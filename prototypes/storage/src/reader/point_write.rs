//! Narrow v2 point updates. An exclusive owner verifies the file once. A
//! mutation changes one unindexed scalar per node and preserves every row length.
use super::{IndexAudit, RecordReader, inconsistent};
use crate::{CommitStats, StoreOptions, disk, index, publish_after_commit, records, storage};
use pavodb_contracts::{Budget, Error, Result, Value};
use redb::{
    Database, Durability, ReadOnlyTable, ReadTransaction, ReadableDatabase, ReadableTable,
    ReadableTableMetadata, WriteTransaction,
};
use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock, TryLockError};

/// Exclusive, on-demand owner for existing indexed v2 files. Open performs
/// a complete streaming audit. There is no fallback to a resident Store.
pub struct PointWriter {
    // Drop all pinned redb tables before the database.
    current: RwLock<Option<Arc<Version>>>,
    writer: Mutex<()>,
    options: StoreOptions,
    db: Database,
}

/// One immutable read transaction borrowed from its exclusive file owner.
/// Dereferences to RecordReader, including the scan and adjacency cursors.
/// Drop promptly: long-lived versions delay reuse of superseded disk pages.
pub struct PointSnapshot<'owner> {
    version: Arc<Version>,
    _owner: &'owner PointWriter,
}

impl Deref for PointSnapshot<'_> {
    type Target = RecordReader;

    fn deref(&self) -> &Self::Target {
        &self.version.reader
    }
}

type Catalogue = ReadOnlyTable<&'static str, &'static [u8]>;

struct Version {
    reader: RecordReader,
    raw_catalogue: Catalogue,
}

// The catalogue is the only graph-wide structure held by a point snapshot.
// Bound both views before decoding definitions. Charge the same locked
// catalogue only once, on the first view that can read it.
fn check_catalogue(catalogue: &Catalogue, charge: Option<&Budget>) -> Result<()> {
    if catalogue.len().map_err(storage)? > 1024 {
        return Err(unsupported("point writer supports at most 1024 tables"));
    }
    let mut remaining = 1 << 20;
    for item in catalogue.iter().map_err(storage)? {
        if let Some(budget) = charge {
            budget.tick(1)?;
        }
        let (_, raw) = item.map_err(storage)?;
        let len = raw.value().len();
        if len > remaining {
            return Err(unsupported("point writer catalogue exceeds 1 MiB"));
        }
        remaining -= len;
        if let Some(budget) = charge {
            budget.charge(len)?;
        }
    }
    Ok(())
}

fn unsupported(message: &'static str) -> Error {
    Error::new("unsupported", message)
}

impl Version {
    fn indexed(
        tx: &ReadTransaction,
        mut reader: RecordReader,
        raw_catalogue: Catalogue,
    ) -> Result<Self> {
        let tables = index::open(tx, reader.stamp(), &reader.catalogue)?
            .ok_or_else(|| storage("point writer requires current v2 indexes; rebuild offline"))?;
        index::check_point_layout(tx, &tables)?;
        reader.indexes = Some(tables);
        Ok(Self {
            reader,
            raw_catalogue,
        })
    }

    fn initial(
        tx: &ReadTransaction,
        options: StoreOptions,
        charge: Option<&Budget>,
    ) -> Result<Self> {
        let catalogue = tx.open_table(records::CATALOG).map_err(storage)?;
        check_catalogue(&catalogue, charge)?;
        let reader = RecordReader::from_records(tx, options)?;
        if reader.schemas().any(|s| !s.constraints.is_empty()) {
            return Err(unsupported(
                "point writer does not accept constrained catalogues",
            ));
        }
        Self::indexed(tx, reader, catalogue)
    }

    // Only the immutable, decoded catalogue can be shared across versions.
    // Reopen every redb table on the new read transaction, even if its bytes
    // did not change: retaining an old table would pin that entire version.
    fn refresh(&self, db: &Database, options: StoreOptions) -> Result<Arc<Self>> {
        let tx = db.begin_read().map_err(storage)?;
        let catalogue = tx.open_table(records::CATALOG).map_err(storage)?;
        let nodes = tx.open_table(records::NODES).map_err(storage)?;
        let edges = tx.open_table(records::EDGES).map_err(storage)?;
        let prior = &self.reader;
        if records::read_stamp(&tx, options)? != prior.stamp()
            || nodes.len().map_err(storage)? != prior.info.nodes
            || edges.len().map_err(storage)? != prior.info.edges
            || catalogue.len().map_err(storage)? != self.raw_catalogue.len().map_err(storage)?
        {
            return Err(inconsistent());
        }
        for item in self.raw_catalogue.iter().map_err(storage)? {
            let (k, raw) = item.map_err(storage)?;
            let found = catalogue
                .get(k.value())
                .map_err(storage)?
                .ok_or_else(inconsistent)?;
            if found.value() != raw.value() {
                return Err(inconsistent());
            }
        }
        let next = Self::indexed(
            &tx,
            RecordReader {
                catalogue: prior.catalogue.clone(),
                field_limits: prior.field_limits,
                info: prior.info,
                entity_bytes: prior.entity_bytes,
                nodes,
                edges,
                indexes: None,
                _db: None,
            },
            catalogue,
        )?;
        if !next.reader.property_indexes().eq(prior.property_indexes()) {
            return Err(inconsistent());
        }
        Ok(Arc::new(next))
    }
}

