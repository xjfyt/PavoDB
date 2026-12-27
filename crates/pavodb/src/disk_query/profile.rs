//! Optional, per-invocation disk measurements. The plan and the rows come
//! from one binding, one execution and one immutable reader.
use super::{Budget, DiskQuery, Output, Params, Result, SnapshotQuery, Value};
use crate::json;
use pavodb_execution::StreamEvent;
use pavodb_storage::ReadCounts;
use std::cell::Cell;
use std::time::{Duration, Instant};

/// One physical operator. Only access operators have disk counters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskOperator {
    pub operator: String,
    pub detail: String,
    pub estimated_reads: Option<u64>,
    pub reads: Option<DiskReads>,
}

/// One root lookup/scan or one depth of expansion, summed across invocations.
/// Records include repeated decodes such as checking edge endpoints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskReads {
    pub calls: usize,
    pub logical: usize,
    pub node_records: usize,
    pub edge_records: usize,
}

/// Durations from before parsing the query. Consumer time is included in elapsed
/// time and covers the entire batch callback (including acknowledgement).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskTiming {
    pub first_row: Option<Duration>,
    pub last_row: Option<Duration>,
    pub elapsed: Duration,
    pub consumer: Duration,
}

/// Results are provisional until `complete`. A fresh measurement replaces
/// previous counters, preserving only the choice to enable row timing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskProfile {
    pub complete: bool,
    pub operators: Vec<DiskOperator>,
    /// Rows passing the terminal pattern and filter, before slicing/counting.
    pub matched_rows: usize,
    /// Rows offered to the consumer, including a rejected final callback.
    pub rows: usize,
    pub batches: usize,
    pub steps: usize,
    pub bytes: usize,
    pub timing: Option<DiskTiming>,
}

impl DiskProfile {
    /// Explicit opt-in. Ordinary profiling reads no per-row clock.
    pub fn with_timing() -> Self {
        Self {
            timing: Some(DiskTiming::default()),
            ..Self::default()
        }
    }

    /// The same report as the local disk session. No parameter values or query text.
    pub fn to_json(&self) -> Value {
        let operators: Vec<_> = self
            .operators
            .iter()
            .map(|step| {
                json!({
                    "operator":step.operator, "detail":step.detail,
                    "estimatedReads":step.estimated_reads,
                    "calls":step.reads.map(|r| r.calls),
                    "actualReads":step.reads.map(|r| r.logical),
                    "nodeRecords":step.reads.map(|r| r.node_records),
                    "edgeRecords":step.reads.map(|r| r.edge_records),
                })
            })
            .collect();
        let nanos = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        let timing = self.timing.map(|t| {
            json!({
                "firstRowNs":t.first_row.map(nanos),
                "lastRowNs":t.last_row.map(nanos),
                "elapsedNs":nanos(t.elapsed),
                "consumerNs":nanos(t.consumer),
            })
        });
        json!({
            "complete":self.complete, "operators":operators,
            "matchedRows":self.matched_rows, "rows":self.rows, "batches":self.batches,
            "steps":self.steps, "bytes":self.bytes, "timing":timing,
        })
    }
}

#[derive(Default)]
struct Access {
    calls: Cell<usize>,
    counts: ReadCounts,
}

impl Access {
    fn snapshot(&self) -> DiskReads {
        let (logical, node_records, edge_records) = self.counts.totals();
        DiskReads {
            calls: self.calls.get(),
            logical,
            node_records,
            edge_records,
        }
    }
}

#[derive(Default)]
pub(super) struct Trace {
    // Disk MATCH accepts a root and at most two directed expansions.
    access: [Access; 3],
    matched: Cell<usize>,
    start: Option<Instant>,
    first: Cell<Option<Duration>>,
    last: Cell<Option<Duration>>,
}

impl Trace {
    pub(super) fn open(&self, depth: usize) -> &ReadCounts {
        let slot = &self.access[depth];
        slot.calls.set(slot.calls.get() + 1);
        &slot.counts
    }

    fn observe(&self, event: StreamEvent) {
        match event {
            StreamEvent::Matched => self.matched.set(self.matched.get() + 1),
            StreamEvent::Produced => {
                if let Some(start) = self.start {
                    let now = start.elapsed();
                    if self.first.get().is_none() {
                        self.first.set(Some(now));
                    }
                    self.last.set(Some(now));
                }
            }
        }
    }
}

