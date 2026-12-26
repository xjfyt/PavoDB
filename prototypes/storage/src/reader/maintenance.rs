//! Offline maintenance. Never trust the accelerator to enumerate the records
//! that should appear in it. Each walk pins a single committed snapshot.
use super::*;
use redb::Durability;
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

/// Work proven by one successful full verification of one snapshot.
/// Node and edge times include the corresponding index checks performed
/// in the walk. The final pass drains pending batches and checks totals.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct IndexAudit {
    pub nodes: u64,
    pub edges: u64,
    pub property_keys: u64,
    pub endpoint_checks: u64,
    pub endpoint_hits: u64,
    pub dense_edges: u64,
    pub packed_edges: u64,
    pub wide_edges: u64,
    pub direct_edges: u64,
    pub node_pass: Duration,
    pub edge_pass: Duration,
    pub finish: Duration,
    pub elapsed: Duration,
}

mod endpoints;
#[cfg(test)]
#[path = "../tests/rebuild_batches.rs"]
mod rebuild_batches;

// Rebuilds need the original row. Verification only needs the checked
// endpoint pair and can avoid allocating a property map for a plain edge.
type RowVisitor<'a> = dyn FnMut(RecordKind, u64, &Value) -> Result<()> + 'a;
enum WalkTarget<'a, 'db> {
    Rows(&'a mut RowVisitor<'a>),
    Indexes(&'a mut index::Audit<'db>),
}

impl RecordReader {
    fn edge_span(&self) -> Result<Option<RangeInclusive<u64>>> {
        let first = self.edges.first().map_err(storage)?.map(|(k, _)| k.value());
        let last = self.edges.last().map_err(storage)?.map(|(k, _)| k.value());
        match (self.info.edges, first, last) {
            (0, None, None) => Ok(None),
            (n, Some(lo), Some(hi)) if n > 0 && lo > 0 && lo <= hi => Ok(Some(lo..=hi)),
            _ => Err(inconsistent()),
        }
    }

    fn walk(
        &self,
        budget: &Budget,
        edge_ids: Option<RangeInclusive<u64>>,
        mut visit: impl FnMut(RecordKind, u64, &Value) -> Result<()>,
    ) -> Result<()> {
        self.walk_with(budget, edge_ids, None, WalkTarget::Rows(&mut visit))
    }

    fn walk_with(
        &self,
        budget: &Budget,
        edge_ids: Option<RangeInclusive<u64>>,
        mut report: Option<&mut IndexAudit>,
        mut target: WalkTarget<'_, '_>,
    ) -> Result<()> {
        budget.check()?;
        let mut bytes = 0;
        let mut endpoints = endpoints::CheckedNodes::new(self);
        let plain_edges = self.field_limits.edges == 4 && matches!(target, WalkTarget::Indexes(_));
        // The node pass proves disjointness for both kinds on this snapshot.
        // Only node IDs inside the actual edge-key range need a point lookup.
        for (kind, expected) in [
            (RecordKind::Node, self.info.nodes),
            (RecordKind::Edge, self.info.edges),
        ] {
            let started = report.as_ref().map(|_| Instant::now());
            let mut previous = 0;
            let mut count = 0;
            for pair in self.tables(kind).0.iter().map_err(storage)? {
                budget.tick(1)?;
                let (key, raw) = pair.map_err(storage)?;
                let id = key.value();
                records::account(&mut bytes, raw.value().len(), self.entity_bytes)?;
                if id <= previous || count == expected {
                    return Err(inconsistent());
                }
                count += 1;
                previous = id;
                let in_span = edge_ids.as_ref().is_some_and(|span| span.contains(&id));
                match kind {
                    RecordKind::Node
                        if in_span && self.edges.get(id).map_err(storage)?.is_some() =>
                    {
                        return Err(inconsistent());
                    }
                    // Check the range assumption used to skip node lookups
                    // against every authoritative edge in this same snapshot.
                    RecordKind::Edge if !in_span => return Err(inconsistent()),
                    _ => {}
                }
                let raw = raw.value();
                budget.charge(raw.len())?;
                match kind {
                    RecordKind::Node => {
                        let (row, schema) = self.checked_value(kind, id, raw)?;
                        budget.check()?;
                        match &mut target {
                            WalkTarget::Indexes(audit) => audit.check_node(id, &row)?,
                            WalkTarget::Rows(visit) => visit(kind, id, &row)?,
                        }
                        endpoints.remember(id, schema, raw.len());
                    }
                    RecordKind::Edge => {
                        let (schema, src, dst, row) = if plain_edges
                            && let Some((schema, src, dst)) = self.catalogue.plain_v2_edge(id, raw)
                        {
                            (schema, src, dst, None)
                        } else {
                            let (row, schema) = self.checked_value(kind, id, raw)?;
                            let src = row["_src"].as_u64().ok_or_else(inconsistent)?;
                            let dst = row["_dst"].as_u64().ok_or_else(inconsistent)?;
                            (schema, src, dst, Some(row))
                        };
                        endpoints.check_edge(schema, src, dst, budget, report.as_deref_mut())?;
                        budget.check()?;
                        match &mut target {
                            WalkTarget::Indexes(audit) => audit.check_edge(id, src, dst)?,
                            WalkTarget::Rows(visit) => {
                                visit(kind, id, row.as_ref().ok_or_else(inconsistent)?)?
                            }
                        }
                    }
                }
            }
            if count != expected {
                return Err(inconsistent());
            }
            if let (Some(t), Some(profile)) = (started, report.as_deref_mut()) {
                match kind {
                    RecordKind::Node => {
                        profile.nodes = count;
                        profile.node_pass = t.elapsed();
                    }
                    RecordKind::Edge => {
                        profile.edges = count;
                        profile.edge_pass = t.elapsed();
                    }
                }
            }
        }
        if bytes != self.entity_bytes {
            return Err(inconsistent());
        }
        budget.check()
    }

