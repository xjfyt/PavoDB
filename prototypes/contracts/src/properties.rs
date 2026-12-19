//! Non-key scalar updates preserve entity identity and adjacency.
use super::{Error, Graph, Result, Value};

fn same_scalar(left: &Value, right: &Value) -> bool {
    left == right
        && (!left.is_f64() || left.as_f64().map(f64::to_bits) == right.as_f64().map(f64::to_bits))
}

impl Graph {
    /// Storage and alias refresh compare flat records, including the sign
    /// of DOUBLE zero. This is deliberately separate from Cypher equality.
    pub fn same_entity(left: &Value, right: &Value) -> bool {
        if std::ptr::eq(left, right) {
            return true;
        }
        let (Some(a), Some(b)) = (left.as_object(), right.as_object()) else {
            return false;
        };
        a.len() == b.len()
            && a.iter()
                .all(|(key, v)| b.get(key).is_some_and(|w| same_scalar(v, w)))
    }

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
        if current
            .get(key)
            .is_some_and(|old| same_scalar(old, &normalized))
        {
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
