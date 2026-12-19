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

pub(crate) struct Audit<'a> {
    tables: &'a Tables,
    graph: &'a Graph,
    budget: &'a Budget,
    counts: Vec<property::Counts>,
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
        }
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
            for (name, table) in [
                ("_src", &self.tables.outgoing),
                ("_dst", &self.tables.incoming),
            ] {
                let endpoint = row[name].as_u64().ok_or_else(inconsistent)?;
                if table.get((endpoint, id)).map_err(storage)?.is_none() {
                    return Err(storage(format!(
                        "adjacency index {name} disagrees with edge {id}"
                    )));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<()> {
        if let Some(properties) = &self.tables.properties {
            properties.check_counts(&self.counts)?;
        }
        Ok(())
    }
}
