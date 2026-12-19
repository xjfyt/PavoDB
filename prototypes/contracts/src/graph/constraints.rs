//! Optional business keys. These are final-state checks: two rows can
//! exchange a key through intermediate duplicates in a single transaction.
use super::*;

impl Schema {
    pub(super) fn validate_constraints(&self) -> Result<()> {
        if self.constraints.is_empty() {
            return Ok(());
        }
        let fields: BTreeMap<_, _> = self
            .fields
            .iter()
            .map(|f| (f.name.as_str(), f.ty.as_str()))
            .collect();
        if self
            .constraints
            .required
            .iter()
            .any(|name| !fields.contains_key(name.as_str()))
        {
            return Err(bind("NOT NULL requires a declared property"));
        }
        if self.constraints.unique.len() > 8 {
            return Err(bind("at most 8 UNIQUE constraints per table"));
        }
        let mut seen = BTreeSet::new();
        for key in &self.constraints.unique {
            let names = key.iter().collect::<BTreeSet<_>>();
            if !(1..=8).contains(&key.len()) || key.len() != names.len() || !seen.insert(names) {
                return Err(bind(
                    "invalid or duplicate UNIQUE key (1..8 distinct fields)",
                ));
            }
            for name in key {
                match fields.get(name.as_str()).copied() {
                    Some("STRING" | "INT64" | "BOOLEAN") => {}
                    Some(_) => return Err(Error::new("unsupported", "DOUBLE in UNIQUE key")),
                    None => return Err(bind(format!("unknown UNIQUE field {name}"))),
                }
            }
        }
        Ok(())
    }
}

#[derive(PartialOrd, Ord, PartialEq, Eq)]
enum Part<'a> {
    Text(&'a str),
    Integer(i64),
    Boolean(bool),
}

impl Graph {
    // Build one borrowed tuple set at a time, without copying user strings.
    // No per-entity work for a graph without composite constraints.
    pub(super) fn check_unique_keys(&self) -> Result<()> {
        for schema in self.tables.values() {
            let records = if schema.is_node() {
                &self.nodes
            } else {
                &self.edges
            };
            for key in &schema.constraints.unique {
                let mut seen = BTreeSet::new();
                'rows: for (_, row) in records.iter() {
                    if row["_label"] != schema.name {
                        continue;
                    }
                    let mut values = Vec::with_capacity(key.len());
                    for field in key {
                        values.push(match &row[field] {
                            Value::Null => continue 'rows,
                            Value::String(s) => Part::Text(s),
                            Value::Number(n) => Part::Integer(n.as_i64().ok_or_else(corrupt)?),
                            Value::Bool(b) => Part::Boolean(*b),
                            _ => return Err(corrupt()),
                        });
                    }
                    if !seen.insert(values) {
                        return Err(constraint(format!(
                            "duplicate UNIQUE key on {} ({})",
                            schema.name,
                            key.join(", ")
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}
