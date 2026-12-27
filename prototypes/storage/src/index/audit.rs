//! Check count-matching indexes against authoritative entities. The first
//! disk-changing commit has a resident baseline. Streaming verification and
//! point-writer open build their own bounded buffers on the pinned snapshot.
use super::*;
use crate::StoreOptions;
use redb::ReadableDatabase;
use std::ops::RangeInclusive;

pub(crate) fn verify_snapshot(
    db: &redb::Database,
    graph: &Graph,
    options: StoreOptions,
) -> Result<()> {
    let tx = db.begin_read().map_err(storage)?;
    let stamp = records::read_stamp(&tx, options)?;
    let Some(tables) = open(&tx, stamp, graph)? else {
        // Unindexed legacy records are fully rebuilt at the next commit.
        return Ok(());
    };
    let budget = Budget::new(usize::MAX, usize::MAX);
    let mut audit = Audit::new(&tables, graph, &budget);
    for (&id, row) in graph.nodes.iter() {
        audit.check_node(id, row)?;
    }
    // The pinned graph's two adjacency lists were validated against the
    // authoritative edge records. Compare both ordered streams in full.
    // redb orders the tuple by numeric endpoint and then numeric edge ID.
    for (name, outgoing, table) in [
        ("_src", true, &tables.outgoing),
        ("_dst", false, &tables.incoming),
    ] {
        let mut expected = graph.ordered_adjacency_keys(outgoing);
        let mut checked = 0;
        for item in table.iter().map_err(storage)? {
            let key @ (_, id) = item.map_err(storage)?.0.value();
            if expected.next() != Some(key) {
                return Err(storage(format!(
                    "adjacency index {name} disagrees with edge {id}"
                )));
            }
            checked += 1;
        }
        if expected.next().is_some() || checked != graph.edges.len() {
            return Err(inconsistent());
        }
    }
    audit.finish()
}

// Optional read-locality buffer for the streaming verifier only. A full
// resident graph already has sorted adjacency streams; do not duplicate them.
type Endpoints = (u64, u64, u64);
const _: () = assert!(REBUILD_ROWS * size_of::<Endpoints>() <= 6 * 1024 * 1024);

// If the entire edge ID interval fits, one slot per edge can check both
// adjacency streams without searching or sorting. Each endpoint is an exact
// nonzero 24-bit ID. Zero marks a key already consumed in that direction.
type Pair = [[u8; 3]; 2];
const _: () = assert!(4 * REBUILD_ROWS * size_of::<Pair>() <= 6 * 1024 * 1024);

struct Dense {
    first: u64,
    pairs: Vec<Pair>,
    count: usize,
}

impl Dense {
    const MAX_ID: u64 = (1 << 24) - 1;

    fn new(span: &RangeInclusive<u64>, count: u64, watermark: u64, rows: usize) -> Option<Self> {
        if count == 0
            || count > (rows * 4) as u64
            || watermark > Self::MAX_ID
            || span.end().checked_sub(*span.start())? != count - 1
        {
            return None;
        }
        // Pick a bounded allocation class only after checking both real
        // table boundaries. Never allocate directly from a file-supplied ID.
        let count = usize::try_from(count).ok()?;
        let capacity = [64, 1024, 16384, REBUILD_ROWS, 4 * REBUILD_ROWS]
            .into_iter()
            .find(|&n| count <= n)?;
        let mut pairs = Vec::new();
        pairs.try_reserve_exact(capacity).ok()?;
        Some(Self {
            first: *span.start(),
            pairs,
            count,
        })
    }

    fn push(&mut self, src: u64, dst: u64, id: u64) -> Result<()> {
        if self.pairs.len() == self.count
            || id.checked_sub(self.first) != Some(self.pairs.len() as u64)
            || !(1..=Self::MAX_ID).contains(&src)
            || !(1..=Self::MAX_ID).contains(&dst)
        {
            return Err(inconsistent());
        }
        let encode = |x: u64| [x as u8, (x >> 8) as u8, (x >> 16) as u8];
        self.pairs.push([encode(src), encode(dst)]);
        Ok(())
    }

