//! Memory pages only. Both disk formats still use individual, ordered u64 keys.
use super::Value;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::ops::Index;
use std::sync::Arc;

const PAGE_SIZE: u64 = 256;
type Page = BTreeMap<u64, Arc<Value>>;
type Pages = BTreeMap<u64, Arc<Page>>;

/// Cloning shares the directory. A mutation copies at most one page of
/// references and, for in-place updates, only the touched entity payload.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Records {
    pages: Arc<Pages>,
    len: usize,
}

impl Records {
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
        let page = Arc::make_mut(&mut self.pages)
            .entry(id / PAGE_SIZE)
            .or_default();
        if Arc::make_mut(page).insert(id, Arc::new(value)).is_none() {
            self.len += 1;
        }
    }

    pub(super) fn remove(&mut self, id: &u64) -> Option<Arc<Value>> {
        self.get(id)?;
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
