//! Derived v2 access paths. All modifications use the entity write transaction.
//! The graph loaded from authoritative records remains independent of this cache.
use super::{records, storage};
use pavodb_contracts::{Budget, Graph, Result, Value};
use records::inconsistent;
use redb::{
    ReadOnlyTable, ReadTransaction, ReadableTable, ReadableTableMetadata, Table, TableDefinition,
    WriteTransaction,
};

const PRIMARY: TableDefinition<&[u8], u64> = TableDefinition::new("ix1_primary");
const OUT: TableDefinition<(u64, u64), ()> = TableDefinition::new("ix1_out");
const IN: TableDefinition<(u64, u64), ()> = TableDefinition::new("ix1_in");
const STAMP: TableDefinition<u8, &[u8]> = TableDefinition::new("ix1_stamp");

// Earlier v2 writers always replace meta/v2 with a compact JSON array on
// commit, leaving unknown tables in place. A single LF is legal trailing
// JSON whitespace for those readers and is erased even by a same-size
// legacy rewrite. Never infer freshness from equal counts/byte totals alone.
const INDEXED_END: u8 = b'\n';

pub(super) fn encode(stamp: [u64; 6]) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&stamp).map_err(storage)?;
    bytes.push(INDEXED_END);
    Ok(bytes)
}

pub(super) struct Tables {
    pub(super) primary: ReadOnlyTable<&'static [u8], u64>,
    pub(super) outgoing: ReadOnlyTable<(u64, u64), ()>,
    pub(super) incoming: ReadOnlyTable<(u64, u64), ()>,
}

pub(super) fn open(tx: &ReadTransaction, stamp: [u64; 6]) -> Result<Option<Tables>> {
    let meta = tx.open_table(records::META).map_err(storage)?;
    let value = meta
        .get(records::KEY)
        .map_err(storage)?
        .ok_or_else(inconsistent)?;
    if value.value().last() != Some(&INDEXED_END) {
        return Ok(None);
    }
    let seal = tx.open_table(STAMP).map_err(storage)?;
    if value.value() != encode(stamp)?
        || seal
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
    rebuilding: bool,
    key: Vec<u8>,
}

impl<'tx> Writer<'tx> {
    pub(super) fn begin(
        tx: &'tx WriteTransaction,
        old: &Graph,
        prior: Option<&[u8]>,
    ) -> Result<Self> {
        let rebuilding = prior.and_then(|p| p.last()) != Some(&INDEXED_END);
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
        }
        Ok(writer)
    }

    fn open(tx: &'tx WriteTransaction) -> Result<Self> {
        Ok(Self {
            primary: tx.open_table(PRIMARY).map_err(storage)?,
            outgoing: tx.open_table(OUT).map_err(storage)?,
            incoming: tx.open_table(IN).map_err(storage)?,
            seal: tx.open_table(STAMP).map_err(storage)?,
            rebuilding: false,
            key: Vec::new(),
        })
    }

    pub(super) fn empty(tx: &'tx WriteTransaction) -> Result<Self> {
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

    pub(super) fn finish(mut self, graph: &Graph, stamp: &[u8]) -> Result<()> {
        if self.rebuilding {
            self.rebuilding = false;
            for node in graph.nodes.values() {
                self.change(graph, true, node, true)?;
            }
            for edge in graph.edges.values() {
                self.change(graph, false, edge, true)?;
            }
        }
        self.seal(graph.nodes.len() as u64, graph.edges.len() as u64, stamp)
    }

    pub(super) fn seal(mut self, nodes: u64, edges: u64, stamp: &[u8]) -> Result<()> {
        self.check_counts(nodes, edges)?;
        self.seal.insert(0, stamp).map_err(storage)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/index.rs"]
mod tests;