    fn verify(mut self, tables: &Tables, budget: &Budget) -> Result<()> {
        if self.pairs.len() != self.count {
            return Err(inconsistent());
        }
        for (side, name, table) in [(0, "_src", &tables.outgoing), (1, "_dst", &tables.incoming)] {
            budget.check()?;
            let mut checked = 0;
            let mut previous = None;
            for item in table.iter().map_err(storage)? {
                budget.check()?;
                let key @ (node, id) = item.map_err(storage)?.0.value();
                let mismatch =
                    || storage(format!("adjacency index {name} disagrees with edge {id}"));
                let slot = id
                    .checked_sub(self.first)
                    .and_then(|offset| usize::try_from(offset).ok())
                    .and_then(|i| self.pairs.get_mut(i))
                    .ok_or_else(mismatch)?;
                let [a, b, c] = std::mem::take(&mut slot[side]);
                let expected = u32::from_le_bytes([a, b, c, 0]);
                if expected == 0
                    || node != u64::from(expected)
                    || previous.is_some_and(|k| k >= key)
                {
                    return Err(mismatch());
                }
                previous = Some(key);
                checked += 1;
            }
            if checked != self.count {
                return Err(inconsistent());
            }
        }
        Ok(())
    }
}

// Three packed triples fit in the space of one full-width triple. The bits
// are [source:22, edge ID minus batch base:20, destination:22]. Numeric
// ordering gives (source, edge ID) because edge IDs are unique. Swap the
// outer fields to get the other direction without allocating a second buffer.
const _: () = assert!(3 * REBUILD_ROWS * size_of::<u64>() <= 6 * 1024 * 1024);

#[derive(Default)]
struct Packed {
    first: u64,
    keys: Vec<u64>,
}

impl Packed {
    const NODE_BITS: u32 = 22;
    const SHIFT: u32 = u64::BITS - Self::NODE_BITS;
    const NODE: u64 = (1 << Self::NODE_BITS) - 1;
    const OFFSET: u64 = (1 << (Self::SHIFT - Self::NODE_BITS)) - 1;

    fn push(&mut self, src: u64, dst: u64, id: u64, limit: usize) -> bool {
        if src > Self::NODE || dst > Self::NODE {
            return false;
        }
        if self.keys.is_empty() {
            self.first = id;
        }
        let Some(offset) = id.checked_sub(self.first).filter(|n| *n <= Self::OFFSET) else {
            return false;
        };
        if self.keys.capacity() == 0 && self.keys.try_reserve_exact(3 * limit).is_err() {
            return false;
        }
        self.keys
            .push((src << Self::SHIFT) | (offset << Self::NODE_BITS) | dst);
        true
    }

    fn flush(&mut self, tables: &Tables, budget: &Budget) -> Result<()> {
        for (name, table, out) in [
            ("_src", &tables.outgoing, true),
            ("_dst", &tables.incoming, false),
        ] {
            budget.check()?;
            self.keys.sort_unstable();
            let keys = self.keys.iter_mut().map(|key| {
                let node = *key >> Self::SHIFT;
                let offset = (*key >> Self::NODE_BITS) & Self::OFFSET;
                if out {
                    *key = (*key << Self::SHIFT) | (offset << Self::NODE_BITS) | node;
                }
                // push() obtained this offset by checked subtraction from
                // an actual u64 ID. Reconstructing it cannot overflow.
                (node, self.first + offset)
            });
            check_sorted(table, name, budget, keys)?;
        }
        self.keys.clear();
        Ok(())
    }
}

// A single read cursor can cover nodes inserted in primary-key order.
// Compare the actual encoded key, not the logical order of its components.
// A different insertion order is valid: retry that key and all later keys
// by exact lookup. Never infer that a node is absent from cursor position.
enum Primary<'a> {
    Start,
    Scan(redb::Cursor<'a, &'static [u8], u64>, u64),
    Direct,
}

