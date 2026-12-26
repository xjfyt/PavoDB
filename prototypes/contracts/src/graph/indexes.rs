//! Attribute-only writes leave all indexes shared. For structural edits
//! copy the affected partitions and adjacency blocks on first use.
use super::adjacency::EdgeIds;
use super::shards::Shards;
use super::{Direction, Graph, Result, Value, corrupt};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

type Buckets = Shards<u64, Arc<EdgeIds>>;
type Primary = BTreeMap<String, Arc<Keys>>;

#[derive(Debug, Default, Clone, PartialEq)]
struct Keys {
    integers: Shards<i64, u64>,
    strings: Shards<String, u64>,
}

impl Keys {
    fn len(&self) -> usize {
        self.integers.len() + self.strings.len()
    }
}

#[derive(Debug, Default, Clone)]
pub(super) struct Indexes {
    primary: Arc<Primary>,
    outgoing: Arc<Buckets>,
    incoming: Arc<Buckets>,
    changes: Option<Box<Changes>>,
}

// Index edits are private. Only successful edits to the exact ID contribute
// to counts. Rejected or partial edits must never lose another ID's membership.
#[derive(Debug, Clone)]
pub(super) struct Changes {
    primary: Weak<Primary>,
    outgoing: Weak<Buckets>,
    incoming: Weak<Buckets>,
    pub(super) ids: BTreeSet<u64>,
    pub(super) nodes: isize,
    pub(super) edges: isize,
}

impl PartialEq for Indexes {
    fn eq(&self, other: &Self) -> bool {
        self.primary == other.primary
            && self.outgoing == other.outgoing
            && self.incoming == other.incoming
    }
}

impl Indexes {
    pub(super) fn track(&mut self) {
        self.changes = Some(Box::new(Changes {
            primary: Arc::downgrade(&self.primary),
            outgoing: Arc::downgrade(&self.outgoing),
            incoming: Arc::downgrade(&self.incoming),
            ids: BTreeSet::new(),
            nodes: 0,
            edges: 0,
        }));
    }

    pub(super) fn forget_changes(&mut self) {
        self.changes = None;
    }

    pub(super) fn changes_since(&self, before: &Self) -> Option<&Changes> {
        let c = self.changes.as_deref()?;
        (Weak::ptr_eq(&c.primary, &Arc::downgrade(&before.primary))
            && Weak::ptr_eq(&c.outgoing, &Arc::downgrade(&before.outgoing))
            && Weak::ptr_eq(&c.incoming, &Arc::downgrade(&before.incoming)))
        .then_some(c)
    }

    fn touch(&mut self, id: u64, nodes: isize, edges: isize) {
        if let Some(c) = &mut self.changes {
            c.ids.insert(id);
            c.nodes += nodes;
            c.edges += edges;
            if c.ids.len() > super::delta::LIMIT {
                self.forget_changes();
            }
        }
    }

    pub(super) fn incident(&self, id: u64) -> bool {
        self.outgoing.get(&id).is_some() || self.incoming.get(&id).is_some()
    }

    /// Use index keys directly. A malformed payload must never redirect
    /// deletion to another ID, including back to the node being detached.
    pub(super) fn incident_ids(&self, id: u64) -> Vec<u64> {
        match (self.outgoing.get(&id), self.incoming.get(&id)) {
            (Some(out), Some(input)) => out.union(input),
            (Some(set), None) | (None, Some(set)) => set.iter().copied().collect(),
            (None, None) => Vec::new(),
        }
    }

    pub(super) fn find(&self, label: &str, key: &Value) -> Option<u64> {
        let keys = self.primary.get(label)?;
        if let Some(s) = key.as_str() {
            keys.strings.get(s).copied()
        } else {
            keys.integers.get(&key.as_i64()?).copied()
        }
    }

    pub(super) fn add(&mut self, label: &str, key: &Value, id: u64) -> Result<()> {
        if !key.is_string() && !key.is_i64() {
            return Err(corrupt());
        }
        let table = Arc::make_mut(&mut self.primary)
            .entry(label.to_owned())
            .or_default();
        let keys = Arc::make_mut(table);
        let inserted = if let Some(s) = key.as_str() {
            keys.strings.entry(s.to_owned(), || id).1
        } else {
            keys.integers
                .entry(key.as_i64().ok_or_else(corrupt)?, || id)
                .1
        };
        if !inserted {
            return Err(corrupt());
        }
        self.touch(id, 1, 0);
        Ok(())
    }

    pub(super) fn remove(&mut self, label: &str, key: &Value, id: u64) -> Result<()> {
        if self.find(label, key) != Some(id) {
            return Err(corrupt());
        }
        let primary = Arc::make_mut(&mut self.primary);
        let keys = Arc::make_mut(primary.get_mut(label).ok_or_else(corrupt)?);
        let previous = if let Some(s) = key.as_str() {
            keys.strings.remove(s)
        } else {
            keys.integers.remove(&key.as_i64().ok_or_else(corrupt)?)
        };
        if previous != Some(id) {
            return Err(corrupt());
        }
        if keys.len() == 0 {
            primary.remove(label);
        }
        self.touch(id, -1, 0);
        Ok(())
    }

