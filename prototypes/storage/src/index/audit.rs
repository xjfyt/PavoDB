//! The first disk-changing commit must not bless bad but count-matching
//! indexes inherited from an earlier process. Validate against the entire
//! in-memory baseline once for the lifetime of the exclusive file owner.
use super::*;
use crate::StoreOptions;
use redb::ReadableDatabase;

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
        audit.check(true, id, row)?;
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

pub(crate) struct Audit<'a> {
    tables: &'a Tables,
    graph: &'a Graph,
    budget: &'a Budget,
    counts: Vec<property::Counts>,
    edges: Vec<Endpoints>,
    limit: usize,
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
            edges: Vec::new(),
            limit: 0,
        }
    }

    pub(crate) fn batched(mut self, edge_count: u64, rows: usize) -> Self {
        let limit = rows.min(REBUILD_ROWS);
        if edge_count >= limit as u64 {
            self.limit = limit;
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
            for edge in &self.edges {
                self.budget.check()?;
                check_key(table, name, key(edge))?;
            }
        }
        self.edges.clear();
        Ok(())
    }

    // Counts were verified on open. One distinct key per authoritative
    // record, mapping to the exact ID, also excludes extra entries.
    pub(crate) fn check(&mut self, node: bool, id: u64, row: &Value) -> Result<()> {
        if node {
            let label = row["_label"].as_str().ok_or_else(inconsistent)?;
            let pk = self.graph.tables[label]
                .primary_key
                .as_ref()
                .ok_or_else(inconsistent)?;
            let key = primary_key(label, &row[pk], self.budget)?;
            if self
                .tables
                .primary
                .get(key.as_slice())
                .map_err(storage)?
                .map(|v| v.value())
                != Some(id)
            {
                return Err(storage(format!("primary index disagrees with node {id}")));
            }
            if let Some(properties) = &self.tables.properties {
                properties.check(&mut self.counts, row, id, self.budget)?;
            }
        } else {
            let src = row["_src"].as_u64().ok_or_else(inconsistent)?;
            let dst = row["_dst"].as_u64().ok_or_else(inconsistent)?;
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
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        self.flush()?;
        self.budget.check()?;
        if let Some(properties) = &self.tables.properties {
            properties.check_counts(&self.counts)?;
        }
        Ok(())
    }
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
