//! Read-only v2 access for bounded exports and keyset pagination. This path
//! never constructs an in-memory primary-key index or adjacency list.
use super::{StoreOptions, disk, index, records, storage};
use pavodb_contracts::{Budget, Graph, Records, Result, Schema, Value};
use records::inconsistent;
use redb::{
    ReadOnlyDatabase, ReadOnlyTable, ReadableDatabase, ReadableTable, ReadableTableMetadata,
};
use std::path::Path;
use std::sync::Arc;

mod access;
mod maintenance;
mod point_write;
mod seek;

pub use access::{ReadAccess, ReadCounts};
pub use maintenance::IndexAudit;
pub use point_write::{PointSnapshot, PointWriter};

type Table = ReadOnlyTable<u64, &'static [u8]>;

// Hold just the validated starting node's label for one snapshot and one
// traversal. Never accept caller-provided rows as evidence for an endpoint.
struct Anchor {
    id: u64,
    label: Option<String>,
}

type Decoded = (Value, Option<Value>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    Node,
    Edge,
}

/// Metadata from a single committed v2 snapshot. The high water mark includes
/// deleted identities. Logical bytes exclude keys, headers and storage overhead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordInfo {
    pub epoch: u64,
    pub high_water_mark: u64,
    pub nodes: u64,
    pub edges: u64,
    pub logical_bytes: u64,
}

/// Open an existing, closed v2 database without loading all of its entities.
/// Checks the catalogue and counts on open, records and endpoints on demand.
/// Does not prove global primary key uniqueness or inspect unread rows. Use
/// Store::open_read_only to validate the complete graph before import.
pub struct RecordReader {
    catalogue: Arc<Graph>,
    field_limits: records::FieldLimits,
    info: RecordInfo,
    entity_bytes: u64,
    nodes: Table,
    edges: Table,
    indexes: Option<index::Tables>,
    // Release the tables and their read transaction before closing the file.
    _db: Option<ReadOnlyDatabase>,
}

impl RecordReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_options(path, StoreOptions::default())
    }

    pub fn open_with_options(path: impl AsRef<Path>, options: StoreOptions) -> Result<Self> {
        let db = disk::open_reader(path.as_ref())?;
        let tx = db.begin_read().map_err(storage)?;
        let mut reader = Self::from_records(&tx, options)?;
        reader.indexes = index::open(&tx, reader.stamp(), &reader.catalogue)?;
        reader._db = Some(db);
        Ok(reader)
    }

    // Rebuilding a damaged index must not depend on opening that index.
    // In that case the caller holds the exclusive database for this snapshot.
    fn from_records(tx: &redb::ReadTransaction, options: StoreOptions) -> Result<Self> {
        let stamp = records::read_stamp(tx, options)?;
        let [epoch, high_water_mark, tables, nodes, edges, logical_bytes] = stamp;
        let mut used = 0;
        let schemas = records::read_catalog(tx, &mut used, logical_bytes)?;
        let ns = tx.open_table(records::NODES).map_err(storage)?;
        let es = tx.open_table(records::EDGES).map_err(storage)?;
        let entity_bytes = logical_bytes.checked_sub(used).ok_or_else(inconsistent)?;
        let count = nodes.checked_add(edges).ok_or_else(inconsistent)?;
        if tables != schemas.len() as u64
            || ns.len().map_err(storage)? != nodes
            || es.len().map_err(storage)? != edges
            || count > entity_bytes
            || entity_bytes > count.saturating_mul(records::MAX_RECORD as u64)
            || (nodes == 0 && edges != 0)
        {
            return Err(inconsistent());
        }
        let catalogue = Graph::from_records(
            epoch,
            high_water_mark,
            schemas,
            Records::default(),
            Records::default(),
        )
        .map_err(storage)?;
        Ok(Self {
            field_limits: records::FieldLimits::new(catalogue.tables.values()),
            catalogue: Arc::new(catalogue),
            info: RecordInfo {
                epoch,
                high_water_mark,
                nodes,
                edges,
                logical_bytes,
            },
            entity_bytes,
            nodes: ns,
            edges: es,
            indexes: None,
            _db: None,
        })
    }

    fn stamp(&self) -> [u64; 6] {
        let i = self.info;
        [
            i.epoch,
            i.high_water_mark,
            self.catalogue.tables.len() as u64,
            i.nodes,
            i.edges,
            i.logical_bytes,
        ]
    }

    pub fn info(&self) -> RecordInfo {
        self.info
    }

    /// Catalogue for query binding. Entity collections in this view are empty.
    pub fn catalogue(&self) -> &Graph {
        &self.catalogue
    }

    /// Whether lookups on this snapshot can use persistent indexes.
    pub fn has_indexes(&self) -> bool {
        self.indexes.is_some()
    }

    pub fn schemas(&self) -> impl Iterator<Item = &Schema> {
        self.catalogue.tables.values()
    }

    fn tables(&self, kind: RecordKind) -> (&Table, &Table) {
        match kind {
            RecordKind::Node => (&self.nodes, &self.edges),
            RecordKind::Edge => (&self.edges, &self.nodes),
        }
    }

    /// Fetch by internal identity, not the table's user-defined primary key.
    pub fn get(&self, kind: RecordKind, id: u64, budget: &Budget) -> Result<Option<Value>> {
        self.access(budget, None).get(kind, id)
    }

    // Always validate the authoritative record, including cross-kind identity,
    // before deciding whether the caller needs a materialized neighbor.
    fn checked_row(
        &self,
        kind: RecordKind,
        id: u64,
        raw: &[u8],
        budget: &Budget,
    ) -> Result<(Value, &Schema)> {
        if raw.len() > records::MAX_RECORD
            || raw.len() as u64 > self.entity_bytes
            || self.tables(kind).1.get(id).map_err(storage)?.is_some()
        {
            return Err(inconsistent());
        }
        self.checked_value(kind, id, raw, budget)
    }

    // The caller has validated the raw length and cross-kind identity.
    fn checked_value(
        &self,
        kind: RecordKind,
        id: u64,
        raw: &[u8],
        budget: &Budget,
    ) -> Result<(Value, &Schema)> {
        budget.charge(raw.len())?;
        let fields = match kind {
            RecordKind::Node => self.field_limits.nodes,
            RecordKind::Edge => self.field_limits.edges,
        };
        let row = Graph::decode_v2_entity(raw, fields).map_err(storage)?;
        let schema = self
            .catalogue
            .check_record(kind == RecordKind::Node, id, &row)
            .map_err(storage)?;
        Ok((row, schema))
    }

    fn check_endpoints(schema: &Schema, from: &str, to: &str) -> Result<()> {
        if !schema.endpoints.iter().any(|(a, b)| a == from && b == to) {
            return Err(inconsistent());
        }
        Ok(())
    }

    /// Iterate in ascending internal identity order. Use zero for the first
    /// page, then the last successfully returned _id. No skipped prefix is
    /// decoded. Drop or use take() for early termination. The first error ends
    /// the iterator; discard partial exports on any error. Budget charges the
    /// serialized bytes of each decoded record, including endpoint checks.
    pub fn scan<'a>(
        &'a self,
        kind: RecordKind,
        after: u64,
        budget: &'a Budget,
    ) -> Result<impl Iterator<Item = Result<Value>> + 'a> {
        self.access(budget, None).scan(kind, after)
    }
}