    /// Validate every entity, endpoint, primary key and both adjacency indexes.
    /// Unindexed v2 files require an explicit rebuild first. Never repairs data.
    pub fn verify_indexes(&self, budget: &Budget) -> Result<()> {
        self.verify_batched(budget, index::REBUILD_ROWS)
    }

    /// Verify the same indexes as [Self::verify_indexes], with per-pass timing
    /// and access counts. No per-record clocks. Errors never yield a report.
    pub fn verify_indexes_profiled(&self, budget: &Budget) -> Result<IndexAudit> {
        let mut report = IndexAudit::default();
        self.audit_with(budget, index::REBUILD_ROWS, Some(&mut report))?;
        Ok(report)
    }

    fn verify_batched(&self, budget: &Budget, rows: usize) -> Result<()> {
        self.audit_with(budget, rows, None)
    }

    fn audit_with(
        &self,
        budget: &Budget,
        rows: usize,
        mut report: Option<&mut IndexAudit>,
    ) -> Result<()> {
        let started = report.as_ref().map(|_| Instant::now());
        budget.check()?;
        let tables = self
            .indexes
            .as_ref()
            .ok_or_else(|| storage("v2 indexes unavailable"))?;
        let span = self.edge_span()?;
        let mut audit = index::Audit::new(tables, &self.catalogue, budget).batched(
            self.info.edges,
            rows,
            span.as_ref(),
        );
        self.walk_with(
            budget,
            span,
            report.as_deref_mut(),
            WalkTarget::Indexes(&mut audit),
        )?;
        if let (Some(t), Some(profile)) = (started, report) {
            let finish = Instant::now();
            audit.finish_with(Some(profile))?;
            // check_counts has compared each non-null count with actual hits.
            profile.property_keys = self.property_indexes().map(|(_, _, n, _)| n).sum();
            profile.finish = finish.elapsed();
            profile.elapsed = t.elapsed();
            Ok(())
        } else {
            audit.finish()
        }
    }

    /// Exclusively rebuild derived tables on a closed v2 file. Entity records
    /// are validated as they stream through a single synchronous transaction.
    /// A final commit error requires reopening and checking the result.
    pub fn rebuild_indexes(
        path: impl AsRef<Path>,
        options: StoreOptions,
        budget: &Budget,
    ) -> Result<()> {
        Self::rebuild(path.as_ref(), options, None, budget)
    }

