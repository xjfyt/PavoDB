//! v2 logical record layout. The only committing handle is returned to the
//! publisher. Dropping a partially staged redb transaction rolls it back.
use super::{CommitStats, StoreOptions, index, storage};
use pavodb_contracts::{Error, Graph, Records, Result, Schema, Value};
use redb::{
    Database, Durability, ReadOnlyTable, ReadTransaction, ReadableTable, ReadableTableMetadata,
    TableDefinition, WriteTransaction,
};
use std::collections::BTreeMap;
use std::io;

pub(super) const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog");
pub(super) const NODES: TableDefinition<u64, &[u8]> = TableDefinition::new("nodes");
pub(super) const EDGES: TableDefinition<u64, &[u8]> = TableDefinition::new("edges");
pub(super) const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
pub(super) const KEY: &str = "v2";
pub(super) const MAX_RECORD: usize = 8 * 1024 * 1024;

pub(super) fn inconsistent() -> Error {
    storage("inconsistent v2 record set")
}

// A single transaction seals the allocator watermark, catalog generation,
// counts, and logical byte count. Keys and metadata bytes are not charged.
fn signature(graph: &Graph, bytes: u64) -> [u64; 6] {
    [
        graph.epoch,
        graph.next_id(),
        graph.tables.len() as u64,
        graph.nodes.len() as u64,
        graph.edges.len() as u64,
        bytes,
    ]
}

pub(super) fn decode(bytes: &[u8], options: StoreOptions) -> Result<[u64; 6]> {
    if bytes.len() > 256 {
        return Err(inconsistent());
    }
    let stamp: [u64; 6] = serde_json::from_slice(bytes).map_err(storage)?;
    index::check_encoding(bytes, stamp)?;
    if stamp[5] > StoreOptions::MAX_GRAPH_BYTES
        || stamp[0] != stamp[2]
        || stamp[3].checked_add(stamp[4]).is_none_or(|n| n > stamp[1])
    {
        return Err(inconsistent());
    }
    options.check(stamp[5])?;
    Ok(stamp)
}

pub(super) fn account(total: &mut u64, len: usize, declared: u64) -> Result<()> {
    if len > MAX_RECORD {
        return Err(storage("v2 record exceeds 8 MiB"));
    }
    *total = total.checked_add(len as u64).ok_or_else(inconsistent)?;
    if *total > declared {
        return Err(inconsistent());
    }
    Ok(())
}

pub(super) fn read_stamp(tx: &ReadTransaction, options: StoreOptions) -> Result<[u64; 6]> {
    let table = tx.open_table(META).map_err(storage)?;
    decode(
        table
            .get(KEY)
            .map_err(storage)?
            .ok_or_else(inconsistent)?
            .value(),
        options,
    )
}

// Older readers must fail closed when opening a constrained table. Plain
// catalog entries retain the exact v2 encoding so old databases stay readable.
fn decode_schema(raw: &[u8]) -> Result<Schema> {
    if let Ok(plain) = serde_json::from_slice::<Schema>(raw) {
        return if plain.constraints.is_empty() {
            Ok(plain)
        } else {
            Err(inconsistent())
        };
    }
    let (version, schema): (String, Schema) = serde_json::from_slice(raw).map_err(storage)?;
    if version != "constraints-v1" || schema.constraints.is_empty() {
        return Err(inconsistent());
    }
    Ok(schema)
}

pub(super) fn read_catalog(
    tx: &ReadTransaction,
    total: &mut u64,
    declared: u64,
) -> Result<BTreeMap<String, Schema>> {
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    let mut tables = BTreeMap::new();
    for row in catalog.iter().map_err(storage)? {
        let (key, val) = row.map_err(storage)?;
        account(total, val.value().len(), declared)?;
        if key.value().len() > val.value().len() {
            return Err(inconsistent());
        }
        let schema = decode_schema(val.value())?;
        if key.value() != schema.name {
            return Err(inconsistent());
        }
        tables.insert(schema.name.clone(), schema);
    }
    Ok(tables)
}

// Each stored row has all declared fields, plus _id and _label. Edges
// additionally store _src and _dst. The exact label is checked after decode.
#[derive(Clone, Copy, Default)]
pub(super) struct FieldLimits {
    pub(super) nodes: usize,
    pub(super) edges: usize,
}

