//! Two 4-bit directory levels. First mutation of a shared partition copies
//! at most 16 group pointers, 16 map pointers and the affected map.
//! Only sorted adjacency sets (never partition order) escape to traversal.
use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

type Group<K, V> = [Option<Arc<BTreeMap<K, V>>>; 16];

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Shards<K, V> {
    parts: [Option<Arc<Group<K, V>>>; 16],
    len: usize,
}

pub(super) trait Partition {
    fn bucket(&self) -> u8;
    fn location(&self) -> (usize, usize) {
        let part = usize::from(self.bucket());
        (part >> 4, part & 15)
    }
}
impl Partition for u64 {
    fn bucket(&self) -> u8 {
        // Multiplicative hashing distributes increasing and strided IDs.
        (self.wrapping_mul(0x9e3779b97f4a7c15) >> 56) as u8
    }
}
impl Partition for i64 {
    fn bucket(&self) -> u8 {
        (*self as u64).bucket()
    }
}
impl Partition for str {
    fn bucket(&self) -> u8 {
        let mut hash = DefaultHasher::new();
        self.hash(&mut hash);
        hash.finish() as u8
    }
}
impl Partition for String {
    fn bucket(&self) -> u8 {
        self.as_str().bucket()
    }
}

impl<K: Ord + Clone + Partition, V: Clone> Shards<K, V> {
    pub(super) fn len(&self) -> usize {
        self.len
    }
    pub(super) fn get<Q: Partition + Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let (i, j) = key.location();
        self.parts[i].as_ref()?[j].as_ref()?.get(key)
    }
    pub(super) fn values(&self) -> impl Iterator<Item = &V> {
        self.parts
            .iter()
            .flatten()
            .flat_map(|group| group.iter().flatten())
            .flat_map(|map| map.values())
    }
    pub(super) fn entry(&mut self, key: K, value: impl FnOnce() -> V) -> (&mut V, bool) {
        use std::collections::btree_map::Entry;
        let (i, j) = key.location();
        let group = Arc::make_mut(self.parts[i].get_or_insert_with(Arc::default));
        let map = Arc::make_mut(group[j].get_or_insert_with(Arc::default));
        match map.entry(key) {
            Entry::Occupied(e) => (e.into_mut(), false),
            Entry::Vacant(e) => {
                self.len += 1;
                (e.insert(value()), true)
            }
        }
    }
    pub(super) fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let (i, j) = key.location();
        let group = Arc::make_mut(self.parts[i].as_mut()?);
        Arc::make_mut(group[j].as_mut()?).get_mut(key)
    }
    pub(super) fn remove<Q: Partition + Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let (i, j) = key.location();
        let group = Arc::make_mut(self.parts[i].as_mut()?);
        let map = Arc::make_mut(group[j].as_mut()?);
        let old = map.remove(key)?;
        self.len -= 1;
        if map.is_empty() {
            group[j] = None;
            if group.iter().all(Option::is_none) {
                self.parts[i] = None
            }
        }
        Some(old)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn colliding_keys_survive_detach_without_copying_other_partitions() {
        let mut old = Shards::default();
        for n in 0..1024 {
            assert!(old.entry(n.to_string(), || n).1)
        }
        let mut next = old.clone();
        assert_eq!(next.remove("95"), Some(95));
        assert_eq!(old.get("95"), Some(&95));
        assert_eq!(next.len(), 1023);
        for (i, group) in old.parts.iter().enumerate() {
            if let Some(group) = group
                && i != "95".location().0
            {
                assert!(Arc::ptr_eq(group, next.parts[i].as_ref().unwrap()))
            }
        }
        for n in 0..1024 {
            assert_eq!(next.get(&n.to_string()).copied(), (n != 95).then_some(n));
            next.remove(&n.to_string());
        }
        assert_eq!(next, Shards::default());
    }
}