impl SnapshotQuery<'_> {
    /// Profile a single materialized read. Even an error leaves an incomplete
    /// report in `profile`. The original error and its stage are preserved.
    pub fn profile(
        &self,
        query: &str,
        params: Params,
        budget: &Budget,
        profile: &mut DiskProfile,
    ) -> Result<Output> {
        let mut output = Output::default();
        self.profile_batches(query, params, budget, usize::MAX, profile, |batch| {
            output = batch;
            Ok(())
        })?;
        Ok(output)
    }

    /// Run once. Count successful debits, including binding and repeated
    /// headers, through just this call's handle. Callback work using a separate
    /// clone of the caller's budget still consumes quota but is not attributed.
    pub fn profile_batches(
        &self,
        query: &str,
        params: Params,
        budget: &Budget,
        batch_rows: usize,
        profile: &mut DiskProfile,
        mut consume: impl FnMut(Output) -> Result<()>,
    ) -> Result<()> {
        let timed = profile.timing.is_some();
        // Reuse allocations only. Every field, including those on a shorter
        // plan or a failed bind, must describe the new request.
        let mut operators = std::mem::take(&mut profile.operators);
        let mut described = 0;
        *profile = DiskProfile::default();
        let (budget, usage) = budget.metered();
        let trace = Trace {
            start: timed.then(Instant::now),
            ..Trace::default()
        };
        let mut consumer = Duration::ZERO;
        let result = self.with_plan(query, &params, &budget, |plan, budget| {
            let access = plan.access(self.0.property_indexes());
            let info = self.0.info();
            let access_count = 1 + (0..2).filter(|&i| plan.direction(i).is_some()).count();
            plan.describe(
                access,
                self.0.has_indexes(),
                info.nodes,
                info.edges,
                |operator, detail, estimated_reads| {
                    let reads = (described < access_count).then(DiskReads::default);
                    if let Some(step) = operators.get_mut(described) {
                        operator.clone_into(&mut step.operator);
                        detail.clone_into(&mut step.detail);
                        step.estimated_reads = estimated_reads;
                        step.reads = reads;
                    } else {
                        operators.push(DiskOperator {
                            operator: operator.into(),
                            detail: detail.into(),
                            estimated_reads,
                            reads,
                        });
                    }
                    described += 1;
                    Ok(())
                },
            )?;
            plan.project_observed(
                budget,
                || self.candidates(plan, access, budget, Some(&trace)),
                batch_rows,
                |batch| {
                    profile.rows += batch.rows.len();
                    profile.batches += 1;
                    let start = timed.then(Instant::now);
                    let accepted = consume(batch);
                    if let Some(start) = start {
                        consumer += start.elapsed();
                    }
                    accepted
                },
                |event| trace.observe(event),
            )
        });
        profile.timing = trace.start.map(|start| DiskTiming {
            first_row: trace.first.get(),
            last_row: trace.last.get(),
            elapsed: start.elapsed(),
            consumer,
        });
        operators.truncate(described);
        profile.operators = operators;
        for (step, slot) in profile.operators.iter_mut().zip(&trace.access) {
            if let Some(reads) = &mut step.reads {
                *reads = slot.snapshot();
            }
        }
        profile.matched_rows = trace.matched.get();
        (profile.steps, profile.bytes) = usage.used();
        profile.complete = result.is_ok();
        result
    }
}

impl DiskQuery {
    /// See [SnapshotQuery::profile].
    pub fn profile(
        &self,
        query: &str,
        params: Params,
        budget: &Budget,
        profile: &mut DiskProfile,
    ) -> Result<Output> {
        Self::from_reader(&self.0).profile(query, params, budget, profile)
    }

    /// See [SnapshotQuery::profile_batches].
    pub fn profile_batches(
        &self,
        query: &str,
        params: Params,
        budget: &Budget,
        batch_rows: usize,
        profile: &mut DiskProfile,
        consume: impl FnMut(Output) -> Result<()>,
    ) -> Result<()> {
        Self::from_reader(&self.0)
            .profile_batches(query, params, budget, batch_rows, profile, consume)
    }
}