impl<'a> Primary<'a> {
    fn get(
        &mut self,
        table: &'a ReadOnlyTable<&'static [u8], u64>,
        key: &[u8],
        budget: &Budget,
    ) -> Result<Option<u64>> {
        if matches!(self, Self::Start) {
            // An unbounded start avoids copying a possibly large first key.
            *self = Self::Scan(
                table
                    .lower_bound(std::ops::Bound::<&[u8]>::Unbounded)
                    .map_err(storage)?,
                table.len().map_err(storage)?,
            );
            budget.check()?;
        }
        if let Self::Scan(cursor, remaining) = self {
            if let Some((actual, id)) = cursor.next().map_err(storage)?
                && actual.value() == key
            {
                let id = id.value();
                // The entry count was checked on open. Release the cursor
                // after the final node, before the edge pass.
                if *remaining <= 1 {
                    *self = Self::Direct;
                } else {
                    *remaining -= 1;
                }
                return Ok(Some(id));
            }
            *self = Self::Direct;
            budget.check()?;
        }
        Ok(table.get(key).map_err(storage)?.map(|v| v.value()))
    }
}

pub(crate) struct Audit<'a> {
    primary: Primary<'a>,
    tables: &'a Tables,
    graph: &'a Graph,
    budget: &'a Budget,
    counts: Vec<property::Counts>,
    dense: Option<Dense>,
    packed: Option<Packed>,
    edges: Vec<Endpoints>,
    limit: usize,
    packed_edges: u64,
    wide_edges: u64,
}

impl<'a> Audit<'a> {
    pub(crate) fn new(tables: &'a Tables, graph: &'a Graph, budget: &'a Budget) -> Self {
        let counts = tables
            .properties
            .as_ref()
            .map(|p| p.counters())
            .unwrap_or_default();
        Self {
            tables,
            graph,
            budget,
            counts,
            primary: Primary::Direct,
            dense: None,
            packed: None,
            edges: Vec::new(),
            limit: 0,
            packed_edges: 0,
            wide_edges: 0,
        }
    }

    pub(crate) fn batched(
        mut self,
        edge_count: u64,
        rows: usize,
        span: Option<&RangeInclusive<u64>>,
    ) -> Self {
        let limit = rows.min(REBUILD_ROWS);
        if limit != 0 {
            self.primary = Primary::Start;
        }
        self.dense = span.and_then(|s| Dense::new(s, edge_count, self.graph.next_id(), limit));
        if self.dense.is_none() && limit != 0 && edge_count >= limit as u64 {
            self.limit = limit;
            self.packed = Some(Packed::default());
        }
        self
    }

    fn flush(&mut self) -> Result<()> {
        if self.edges.is_empty() {
            return Ok(());
        }
        // The entity walk already checked endpoints and charged the work.
        // Keep every relationship ID, including parallel edges and loops.
        for (name, table, out) in [
            ("_src", &self.tables.outgoing, true),
            ("_dst", &self.tables.incoming, false),
        ] {
            self.budget.check()?;
            let key = |&(src, dst, id): &Endpoints| (if out { src } else { dst }, id);
            self.edges.sort_unstable_by_key(key);
            check_sorted(table, name, self.budget, self.edges.iter().map(key))?;
        }
        self.wide_edges += self.edges.len() as u64;
        self.edges.clear();
        Ok(())
    }

    // Counts were verified on open. One distinct key per authoritative
    // record, mapping to the exact ID, also excludes extra entries.
    pub(crate) fn check_node(&mut self, id: u64, row: &Value) -> Result<()> {
        let label = row["_label"].as_str().ok_or_else(inconsistent)?;
        let pk = self.graph.tables[label]
            .primary_key
            .as_ref()
            .ok_or_else(inconsistent)?;
        let key = primary_key(label, &row[pk], self.budget)?;
        if self.primary.get(&self.tables.primary, &key, self.budget)? != Some(id) {
            return Err(storage(format!("primary index disagrees with node {id}")));
        }
        if let Some(properties) = &self.tables.properties {
            properties.check(&mut self.counts, row, id, self.budget)?;
        }
        Ok(())
    }

