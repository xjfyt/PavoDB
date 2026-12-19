//! Derived v2 access paths. All modifications use the entity write transaction.
//! The graph loaded from authoritative records remains independent of this cache.
use super::{records, storage};
use pavodb_contracts::{Budget, Graph, Result, Value};
use records::inconsistent;
use redb::{
    ReadOnlyTable, ReadTransaction, ReadableTable, ReadableTableMetadata, Table, TableDefinition,
    WriteTransaction,
};
mod audit;
mod property;
mod rebuild;
pub(super) use audit::{Audit, verify_snapshot};
pub(super) use rebuild::REBUILD_ROWS;

const PRIMARY: TableDefinition<&[u8], u64> = TableDefinition::new("ix1_primary");
const OUT: TableDefinition<(u64, u64), ()> = TableDefinition::new("ix1_out");
const IN: TableDefinition<(u64, u64), ()> = TableDefinition::new("ix1_in");
const STAMP: TableDefinition<u8, &[u8]> = TableDefinition::new("ix1_stamp");

// Earlier v2 writers always replace meta/v2 with a compact JSON array on
// commit, leaving unknown tables in place. A single LF is legal trailing
// JSON whitespace for those readers and is erased even by a same-size
// legacy rewrite. Never infer freshness from equal counts/byte totals alone.
const INDEXED_END: u8 = b'\n';
// Older indexed writers treat this exact marker as unindexed. Their next
// commit writes just LF and cannot accidentally reactivate obsolete postings.
const WITH_PROPERTIES: &[u8] = b"\n ";

pub(super) fn check_encoding(raw: &[u8], stamp: [u64; 6]) -> Result<()> {
    let canonical = serde_json::to_vec(&stamp).map_err(storage)?;
    match raw.strip_prefix(canonical.as_slice()) {
        Some(b"" | b"\n" | WITH_PROPERTIES) => Ok(()),
        _ => Err(storage("unknown v2 index format")),
    }
}

pub(super) fn encode(stamp: [u64; 6]) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&stamp).map_err(storage)?;
    bytes.push(INDEXED_END);
    Ok(bytes)
}

// A redb insert of identical bytes still dirties a copy-on-write page.
// Compare the complete encoded value, including any version suffix.
fn update_seal(seal: &mut Table<'_, u8, &'static [u8]>, key: u8, value: &[u8]) -> Result<()> {
    if seal
        .get(key)
        .map_err(storage)?
        .is_none_or(|old| old.value() != value)
    {
        seal.insert(key, value).map_err(storage)?;
    }
    Ok(())
}

pub(super) struct Tables {
    pub(super) primary: ReadOnlyTable<&'static [u8], u64>,
    pub(super) outgoing: ReadOnlyTable<(u64, u64), ()>,
    pub(super) incoming: ReadOnlyTable<(u64, u64), ()>,
    pub(super) properties: Option<property::Reader>,
}

// The point writer may only leave indexes untouched when all tables and
// configuration keys are known. Call after opening every required table:
// four authoritative tables, four index tables and optionally ixp1_rows.
pub(super) fn check_point_layout(tx: &ReadTransaction, tables: &Tables) -> Result<()> {
    let properties = usize::from(tables.properties.is_some());
    if tx.list_tables().map_err(storage)?.count() != 8 + properties
        || tx.list_multimap_tables().map_err(storage)?.next().is_some()
        || tx
            .open_table(records::META)
            .map_err(storage)?
            .len()
            .map_err(storage)?
            != 1
        || tx
            .open_table(STAMP)
            .map_err(storage)?
            .len()
            .map_err(storage)?
            != 1 + properties as u64
    {
        return Err(storage(
            "point writes require an exact v2 table and index layout",
        ));
    }
    Ok(())
}