impl FieldLimits {
    pub(super) fn new<'a>(schemas: impl Iterator<Item = &'a Schema>) -> Self {
        let mut limits = Self::default();
        for schema in schemas {
            if schema.is_node() {
                limits.nodes = limits.nodes.max(schema.fields.len() + 2);
            } else {
                limits.edges = limits.edges.max(schema.fields.len() + 4);
            }
        }
        limits
    }
}

pub(super) fn load(tx: &ReadTransaction, options: StoreOptions) -> Result<Graph> {
    let stamp = read_stamp(tx, options)?;
    // Reject count mismatches before decoding entities. Do not use
    // untrusted metadata to size a heap allocation.
    let nodes = tx.open_table(NODES).map_err(storage)?;
    let edges = tx.open_table(EDGES).map_err(storage)?;
    let mut total = 0;
    let tables = read_catalog(tx, &mut total, stamp[5])?;
    if tables.len() as u64 != stamp[2]
        || nodes.len().map_err(storage)? != stamp[3]
        || edges.len().map_err(storage)? != stamp[4]
    {
        return Err(inconsistent());
    }
    let count = stamp[3].checked_add(stamp[4]).ok_or_else(inconsistent)?;
    if let Some(max) = options.max_open_records()
        && count > max
    {
        return Err(Error::new(
            "budget",
            format!("full open needs {count} records, exceeds max_open_records={max}"),
        ));
    }
    let limits = FieldLimits::new(tables.values());
    let mut entities = |table: ReadOnlyTable<u64, &'static [u8]>, limit| -> Result<Records> {
        Records::try_from_ordered(table.iter().map_err(storage)?.map(|row| {
            let (key, val) = row.map_err(storage)?;
            account(&mut total, val.value().len(), stamp[5])?;
            Ok((
                key.value(),
                Graph::decode_v2_entity(val.value(), limit).map_err(storage)?,
            ))
        }))
    };
    let nodes = entities(nodes, limits.nodes)?;
    let edges = entities(edges, limits.edges)?;
    if total != stamp[5] {
        return Err(inconsistent());
    }
    Graph::from_records(stamp[0], stamp[1], tables, nodes, edges).map_err(storage)
}

// Merge sorted streams without collecting a changed-key set. A record present
// on both sides is serialized only on replacement.
fn changes<'a, K: Ord + 'a, V: 'a>(
    old: impl IntoIterator<Item = (&'a K, &'a V)>,
    new: impl IntoIterator<Item = (&'a K, &'a V)>,
    same: impl Fn(&V, &V) -> bool,
    mut apply: impl FnMut(&K, bool, Option<&V>) -> Result<()>,
) -> Result<()> {
    let mut prev = old.into_iter().peekable();
    for (key, value) in new {
        while let Some((k, _)) = prev.next_if(|(k, _)| *k < key) {
            apply(k, true, None)?;
        }
        if let Some((_, v)) = prev.next_if(|(k, _)| *k == key) {
            if !same(v, value) {
                apply(key, true, Some(value))?;
            }
        } else {
            apply(key, false, Some(value))?;
        }
    }
    for (key, _) in prev {
        apply(key, true, None)?;
    }
    Ok(())
}

// Reuse one serialization buffer. Enforce limits while JSON is emitted,
// including escaped strings, rather than after allocating an oversized Vec.
// All inserted/replaced values coexist in the final graph. The final total
// also includes unchanged records and is checked before updating metadata.
struct Delta {
    options: StoreOptions,
    stats: CommitStats,
    removed: u64,
    buf: Vec<u8>,
}

