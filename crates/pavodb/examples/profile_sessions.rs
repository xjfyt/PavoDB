//! One immutable K0 reader, one audited open and one observation mode per process.
//! tools/bench/profile_sessions.py independently checks the fixture and results.
#![forbid(unsafe_code)]

#[path = "../../../tools/bench/workload_graph.rs"]
mod graph;
// Record series directly so the timer stops before checking each result.
#[allow(dead_code)]
#[path = "workload/samples.rs"]
mod samples;

use graph::Spec;
use pavodb::{
    Budget, DiskProfile, DiskQuery, Error, Output, Params, RecordReader, Result, SnapshotQuery,
    StoreOptions, Value, json,
};
use std::time::{Duration, Instant};

const POINT: &str = "MATCH (v:V {id:$id}) RETURN v.id AS id, v.score AS score";
const HOT: &str = "MATCH (:V {id:1})-[:E]->(:V)-[:E]->(v:V) RETURN v.id AS id LIMIT 100";
// Node 3 has one incoming edge, distinct from both edges returned at depth 2.
const SPARSE: &str = "MATCH (:V {id:3})<-[:E]-(:V)-[:E]->(v:V) RETURN v.id AS id LIMIT 2";

fn failure(reason: impl ToString) -> Error {
    Error::new("workload", reason.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Hit,
    Miss,
    Hot,
    Sparse,
    Cancel,
    Budget,
    Reuse,
}

impl Case {
    fn query(self, spec: Spec) -> (&'static str, Params) {
        let id = match self {
            Self::Hit => 2,
            Self::Miss => spec.nodes + 1,
            Self::Reuse => spec.nodes,
            Self::Sparse => return (SPARSE, Params::new()),
            _ => return (HOT, Params::new()),
        };
        (POINT, Params::from_iter([("id".into(), json!(id))]))
    }

    fn expected(self, spec: Spec) -> Vec<Output> {
        let point = |id| vec![vec![json!(id), json!(graph::score(id))]];
        let (columns, rows) = match self {
            Self::Budget => return Vec::new(),
            Self::Hit => (vec!["id".into(), "score".into()], point(2)),
            Self::Miss => {
                return vec![Output {
                    columns: vec!["id".into(), "score".into()],
                    rows: vec![],
                }];
            }
            Self::Reuse => (vec!["id".into(), "score".into()], point(spec.nodes)),
            Self::Sparse => (vec!["id".into()], vec![vec![json!(2)]; 2]),
            Self::Hot | Self::Cancel => {
                let n = if self == Self::Cancel { 50 } else { 100 };
                let rows = (1..=n)
                    .map(|i| {
                        let (_, mid) = spec.endpoints(i);
                        vec![json!(spec.endpoints(spec.hub + mid - 1).1)]
                    })
                    .collect::<Vec<_>>();
                (vec!["id".into()], rows)
            }
        };
        rows.chunks(25)
            .map(|page| Output {
                columns: columns.clone(),
                rows: page.to_vec(),
            })
            .collect()
    }

    fn stage(self) -> Option<&'static str> {
        match self {
            Self::Budget => Some("budget"),
            Self::Cancel => Some("cancelled"),
            _ => None,
        }
    }
}