pub(super) fn open(tx: &ReadTransaction, stamp: [u64; 6], graph: &Graph) -> Result<Option<Tables>> {
    let meta = tx.open_table(records::META).map_err(storage)?;
    let value = meta
        .get(records::KEY)
        .map_err(storage)?
        .ok_or_else(inconsistent)?;
    let active = value.value().ends_with(WITH_PROPERTIES);
    if !active && value.value().last() != Some(&INDEXED_END) {
        return Ok(None);
    }
    let seal = tx.open_table(STAMP).map_err(storage)?;
    if seal
        .get(0)
        .map_err(storage)?
        .ok_or_else(inconsistent)?
        .value()
        != value.value()
    {
        return Err(inconsistent());
    }
    let tables = Tables {
        primary: tx.open_table(PRIMARY).map_err(storage)?,
        outgoing: tx.open_table(OUT).map_err(storage)?,
        incoming: tx.open_table(IN).map_err(storage)?,
        properties: active
            .then(|| property::Reader::open(tx, &seal, graph, stamp[3]))
            .transpose()?,
    };
    if tables.primary.len().map_err(storage)? != stamp[3]
        || tables.outgoing.len().map_err(storage)? != stamp[4]
        || tables.incoming.len().map_err(storage)? != stamp[4]
    {
        return Err(inconsistent());
    }
    Ok(Some(tables))
}

// A length prefix isolates arbitrary UTF-8 labels, including embedded NUL.
// Point keys only; the integer representation does not imply numeric order.
pub(super) fn primary_key(label: &str, key: &Value, budget: &Budget) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    encode_key(&mut buf, label, key, Some(budget))?;
    Ok(buf)
}

fn encode_key(buf: &mut Vec<u8>, label: &str, key: &Value, budget: Option<&Budget>) -> Result<()> {
    let integer;
    let (tag, data) = if let Some(text) = key.as_str() {
        (0, text.as_bytes())
    } else {
        integer = key.as_i64().ok_or_else(inconsistent)?.to_be_bytes();
        (1, integer.as_slice())
    };
    // Stored labels and keys are bounded by the v2 record limit.
    let len = 9 + label.len() + data.len();
    if let Some(budget) = budget {
        budget.charge(len)?;
    }
    buf.clear();
    buf.reserve(len);
    buf.extend_from_slice(&(label.len() as u64).to_be_bytes());
    buf.extend_from_slice(label.as_bytes());
    buf.push(tag);
    buf.extend_from_slice(data);
    Ok(())
}

pub(super) struct Writer<'tx> {
    primary: Table<'tx, &'static [u8], u64>,
    outgoing: Table<'tx, (u64, u64), ()>,
    incoming: Table<'tx, (u64, u64), ()>,
    seal: Table<'tx, u8, &'static [u8]>,
    properties: Option<property::Writer<'tx>>,
    rebuilding: bool,
    key: Vec<u8>,
}

impl<'tx> Writer<'tx> {
    pub(super) fn begin(
        tx: &'tx WriteTransaction,
        old: &Graph,
        prior: Option<&[u8]>,
    ) -> Result<Self> {
        let active = prior.is_some_and(|p| p.ends_with(WITH_PROPERTIES));
        let rebuilding = !active && prior.and_then(|p| p.last()) != Some(&INDEXED_END);
        let mut writer = if rebuilding && prior.is_some() {
            Self::empty(tx)?
        } else {
            Self::open(tx)?
        };
        writer.rebuilding = rebuilding;
        if !rebuilding {
            let recorded = writer
                .seal
                .get(0)
                .map_err(storage)?
                .ok_or_else(inconsistent)?;
            if Some(recorded.value()) != prior {
                return Err(inconsistent());
            }
            writer.check_counts(old.nodes.len() as u64, old.edges.len() as u64)?;
            if active {
                writer.properties = Some(property::Writer::open(tx, &writer.seal, old)?);
            }
        }
        Ok(writer)
    }

    fn open(tx: &'tx WriteTransaction) -> Result<Self> {
        Ok(Self {
            primary: tx.open_table(PRIMARY).map_err(storage)?,
            outgoing: tx.open_table(OUT).map_err(storage)?,
            incoming: tx.open_table(IN).map_err(storage)?,
            seal: tx.open_table(STAMP).map_err(storage)?,
            properties: None,
            rebuilding: false,
            key: Vec::new(),
        })
    }

