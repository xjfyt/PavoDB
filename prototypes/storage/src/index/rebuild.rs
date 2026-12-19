//! Only a replacement of empty derived tables can reorder insertions. Normal
//! commits still apply deletions and insertions in the original record order.
use super::{Budget, Graph, Result, Value, Writer, inconsistent, storage};

pub(crate) const REBUILD_ROWS: usize = 1 << 18;

#[cfg(test)]
#[path = "../tests/rebuild_writer.rs"]
mod tests;

struct Edge {
    src: u64,
    dst: u64,
    id: u64,
}

const _: () = assert!(REBUILD_ROWS * size_of::<Edge>() <= 6 * 1024 * 1024);

pub(crate) struct Offline<'tx> {
    writer: Writer<'tx>,
    edges: Vec<Edge>,
    limit: usize,
}

impl<'tx> Offline<'tx> {
    pub(super) fn new(writer: Writer<'tx>, count: u64, rows: usize) -> Self {
        let limit = rows.min(REBUILD_ROWS);
        Self {
            writer,
            edges: Vec::new(),
            limit: if count >= limit as u64 { limit } else { 0 },
        }
    }

    pub(crate) fn insert(
        &mut self,
        graph: &Graph,
        node: bool,
        row: &Value,
        budget: &Budget,
    ) -> Result<()> {
        // Never reserve from a file-supplied count or ID. Before queuing the
        // first edge, allocation failure can safely select the scalar path.
        if !node
            && self.limit != 0
            && self.edges.capacity() == 0
            && self.edges.try_reserve_exact(self.limit).is_err()
        {
            self.limit = 0;
        }
        if node || self.limit == 0 {
            return self.writer.change(graph, node, row, true);
        }
        self.edges.push(Edge {
            src: row["_src"].as_u64().ok_or_else(inconsistent)?,
            dst: row["_dst"].as_u64().ok_or_else(inconsistent)?,
            id: row["_id"].as_u64().ok_or_else(inconsistent)?,
        });
        if self.edges.len() == self.limit {
            self.flush(budget)?;
        }
        Ok(())
    }

    fn flush(&mut self, budget: &Budget) -> Result<()> {
        // Reuse one in-place array for both numeric tuple orders, with the
        // actual identity on every parallel edge and on both sides of a loop.
        for (out, table) in [
            (true, &mut self.writer.outgoing),
            (false, &mut self.writer.incoming),
        ] {
            budget.check()?;
            let key = |edge: &Edge| (if out { edge.src } else { edge.dst }, edge.id);
            self.edges.sort_unstable_by_key(key);
            for edge in &self.edges {
                // The walk already charged this row and its endpoints.
                budget.check()?;
                if table.insert(key(edge), ()).map_err(storage)?.is_some() {
                    return Err(inconsistent());
                }
            }
        }
        self.edges.clear();
        Ok(())
    }

    pub(crate) fn seal(mut self, stamp: [u64; 6], budget: &Budget) -> Result<Vec<u8>> {
        self.flush(budget)?;
        budget.check()?;
        self.writer.seal(stamp)
    }
}
