use crate::{
    Budget, Error, Output, Params, PointSnapshot, RecordKind, RecordReader, Result, StoreOptions,
    Value,
};
use pavodb_contracts::{Direction, Statement};
use pavodb_execution::{StreamAccess, StreamMatch};
use pavodb_language::Parsed;
use std::path::Path;

mod cache;
mod profile;
pub use cache::{DiskCacheStats, DiskStatementCache};
use profile::Trace;
pub use profile::{DiskOperator, DiskProfile, DiskReads, DiskTiming};

/// A read-only Cypher subset over one closed v2 file. Scans decode input
/// incrementally. Choose materialized output or bounded batches. Unsupported
/// statements fail rather than falling back to an unbounded in-memory open.
pub struct DiskQuery(RecordReader);

impl DiskQuery {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_options(path, StoreOptions::default())
    }

    pub fn open_with_options(path: impl AsRef<Path>, options: StoreOptions) -> Result<Self> {
        Ok(Self(RecordReader::open_with_options(path, options)?))
    }

    /// Query an existing reader, for example after auditing its indexes.
    pub fn from_reader(reader: &RecordReader) -> SnapshotQuery<'_> {
        SnapshotQuery(reader, None)
    }

    /// Read a pinned [PointSnapshot] in place without opening the file again
    /// or acquiring a writer lease. The view stays on this revision even when
    /// the owner commits changes. Acquire a fresh snapshot to see them.
    pub fn from_snapshot<'a>(snapshot: &'a PointSnapshot<'_>) -> SnapshotQuery<'a> {
        Self::from_reader(snapshot)
    }

    /// Reuse parsed statements for calls through this view.
    pub fn with_cache<'a>(&'a self, cache: &'a DiskStatementCache) -> SnapshotQuery<'a> {
        Self::from_reader(&self.0).with_cache(cache)
    }

    /// Show the physical disk plan without visiting entities.
    pub fn explain(&self, query: &str, params: Params, budget: &Budget) -> Result<Output> {
        Self::from_reader(&self.0).explain(query, params, budget)
    }

    /// Execute a read-only single-node or rooted one/two-hop MATCH.
    /// See [SnapshotQuery::execute] for limits and budget accounting.
    pub fn execute(&self, query: &str, params: Params, budget: &Budget) -> Result<Output> {
        Self::from_reader(&self.0).execute(query, params, budget)
    }

    /// Stream bounded batches. As with [SnapshotQuery::execute_batches],
    /// output is provisional until the entire call succeeds.
    pub fn execute_batches(
        &self,
        query: &str,
        params: Params,
        budget: &Budget,
        batch_rows: usize,
        consume: impl FnMut(Output) -> Result<()>,
    ) -> Result<()> {
        Self::from_reader(&self.0).execute_batches(query, params, budget, batch_rows, consume)
    }
}

/// Borrowed read-only Cypher view from [DiskQuery::from_snapshot].
/// The view cannot outlive the snapshot or its owner. Keeping the snapshot
/// pinned prevents reuse of superseded pages until the last reader drops it.
pub struct SnapshotQuery<'a>(&'a RecordReader, Option<&'a DiskStatementCache>);

impl<'a> SnapshotQuery<'a> {
    /// Share syntax with other reads, including reads on different revisions.
    /// Parameters, budgets, binding and access decisions are per invocation.
    pub fn with_cache(self, cache: &'a DiskStatementCache) -> Self {
        Self(self.0, Some(cache))
    }
}

