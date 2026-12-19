//! The persisted part contains only the catalogue and entities.
//! Derived indexes are rebuilt after decode and checked before commit.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

type Adj = BTreeMap<u64, BTreeSet<u64>>;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Graph {
    pub epoch: u64,
    next_id: u64,
    pub tables: BTreeMap<String, Schema>,
    pub nodes: BTreeMap<u64, Value>,
    pub edges: BTreeMap<u64, Value>,
    #[serde(skip)]
    indexes: Indexes,
}
#[derive(Debug, Default, Clone, PartialEq)]
struct Indexes {
    primary: BTreeMap<(String, String), u64>,
    outgoing: Adj,
    incoming: Adj,
}
fn constraint(reason: impl Into<String>) -> Error {
    Error::new("constraint", reason)
}
fn bind(reason: impl Into<String>) -> Error {
    Error::new("bind", reason)
}
fn corrupt() -> Error {
    Error::new("storage", "inconsistent graph snapshot")
}

impl Graph {
    /// Largest allocated identity, including deleted records. Never infer this from live keys.
    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    /// Assemble an untrusted record stream and validate it before handing out a graph.
    pub fn from_records(
        epoch: u64,
        next_id: u64,
        tables: BTreeMap<String, Schema>,
        nodes: BTreeMap<u64, Value>,
        edges: BTreeMap<u64, Value>,
    ) -> Result<Self> {
        let mut graph = Self {
            epoch,
            next_id,
            tables,
            nodes,
            edges,
            indexes: Indexes::default(),
        };
        graph.rebuild()?;
        Ok(graph)
    }

