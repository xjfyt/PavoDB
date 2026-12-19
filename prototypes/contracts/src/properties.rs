//! Non-key scalar updates preserve entity identity and adjacency.
use super::{Error, Graph, Props, Result, Value};

impl Graph {
    /// Validate the replacement with the same coercions used on insertion.
    /// A failure leaves this record and its indexes untouched. The enclosing
    /// write transaction owns statement-level rollback across records.
    pub fn update(&mut self, id: u64, key: &str, value: Value) -> Result<()> {
        let missing = || Error::new("execute", "entity no longer exists");
        let current = self
            .nodes
            .get(&id)
            .or_else(|| self.edges.get(&id))
            .ok_or_else(missing)?;
        let label = current["_label"].as_str().ok_or_else(missing)?;
        let schema = self.tables.get(label).ok_or_else(missing)?;
        if schema.primary_key.as_deref() == Some(key) {
            return Err(Error::new("constraint", "primary keys are immutable"));
        }
        if key.starts_with('_') || !schema.fields.iter().any(|field| field.name == key) {
            return Err(Error::new(
                "bind",
                format!("unknown or reserved property {key}"),
            ));
        }
        let mut props = Props::new();
        for field in &schema.fields {
            if field.name != key {
                props.insert(field.name.clone(), current[&field.name].clone());
            }
        }
        props.insert(key.to_owned(), value);
        let mut normalized = self.entity(schema, props)?;
        let records = if schema.is_node() {
            &mut self.nodes
        } else {
            &mut self.edges
        };
        let slot = records
            .get_mut(&id)
            .and_then(|v| v.get_mut(key))
            .ok_or_else(missing)?;
        *slot = normalized.remove(key).ok_or_else(missing)?;
        Ok(())
    }
}