impl SnapshotQuery<'_> {
    // Bind, compile and consume the plan within one statement. A reused
    // caller budget shares counters and cancellation, never a stale clock.
    fn with_plan<T>(
        &self,
        query: &str,
        params: &Params,
        budget: &Budget,
        run: impl FnOnce(&StreamMatch<'_>, &Budget) -> Result<T>,
    ) -> Result<T> {
        budget.check()?;
        #[cfg(feature = "temporal")]
        let budget = &budget.for_statement(None);
        let execute = |stmt: &Statement| {
            let graph = self.0.catalogue();
            let bound = pavodb_binder::plan_with_budget(stmt, graph, params, budget)?;
            let plan = StreamMatch::compile(&bound, graph, params, budget)?;
            run(&plan, budget)
        };
        if let Some(syntax) = self.1.and_then(|cache| cache.lookup(query)) {
            return execute(&syntax);
        }
        let parsed = pavodb_language::parse_compound(query)?;
        if parsed.is_write() {
            return Err(Error::new("transaction", "read-only disk query"));
        }
        let Parsed::Single(stmt) = parsed else {
            return Err(Error::new(
                "unsupported",
                "disk query does not support UNION",
            ));
        };
        let output = execute(&stmt)?;
        if let Some(cache) = self.1 {
            cache.remember(query, stmt);
        }
        Ok(output)
    }

    /// Show the physical disk plan for this snapshot without visiting entities.
    /// Estimates describe candidate reads, never an exact result cardinality.
    pub fn explain(&self, query: &str, params: Params, budget: &Budget) -> Result<Output> {
        self.explain_with(query, params, budget, Ok)
    }

    /// Offer the plan to a synchronous consumer. On a miss, admit syntax
    /// only after acknowledgement, just like a streamed query.
    #[doc(hidden)]
    pub fn explain_with<T>(
        &self,
        query: &str,
        params: Params,
        budget: &Budget,
        consume: impl FnOnce(Output) -> Result<T>,
    ) -> Result<T> {
        self.with_plan(query, &params, budget, |plan, budget| {
            let access = plan.access(self.0.property_indexes());
            let info = self.0.info();
            let output = consume(plan.explain(
                access,
                self.0.has_indexes(),
                info.nodes,
                info.edges,
                budget,
            )?)?;
            budget.check()?;
            Ok(output)
        })
    }

    /// Run a single-node or rooted one/two-hop MATCH with projection or count. ORDER BY
    /// requires LIMIT. The budget charges all decoded records, including
    /// filtered and skipped inputs, as well as projected values.
    pub fn execute(&self, query: &str, params: Params, budget: &Budget) -> Result<Output> {
        self.with_plan(query, &params, budget, |plan, budget| {
            let output = plan.project(budget, || {
                self.candidates(plan, plan.access(self.0.property_indexes()), budget, None)
            })?;
            budget.check()?;
            Ok(output)
        })
    }

    /// Execute once against a fixed snapshot. Each callback receives at most
    /// `batch_rows` rows (positive), or a single empty batch with column names.
    /// Results are provisional until this method returns Ok. A callback error
    /// or cancellation stops the scan. ORDER BY retains its bounded sort window.
    pub fn execute_batches(
        &self,
        query: &str,
        params: Params,
        budget: &Budget,
        batch_rows: usize,
        consume: impl FnMut(Output) -> Result<()>,
    ) -> Result<()> {
        self.with_plan(query, &params, budget, |plan, budget| {
            plan.project_batches(
                budget,
                || self.candidates(plan, plan.access(self.0.property_indexes()), budget, None),
                batch_rows,
                consume,
            )
        })
    }

    fn candidates<'a>(
        &'a self,
        plan: &'a StreamMatch<'_>,
        access: StreamAccess<'a>,
        budget: &'a Budget,
        trace: Option<&'a Trace>,
    ) -> Result<Box<dyn Iterator<Item = Result<Value>> + 'a>> {
        let reader = self.0.access(budget, trace.map(|t| t.open(0)));
        match access {
            StreamAccess::Scan(_) => Ok(Box::new(reader.scan(RecordKind::Node, 0)?)),
            StreamAccess::Property {
                label,
                field,
                value,
                ..
            } => Ok(Box::new(reader.seek_property(label, field, value, 0)?)),
            StreamAccess::Primary(label, key) => {
                let root = reader.get_by_primary_key(label, key)?;
                let Some(direction) = plan.direction(0) else {
                    return Ok(Box::new(root.into_iter().map(Ok)));
                };
                let Some(node) = root else {
                    return Ok(Box::new(std::iter::empty()));
                };
                let first = self.expand(node, direction, 0, plan, budget, trace)?;
                let Some(second) = plan.direction(1) else {
                    return Ok(Box::new(first));
                };
                // Only one inner cursor is alive at a time. Emit a failed
                // range open instead of silently discarding that path.
                Ok(Box::new(first.flat_map(move |entry| {
                    let (rows, error) = match entry
                        .and_then(|middle| self.expand(middle, second, 1, plan, budget, trace))
                    {
                        Ok(rows) => (Some(rows), None),
                        Err(e) => (None, Some(Err(e))),
                    };
                    error.into_iter().chain(rows.into_iter().flatten())
                })))
            }
        }
    }

    fn expand<'a>(
        &'a self,
        node: Value,
        direction: Direction,
        depth: usize,
        plan: &'a StreamMatch<'_>,
        budget: &'a Budget,
        trace: Option<&'a Trace>,
    ) -> Result<impl Iterator<Item = Result<Value>> + 'a> {
        let id = node["_id"]
            .as_u64()
            .ok_or_else(|| Error::new("storage", "invalid node identity"))?;
        let reader = self.0.access(budget, trace.map(|t| t.open(depth + 1)));
        let neighbors = reader.checked_neighbors(id, direction, 0)?;
        Ok(neighbors.filter_map(move |entry| match entry {
            Ok((edge, node)) => plan.accepts_hop(depth, &edge, &node).then_some(Ok(node)),
            Err(e) => Some(Err(e)),
        }))
    }
}