    pub(super) fn link(&mut self, id: u64, src: u64, dst: u64) {
        for (adj, node) in [(&mut self.outgoing, src), (&mut self.incoming, dst)] {
            let set = Arc::make_mut(adj).entry(node, Arc::default).0;
            if !Arc::make_mut(set).insert(id) {
                self.changes = None;
            }
        }
        self.touch(id, 0, 1);
    }

    pub(super) fn unlink(&mut self, id: u64, edge: &Value) -> Result<()> {
        let src = edge["_src"].as_u64().ok_or_else(corrupt)?;
        let dst = edge["_dst"].as_u64().ok_or_else(corrupt)?;
        if !self.linked(id, src, dst) {
            return Err(corrupt());
        }
        for (index, node) in [(&mut self.outgoing, src), (&mut self.incoming, dst)] {
            let adj = Arc::make_mut(index);
            let set = Arc::make_mut(adj.get_mut(&node).ok_or_else(corrupt)?);
            if !set.remove(&id) {
                return Err(corrupt());
            }
            if set.len() == 0 {
                adj.remove(&node);
            }
        }
        self.touch(id, 0, -1);
        Ok(())
    }

    // Each row's exact membership is checked separately. Equal cardinalities
    // exclude surplus entries. Empty buckets must be removed on deletion.
    pub(super) fn check_counts(&self, nodes: usize, edges: usize) -> Result<()> {
        let check = |total: usize, n: usize| {
            if n == 0 {
                Err(corrupt())
            } else {
                total.checked_add(n).ok_or_else(corrupt)
            }
        };
        if self
            .primary
            .values()
            .map(|keys| keys.len())
            .try_fold(0, check)?
            != nodes
        {
            return Err(corrupt());
        }
        for adj in [&self.outgoing, &self.incoming] {
            if adj.values().map(|set| set.len()).try_fold(0, check)? != edges {
                return Err(corrupt());
            }
        }
        Ok(())
    }

    pub(super) fn linked(&self, id: u64, src: u64, dst: u64) -> bool {
        self.outgoing.get(&src).is_some_and(|ids| ids.contains(&id))
            && self.incoming.get(&dst).is_some_and(|ids| ids.contains(&id))
    }
}

impl Graph {
    /// Exact degree and ordered incident IDs, without fetching the opposite
    /// node for callers that only need to match existing relationships.
    #[doc(hidden)]
    pub fn directed_edge_ids(
        &self,
        id: u64,
        outgoing: bool,
    ) -> (usize, impl Iterator<Item = u64> + '_) {
        let index = if outgoing {
            &self.indexes.outgoing
        } else {
            &self.indexes.incoming
        };
        let edges = index.get(&id);
        (
            edges.map_or(0, |ids| ids.len()),
            edges.into_iter().flat_map(|ids| ids.iter().copied()),
        )
    }

    /// For storage's comparison with a previously validated, pinned graph.
    /// Records are ordered by physical ID and each directed EdgeIds bucket
    /// is ordered by edge ID, including after a split, deletion or merge.
    #[doc(hidden)]
    pub fn ordered_adjacency_keys(&self, outgoing: bool) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.nodes.iter().flat_map(move |(&node, _)| {
            self.directed_edge_ids(node, outgoing)
                .1
                .map(move |edge| (node, edge))
        })
    }

    /// Exact node cardinality, using the primary index for a single table.
    pub fn node_count(&self, label: Option<&str>) -> usize {
        match label {
            None => self.nodes.len(),
            Some(name) => self.indexes.primary.get(name).map_or(0, |keys| keys.len()),
        }
    }

    pub fn neighbors(&self, id: u64, dir: Direction) -> impl Iterator<Item = (&Value, &Value)> {
        let out = self
            .indexes
            .outgoing
            .get(&id)
            .filter(|_| dir != Direction::In);
        let incoming = self
            .indexes
            .incoming
            .get(&id)
            .filter(|_| dir != Direction::Out);
        out.into_iter()
            .flat_map(|set| set.iter())
            .map(|e| (e, "_dst"))
            .chain(
                incoming
                    .into_iter()
                    .flat_map(|set| set.iter())
                    .filter(move |e| {
                        dir != Direction::Both
                            || self.edges.get(e).is_some_and(|edge| edge["_src"] != id)
                    })
                    .map(|e| (e, "_src")),
            )
            .filter_map(|(e, key)| {
                let edge = self.edges.get(e)?;
                Some((edge, self.nodes.get(&edge[key].as_u64()?)?))
            })
    }
}
