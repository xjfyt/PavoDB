//! Non-key scalar updates preserve entity identity and adjacency.
use super::{Error, Graph, Result, Value};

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
        let field = schema
            .fields
            .iter()
            .find(|field| field.name == key && !key.starts_with('_'))
            .ok_or_else(|| Error::new("bind", format!("unknown or reserved property {key}")))?;
        let normalized = Self::coercion(schema, field, &value)?.unwrap_or(value);
        // Avoid detaching a shared page for idempotent updates. JSON equality
        // alone would incorrectly skip a change from +0.0 to -0.0.
        if current.get(key).is_some_and(|old| {
            *old == normalized
                && (!old.is_f64()
                    || old.as_f64().map(f64::to_bits) == normalized.as_f64().map(f64::to_bits))
        }) {
            return Ok(());
        }
        let records = if schema.is_node() {
            &mut self.nodes
        } else {
            &mut self.edges
        };
        let slot = records
            .get_mut(&id)
            .and_then(|v| v.get_mut(key))
            .ok_or_else(missing)?;
        *slot = normalized;
        Ok(())
    }
}
