//! Read-only v2 access for bounded exports and keyset pagination. This path
//! never constructs an in-memory primary-key index or adjacency list.
use super::{StoreOptions, disk, records, storage};
use pavodb_contracts::{Budget, Graph, Records, Result, Schema, Value};
use records::inconsistent;
use redb::{
    ReadOnlyDatabase, ReadOnlyTable, ReadableDatabase, ReadableTable, ReadableTableMetadata,
};
use std::path::Path;

type Table = ReadOnlyTable<u64, &'static [u8]>;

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
    catalogue: Graph,
    info: RecordInfo,
    entity_bytes: u64,
    nodes: Table,
    edges: Table,
    // Release the tables and their read transaction before closing the file.
    _db: ReadOnlyDatabase,
}

impl RecordReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_options(path, StoreOptions::default())
    }

    pub fn open_with_options(path: impl AsRef<Path>, options: StoreOptions) -> Result<Self> {
        let db = disk::open_reader(path.as_ref())?;
        let tx = db.begin_read().map_err(storage)?;
        let [epoch, high_water_mark, tables, nodes, edges, logical_bytes] =
            records::read_stamp(&tx, options)?;
        let mut used = 0;
        let schemas = records::read_catalog(&tx, &mut used, logical_bytes)?;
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
            catalogue,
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
            _db: db,
        })
    }

    pub fn info(&self) -> RecordInfo {
        self.info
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
        budget.tick(1)?;
        self.tables(kind)
            .0
            .get(id)
            .map_err(storage)?
            .map(|v| self.decode(kind, id, v.value(), budget))
            .transpose()
    }

    fn decode(&self, kind: RecordKind, id: u64, raw: &[u8], budget: &Budget) -> Result<Value> {
        if raw.len() > records::MAX_RECORD
            || raw.len() as u64 > self.entity_bytes
            || self.tables(kind).1.get(id).map_err(storage)?.is_some()
        {
            return Err(inconsistent());
        }
        budget.charge(raw.len())?;
        let row: Value = serde_json::from_slice(raw).map_err(storage)?;
        let schema = self
            .catalogue
            .check_record(kind == RecordKind::Node, id, &row)
            .map_err(storage)?;
        if kind == RecordKind::Edge {
            let src = row["_src"].as_u64().ok_or_else(inconsistent)?;
            let dst = row["_dst"].as_u64().ok_or_else(inconsistent)?;
            let endpoint = |key| -> Result<Value> {
                self.get(RecordKind::Node, key, budget)?
                    .ok_or_else(inconsistent)
            };
            let from = endpoint(src)?;
            let to = if dst == src {
                None
            } else {
                Some(endpoint(dst)?)
            };
            let to = to.as_ref().unwrap_or(&from);
            if !schema
                .endpoints
                .iter()
                .any(|(a, b)| from["_label"] == a.as_str() && to["_label"] == b.as_str())
            {
                return Err(inconsistent());
            }
        }
        budget.check()?;
        Ok(row)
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
        budget.check()?;
        let start = if after == 0 {
            0
        } else {
            after.saturating_add(1)
        };
        let mut rows = self.tables(kind).0.range(start..).map_err(storage)?;
        let mut done = after == u64::MAX;
        let mut bytes = 0;
        Ok(std::iter::from_fn(move || {
            if done {
                return None;
            }
            let next = rows.next()?;
            let result = (|| {
                budget.tick(1)?;
                let (id, raw) = next.map_err(storage)?;
                records::account(&mut bytes, raw.value().len(), self.entity_bytes)?;
                self.decode(kind, id.value(), raw.value(), budget)
            })();
            done = result.is_err();
            Some(result)
        })
        .fuse())
    }
}
