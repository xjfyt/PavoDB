use crate::{Budget, Error, Output, Params, RecordKind, RecordReader, Result, StoreOptions, Value};
use pavodb_contracts::Direction;
use pavodb_execution::{StreamAccess, StreamMatch};
use pavodb_language::Parsed;
use std::borrow::Cow;
use std::path::Path;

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
        let parsed = pavodb_language::parse_compound(query)?;
        if parsed.is_write() {
            return Err(Error::new("transaction", "read-only disk query"));
        }
        let Parsed::Single(mut stmt) = parsed else {
            return Err(Error::new(
                "unsupported",
                "disk query does not support UNION",
            ));
        };
        let graph = self.0.catalogue();
        if let Cow::Owned(expanded) = pavodb_binder::plan(&stmt, graph, params)? {
            stmt = expanded;
        }
        let plan = StreamMatch::compile(&mut stmt, graph, params, budget)?;
        run(&plan, budget)
    }

    /// Show the physical disk plan for this snapshot without visiting entities.
    /// Estimates describe candidate reads, never an exact result cardinality.
    pub fn explain(&self, query: &str, params: Params, budget: &Budget) -> Result<Output> {
        self.with_plan(query, &params, budget, |plan, budget| {
            let access = plan.access(self.0.property_indexes());
            let info = self.0.info();
            plan.explain(access, self.0.has_indexes(), info.nodes, info.edges, budget)
        })
    }

    /// Run a single-node or rooted one/two-hop MATCH with projection or count. ORDER BY
    /// requires LIMIT. The budget charges all decoded records, including
    /// filtered and skipped inputs, as well as projected values.
    pub fn execute(&self, query: &str, params: Params, budget: &Budget) -> Result<Output> {
        self.with_plan(query, &params, budget, |plan, budget| {
            let output = plan.project(budget, || self.candidates(plan, budget))?;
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
                || self.candidates(plan, budget),
                batch_rows,
                consume,
            )
        })
    }

    fn candidates<'a>(
        &'a self,
        plan: &'a StreamMatch<'_>,
        budget: &'a Budget,
    ) -> Result<Box<dyn Iterator<Item = Result<Value>> + 'a>> {
        match plan.access(self.0.property_indexes()) {
            StreamAccess::Scan(_) => Ok(Box::new(self.0.scan(RecordKind::Node, 0, budget)?)),
            StreamAccess::Property {
                label,
                field,
                value,
                ..
            } => Ok(Box::new(
                self.0.seek_property(label, field, value, 0, budget)?,
            )),
            StreamAccess::Primary(label, key) => {
                let root = self.0.get_by_primary_key(label, key, budget)?;
                let Some(direction) = plan.direction(0) else {
                    return Ok(Box::new(root.into_iter().map(Ok)));
                };
                let Some(node) = root else {
                    return Ok(Box::new(std::iter::empty()));
                };
                let first = self.expand(node, direction, 0, plan, budget)?;
                let Some(second) = plan.direction(1) else {
                    return Ok(Box::new(first));
                };
                // Only one inner cursor is alive at a time. Emit a failed
                // range open instead of silently discarding that path.
                Ok(Box::new(first.flat_map(move |entry| {
                    let (rows, error) = match entry
                        .and_then(|middle| self.expand(middle, second, 1, plan, budget))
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
    ) -> Result<impl Iterator<Item = Result<Value>> + 'a> {
        let id = node["_id"]
            .as_u64()
            .ok_or_else(|| Error::new("storage", "invalid node identity"))?;
        let neighbors = self.0.checked_neighbors(id, direction, 0, budget)?;
        Ok(neighbors.filter_map(move |entry| match entry {
            Ok((edge, node)) => plan.accepts_hop(depth, &edge, &node).then_some(Ok(node)),
            Err(e) => Some(Err(e)),
        }))
    }
}