fn run_case(
    reader: &SnapshotQuery<'_>,
    spec: Spec,
    mode: &str,
    case: Case,
    repetitions: usize,
) -> (Value, Value) {
    let expected = case.expected(spec);
    let (query, params) = case.query(spec);
    let mut profile = if mode == "timing" {
        DiskProfile::with_timing()
    } else {
        DiskProfile::default()
    };
    let mut previous = None;
    let mut series = samples::Series::default();
    for i in 0..samples::WARMUP + repetitions {
        let budget = if case == Case::Budget {
            Budget::new(1, 128 * 1024 * 1024)
        } else {
            Budget::default()
        };
        let mut received = Vec::new();
        let mut first = None;
        let params = params.clone();
        let start = Instant::now();
        let consume = |page: Output| {
            if received.is_empty() && !page.rows.is_empty() {
                first = Some(start.elapsed());
            }
            received.push(page);
            if case == Case::Cancel && received.len() == 2 {
                budget.cancel();
            }
            Ok(())
        };
        let outcome = if mode == "plain" {
            reader.execute_batches(query, params, &budget, 25, consume)
        } else {
            reader.profile_batches(query, params, &budget, 25, &mut profile, consume)
        };
        let elapsed = start.elapsed();
        // Validation and JSON production are outside the timed interval.
        let answer = (|| {
            if outcome.as_ref().err().map(|e| e.stage.as_str()) != case.stage()
                || received != expected
            {
                return Err(failure(format!("unexpected rows or stage: {outcome:?}")));
            }
            if mode != "plain" {
                if profile.complete != outcome.is_ok()
                    || profile.timing.is_some() != (mode == "timing")
                    || profile.batches != received.len()
                    || profile.rows != received.iter().map(|p| p.rows.len()).sum::<usize>()
                {
                    return Err(failure("completion or batch count changed"));
                }
                let mut costs = profile.clone();
                costs.timing = None;
                if let Some(last) = &previous {
                    if last != &costs {
                        return Err(failure("costs changed for identical requests"));
                    }
                } else {
                    previous = Some(costs);
                }
            }
            Ok(first)
        })();
        series.record(i, elapsed, answer);
    }
    let rows = expected
        .into_iter()
        .flat_map(|b| b.rows)
        .collect::<Vec<_>>();
    (
        series.report(),
        json!({
            "rows":rows, "error":case.stage(),
            "profile":(mode!="plain").then(||profile.to_json())
        }),
    )
}

fn ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn main() -> Result<()> {
    let args = std::env::args_os().collect::<Vec<_>>();
    let [_, path, scale, distribution, mode, count] = args.as_slice() else {
        return Err(failure(
            "usage: profile_sessions FILE SCALE DISTRIBUTION plain|counts|timing SAMPLES",
        ));
    };
    let spec =
        Spec::parse(&scale.to_string_lossy(), &distribution.to_string_lossy()).map_err(failure)?;
    let mode = mode.to_string_lossy();
    let repetitions: usize = count.to_string_lossy().parse().map_err(failure)?;
    if !matches!(mode.as_ref(), "plain" | "counts" | "timing") || !(1..=1000).contains(&repetitions)
    {
        return Err(failure("expected observation mode and 1..1000 samples"));
    }
    let options = StoreOptions::new(StoreOptions::MAX_GRAPH_BYTES)?.with_max_open_records(0);
    let start = Instant::now();
    let db = RecordReader::open_with_options(path, options)?;
    if !db.has_indexes()
        || db.info().nodes != spec.nodes
        || db.info().edges != spec.edges
        || db.info().epoch != 2
        || db.info().high_water_mark != spec.nodes + spec.edges
    {
        return Err(failure("expected indexed K0 fixture"));
    }
    let budget = Budget::new(usize::MAX, usize::MAX);
    let audit = if mode == "plain" {
        db.verify_indexes(&budget)?;
        None
    } else {
        Some(db.verify_indexes_profiled(&budget)?)
    };
    let open = ns(start.elapsed());
    let view = DiskQuery::from_reader(&db);
    let mut measurements = json!({});
    let mut results = json!({});
    for (name, case) in [
        ("hit", Case::Hit),
        ("miss", Case::Miss),
        ("hot", Case::Hot),
        ("sparse", Case::Sparse),
        ("cancel", Case::Cancel),
        ("budget", Case::Budget),
        ("reuse", Case::Reuse),
    ] {
        let (series, result) = run_case(&view, spec, &mode, case, repetitions);
        measurements[name] = series;
        results[name] = result;
    }
    let report = json!({
        "format":1, "input":spec.describe(), "mode":mode.as_ref(), "openNs":open,
        "audit":audit.map(|a|json!({
            "nodePassNs":ns(a.node_pass),"edgePassNs":ns(a.edge_pass),"finishNs":ns(a.finish),
            "auditNs":ns(a.elapsed),"nodes":a.nodes,"edges":a.edges,"propertyKeys":a.property_keys,
            "endpointChecks":a.endpoint_checks,"endpointHits":a.endpoint_hits,
            "denseEdges":a.dense_edges,"packedEdges":a.packed_edges,"wideEdges":a.wide_edges,
            "directEdges":a.direct_edges,
        })),
        "timings":samples::summarize(measurements), "results":results,
    });
    println!("{report}");
    Ok(())
}
