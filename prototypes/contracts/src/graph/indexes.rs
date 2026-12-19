//! Attribute-only writes leave all indexes shared. For structural edits
//! copy the affected primary table or endpoint sets on first use.
use super::{Direction, Graph, Result, Value, corrupt};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

type Adj = Arc<BTreeMap<u64, Arc<BTreeSet<u64>>>>;

#[derive(Debug, Default, Clone, PartialEq)]
struct Keys {
    integers: BTreeMap<i64, u64>,
    strings: BTreeMap<String, u64>,
}

impl Keys {
    fn len(&self) -> usize {
        self.integers.len() + self.strings.len()
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Indexes {
    primary: Arc<BTreeMap<String, Arc<Keys>>>,
    outgoing: Adj,
    incoming: Adj,
}

impl Indexes {
    pub(super) fn find(&self, label: &str, key: &Value) -> Option<u64> {
        let keys = self.primary.get(label)?;
        if let Some(s) = key.as_str() {
            keys.strings.get(s).copied()
        } else {
            keys.integers.get(&key.as_i64()?).copied()
        }
    }

    pub(super) fn add(&mut self, label: &str, key: &Value, id: u64) -> Result<()> {
        let table = Arc::make_mut(&mut self.primary)
            .entry(label.to_owned())
            .or_default();
        let keys = Arc::make_mut(table);
        let prior = if let Some(s) = key.as_str() {
            keys.strings.insert(s.to_owned(), id)
        } else {
            keys.integers.insert(key.as_i64().ok_or_else(corrupt)?, id)
        };
        if prior.is_some() {
            return Err(corrupt());
        }
        Ok(())
    }

    pub(super) fn remove(&mut self, label: &str, key: &Value, id: u64) -> Result<()> {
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
        Ok(())
    }

    pub(super) fn link(&mut self, id: u64, src: u64, dst: u64) {
        for (adj, node) in [(&mut self.outgoing, src), (&mut self.incoming, dst)] {
            let set = Arc::make_mut(adj).entry(node).or_default();
            Arc::make_mut(set).insert(id);
        }
    }

    pub(super) fn unlink(&mut self, id: u64, edge: &Value) -> Result<()> {
        for (index, key) in [(&mut self.outgoing, "_src"), (&mut self.incoming, "_dst")] {
            let node = edge[key].as_u64().ok_or_else(corrupt)?;
            let adj = Arc::make_mut(index);
            let set = Arc::make_mut(adj.get_mut(&node).ok_or_else(corrupt)?);
            if !set.remove(&id) {
                return Err(corrupt());
            }
            if set.is_empty() {
                adj.remove(&node);
            }
        }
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
                    .filter(move |e| dir != Direction::Both || self.edges[e]["_src"] != id)
                    .map(|e| (e, "_src")),
            )
            .filter_map(|(e, key)| {
                let edge = self.edges.get(e)?;
                Some((edge, self.nodes.get(&edge[key].as_u64()?)?))
            })
    }
}