impl PointWriter {
    /// Exclusively open an existing indexed v2 file. Validation charges the
    /// catalogue, entities, endpoints and index keys to the supplied budget.
    /// Cleanly closed, unindexed files are rejected without writing. An
    /// interrupted file may require recovery before its indexes can be checked.
    pub fn open(path: impl AsRef<Path>, budget: &Budget) -> Result<Self> {
        Self::open_with_options(path, StoreOptions::default(), budget)
    }

    /// As for [Self::open], with an explicit logical graph byte limit.
    pub fn open_with_options(
        path: impl AsRef<Path>,
        options: StoreOptions,
        budget: &Budget,
    ) -> Result<Self> {
        Self::open_inner(path.as_ref(), options, budget, None)
    }

    /// As for [Self::open_with_options], reporting the mandatory verification
    /// of the initial snapshot. Subsequent snapshots do not repeat the audit.
    pub fn open_profiled(
        path: impl AsRef<Path>,
        options: StoreOptions,
        budget: &Budget,
    ) -> Result<(Self, IndexAudit)> {
        let mut report = IndexAudit::default();
        let writer = Self::open_inner(path.as_ref(), options, budget, Some(&mut report))?;
        Ok((writer, report))
    }

    fn open_inner(
        path: &Path,
        options: StoreOptions,
        budget: &Budget,
        report: Option<&mut IndexAudit>,
    ) -> Result<Self> {
        budget.check()?;
        let mut charge = Some(budget);
        let db = disk::open_point_writer(path, budget, |tx| {
            Version::initial(tx, options, charge.take()).map(drop)
        })?;
        // Reopen and check every table on the writable handle. If recovery
        // was necessary the read-only callback never ran, so charge here.
        let version = Version::initial(&db.begin_read().map_err(storage)?, options, charge)?;
        if let Some(profile) = report {
            *profile = version.reader.verify_indexes_profiled(budget)?;
        } else {
            version.reader.verify_indexes(budget)?;
        }
        Ok(Self {
            current: RwLock::new(Some(Arc::new(version))),
            writer: Mutex::new(()),
            options,
            db,
        })
    }

    /// Release the current snapshot and report any error closing the database.
    /// Drop all borrowed snapshots first. A close error may require recovery
    /// on the next writable open. It does not undo a confirmed update.
    pub fn close(self) -> Result<()> {
        drop(self.current);
        self.db.close().map_err(storage)
    }