    fn empty(tx: &'tx WriteTransaction) -> Result<Self> {
        // Type check before replacing our derived tables. The old tables
        // remain visible until the entire replacement commits.
        tx.delete_table(tx.open_table(PRIMARY).map_err(storage)?)
            .map_err(storage)?;
        tx.delete_table(tx.open_table(OUT).map_err(storage)?)
            .map_err(storage)?;
        tx.delete_table(tx.open_table(IN).map_err(storage)?)
            .map_err(storage)?;
        tx.delete_table(tx.open_table(STAMP).map_err(storage)?)
            .map_err(storage)?;
        Self::open(tx)
    }

    pub(super) fn replacement(
        tx: &'tx WriteTransaction,
        graph: &Graph,
        prior: &[u8],
        requested: Option<&[(&str, &str)]>,
        edges: u64,
        batch_rows: usize,
    ) -> Result<rebuild::Offline<'tx>> {
        let properties =
            property::Writer::replace(tx, graph, prior.ends_with(WITH_PROPERTIES), requested)?;
        let mut writer = Self::empty(tx)?;
        writer.properties = properties;
        Ok(rebuild::Offline::new(writer, edges, batch_rows))
    }

    pub(super) fn update_properties(
        &mut self,
        old: Option<&Value>,
        new: Option<&Value>,
    ) -> Result<()> {
        if let Some(properties) = self.properties.as_mut() {
            properties.update(old, new)?;
        }
        Ok(())
    }

    fn check_counts(&self, nodes: u64, edges: u64) -> Result<()> {
        if self.primary.len().map_err(storage)? != nodes
            || self.outgoing.len().map_err(storage)? != edges
            || self.incoming.len().map_err(storage)? != edges
        {
            return Err(inconsistent());
        }
        Ok(())
    }

    /// Called in ascending identity order. All deletions precede new IDs,
    /// including a delete followed by reusing the primary key in this commit.
    pub(super) fn change(
        &mut self,
        graph: &Graph,
        node: bool,
        row: &Value,
        insert: bool,
    ) -> Result<()> {
        if self.rebuilding {
            return Ok(());
        }
        let id = row["_id"].as_u64().ok_or_else(inconsistent)?;
        if node {
            let label = row["_label"].as_str().ok_or_else(inconsistent)?;
            let field = graph
                .tables
                .get(label)
                .and_then(|s| s.primary_key.as_ref())
                .ok_or_else(inconsistent)?;
            encode_key(&mut self.key, label, &row[field], None)?;
            let key = self.key.as_slice();
            let previous = if insert {
                self.primary.insert(key, id)
            } else {
                self.primary.remove(key)
            }
            .map_err(storage)?;
            if previous.map(|v| v.value()) != (!insert).then_some(id) {
                return Err(inconsistent());
            }
            self.update_properties((!insert).then_some(row), insert.then_some(row))?;
        } else {
            for (table, field) in [(&mut self.outgoing, "_src"), (&mut self.incoming, "_dst")] {
                let key = (row[field].as_u64().ok_or_else(inconsistent)?, id);
                let previous = if insert {
                    table.insert(key, ())
                } else {
                    table.remove(key)
                }
                .map_err(storage)?;
                if previous.is_some() == insert {
                    return Err(inconsistent());
                }
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self, graph: &Graph, stamp: [u64; 6]) -> Result<Vec<u8>> {
        if self.rebuilding {
            self.rebuilding = false;
            for node in graph.nodes.values() {
                self.change(graph, true, node, true)?;
            }
            for edge in graph.edges.values() {
                self.change(graph, false, edge, true)?;
            }
        }
        self.seal(stamp)
    }

    fn seal(mut self, stamp: [u64; 6]) -> Result<Vec<u8>> {
        self.check_counts(stamp[3], stamp[4])?;
        let mut encoded = encode(stamp)?;
        if let Some(props) = self.properties {
            props.seal(&mut self.seal, stamp[3])?;
            encoded.push(b' ');
        }
        update_seal(&mut self.seal, 0, &encoded)?;
        Ok(encoded)
    }
}

#[cfg(test)]
#[path = "tests/index.rs"]
mod tests;
