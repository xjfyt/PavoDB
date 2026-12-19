//! The persisted part contains only the catalogue and entities.
//! Derived indexes are rebuilt after decode and checked before commit.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod adjacency;
mod constraints;
mod delta;
mod encoding;
mod indexes;
mod records;
mod shards;
use indexes::Indexes;
pub use records::Records;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Graph {
    pub epoch: u64,
    next_id: u64,
    pub tables: BTreeMap<String, Schema>,
    pub nodes: Records,
    pub edges: Records,
    #[serde(skip)]
    indexes: Indexes,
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
        nodes: impl Into<Records>,
        edges: impl Into<Records>,
    ) -> Result<Self> {
        let mut graph = Self {
            epoch,
            next_id,
            tables,
            nodes: nodes.into(),
            edges: edges.into(),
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
        self.validate_schema(s)
    }
    fn validate_schema(&self, s: &Schema) -> Result<()> {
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
        s.validate_constraints()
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
    /// Return a replacement only if an input requires coercion. A stored
    /// property is valid only when it already has its canonical type.
    pub(crate) fn coercion(s: &Schema, f: &Field, v: &Value) -> Result<Option<Value>> {
        if v.is_null() {
            return if s.primary_key.as_ref() == Some(&f.name) {
                Err(constraint("NULL primary key"))
            } else if s.constraints.required.contains(&f.name) {
                Err(constraint(format!(
                    "{}.{} must not be NULL",
                    s.name, f.name
                )))
            } else {
                Ok(None)
            };
        }
        match f.ty.as_str() {
            "INT64" if v.is_i64() => Ok(None),
            "STRING" if v.is_string() => Ok(None),
            "BOOLEAN" if v.is_boolean() => Ok(None),
            "DOUBLE" if v.is_f64() => Ok(None),
            "DOUBLE" if v.is_number() => Ok(Some(json!(v.as_f64().ok_or_else(corrupt)?))),
            _ => Err(constraint(format!("{} expects {}", f.name, f.ty))),
        }
    }
    fn entity(&self, s: &Schema, mut props: Props) -> Result<Props> {
        if let Some(k) = props
            .keys()
            .find(|k| !s.fields.iter().any(|f| f.name == **k))
        {
            return Err(bind(format!("unknown property {k}")));
        }
        for f in &s.fields {
            let v = props.entry(f.name.clone()).or_insert(Value::Null);
            if let Some(normalized) = Self::coercion(s, f, v)? {
                *v = normalized;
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
        let id = self.insert_node_id(label, props)?;
        self.nodes.get(&id).cloned().ok_or_else(corrupt)
    }

    /// Insert without cloning the stored payload for a RETURN projection.
    pub fn insert_node_id(&mut self, label: &str, props: Props) -> Result<u64> {
        let s = self.table(label, true)?;
        let mut node = self.entity(s, props)?;
        let pk = s.primary_key.as_ref().ok_or_else(corrupt)?.clone();
        let key = node.get(&pk).ok_or_else(corrupt)?;
        if self.indexes.find(label, key).is_some() {
            return Err(constraint(format!("duplicate primary key in {label}")));
        }
        let id = self.allocate(&mut node)?;
        let node = Value::Object(node);
        self.indexes.add(label, &node[&pk], id)?;
        self.nodes.insert(id, node);
        Ok(id)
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
        let id = self.insert_edge_id(label, src, dst, props)?;
        self.edges.get(&id).cloned().ok_or_else(corrupt)
    }

    /// Insert without cloning the stored payload for a RETURN projection.
    pub fn insert_edge_id(&mut self, label: &str, src: u64, dst: u64, props: Props) -> Result<u64> {
        let s = self.table(label, false)?;
        self.check_pair(s, src, dst)?;
        let mut edge = self.entity(s, props)?;
        edge.insert("_src".into(), json!(src));
        edge.insert("_dst".into(), json!(dst));
        let id = self.allocate(&mut edge)?;
        let edge = Value::Object(edge);
        self.edges.insert(id, edge);
        self.indexes.link(id, src, dst);
        Ok(id)
    }
    /// Resolve a typed primary key without fetching the entity.
    pub fn lookup_id(&self, label: &str, key: &Value) -> Option<u64> {
        self.indexes.find(label, key)
    }
    pub fn lookup(&self, label: &str, key: &Value) -> Option<&Value> {
        self.nodes.get(&self.lookup_id(label, key)?)
    }
    fn delete_edge(&mut self, id: u64) -> Result<()> {
        let edge = self.edges.get(&id).ok_or_else(corrupt)?;
        if edge["_id"] != id {
            return Err(corrupt());
        }
        self.indexes.unlink(id, edge)?;
        self.edges.remove(&id);
        Ok(())
    }

    pub fn delete(&mut self, id: u64, detach: bool) -> Result<()> {
        if self.edges.get(&id).is_some() {
            return self.delete_edge(id);
        }
        if self.nodes.get(&id).is_none() {
            return Ok(());
        }
        if self.indexes.incident(id) {
            if !detach {
                return Err(constraint("node has relationships"));
            }
            for edge in self.indexes.incident_ids(id) {
                self.delete_edge(edge)?;
            }
        }
        let node = self.nodes.get(&id).ok_or_else(corrupt)?;
        let label = node["_label"].as_str().ok_or_else(corrupt)?;
        let pk = self
            .tables
            .get(label)
            .and_then(|s| s.primary_key.as_ref())
            .ok_or_else(corrupt)?;
        self.indexes.remove(label, &node[pk], id)?;
        self.nodes.remove(&id);
        Ok(())
    }

    /// Full validation and index rebuild share the row checks used on small commits.
    fn inspect(&self, mut build: Option<&mut Indexes>) -> Result<()> {
        if self.epoch != self.tables.len() as u64 {
            return Err(corrupt());
        }
        for (name, s) in &self.tables {
            if *name != s.name {
                return Err(corrupt());
            }
            self.validate_schema(s)?;
        }
        if build.is_none() {
            self.indexes
                .check_counts(self.nodes.len(), self.edges.len())?;
        }
        for (is_node, records) in [(true, &self.nodes), (false, &self.edges)] {
            for (&id, v) in records.iter() {
                self.inspect_entity(is_node, id, v, build.as_deref_mut())?;
            }
        }
        self.check_unique_keys()
    }
    /// Check a single stored entity against a validated catalogue. Adjacency
    /// and uniqueness require separate checks against the surrounding data.
    #[doc(hidden)]
    pub fn check_record(&self, is_node: bool, id: u64, v: &Value) -> Result<&Schema> {
        if id == 0
            || id > self.next_id
            || v["_id"] != id
            || (!is_node && self.nodes.get(&id).is_some())
        {
            return Err(corrupt());
        }
        let label = v["_label"].as_str().ok_or_else(corrupt)?;
        let schema = self.table(label, is_node)?;
        let fields = v.as_object().ok_or_else(corrupt)?;
        let reserved = if is_node { 2 } else { 4 };
        if fields.len() != schema.fields.len() + reserved {
            return Err(corrupt());
        }
        for f in &schema.fields {
            let value = fields.get(&f.name).ok_or_else(corrupt)?;
            if Self::coercion(schema, f, value)?.is_some() {
                return Err(corrupt());
            }
        }
        Ok(schema)
    }

    fn inspect_entity(
        &self,
        is_node: bool,
        id: u64,
        v: &Value,
        build: Option<&mut Indexes>,
    ) -> Result<()> {
        let schema = self.check_record(is_node, id, v)?;
        let label = schema.name.as_str();
        if let Some(pk) = &schema.primary_key {
            if let Some(idx) = build {
                idx.add(label, &v[pk], id)?;
            } else if self.indexes.find(label, &v[pk]) != Some(id) {
                return Err(corrupt());
            }
        } else {
            let src = v["_src"].as_u64().ok_or_else(corrupt)?;
            let dst = v["_dst"].as_u64().ok_or_else(corrupt)?;
            self.check_pair(schema, src, dst)?;
            if let Some(idx) = build {
                idx.link(id, src, dst);
            } else if !self.indexes.linked(id, src, dst) {
                return Err(corrupt());
            }
        }
        Ok(())
    }
    pub fn rebuild(&mut self) -> Result<()> {
        let mut indexes = Indexes::default();
        self.inspect(Some(&mut indexes))?;
        self.indexes = indexes;
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        self.inspect(None)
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
                constraints: Default::default(),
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

#[cfg(test)]
mod snapshot_tests {
    use super::*;

    #[test]
    fn legacy_map_and_strongly_typed_primary_keys() -> Result<()> {
        let raw = json!({
            "epoch":1, "next_id":300,
            "tables":{"N":{"name":"N","primary_key":"key","fields":[{"name":"key","ty":"STRING"}],"endpoints":[]}},
            "nodes":{"1":{"_label":"N","_id":1,"key":"42"},"300":{"_label":"N","_id":300,"key":"a\"b"}},
            "edges":{}
        });
        let mut g: Graph = serde_json::from_value(raw.clone()).unwrap();
        assert!(g.validate().is_err());
        g.rebuild()?;
        assert!(g.lookup("N", &json!(42)).is_none());
        assert_eq!(g.lookup("N", &json!("42")).unwrap()["_id"], 1);
        assert_eq!(g.lookup("N", &json!("a\"b")).unwrap()["_id"], 300);
        assert_eq!(serde_json::to_value(&g).unwrap(), raw);
        let mut extra = g.clone();
        extra.indexes.link(7, 1, 300);
        assert!(extra.validate().is_err());
        let mut extra = g.clone();
        extra.indexes.add("N", &json!("extra"), 1)?;
        assert!(extra.validate().is_err());
        g.delete(1, false)?;
        g.delete(300, false)?;
        g.validate()?;
        assert!(g.nodes.is_empty());
        assert!(g.lookup("N", &json!("42")).is_none());
        Ok(())
    }
}