    pub(crate) fn check_edge(&mut self, id: u64, src: u64, dst: u64) -> Result<()> {
        if let Some(dense) = &mut self.dense {
            return dense.push(src, dst, id);
        }
        if let Some(packed) = &mut self.packed {
            if packed.push(src, dst, id, self.limit) {
                self.packed_edges += 1;
                if packed.keys.len() == 3 * self.limit {
                    packed.flush(self.tables, self.budget)?;
                }
                return Ok(());
            }
            // A wide endpoint, sparse edge IDs or a failed reservation
            // cannot discard pending keys. Release this buffer first.
            packed.flush(self.tables, self.budget)?;
            self.packed = None;
        }
        if self.limit != 0
            && self.edges.capacity() == 0
            && self.edges.try_reserve_exact(self.limit).is_err()
        {
            self.limit = 0;
        }
        if self.limit == 0 {
            check_key(&self.tables.outgoing, "_src", (src, id))?;
            check_key(&self.tables.incoming, "_dst", (dst, id))?;
        } else {
            self.edges.push((src, dst, id));
            if self.edges.len() == self.limit {
                self.flush()?;
            }
        }
        Ok(())
    }

    // The uncached reference walk extracts the pair independently from the row.
    #[cfg(test)]
    pub(crate) fn check(&mut self, node: bool, id: u64, row: &Value) -> Result<()> {
        if node {
            self.check_node(id, row)
        } else {
            let src = row["_src"].as_u64().ok_or_else(inconsistent)?;
            let dst = row["_dst"].as_u64().ok_or_else(inconsistent)?;
            self.check_edge(id, src, dst)
        }
    }

    pub(crate) fn finish(self) -> Result<()> {
        self.finish_with(None)
    }

    pub(crate) fn finish_with(mut self, report: Option<&mut crate::IndexAudit>) -> Result<()> {
        let dense_edges = self.dense.as_ref().map_or(0, |d| d.count as u64);
        if let Some(dense) = self.dense.take() {
            dense.verify(self.tables, self.budget)?;
        }
        if let Some(packed) = &mut self.packed {
            packed.flush(self.tables, self.budget)?;
        }
        self.flush()?;
        self.budget.check()?;
        if let Some(properties) = &self.tables.properties {
            properties.check_counts(&self.counts)?;
        }
        if let Some(profile) = report {
            profile.dense_edges = dense_edges;
            profile.packed_edges = self.packed_edges;
            profile.wide_edges = self.wide_edges;
            profile.direct_edges = profile
                .edges
                .checked_sub(dense_edges)
                .and_then(|n| n.checked_sub(self.packed_edges))
                .and_then(|n| n.checked_sub(self.wide_edges))
                .ok_or_else(inconsistent)?;
        }
        Ok(())
    }
}

// A sorted batch can occupy a contiguous range even across endpoints.
// Try one forward scan. On the first gap, revert to one seek per run
// and point-check singletons for the rest of this direction and batch.
fn check_sorted(
    table: &ReadOnlyTable<(u64, u64), ()>,
    name: &str,
    budget: &Budget,
    keys: impl Iterator<Item = (u64, u64)>,
) -> Result<()> {
    let mut cursor = None;
    let mut contiguous = true;
    let mut keys = keys.peekable();
    while let Some(expected) = keys.next() {
        budget.check()?;
        let more = keys
            .peek()
            .is_some_and(|next| contiguous || next.0 == expected.0);
        if more && cursor.is_none() {
            cursor = Some(
                table
                    .lower_bound(std::ops::Bound::Included(expected))
                    .map_err(storage)?,
            );
            budget.check()?;
        }
        if let Some(scan) = &mut cursor {
            let actual = scan.next().map_err(storage)?.map(|(k, _)| k.value());
            if actual != Some(expected) {
                // Another batch or a stray key can precede a valid key.
                // Recheck this exact ID and avoid repeated speculative scans.
                contiguous = false;
                cursor = None;
                budget.check()?;
            }
        }
        if cursor.is_none() {
            check_key(table, name, expected)?;
        }
        if !more {
            cursor = None;
        }
    }
    Ok(())
}

fn check_key(table: &ReadOnlyTable<(u64, u64), ()>, name: &str, key: (u64, u64)) -> Result<()> {
    if table.get(key).map_err(storage)?.is_none() {
        let id = key.1;
        return Err(storage(format!(
            "adjacency index {name} disagrees with edge {id}"
        )));
    }
    Ok(())
}
