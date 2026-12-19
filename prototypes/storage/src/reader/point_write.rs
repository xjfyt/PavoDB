//! Narrow v2 point updates. An exclusive owner verifies the file once. A
//! mutation changes exactly one unindexed scalar and preserves the byte count.
use super::{RecordReader, inconsistent};
use crate::{CommitStats, StoreOptions, disk, index, publish_after_commit, records, storage};
use pavodb_contracts::{Budget, Error, Result, Value};
use redb::{
    Database, Durability, ReadableDatabase, ReadableTable, ReadableTableMetadata, WriteTransaction,
};
use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock, TryLockError};

/// Exclusive, on-demand owner for existing indexed v2 files. Open performs
/// a complete streaming audit. There is no fallback to a resident Store.
pub struct PointWriter {
    // Drop all pinned redb tables before the database.
    current: RwLock<Option<Arc<RecordReader>>>,
    writer: Mutex<()>,
    options: StoreOptions,
    db: Database,
}

/// One immutable read transaction borrowed from its exclusive file owner.
/// Dereferences to RecordReader, including the scan and adjacency cursors.
/// Drop promptly: long-lived versions delay reuse of superseded disk pages.
pub struct PointSnapshot<'owner> {
    reader: Arc<RecordReader>,
    _owner: &'owner PointWriter,
}

impl Deref for PointSnapshot<'_> {
    type Target = RecordReader;

    fn deref(&self) -> &Self::Target {
        &self.reader
    }
}

// The catalogue is the only graph-wide structure held by a point snapshot.
// Bound it before decoding untrusted definitions or collecting them in memory.
fn check_catalogue(tx: &redb::ReadTransaction, budget: &Budget) -> Result<()> {
    let catalogue = tx.open_table(records::CATALOG).map_err(storage)?;
    if catalogue.len().map_err(storage)? > 1024 {
        return Err(unsupported("point writer supports at most 1024 tables"));
    }
    let mut remaining = 1 << 20;
    for item in catalogue.iter().map_err(storage)? {
        budget.tick(1)?;
        let (_, raw) = item.map_err(storage)?;
        let len = raw.value().len();
        if len > remaining {
            return Err(unsupported("point writer catalogue exceeds 1 MiB"));
        }
        remaining -= len;
        budget.charge(len)?;
    }
    Ok(())
}

fn unsupported(message: &'static str) -> Error {
    Error::new("unsupported", message)
}

fn committed(
    db: &Database,
    options: StoreOptions,
    opening: Option<&Budget>,
) -> Result<Arc<RecordReader>> {
    let tx = db.begin_read().map_err(storage)?;
    if let Some(budget) = opening {
        check_catalogue(&tx, budget)?;
    }
    let mut reader = RecordReader::from_records(&tx, options)?;
    if reader.schemas().any(|s| !s.constraints.is_empty()) {
        return Err(unsupported(
            "point writer does not accept constrained catalogues",
        ));
    }
    let tables = index::open(&tx, reader.stamp(), &reader.catalogue)?
        .ok_or_else(|| storage("point writer requires current v2 indexes; rebuild offline"))?;
    index::check_point_layout(&tx, &tables)?;
    reader.indexes = Some(tables);
    if let Some(budget) = opening {
        reader.verify_indexes(budget)?;
    }
    Ok(Arc::new(reader))
}

impl PointWriter {
    /// Exclusively open an existing indexed v2 file. Validation charges the
    /// catalogue, entities, endpoints and index keys to the supplied budget.
    pub fn open(path: impl AsRef<Path>, budget: &Budget) -> Result<Self> {
        Self::open_with_options(path, StoreOptions::default(), budget)
    }

    /// As for [Self::open], with an explicit logical graph byte limit.
    pub fn open_with_options(
        path: impl AsRef<Path>,
        options: StoreOptions,
        budget: &Budget,
    ) -> Result<Self> {
        budget.check()?;
        let db = disk::open_maintenance(path.as_ref())?;
        let reader = committed(&db, options, Some(budget))?;
        Ok(Self {
            current: RwLock::new(Some(reader)),
            writer: Mutex::new(()),
            options,
            db,
        })
    }

    /// Pin the last published version. Reads never wait for a disk flush.
    pub fn snapshot(&self) -> Result<PointSnapshot<'_>> {
        let reader = self
            .current
            .read()
            .map_err(storage)?
            .clone()
            .ok_or_else(|| storage("commit outcome uncertain; reopen the point writer"))?;
        Ok(PointSnapshot {
            reader,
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
        let _lease = self.writer.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => Error::new("transaction", "another writer is active"),
            TryLockError::Poisoned(_) => storage("point writer failed; reopen the store"),
        })?;
        let Some((tx, stats)) = self.stage(label, key, field, value, budget)? else {
            return Ok(CommitStats::default());
        };
        budget.tick(1)?;
        publish_after_commit(&self.current, || {
            tx.commit().map_err(storage)?;
            committed(&self.db, self.options, None)
        })?;
        Ok(stats)
    }

    fn stage(
        &self,
        label: &str,
        key: &Value,
        field: &str,
        value: i64,
        budget: &Budget,
    ) -> Result<Option<(WriteTransaction, CommitStats)>> {
        budget.tick(1)?;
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
        let mut row = reader
            .get_by_primary_key(label, key, budget)?
            .ok_or_else(|| Error::new("bind", "no matching typed primary key"))?;
        let id = row["_id"].as_u64().ok_or_else(inconsistent)?;
        let old = row[field]
            .as_i64()
            .ok_or_else(|| unsupported("point update requires a non-null INT64"))?;
        let raw = reader
            .nodes
            .get(id)
            .map_err(storage)?
            .ok_or_else(inconsistent)?;
        let len = raw.value().len();
        budget.charge(len)?;
        let mut encoded = serde_json::to_vec(&row).map_err(storage)?;
        if encoded != raw.value() {
            return Err(unsupported(
                "point update requires canonical record encoding",
            ));
        }
        if value == old {
            budget.check()?;
            return Ok(None);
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
        let mut tx = self.db.begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        let mut nodes = tx.open_table(records::NODES).map_err(storage)?;
        let previous = nodes.insert(id, encoded.as_slice()).map_err(storage)?;
        if previous.as_ref().map(|v| v.value()) != Some(raw.value()) {
            return Err(inconsistent());
        }
        drop(previous);
        drop(nodes);
        Ok(Some((
            tx,
            CommitStats {
                changed_records: 1,
                encoded_bytes: len,
            },
        )))
    }
}

#[cfg(test)]
#[path = "../tests/point_write.rs"]
mod tests;