impl io::Write for Delta {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_RECORD - self.buf.len() {
            return Err(io::Error::other("v2 record exceeds 8 MiB"));
        }
        let written = self.stats.encoded_bytes as u64 + (self.buf.len() + bytes.len()) as u64;
        self.options
            .check(written)
            .map_err(|e| io::Error::other(e.message))?;
        self.buf.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Delta {
    fn change(&mut self, existed: bool, old_len: Option<usize>) -> Result<()> {
        if existed != old_len.is_some() {
            return Err(inconsistent());
        }
        self.removed = self
            .removed
            .checked_add(old_len.unwrap_or_default() as u64)
            .ok_or_else(inconsistent)?;
        self.stats.changed_records += 1;
        self.stats.encoded_bytes += self.buf.len();
        self.buf.clear();
        Ok(())
    }
}

pub(super) fn stage(
    db: &Database,
    before: Option<&Graph>,
    after: &Graph,
    options: StoreOptions,
) -> Result<(WriteTransaction, CommitStats)> {
    let mut tx = db.begin_write().map_err(storage)?;
    tx.set_durability(Durability::Immediate).map_err(storage)?;
    let mut delta = Delta {
        options,
        stats: CommitStats::default(),
        removed: 0,
        buf: Vec::new(),
    };
    {
        let mut meta = tx.open_table(META).map_err(storage)?;
        let raw = meta.get(KEY).map_err(storage)?;
        let prior = raw.as_ref().map(|v| v.value());
        let existing = prior.map(|v| decode(v, options)).transpose()?;
        let base = match (before, existing) {
            (None, None) => 0,
            (Some(old), Some(stamp)) if stamp == signature(old, stamp[5]) => stamp[5],
            _ => return Err(inconsistent()),
        };
        let empty = Graph::default();
        let old = before.unwrap_or(&empty);
        if after.next_id() < old.next_id() || after.epoch < old.epoch {
            return Err(inconsistent());
        }
        let mut indexes = index::Writer::begin(&tx, old, prior)?;
        let mut catalog = tx.open_table(CATALOG).map_err(storage)?;
        changes(
            &old.tables,
            &after.tables,
            PartialEq::eq,
            |key, existed, value| {
                let prev = if let Some(schema) = value {
                    if schema.constraints.is_empty() {
                        serde_json::to_writer(&mut delta, schema)
                    } else {
                        serde_json::to_writer(&mut delta, &("constraints-v1", schema))
                    }
                    .map_err(storage)?;
                    catalog
                        .insert(key.as_str(), delta.buf.as_slice())
                        .map_err(storage)?
                } else {
                    catalog.remove(key.as_str()).map_err(storage)?
                };
                delta.change(existed, prev.map(|v| v.value().len()))
            },
        )?;
        for (node, def, left, right) in [
            (true, NODES, &old.nodes, &after.nodes),
            (false, EDGES, &old.edges, &after.edges),
        ] {
            let mut table = tx.open_table(def).map_err(storage)?;
            let mut apply = |key: &u64, existed: bool, value: Option<&Value>| {
                let prev = if let Some(entity) = value {
                    serde_json::to_writer(&mut delta, entity).map_err(storage)?;
                    table.insert(*key, delta.buf.as_slice()).map_err(storage)?
                } else {
                    table.remove(*key).map_err(storage)?
                };
                delta.change(existed, prev.map(|v| v.value().len()))?;
                // Existing entities can change properties only. Identity, label,
                // primary key and endpoints are immutable across commits.
                match (existed, value) {
                    (false, Some(row)) => indexes.change(after, node, row, true),
                    (true, None) => {
                        indexes.change(old, node, left.get(key).ok_or_else(inconsistent)?, false)
                    }
                    (true, Some(row)) if node => {
                        indexes.update_properties(left.get(key), Some(row))
                    }
                    _ => Ok(()),
                }
            };
            if let Some(ids) = right.touched_since(left) {
                for id in ids {
                    let prior = left.get(id);
                    let current = right.get(id);
                    match (prior, current) {
                        (None, None) => continue,
                        (Some(a), Some(b)) if Graph::same_entity(a, b) => continue,
                        _ => apply(id, prior.is_some(), current)?,
                    }
                }
            } else {
                changes(
                    left.unshared_pages(right),
                    right.unshared_pages(left),
                    Graph::same_entity,
                    apply,
                )?;
            }
        }
        let total = base.checked_sub(delta.removed).ok_or_else(inconsistent)?
            + delta.stats.encoded_bytes as u64;
        options.check(total)?;
        let record = indexes.finish(after, signature(after, total))?;
        // Compare exact bytes after all validation and index maintenance.
        // Equal-size edits may leave the stamp unchanged, but an old
        // unindexed writer's suffix must always change on a rebuild.
        let changed = prior != Some(record.as_slice());
        drop(raw);
        if changed {
            meta.insert(KEY, record.as_slice()).map_err(storage)?;
        }
    }
    Ok((tx, delta.stats))
}