    /// Pin the last published version. Reads never wait for a disk flush.
    pub fn snapshot(&self) -> Result<PointSnapshot<'_>> {
        let version = self
            .current
            .read()
            .map_err(storage)?
            .clone()
            .ok_or_else(|| storage("commit outcome uncertain; reopen the point writer"))?;
        Ok(PointSnapshot {
            version,
            _owner: self,
        })
    }

    /// Set one existing non-null, non-key, unindexed INT64 node property.
    /// The new value must have the same JSON width. Missing keys are errors.
    /// Concurrent writers fail immediately. Cancellation is honored up to
    /// the final synchronous commit, after which the outcome must be reported.
    pub fn set_i64(
        &self,
        label: &str,
        key: &Value,
        field: &str,
        value: i64,
        budget: &Budget,
    ) -> Result<CommitStats> {
        self.apply(label, field, std::iter::once((key, value)), budget)
    }

    /// Maximum number of input keys per atomic integer batch, including no-ops.
    pub const MAX_BATCH_ROWS: usize = 4096;

    /// Change one unindexed, non-key INT64 property on distinct nodes of
    /// the same label in a single synchronous commit. Each pair is a typed
    /// primary key and its new value, with the same restrictions as set_i64.
    /// Empty batches, repeated targets and inputs larger than MAX_BATCH_ROWS
    /// are rejected. No-ops are checked but excluded from the returned stats.
    /// All rows share one budget. No pre-commit failure publishes a prefix.
    pub fn set_i64_batch(
        &self,
        label: &str,
        field: &str,
        updates: &[(Value, i64)],
        budget: &Budget,
    ) -> Result<CommitStats> {
        self.apply(
            label,
            field,
            updates.iter().map(|(key, value)| (key, *value)),
            budget,
        )
    }

    fn apply<'a>(
        &self,
        label: &str,
        field: &str,
        updates: impl ExactSizeIterator<Item = (&'a Value, i64)>,
        budget: &Budget,
    ) -> Result<CommitStats> {
        let _lease = self.writer.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => Error::new("transaction", "another writer is active"),
            TryLockError::Poisoned(_) => storage("point writer failed; reopen the store"),
        })?;
        let Some((tx, stats)) = self.stage(label, field, updates, budget)? else {
            return Ok(CommitStats::default());
        };
        let previous = self.snapshot()?;
        budget.tick(1)?;
        publish_after_commit(&self.current, || {
            tx.commit().map_err(storage)?;
            previous.version.refresh(&self.db, self.options)
        })?;
        Ok(stats)
    }

    fn stage<'a>(
        &self,
        label: &str,
        field: &str,
        updates: impl ExactSizeIterator<Item = (&'a Value, i64)>,
        budget: &Budget,
    ) -> Result<Option<(WriteTransaction, CommitStats)>> {
        budget.tick(1)?;
        let count = updates.len();
        if count == 0 || count > Self::MAX_BATCH_ROWS {
            return Err(Error::new(
                "bind",
                format!("expected 1..={} point updates", Self::MAX_BATCH_ROWS),
            ));
        }
        let reader = self.snapshot()?;
        let schema = reader
            .catalogue
            .tables
            .get(label)
            .filter(|s| s.is_node())
            .ok_or_else(|| Error::new("bind", "expected a node label"))?;
        if schema.primary_key.as_deref() == Some(field)
            || !schema
                .fields
                .iter()
                .any(|f| f.name == field && f.ty == "INT64")
            || reader
                .property_indexes()
                .any(|(l, f, _, _)| l == label && f == field)
        {
            return Err(unsupported(
                "expected a non-key, unindexed INT64 node field",
            ));
        }
        // Track physical IDs, not JSON representations of typed keys.
        let mut seen = std::collections::HashSet::new();
        if count > 1 {
            budget.charge(count * size_of::<u64>())?;
            seen.try_reserve(count).map_err(storage)?;
        }
        let mut pending = None;
        let mut stats = CommitStats::default();
        let mut encoded = Vec::new();
        for (key, value) in updates {
            let mut row = reader
                .get_by_primary_key(label, key, budget)?
                .ok_or_else(|| Error::new("bind", "no matching typed primary key"))?;
            let id = row["_id"].as_u64().ok_or_else(inconsistent)?;
            if count > 1 && !seen.insert(id) {
                return Err(Error::new("bind", "duplicate target in point update batch"));
            }
            let old = row[field]
                .as_i64()
                .ok_or_else(|| unsupported("point update requires a non-null INT64"))?;
            if old.to_string().len() != value.to_string().len() {
                return Err(unsupported("point update changes encoded record length"));
            }
            let raw = reader
                .nodes
                .get(id)
                .map_err(storage)?
                .ok_or_else(inconsistent)?;
            let len = raw.value().len();
            budget.charge(len)?;
            encoded.clear();
            encoded.try_reserve(len).map_err(storage)?;
            serde_json::to_writer(&mut encoded, &row).map_err(storage)?;
            if encoded != raw.value() {
                return Err(unsupported(
                    "point update requires canonical record encoding",
                ));
            }
            if value == old {
                budget.check()?;
                continue;
            }

            row[field] = Value::from(value);
            reader
                .catalogue
                .check_record(true, id, &row)
                .map_err(storage)?;
            budget.charge(len)?;
            encoded.clear();
            serde_json::to_writer(&mut encoded, &row).map_err(storage)?;
            if encoded.len() != len {
                return Err(unsupported("point update changes encoded record length"));
            }

            // Identity, primary and indexed properties, endpoints and record
            // length are unchanged. Every index and both seals remain exact.
            budget.tick(1)?;
            if pending.is_none() {
                let mut tx = self.db.begin_write().map_err(storage)?;
                tx.set_durability(Durability::Immediate).map_err(storage)?;
                pending = Some(tx);
            }
            let tx = pending.as_ref().ok_or_else(inconsistent)?;
            let mut nodes = tx.open_table(records::NODES).map_err(storage)?;
            let previous = nodes.insert(id, encoded.as_slice()).map_err(storage)?;
            if previous.as_ref().map(|v| v.value()) != Some(raw.value()) {
                return Err(inconsistent());
            }
            stats.changed_records += 1;
            stats.encoded_bytes += len;
        }
        Ok(pending.map(|tx| (tx, stats)))
    }
}

#[cfg(test)]
#[path = "../tests/point_write.rs"]
mod tests;
