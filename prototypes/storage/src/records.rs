//! v2 logical record layout. The only committing handle is returned to the
//! publisher. Dropping a partially staged redb transaction rolls it back.
use super::{CommitStats, storage};
use pavodb_contracts::{Error, Graph, Records, Result, Value};
use redb::{
    Database, Durability, ReadTransaction, ReadableTable, TableDefinition, WriteTransaction,
};
use std::collections::BTreeMap;

const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog");
const NODES: TableDefinition<u64, &[u8]> = TableDefinition::new("nodes");
const EDGES: TableDefinition<u64, &[u8]> = TableDefinition::new("edges");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
const KEY: &str = "v2";
const MAX_GRAPH: u64 = 256 * 1024 * 1024;
const MAX_RECORD: usize = 8 * 1024 * 1024;

fn inconsistent() -> Error {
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

fn decode(bytes: &[u8]) -> Result<[u64; 6]> {
    if bytes.len() > 256 {
        return Err(inconsistent());
    }
    let stamp: [u64; 6] = serde_json::from_slice(bytes).map_err(storage)?;
    if stamp[5] > MAX_GRAPH {
        return Err(inconsistent());
    }
    Ok(stamp)
}

fn account(total: &mut u64, len: usize) -> Result<()> {
    if len > MAX_RECORD {
        return Err(storage("v2 record exceeds 8 MiB"));
    }
    *total = total.checked_add(len as u64).ok_or_else(inconsistent)?;
    if *total > MAX_GRAPH {
        return Err(storage("v2 combined record values exceed 256 MiB"));
    }
    Ok(())
}

pub(super) fn load(tx: &ReadTransaction) -> Result<Graph> {
    let table = tx.open_table(META).map_err(storage)?;
    let stamp = decode(
        table
            .get(KEY)
            .map_err(storage)?
            .ok_or_else(inconsistent)?
            .value(),
    )?;
    let mut total = 0;
    let mut tables = BTreeMap::new();
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    for row in catalog.iter().map_err(storage)? {
        let (key, val) = row.map_err(storage)?;
        account(&mut total, val.value().len())?;
        if key.value().len() > val.value().len() {
            return Err(inconsistent());
        }
        tables.insert(
            key.value().to_owned(),
            serde_json::from_slice(val.value()).map_err(storage)?,
        );
    }
    let mut entities = |def: TableDefinition<'static, u64, &'static [u8]>| -> Result<Records> {
        let table = tx.open_table(def).map_err(storage)?;
        Records::try_from_ordered(table.iter().map_err(storage)?.map(|row| {
            let (key, val) = row.map_err(storage)?;
            account(&mut total, val.value().len())?;
            Ok((
                key.value(),
                serde_json::from_slice(val.value()).map_err(storage)?,
            ))
        }))
    };
    let graph = Graph::from_records(
        stamp[0],
        stamp[1],
        tables,
        entities(NODES)?,
        entities(EDGES)?,
    )
    .map_err(storage)?;
    if stamp != signature(&graph, total) {
        return Err(inconsistent());
    }
    Ok(graph)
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

// Equality of JSON numbers equates -0.0 and 0.0. Preserve their signs in
// durable DOUBLE properties as well as the in-memory view.
fn same_entity(a: &Value, b: &Value) -> bool {
    if std::ptr::eq(a, b) {
        return true;
    }
    a == b
        && a.as_object().is_some_and(|props| {
            props.iter().all(|(key, value)| {
                !value.is_f64()
                    || value.as_f64() != Some(0.0)
                    || value.as_f64().map(f64::to_bits) == b[key].as_f64().map(f64::to_bits)
            })
        })
}

#[derive(Default)]
struct Delta {
    stats: CommitStats,
    removed: u64,
}

impl Delta {
    fn change(&mut self, existed: bool, old_len: Option<usize>, new_len: usize) -> Result<()> {
        if existed != old_len.is_some() {
            return Err(inconsistent());
        }
        self.removed += old_len.unwrap_or_default() as u64;
        self.stats.changed_records += 1;
        self.stats.encoded_bytes = self
            .stats
            .encoded_bytes
            .checked_add(new_len)
            .ok_or_else(inconsistent)?;
        if self.stats.encoded_bytes as u64 > MAX_GRAPH {
            return Err(storage("v2 combined record values exceed 256 MiB"));
        }
        Ok(())
    }
}

fn check_size(bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_RECORD {
        return Err(storage("v2 record exceeds 8 MiB"));
    }
    Ok(())
}

pub(super) fn stage(
    db: &Database,
    before: Option<&Graph>,
    after: &Graph,
) -> Result<(WriteTransaction, CommitStats)> {
    let mut tx = db.begin_write().map_err(storage)?;
    tx.set_durability(Durability::Immediate).map_err(storage)?;
    let mut delta = Delta::default();
    {
        let mut meta = tx.open_table(META).map_err(storage)?;
        let existing = meta
            .get(KEY)
            .map_err(storage)?
            .map(|v| decode(v.value()))
            .transpose()?;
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
        let mut buf = Vec::new();
        let mut catalog = tx.open_table(CATALOG).map_err(storage)?;
        changes(
            &old.tables,
            &after.tables,
            PartialEq::eq,
            |key, existed, value| {
                buf.clear();
                let prev = if let Some(schema) = value {
                    serde_json::to_writer(&mut buf, schema).map_err(storage)?;
                    check_size(&buf)?;
                    catalog
                        .insert(key.as_str(), buf.as_slice())
                        .map_err(storage)?
                } else {
                    catalog.remove(key.as_str()).map_err(storage)?
                };
                delta.change(existed, prev.map(|v| v.value().len()), buf.len())
            },
        )?;
        for (def, left, right) in [
            (NODES, &old.nodes, &after.nodes),
            (EDGES, &old.edges, &after.edges),
        ] {
            let mut table = tx.open_table(def).map_err(storage)?;
            let mut apply = |key: &u64, existed: bool, value: Option<&Value>| {
                buf.clear();
                let prev = if let Some(entity) = value {
                    serde_json::to_writer(&mut buf, entity).map_err(storage)?;
                    check_size(&buf)?;
                    table.insert(*key, buf.as_slice()).map_err(storage)?
                } else {
                    table.remove(*key).map_err(storage)?
                };
                delta.change(existed, prev.map(|v| v.value().len()), buf.len())
            };
            if let Some(ids) = right.touched_since(left) {
                for id in ids {
                    let prior = left.get(id);
                    let current = right.get(id);
                    match (prior, current) {
                        (None, None) => continue,
                        (Some(a), Some(b)) if same_entity(a, b) => continue,
                        _ => apply(id, prior.is_some(), current)?,
                    }
                }
            } else {
                changes(
                    left.unshared_pages(right),
                    right.unshared_pages(left),
                    same_entity,
                    apply,
                )?;
            }
        }
        let total = base.checked_sub(delta.removed).ok_or_else(inconsistent)?
            + delta.stats.encoded_bytes as u64;
        if total > MAX_GRAPH {
            return Err(storage("v2 combined record values exceed 256 MiB"));
        }
        let record = serde_json::to_vec(&signature(after, total)).map_err(storage)?;
        meta.insert(KEY, record.as_slice()).map_err(storage)?;
    }
    Ok((tx, delta.stats))
}
