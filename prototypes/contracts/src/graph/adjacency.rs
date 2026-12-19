//! Sorted physical edge IDs of a single endpoint and direction. Group by
//! membership count rather than ID distance: a hub may have widely spaced IDs.
use std::collections::BTreeMap;
use std::sync::Arc;

const BLOCK: usize = 256;

#[derive(Debug, Clone)]
pub(super) enum EdgeIds {
    Small(Vec<u64>),
    Paged {
        // Inclusive lower bounds. Removing the first ID need not change a key.
        pages: BTreeMap<u64, Arc<Vec<u64>>>,
        len: usize,
    },
}

impl Default for EdgeIds {
    fn default() -> Self {
        Self::Small(Vec::new())
    }
}

impl PartialEq for EdgeIds {
    fn eq(&self, other: &Self) -> bool {
        // Rebuilds can pack the same membership into different blocks.
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl EdgeIds {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Small(ids) => ids.len(),
            Self::Paged { len, .. } => *len,
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &u64> {
        let (small, pages) = match self {
            Self::Small(ids) => (ids.as_slice(), None),
            Self::Paged { pages, .. } => (&[][..], Some(pages)),
        };
        small.iter().chain(
            pages
                .into_iter()
                .flat_map(|p| p.values())
                .flat_map(|ids| ids.iter()),
        )
    }

    pub(super) fn contains(&self, id: &u64) -> bool {
        match self {
            Self::Small(ids) => ids.binary_search(id).is_ok(),
            Self::Paged { pages, .. } => pages
                .range(..=id)
                .next_back()
                .is_some_and(|(_, ids)| ids.binary_search(id).is_ok()),
        }
    }

    pub(super) fn insert(&mut self, id: u64) -> bool {
        if let Self::Small(ids) = self {
            if ids.len() < BLOCK {
                return insert(ids, id);
            }
            *self = Self::Paged {
                pages: BTreeMap::from([(0, Arc::new(std::mem::take(ids)))]),
                len: BLOCK,
            };
        }
        let Self::Paged { pages, len } = self else {
            unreachable!()
        };
        let key = pages.range(..=id).next_back().map_or(0, |(&k, _)| k);
        let page = pages.entry(key).or_default();
        // Creation and rebuild append monotonically. A boundary append
        // leaves the full previous block shared even across a snapshot.
        if page.len() == BLOCK && id > page[BLOCK - 1] {
            pages.insert(id, Arc::new(vec![id]));
        } else {
            let ids = Arc::make_mut(page);
            if !insert(ids, id) {
                return false;
            }
            if ids.len() > BLOCK {
                let right = ids.split_off(BLOCK / 2);
                pages.insert(right[0], Arc::new(right));
            }
        }
        *len += 1;
        true
    }

    pub(super) fn remove(&mut self, id: &u64) -> bool {
        match self {
            Self::Small(ids) => remove(ids, id),
            Self::Paged { pages, len } => {
                let Some((&key, page)) = pages.range_mut(..=id).next_back() else {
                    return false;
                };
                if !remove(Arc::make_mut(page), id) {
                    return false;
                }
                if page.is_empty() {
                    pages.remove(&key);
                }
                *len -= 1;
                if *len <= BLOCK / 2 {
                    *self = Self::Small(self.iter().copied().collect());
                }
                true
            }
        }
    }

    /// Sorted union for DETACH DELETE. A self-loop occurs in both inputs.
    pub(super) fn union(&self, other: &Self) -> Vec<u64> {
        let mut out = Vec::with_capacity(self.len().max(other.len()));
        let mut right = other.iter().copied().peekable();
        for &left in self.iter() {
            while let Some(id) = right.next_if(|&id| id < left) {
                out.push(id);
            }
            right.next_if_eq(&left);
            out.push(left);
        }
        out.extend(right);
        out
    }
}

fn insert(ids: &mut Vec<u64>, id: u64) -> bool {
    if ids.last().is_none_or(|&last| last < id) {
        ids.push(id);
    } else if let Err(i) = ids.binary_search(&id) {
        ids.insert(i, id);
    } else {
        return false;
    }
    true
}

fn remove(ids: &mut Vec<u64>, id: &u64) -> bool {
    let Ok(i) = ids.binary_search(id) else {
        return false;
    };
    ids.remove(i);
    if ids.capacity() > 8 && ids.len() <= ids.capacity() / 4 {
        ids.shrink_to_fit();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn sparse_hub_copies_only_touched_blocks() {
        let count = 64 * BLOCK;
        let key = |n: usize| n as u64 * 4099;
        let mut old = EdgeIds::default();
        for i in 0..count {
            assert!(old.insert(key(i)));
        }
        let mut next = old.clone();
        assert!(next.insert(key(count)));
        assert!(next.remove(&key(BLOCK)));
        assert!(next.remove(&key(BLOCK + 1)));
        assert_eq!(next.len(), count - 1);
        assert_eq!(old.len(), count);
        assert!(old.contains(&key(BLOCK)));
        assert!(!old.contains(&key(count)));
        let (EdgeIds::Paged { pages: a, .. }, EdgeIds::Paged { pages: b, .. }) = (&old, &next)
        else {
            panic!("expected a paged hub")
        };
        assert_eq!((a.len(), b.len()), (64, 65));
        for (bound, page) in a {
            assert_eq!(Arc::ptr_eq(page, &b[bound]), *bound != key(BLOCK));
        }
    }

    #[test]
    fn split_delete_repack_and_union_match_an_ordered_set() {
        let mut ids = EdgeIds::default();
        let mut set = BTreeSet::new();
        // Force internal splits, sparse blocks, duplicate keys and boundary IDs.
        for id in (0..4096)
            .map(|n| (n * 337) % 4096)
            .chain([u64::MAX, 0, 1, 4095])
        {
            assert_eq!(ids.insert(id), set.insert(id));
            assert!(ids.contains(&id));
        }
        let mut packed = EdgeIds::default();
        for &id in &set {
            assert!(packed.insert(id));
        }
        assert_eq!(packed, ids);
        let old = packed.clone();
        for id in 0..4000 {
            assert_eq!(ids.remove(&id), set.remove(&id));
            assert!(!ids.contains(&id));
            if id % 2 == 0 {
                assert!(packed.remove(&id));
            }
            if id % 257 == 0 {
                assert!(ids.iter().eq(set.iter()));
                assert_eq!(ids.len(), set.len());
            }
        }
        assert!(matches!(ids, EdgeIds::Small(_)));
        assert!(ids.insert(0));
        assert!(packed.insert(0));
        assert!(ids.remove(&u64::MAX));
        assert!(!ids.remove(&u64::MAX));
        assert!(old.contains(&u64::MAX));
        let expected: BTreeSet<_> = packed.iter().chain(ids.iter()).copied().collect();
        assert!(ids.union(&packed).into_iter().eq(expected));
        assert_eq!(ids.union(&packed), packed.union(&ids));
    }
}
