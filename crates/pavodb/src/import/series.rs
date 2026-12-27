//! Cumulative previews for an ordered set of batches from a single source.
use super::*;

/// One batch of a [cumulative preview](Database::preview_import_batches).
#[derive(Clone, Copy, Debug)]
pub struct ImportBatch<'a> {
    pub sequence: u64,
    pub nodes: &'a [BulkNode<'a>],
    pub edges: &'a [BulkEdge<'a>],
}

impl ImportBatch<'_> {
    /// Maximum number of batches, including rejected and replayed inputs.
    pub const MAX_SERIES_BATCHES: usize = 64;
    /// Combined node and edge limit. Each batch still allows at most 4096 rows.
    pub const MAX_SERIES_ROWS: usize = 65_536;
}

/// One result in input order. No result in a preview is a commit receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportBatchPreview {
    pub sequence: u64,
    /// Hypothetical position after this batch. Only `Ready` advances it.
    pub projected_position: u64,
    /// `position` always refers to the original committed snapshot.
    pub report: ImportReport,
}

impl Database {
    /// Preview 1..=64 batches (at most 65,536 total rows) with one shared budget.
    /// Starts from a single committed snapshot, including on a read-only handle.
    /// Ready batches are visible to subsequent batches in this call only.
    /// Duplicate and rejected batches do not change the projection, so a
    /// rejected sequence can be corrected and tried again in the same call.
    /// Errors such as cancellation abort the whole preview. No writer is taken.
    pub fn preview_import_batches(
        &self,
        source: &str,
        batches: &[ImportBatch<'_>],
        budget: &Budget,
    ) -> Result<Vec<ImportBatchPreview>> {
        budget.check()?;
        if !(1..=ImportBatch::MAX_SERIES_BATCHES).contains(&batches.len()) {
            return Err(invalid("expected 1..64 batches in a preview"));
        }
        let rows = batches.iter().fold(0_usize, |count, b| {
            count
                .saturating_add(b.nodes.len())
                .saturating_add(b.edges.len())
        });
        if rows > ImportBatch::MAX_SERIES_ROWS {
            return Err(invalid("expected at most 65536 rows in a preview"));
        }

        let snapshot = self.0.snapshot()?;
        let committed = position(&snapshot, source)?;
        let mut projected_position = committed;
        let mut projected: Option<Graph> = None;
        budget.charge(batches.len() * size_of::<ImportBatchPreview>())?;
        let mut previews = Vec::with_capacity(batches.len());
        for input in batches {
            budget.tick(1)?;
            let batch = Batch {
                source,
                sequence: input.sequence,
                nodes: input.nodes,
                edges: input.edges,
                budget,
            };
            let before = projected.as_ref().unwrap_or(&snapshot);
            let (mut report, candidate) = batch.resident(before, projected_position, None)?;
            if let Some(mut accepted) = candidate {
                accepted.forget_changes();
                projected = Some(accepted);
                projected_position = input.sequence;
            }
            report.position = committed;
            previews.push(ImportBatchPreview {
                sequence: input.sequence,
                projected_position,
                report,
            });
        }
        budget.check()?;
        Ok(previews)
    }
}
