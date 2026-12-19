//! Grouping and DISTINCT share numeric and recursive equality. Unlike the
//! equality predicate, two NULLs belong to the same group.
use super::*;
use std::collections::btree_map::Entry;

pub(super) struct Key(Value);

impl Key {
    pub(super) fn into_values(self) -> Result<Vec<Value>> {
        match self.0 {
            Value::Array(values) => Ok(values),
            _ => Err(invalid()),
        }
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        compare(&self.0, &other.0)
    }
}

pub(super) fn unique(
    seen: &mut BTreeSet<Key>,
    mut value: Value,
    budget: &Budget,
) -> Result<Option<Value>> {
    let cost = crate::value_cost(&value);
    budget.tick(cost.div_ceil(64))?;
    // Charge only retained keys, while accounting for comparison work even
    // when the value is a duplicate.
    value.sort_all_objects();
    let key = Key(value);
    if seen.contains(&key) {
        return Ok(None);
    }
    budget.charge(cost.saturating_add(64))?;
    let original = key.0.clone();
    seen.insert(key);
    Ok(Some(original))
}

pub(super) fn append(
    groups: &mut BTreeMap<Key, Vec<Row>>,
    values: Vec<Value>,
    row: Row,
    budget: &Budget,
) -> Result<()> {
    let mut key = Value::Array(values);
    let cost = crate::value_cost(&key);
    budget.tick(cost.div_ceil(64))?;
    key.sort_all_objects();
    budget.charge(size_of::<Row>())?;
    match groups.entry(Key(key)) {
        Entry::Occupied(mut entry) => entry.get_mut().push(row),
        Entry::Vacant(entry) => {
            budget.charge(cost.saturating_add(96))?;
            entry.insert(vec![row]);
        }
    }
    Ok(())
}