    /// Atomically replace the complete set of optional property indexes.
    /// Supply an empty slice to remove them. The primary and both adjacency
    /// indexes are always rebuilt and validated in the same transaction.
    pub fn replace_property_indexes(
        path: impl AsRef<Path>,
        options: StoreOptions,
        fields: &[(&str, &str)],
        budget: &Budget,
    ) -> Result<()> {
        Self::rebuild(path.as_ref(), options, Some(fields), budget)
    }

    fn rebuild(
        path: &Path,
        options: StoreOptions,
        fields: Option<&[(&str, &str)]>,
        budget: &Budget,
    ) -> Result<()> {
        budget.check()?;
        let db = disk::open_maintenance(path)?;
        let read = db.begin_read().map_err(storage)?;
        let reader = Self::from_records(&read, options)?;
        let mut tx = db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        reader.stage_rebuild(&tx, fields, budget, index::REBUILD_ROWS)?;
        drop(reader);
        drop(read);
        budget.check()?;
        tx.commit().map_err(|e| {
            storage(format!(
                "index commit outcome uncertain; reopen and verify: {e}"
            ))
        })
    }

    fn stage_rebuild(
        &self,
        tx: &redb::WriteTransaction,
        fields: Option<&[(&str, &str)]>,
        budget: &Budget,
        batch_rows: usize,
    ) -> Result<()> {
        budget.check()?;
        let mut meta = tx.open_table(records::META).map_err(storage)?;
        let raw = meta
            .get(records::KEY)
            .map_err(storage)?
            .ok_or_else(inconsistent)?;
        let mut writer = index::Writer::replacement(
            tx,
            &self.catalogue,
            raw.value(),
            fields,
            self.info.edges,
            batch_rows,
        )?;
        drop(raw);
        self.walk(budget, self.edge_span()?, |kind, _, row| {
            writer.insert(&self.catalogue, kind == RecordKind::Node, row, budget)
        })?;
        let stamp = writer.seal(self.stamp(), budget)?;
        meta.insert(records::KEY, stamp.as_slice())
            .map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn index_rebuild_process_exit_before_commit_recovers_previous_tables() -> Result<()> {
    use crate::{
        Store,
        tests::{Fixture, seed},
    };
    use std::process::{self, Command};
    const CHILD: &str = "PAVODB_TEST_EXIT_BEFORE_INDEX_COMMIT";
    let options = StoreOptions::default();
    let budget = Budget::default();
    if std::env::var_os(CHILD).is_some() {
        // Child exclusively creates its own file in the parent's temporary directory.
        let path = Path::new("db.pavo");
        let mut writer = Store::create_new(path)?.begin()?;
        seed(writer.graph())?;
        writer.commit()?;
        let db = disk::open_maintenance(path)?;
        let tx = db.begin_write().map_err(storage)?;
        {
            let mut meta = tx.open_table(records::META).map_err(storage)?;
            let mut bytes = meta
                .get(records::KEY)
                .map_err(storage)?
                .unwrap()
                .value()
                .to_vec();
            assert_eq!(bytes.pop(), Some(b'\n'));
            meta.insert(records::KEY, bytes.as_slice())
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
        let reader = RecordReader::from_records(&db.begin_read().map_err(storage)?, options)?;
        let mut tx = db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        // One full adjacency batch and a trailing self-contained key pair.
        reader.stage_rebuild(&tx, None, &budget, 2)?;
        // Do not run transaction rollback or database destructors.
        process::exit(73);
    }
    let f = Fixture::new();
    let status = Command::new(std::env::current_exe().unwrap())
        .arg("index_rebuild_process_exit_before_commit_recovers_previous_tables")
        .env(CHILD, "1")
        .current_dir(f.0.parent().unwrap())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let snapshot = Store::open_existing(&f.0)?.snapshot()?;
    assert_eq!((snapshot.nodes.len(), snapshot.edges.len()), (2, 3));
    assert!(!RecordReader::open(&f.0)?.has_indexes());
    RecordReader::rebuild_indexes(&f.0, options, &budget)?;
    RecordReader::open(&f.0)?.verify_indexes(&budget)
}