impl<'a> ReadAccess<'a> {
    fn get(self, kind: RecordKind, id: u64) -> Result<Option<Value>> {
        Ok(self.fetch(kind, id, None)?.map(|(row, _)| row))
    }

    fn fetch(
        self,
        kind: RecordKind,
        id: u64,
        anchor: Option<&mut Anchor>,
    ) -> Result<Option<Decoded>> {
        self.budget.tick(1)?;
        self.reader
            .tables(kind)
            .0
            .get(id)
            .map_err(storage)?
            .map(|v| self.decode(kind, id, v.value(), anchor))
            .transpose()
    }

    fn decode(
        self,
        kind: RecordKind,
        id: u64,
        raw: &[u8],
        anchor: Option<&mut Anchor>,
    ) -> Result<Decoded> {
        let (row, schema) = self.reader.checked_row(kind, id, raw, self.budget)?;
        self.decoded(kind);
        let neighbor = if kind == RecordKind::Edge {
            let src = row["_src"].as_u64().ok_or_else(inconsistent)?;
            let dst = row["_dst"].as_u64().ok_or_else(inconsistent)?;
            let endpoint = |key| -> Result<Value> {
                self.get(RecordKind::Node, key)?.ok_or_else(inconsistent)
            };
            // Put the anchor first for incoming edges as well. The far node
            // must be materialized only once, including for a self-loop.
            let reverse = anchor.as_ref().is_some_and(|a| a.id == dst);
            let (start, end) = if reverse { (dst, src) } else { (src, dst) };
            let other = endpoint(end)?;
            let other_label = other["_label"].as_str().ok_or_else(inconsistent)?;
            let mut scratch = None;
            let label = anchor
                .filter(|a| a.id == start)
                .map(|a| &mut a.label)
                .unwrap_or(&mut scratch);
            let start_label = if start == end {
                other_label
            } else {
                if label.is_none() {
                    let Value::String(name) = endpoint(start)?["_label"].take() else {
                        return Err(inconsistent());
                    };
                    *label = Some(name);
                }
                label.as_deref().ok_or_else(inconsistent)?
            };
            let (from, to) = if reverse {
                (other_label, start_label)
            } else {
                (start_label, other_label)
            };
            RecordReader::check_endpoints(schema, from, to)?;
            Some(other)
        } else {
            None
        };
        self.budget.check()?;
        Ok((row, neighbor))
    }

    pub fn scan(
        self,
        kind: RecordKind,
        after: u64,
    ) -> Result<impl Iterator<Item = Result<Value>> + 'a> {
        Ok(self
            .scan_records(kind, after, None)?
            .map(|row| row.map(|(record, _)| record)))
    }

    fn scan_records(
        self,
        kind: RecordKind,
        after: u64,
        mut anchor: Option<Anchor>,
    ) -> Result<impl Iterator<Item = Result<Decoded>> + 'a> {
        self.budget.check()?;
        let start = if after == 0 {
            0
        } else {
            after.saturating_add(1)
        };
        let mut rows = self.reader.tables(kind).0.range(start..).map_err(storage)?;
        let mut done = after == u64::MAX;
        let mut bytes = 0;
        Ok(std::iter::from_fn(move || {
            if done {
                return None;
            }
            let next = rows.next()?;
            let result = (|| {
                self.budget.tick(1)?;
                let (id, raw) = next.map_err(storage)?;
                self.logical_read();
                records::account(&mut bytes, raw.value().len(), self.reader.entity_bytes)?;
                self.decode(kind, id.value(), raw.value(), anchor.as_mut())
            })();
            done = result.is_err();
            Some(result)
        })
        .fuse())
    }
}

#[cfg(test)]
#[path = "tests/reader_index.rs"]
mod reader_index;
