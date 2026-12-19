//! Commit validation against a pinned, previously validated snapshot.
//! A caller may replace the graph or either public record map. Each independent
//! journal must therefore prove its own origin, including after a clone.
use super::{Graph, Result, corrupt};

pub(super) const LIMIT: usize = 4096;

impl Graph {
    /// Start a bounded journal for storage. Doesn't make this graph trusted.
    #[doc(hidden)]
    pub fn fork_for_write(&self) -> Self {
        let mut next = self.clone();
        next.nodes.track();
        next.edges.track();
        next.indexes.track();
        next
    }

    /// Release transaction-local metadata before publication.
    #[doc(hidden)]
    pub fn forget_changes(&mut self) {
        self.nodes.forget_changes();
        self.edges.forget_changes();
        self.indexes.forget_changes();
    }

    /// Only for storage with its pinned, validated baseline. For untrusted
    /// input use validate() or rebuild().
    #[doc(hidden)]
    pub fn validate_for_commit(&self, before: &Self) -> Result<()> {
        if self.next_id < before.next_id || self.epoch < before.epoch {
            return Err(corrupt());
        }
        if !self.validate_delta(before)? {
            self.validate()?;
            // A replacement graph must not resurrect a deleted identity or
            // turn an old relationship into a node (or the reverse).
            for (new, old) in [(&self.nodes, &before.nodes), (&self.edges, &before.edges)] {
                for (id, _) in new.iter().take_while(|(id, _)| **id <= before.next_id) {
                    if old.get(id).is_none() {
                        return Err(corrupt());
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_delta(&self, before: &Self) -> Result<bool> {
        if self.epoch != before.epoch || self.tables != before.tables {
            return Ok(false);
        }
        let (Some(nodes), Some(edges), Some(indexes)) = (
            self.nodes.touched_since(&before.nodes),
            self.edges.touched_since(&before.edges),
            self.indexes.changes_since(&before.indexes),
        ) else {
            return Ok(false);
        };

        // Every untouched row retains its membership. Inspect changed rows AND
        // IDs affected by index edits (a caller can restore a sibling record
        // map). Exact counts then exclude any surplus primary or adjacency entry.
        if before.nodes.len().checked_add_signed(indexes.nodes) != Some(self.nodes.len())
            || before.edges.len().checked_add_signed(indexes.edges) != Some(self.edges.len())
        {
            return Err(corrupt());
        }
        for &id in nodes.iter().chain(edges).chain(
            indexes
                .ids
                .iter()
                .filter(|id| !nodes.contains(*id) && !edges.contains(*id)),
        ) {
            if let Some(node) = self.nodes.get(&id) {
                if self.edges.get(&id).is_some() {
                    return Err(corrupt());
                }
                if id <= before.next_id {
                    let old = before.nodes.get(&id).ok_or_else(corrupt)?;
                    // A new label would invalidate untouched incident edges.
                    if node["_label"] != old["_label"] {
                        return Err(corrupt());
                    }
                }
                self.inspect_entity(true, id, node, None)?;
            } else {
                // Includes nodes created and removed within this transaction.
                if self.indexes.incident(id) {
                    return Err(corrupt());
                }
                if let Some(edge) = self.edges.get(&id) {
                    if id <= before.next_id && before.edges.get(&id).is_none() {
                        return Err(corrupt());
                    }
                    self.inspect_entity(false, id, edge, None)?;
                }
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Props, json};

    fn base() -> Result<Graph> {
        let mut graph: Graph = serde_json::from_value(json!({
            "epoch": 2, "next_id": 4,
            "tables": {
                "N":{"name":"N","primary_key":"k","fields":[{"name":"k","ty":"INT64"}],"endpoints":[]},
                "R":{"name":"R","primary_key":null,"fields":[],"endpoints":[["N","N"]]}
            },
            "nodes": {"1":{"_id":1,"_label":"N","k":10},"2":{"_id":2,"_label":"N","k":20}},
            "edges": {"3":{"_id":3,"_label":"R","_src":1,"_dst":2}}
        })).unwrap();
        graph.rebuild()?;
        Ok(graph)
    }

    #[test]
    fn structural_path_and_independent_journals() -> Result<()> {
        let old = base()?;
        let mut tx = old.fork_for_write();
        assert_eq!(tx, old);
        tx.delete(1, true)?;
        let id = tx.insert_node_id("N", Props::from_iter([("k".into(), json!(10))]))?;
        assert_eq!(tx.lookup_id("N", &json!(10)), Some(id));
        tx.insert_edge_id("R", id, id, Props::new())?;
        assert!(tx.validate_delta(&old)?);
        tx.validate()?;
        assert_eq!(tx.node_count(None), 2);
        assert_eq!(tx.node_count(Some("N")), 2);
        assert_eq!(tx.node_count(Some("R")), 0);
        // Both sibling maps have the correct cardinality and an empty
        // change set, but membership for 1 and 3 was removed in this fork.
        let sibling = old.fork_for_write();
        tx.nodes = sibling.nodes;
        tx.edges = sibling.edges;
        assert!(tx.validate_for_commit(&old).is_err());
        Ok(())
    }

    #[test]
    fn rejects_missing_endpoint_surplus_index_and_reused_ids() -> Result<()> {
        let old = base()?;
        let mut tx = old.fork_for_write();
        tx.nodes.remove(&1);
        tx.indexes.remove("N", &json!(10), 1)?;
        assert!(tx.validate_for_commit(&old).is_err());
        let mut tx = old.fork_for_write();
        tx.indexes.link(4, 1, 2);
        assert!(tx.validate_for_commit(&old).is_err());
        let mut tx = old.fork_for_write();
        tx.nodes.insert(4, json!({"_id":4,"_label":"N","k":40}));
        tx.indexes.add("N", &json!(40), 4)?;
        tx.validate()?;
        assert!(tx.validate_for_commit(&old).is_err());
        tx.rebuild()?;
        assert!(!tx.validate_delta(&old)?);
        assert!(tx.validate_for_commit(&old).is_err());
        Ok(())
    }

    #[test]
    fn reset_on_foreign_pages_and_bounded_journal_overflow() -> Result<()> {
        let old = base()?;
        let mut tx = old.fork_for_write();
        tx.nodes.get_mut(&1).unwrap()["_id"] = json!(9);
        let mut foreign = tx.fork_for_write();
        assert!(!foreign.validate_delta(&old)?);
        assert!(foreign.validate_for_commit(&old).is_err());
        foreign.nodes = old.fork_for_write().nodes;
        assert!(foreign.validate_delta(&old)?);
        for i in 1..=LIMIT as u64 + 1 {
            let _ = foreign.nodes.get_mut(&i);
        }
        assert!(!foreign.validate_delta(&old)?);
        foreign.validate_for_commit(&old)?;
        Ok(())
    }
}
