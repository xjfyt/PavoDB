//! Memory pages only. Both disk formats still use individual, ordered u64 keys.
use super::Value;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Index;
use std::sync::{Arc, OnceLock, Weak};

const PAGE_SIZE: u64 = 256;
type Page = BTreeMap<u64, Arc<Value>>;
type Pages = BTreeMap<u64, Arc<Page>>;

/// Cloning shares the directory. A mutation copies at most one page of
/// references and, for in-place updates, only the touched entity payload.
#[derive(Debug, Clone, Default)]
pub struct Records {
    pages: Arc<Pages>,
    len: usize,
    changes: Option<Box<Changes>>,
    counts: OnceLock<Arc<BTreeMap<String, usize>>>,
}

#[derive(Clone, Debug)]
struct Changes {
    origin: Weak<Pages>,
    ids: BTreeSet<u64>,
}

impl PartialEq for Records {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.pages == other.pages
    }
}

impl Records {
    /// Decode ordered disk rows directly into final pages. Reject duplicates or
    /// non-monotone IDs instead of silently overwriting a previous value.
    pub fn try_from_ordered(
        rows: impl IntoIterator<Item = crate::Result<(u64, Value)>>,
    ) -> crate::Result<Self> {
        let mut records = Self::default();
        let mut prev = 0;
        for row in rows {
            let (id, value) = row?;
            if id <= prev {
                return Err(super::corrupt());
            }
            records.insert(id, value);
            prev = id;
        }
        Ok(records)
    }

    pub(super) fn track(&mut self) {
        self.changes = Some(Box::new(Changes {
            origin: Arc::downgrade(&self.pages),
            ids: BTreeSet::new(),
        }));
    }

    pub(super) fn forget_changes(&mut self) {
        self.changes = None;
    }

    /// Per-snapshot histogram, published only after an entire successful scan.
    /// A concurrent reader may build its own copy with an independent budget.
    pub fn label_count(&self, label: &str, budget: &crate::Budget) -> crate::Result<usize> {
        budget.check()?;
        if let Some(counts) = self.counts.get() {
            return Ok(counts.get(label).copied().unwrap_or(0));
        }
        let mut counts = BTreeMap::<String, usize>::new();
        for value in self.values() {
            budget.tick(1)?;
            let name = value["_label"].as_str().ok_or_else(super::corrupt)?;
            if let Some(n) = counts.get_mut(name) {
                *n += 1
            } else {
                budget.charge(name.len() + 96)?;
                counts.insert(name.to_owned(), 1);
            }
        }
        let n = counts.get(label).copied().unwrap_or(0);
        budget.check()?;
        let _ = self.counts.set(Arc::new(counts));
        Ok(n)
    }

    fn touch(&mut self, id: u64) {
        self.counts.take();
        if let Some(changes) = &mut self.changes {
            changes.ids.insert(id);
            if changes.ids.len() > super::delta::LIMIT {
                self.forget_changes();
            }
        }
    }

    /// Superset of the changed keys, only when bound to exactly this directory.
    /// A missing set requires the caller to compare the snapshots directly.
    pub fn touched_since(&self, before: &Self) -> Option<&BTreeSet<u64>> {
        let changes = self.changes.as_ref()?;
        Weak::ptr_eq(&changes.origin, &Arc::downgrade(&before.pages)).then_some(&changes.ids)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, id: &u64) -> Option<&Value> {
        self.pages.get(&(id / PAGE_SIZE))?.get(id).map(Arc::as_ref)
    }

    pub fn get_mut(&mut self, id: &u64) -> Option<&mut Value> {
        self.touch(*id);
        let page = Arc::make_mut(&mut self.pages).get_mut(&(id / PAGE_SIZE))?;
        Arc::make_mut(page).get_mut(id).map(Arc::make_mut)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u64, &Value)> {
        self.pages.values().flat_map(|page| entries(page))
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.iter().map(|(_, value)| value)
    }

    /// Walk both sides with this filter to merge only unshared pages. Arc
    /// identity is conclusive while both snapshots are pinned and immutable.
    /// Within changed pages, compare by key and value as usual.
    pub fn unshared_pages<'a>(
        &'a self,
        other: &'a Self,
    ) -> impl Iterator<Item = (&'a u64, &'a Value)> {
        let shared = Arc::ptr_eq(&self.pages, &other.pages);
        self.pages
            .iter()
            .take(if shared { 0 } else { self.pages.len() })
            .filter(|&(id, page)| {
                !other
                    .pages
                    .get(id)
                    .is_some_and(|old| Arc::ptr_eq(old, page))
            })
            .flat_map(|(_, page)| entries(page))
    }

    pub(super) fn insert(&mut self, id: u64, value: Value) {
        self.touch(id);
        let page = Arc::make_mut(&mut self.pages)
            .entry(id / PAGE_SIZE)
            .or_default();
        if Arc::make_mut(page).insert(id, Arc::new(value)).is_none() {
            self.len += 1;
        }
    }

    pub(super) fn remove(&mut self, id: &u64) -> Option<Arc<Value>> {
        self.get(id)?;
        self.touch(*id);
        let key = id / PAGE_SIZE;
        let dir = Arc::make_mut(&mut self.pages);
        let page = Arc::make_mut(dir.get_mut(&key)?);
        let value = page.remove(id)?;
        self.len -= 1;
        if page.is_empty() {
            dir.remove(&key);
        }
        Some(value)
    }
}

fn entries(page: &Page) -> impl Iterator<Item = (&u64, &Value)> {
    page.iter().map(|(id, value)| (id, value.as_ref()))
}

impl Index<&u64> for Records {
    type Output = Value;
    fn index(&self, id: &u64) -> &Self::Output {
        self.get(id).expect("missing entity")
    }
}

impl<'a> IntoIterator for &'a Records {
    type Item = (&'a u64, &'a Value);
    type IntoIter = Box<dyn Iterator<Item = Self::Item> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

impl From<BTreeMap<u64, Value>> for Records {
    fn from(rows: BTreeMap<u64, Value>) -> Self {
        let mut records = Self::default();
        for (key, value) in rows {
            records.insert(key, value);
        }
        records
    }
}

// Only v1 snapshots serialize Records as a single map. Do not encode pages,
// reference counts or the derived length.
impl Serialize for Records {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.iter())
    }
}

impl<'de> Deserialize<'de> for Records {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BTreeMap::<u64, Value>::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordered_ingest_does_not_mask_invalid_identity_sequences() {
        for ids in [[1, 1], [0, 1], [2, 1]] {
            assert!(Records::try_from_ordered(ids.map(|id| Ok((id, Value::Null)))).is_err());
        }
        let r = Records::try_from_ordered([1, 256, 257].map(|id| Ok((id, Value::Null)))).unwrap();
        assert_eq!(r.len(), 3);
    }
}