    pub fn check_schema(&self, s: &Schema, if_not_exists: bool) -> Result<()> {
        if let Some(old) = self.tables.get(&s.name) {
            return if if_not_exists && s == old {
                Ok(())
            } else {
                Err(constraint(format!("table {} already exists", s.name)))
            };
        }
        if s.name.is_empty() {
            return Err(bind("empty table name"));
        }
        let mut names = BTreeSet::new();
        for f in &s.fields {
            if f.name.is_empty() || f.name.starts_with('_') || !names.insert(&f.name) {
                return Err(bind(format!(
                    "invalid, reserved or duplicate property {}",
                    f.name
                )));
            }
            if !matches!(f.ty.as_str(), "INT64" | "STRING" | "BOOLEAN" | "DOUBLE") {
                return Err(Error::new("unsupported", format!("property type {}", f.ty)));
            }
        }
        if s.is_node() {
            let key = s
                .primary_key
                .as_ref()
                .ok_or_else(|| bind("missing primary key"))?;
            if !s
                .fields
                .iter()
                .any(|f| &f.name == key && matches!(f.ty.as_str(), "INT64" | "STRING"))
            {
                return Err(bind("primary key must name an INT64 or STRING field"));
            }
        } else {
            if s.primary_key.is_some() {
                return Err(bind("relationship cannot have a primary key"));
            }
            let mut pairs = BTreeSet::new();
            for pair in &s.endpoints {
                if !pairs.insert(pair) {
                    return Err(bind("duplicate endpoint pair"));
                }
                for n in [&pair.0, &pair.1] {
                    if !self.tables.get(n).is_some_and(Schema::is_node) {
                        return Err(bind(format!("unknown node table {n}")));
                    }
                }
            }
        }
        Ok(())
    }
    pub fn create_table(&mut self, schema: Schema, if_not_exists: bool) -> Result<()> {
        self.check_schema(&schema, if_not_exists)?;
        if !self.tables.contains_key(&schema.name) {
            self.epoch = self.epoch.checked_add(1).ok_or_else(corrupt)?;
            self.tables.insert(schema.name.clone(), schema);
        }
        Ok(())
    }
    fn table(&self, name: &str, node: bool) -> Result<&Schema> {
        self.tables
            .get(name)
            .filter(|s| s.is_node() == node)
            .ok_or_else(|| bind(format!("wrong or missing table {name}")))
    }
    pub(crate) fn entity(&self, s: &Schema, mut props: Props) -> Result<Props> {
        if let Some(k) = props
            .keys()
            .find(|k| !s.fields.iter().any(|f| f.name == **k))
        {
            return Err(bind(format!("unknown property {k}")));
        }
        for f in &s.fields {
            let v = props.entry(f.name.clone()).or_insert(Value::Null);
            if v.is_null() {
                if s.primary_key.as_ref() == Some(&f.name) {
                    return Err(constraint("NULL primary key"));
                }
                continue;
            }
            match f.ty.as_str() {
                "INT64" if v.is_i64() => {}
                "STRING" if v.is_string() => {}
                "BOOLEAN" if v.is_boolean() => {}
                "DOUBLE" if v.is_number() => *v = json!(v.as_f64().ok_or_else(corrupt)?),
                _ => return Err(constraint(format!("{} expects {}", f.name, f.ty))),
            }
        }
        props.insert("_label".into(), json!(s.name));
        Ok(props)
    }
    fn allocate(&mut self, props: &mut Props) -> Result<u64> {
        let id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| constraint("entity id exhausted"))?;
        self.next_id = id;
        props.insert("_id".into(), json!(id));
        Ok(id)
    }
    pub fn insert_node(&mut self, label: &str, props: Props) -> Result<Value> {
        let s = self.table(label, true)?;
        let mut node = self.entity(s, props)?;
        let key = (
            label.to_owned(),
            node[s.primary_key.as_ref().ok_or_else(corrupt)?].to_string(),
        );
        if self.indexes.primary.contains_key(&key) {
            return Err(constraint(format!("duplicate primary key in {label}")));
        }
        let id = self.allocate(&mut node)?;
        let node = Value::Object(node);
        self.indexes.primary.insert(key, id);
        self.nodes.insert(id, node.clone());
        Ok(node)
    }
    fn check_pair(&self, s: &Schema, from: u64, to: u64) -> Result<()> {
        let label = |id| {
            self.nodes
                .get(&id)
                .and_then(|v| v["_label"].as_str())
                .ok_or_else(|| constraint("missing endpoint"))
        };
        let (src, dst) = (label(from)?, label(to)?);
        if !s.endpoints.iter().any(|(a, b)| a == src && b == dst) {
            return Err(constraint("invalid endpoint pair"));
        }
        Ok(())
    }
    pub fn insert_edge(&mut self, label: &str, src: u64, dst: u64, props: Props) -> Result<Value> {
        let s = self.table(label, false)?;
        self.check_pair(s, src, dst)?;
        let mut edge = self.entity(s, props)?;
        edge.insert("_src".into(), json!(src));
        edge.insert("_dst".into(), json!(dst));
        let id = self.allocate(&mut edge)?;
        let edge = Value::Object(edge);
        self.edges.insert(id, edge.clone());
        self.indexes.link(id, src, dst);
        Ok(edge)
    }
    pub fn lookup(&self, label: &str, key: &Value) -> Option<&Value> {
        self.nodes.get(
            self.indexes
                .primary
                .get(&(label.to_owned(), key.to_string()))?,
        )
    }
    pub fn neighbors(&self, id: u64, dir: Direction) -> impl Iterator<Item = (&Value, &Value)> {
        let out = self
            .indexes
            .outgoing
            .get(&id)
            .filter(|_| dir != Direction::In);
        let incoming = self
            .indexes
            .incoming
            .get(&id)
            .filter(|_| dir != Direction::Out);
        out.into_iter()
            .flatten()
            .map(|e| (e, "_dst"))
            .chain(
                incoming
                    .into_iter()
                    .flatten()
                    .filter(move |e| dir != Direction::Both || self.edges[e]["_src"] != id)
                    .map(|e| (e, "_src")),
            )
            .filter_map(|(e, key)| {
                let edge = self.edges.get(e)?;
                Some((edge, self.nodes.get(&edge[key].as_u64()?)?))
            })
    }
    pub fn delete(&mut self, id: u64, detach: bool) -> Result<()> {
        if let Some(edge) = self.edges.remove(&id) {
            for (index, key) in [
                (&mut self.indexes.outgoing, "_src"),
                (&mut self.indexes.incoming, "_dst"),
            ] {
                let node = edge[key].as_u64().ok_or_else(corrupt)?;
                let set = index.get_mut(&node).ok_or_else(corrupt)?;
                set.remove(&id);
                if set.is_empty() {
                    index.remove(&node);
                }
            }
            return Ok(());
        }
        let Some(node) = self.nodes.get(&id) else {
            return Ok(());
        };
        let label = node["_label"].as_str().ok_or_else(corrupt)?;
        let pk = self
            .table(label, true)?
            .primary_key
            .as_ref()
            .ok_or_else(corrupt)?;
        let key = (label.to_owned(), node[pk].to_string());
        let incident = self
            .neighbors(id, Direction::Both)
            .map(|(e, _)| e["_id"].as_u64().ok_or_else(corrupt))
            .collect::<Result<Vec<_>>>()?;
        if !detach && !incident.is_empty() {
            return Err(constraint("node has relationships"));
        }
        for edge in incident {
            self.delete(edge, false)?;
        }
        self.indexes.primary.remove(&key);
        self.nodes.remove(&id);
        Ok(())
    }
    fn derive_indexes(&self) -> Result<Indexes> {
        let mut check = Self::default();
        for node in [true, false] {
            for (name, s) in &self.tables {
                if *name != s.name {
                    return Err(corrupt());
                }
                if node == s.is_node() {
                    check.create_table(s.clone(), false)?
                }
            }
        }
        if self.epoch != check.epoch {
            return Err(corrupt());
        }
        let mut idx = Indexes::default();
        for (is_node, records) in [(true, &self.nodes), (false, &self.edges)] {
            for (&id, v) in records {
                if id == 0
                    || id > self.next_id
                    || v["_id"] != id
                    || (!is_node && self.nodes.contains_key(&id))
                {
                    return Err(corrupt());
                }
                let label = v["_label"].as_str().ok_or_else(corrupt)?;
                let schema = self.table(label, is_node)?;
                let mut p = v.as_object().ok_or_else(corrupt)?.clone();
                p.remove("_id");
                p.remove("_label");
                if let Some(pk) = &schema.primary_key {
                    if idx
                        .primary
                        .insert((label.to_owned(), v[pk].to_string()), id)
                        .is_some()
                    {
                        return Err(corrupt());
                    }
                } else {
                    let src = p
                        .remove("_src")
                        .and_then(|x| x.as_u64())
                        .ok_or_else(corrupt)?;
                    let dst = p
                        .remove("_dst")
                        .and_then(|x| x.as_u64())
                        .ok_or_else(corrupt)?;
                    self.check_pair(schema, src, dst)?;
                    idx.link(id, src, dst);
                }
                if p.len() != schema.fields.len() {
                    return Err(corrupt());
                }
                let normalized = self.entity(schema, p)?;
                if normalized.iter().any(|(k, x)| v.get(k) != Some(x)) {
                    return Err(corrupt());
                }
            }
        }
        Ok(idx)
    }
    pub fn rebuild(&mut self) -> Result<()> {
        self.indexes = self.derive_indexes()?;
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        if self.derive_indexes()? != self.indexes {
            return Err(corrupt());
        }
        Ok(())
    }
}
impl Indexes {
    fn link(&mut self, id: u64, src: u64, dst: u64) {
        self.outgoing.entry(src).or_default().insert(id);
        self.incoming.entry(dst).or_default().insert(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_corrupt_keys_and_stale_secondary_index() -> Result<()> {
        let mut graph = Graph::default();
        graph.create_table(
            Schema {
                name: "N".into(),
                fields: vec![Field {
                    name: "key".into(),
                    ty: "STRING".into(),
                }],
                primary_key: Some("key".into()),
                endpoints: vec![],
            },
            false,
        )?;
        let a = graph.insert_node("N", Props::from_iter([("key".into(), json!("first"))]))?;
        graph.insert_node("N", Props::from_iter([("key".into(), json!("second"))]))?;
        graph.validate()?;
        let id = a["_id"].as_u64().unwrap();
        graph.nodes.get_mut(&id).unwrap()["key"] = json!("changed");
        assert!(graph.validate().is_err());
        graph.rebuild()?;
        assert_eq!(graph.lookup("N", &json!("changed")).unwrap()["_id"], id);
        graph.nodes.get_mut(&id).unwrap()["key"] = json!("second");
        assert!(graph.rebuild().is_err());
        Ok(())
    }
}
