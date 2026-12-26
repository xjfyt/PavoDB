//! Commit validation against a pinned, previously validated snapshot.
//! A caller may replace the graph or either public record map. Each independent
//! journal must therefore prove its own origin, including after a clone.
use super::{Graph, Result, Value, corrupt};

// One full import (4096 business rows) and its atomic receipt must fit
// together. Creating the journal table still changes the schema and falls
// back to full validation, as does any larger set of changed identities.
pub(super) const LIMIT: usize = 4096 + 1;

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
            // DDL currently only adds tables. A replacement cannot exchange
            // a committed schema for another one with the same epoch.
            if before
                .tables
                .iter()
                .any(|(name, schema)| self.tables.get(name) != Some(schema))
            {
                return Err(corrupt());
            }
            for (is_node, new, old) in [
                (true, &self.nodes, &before.nodes),
                (false, &self.edges, &before.edges),
            ] {
                for (&id, row) in new
                    .unshared_pages(old)
                    .take_while(|(id, _)| **id <= before.next_id)
                {
                    before.check_identity(is_node, id, row)?;
                }
            }
        }
        Ok(())
    }

    // Full validation proves the new graph is internally consistent, but
    // rebuilding indexes can also make a re-keyed or rewired graph consistent.
    // Compare the immutable portion with the pinned graph on both paths.
    fn check_identity(&self, is_node: bool, id: u64, row: &Value) -> Result<()> {
        if id > self.next_id {
            return Ok(());
        }
        let records = if is_node { &self.nodes } else { &self.edges };
        let prior = records.get(&id).ok_or_else(corrupt)?;
        if std::ptr::eq(prior, row) {
            return Ok(());
        }
        if prior["_label"] != row["_label"] {
            return Err(corrupt());
        }
        if is_node {
            let label = prior["_label"].as_str().ok_or_else(corrupt)?;
            let key = self
                .tables
                .get(label)
                .and_then(|s| s.primary_key.as_ref())
                .ok_or_else(corrupt)?;
            if prior[key] != row[key] {
                return Err(corrupt());
            }
        } else if prior["_src"] != row["_src"] || prior["_dst"] != row["_dst"] {
            return Err(corrupt());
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
                before.check_identity(true, id, node)?;
                self.inspect_entity(true, id, node, None)?;
            } else {
                // Includes nodes created and removed within this transaction.
                if self.indexes.incident(id) {
                    return Err(corrupt());
                }
                if let Some(edge) = self.edges.get(&id) {
                    before.check_identity(false, id, edge)?;
                    self.inspect_entity(false, id, edge, None)?;
                }
            }
        }
        self.check_unique_keys()?;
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
    fn full_batch_and_receipt_fit_but_one_more_change_forces_full_validation() -> Result<()> {
        let old = base()?;
        for nodes_only in [true, false] {
            let mut tx = old.fork_for_write();
            for i in 0..4096 {
                if nodes_only {
                    tx.insert_node_id("N", Props::from_iter([("k".into(), json!(100 + i))]))?;
                } else {
                    tx.insert_edge_id("R", 1, 2, Props::new())?;
                }
            }
            let last = tx.insert_node_id("N", Props::from_iter([("k".into(), json!(30))]))?;
            assert!(tx.validate_delta(&old)?);
            tx.nodes.get_mut(&last).unwrap()["k"] = json!(31);
            assert!(tx.validate_for_commit(&old).is_err());
            tx.nodes.get_mut(&last).unwrap()["k"] = json!(30);
            tx.insert_edge_id("R", 2, 1, Props::new())?;
            assert!(!tx.validate_delta(&old)?);
            tx.validate_for_commit(&old)?;
            tx.edges.get_mut(&3).unwrap()["_src"] = json!(2);
            assert!(tx.validate_for_commit(&old).is_err());
        }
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

    #[test]
    fn hub_multiedges_and_loops_survive_snapshot_rebuild_and_detach() -> Result<()> {
        let mut old = base()?;
        for _ in 0..512 {
            old.insert_edge_id("R", 1, 1, Props::new())?;
            old.insert_edge_id("R", 2, 1, Props::new())?;
            old.insert_edge_id("R", 1, 2, Props::new())?;
        }
        let mut tx = old.fork_for_write();
        for id in [3, 5, 6, 7, 770, 771, 1539, 1540] {
            tx.delete(id, false)?;
        }
        tx.insert_edge_id("R", 1, 1, Props::new())?;
        assert!(tx.validate_delta(&old)?);
        tx.validate()?;
        let mut rebuilt = tx.clone();
        rebuilt.rebuild()?;
        assert_eq!(tx, rebuilt);
        let direction = crate::Direction::Both;
        assert_eq!(old.neighbors(1, direction).count(), 1537);
        assert_eq!(tx.neighbors(1, direction).count(), 1530);
        tx.delete(1, true)?;
        assert!(tx.edges.is_empty());
        assert!(tx.validate_delta(&old)?);
        tx.validate()?;
        old.validate()?;
        assert_eq!(old.neighbors(1, direction).count(), 1537);
        Ok(())
    }

    #[test]
    fn malformed_edge_id_cannot_redirect_detach_to_its_node() -> Result<()> {
        let mut graph = base()?;
        graph.edges.get_mut(&3).unwrap()["_id"] = json!(1);
        assert!(graph.delete(1, true).is_err());
        assert_eq!(graph.nodes.len(), 2);
        assert_eq!(graph.edges.len(), 1);
        Ok(())
    }
}
