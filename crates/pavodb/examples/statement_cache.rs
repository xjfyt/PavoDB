//! K0 point reads through one audited, immutable snapshot. See tools/bench/statement-cache.md.
#![forbid(unsafe_code)]
#[path = "../../../tools/bench/workload_graph.rs"]
mod graph;

use graph::Spec;
use pavodb::{
    Budget, DiskQuery, DiskStatementCache, Error, Output, Params, RecordReader, Result,
    SnapshotQuery, StoreOptions, Value, json,
};
use pavodb_execution::{StreamAccess, StreamMatch};
use pavodb_language::Parsed;
use std::time::{Duration, Instant};

const PAIRS: usize = 6;
const FILL: usize = 32;
const SAMPLES: usize = 256;
const FOLLOW_UP: usize = 32;
const TOTAL: usize = FILL + SAMPLES;
const BYTES: usize = 1 << 20;

fn failure(reason: impl ToString) -> Error {
    Error::new("workload", reason.to_string())
}

fn ns(d: Duration) -> u64 {
    d.as_nanos().try_into().unwrap_or(u64::MAX)
}

fn key(value: Value) -> Params {
    Params::from_iter([("id".into(), value)])
}

struct Request {
    query: String,
    params: Params,
    expected: Output,
}

impl Request {
    fn new(spec: Spec, texts: usize, i: usize) -> Self {
        // Seven key choices and a power-of-two rotation let each cached text
        // see different bindings. Include a miss and the isolated last node.
        let keys = [2, spec.nodes + 1, 1, spec.nodes / 2, spec.nodes, 101, 102];
        let id = keys[i % keys.len()];
        let alias = format!("score{:03}", i % texts);
        let query = format!("MATCH (v:V {{id:$id}}) RETURN v.id AS id, v.score AS {alias}");
        let rows = if id <= spec.nodes {
            vec![vec![json!(id), json!(graph::score(id))]]
        } else {
            vec![]
        };
        Self {
            query,
            params: key(json!(id)),
            expected: Output {
                columns: vec!["id".into(), alias],
                rows,
            },
        }
    }

    fn time(&self, view: &SnapshotQuery<'_>) -> Result<u64> {
        let params = self.params.clone();
        let budget = Budget::default();
        let start = Instant::now();
        let result = view.execute(&self.query, params, &budget);
        let elapsed = start.elapsed();
        if result? != self.expected {
            return Err(failure("point columns, row order or values changed"));
        }
        Ok(ns(elapsed))
    }

    fn metered(&self, view: &SnapshotQuery<'_>) -> (Result<Output>, (usize, usize)) {
        let (budget, meter) = Budget::default().metered();
        let result = view.execute(&self.query, self.params.clone(), &budget);
        (result, meter.used())
    }
}

// Revisit the last key after the measured series. After each failure the next
// request is a timed success on that same text and a fresh budget. Keep
// subsequent calls separate from both the first recovery and the main run.
fn recover(view: &SnapshotQuery<'_>, last: &Request) -> Result<Value> {
    let (result, (steps, bytes)) = last.metered(view);
    if last.expected.rows.len() != 1
        || result? != last.expected
        || steps == 0
        || bytes == 0
        || view.execute(&last.query, last.params.clone(), &Budget::new(steps, bytes))?
            != last.expected
    {
        return Err(failure("exact point budget rejected"));
    }
    let mut checks = json!({});
    for (name, quota, stage) in [
        ("cancel", Budget::default(), "cancelled"),
        ("steps", Budget::new(steps - 1, bytes), "budget"),
        ("bytes", Budget::new(steps, bytes - 1), "budget"),
    ] {
        let (budget, meter) = quota.metered();
        let mut pages = Vec::new();
        let result = view.execute_batches(&last.query, last.params.clone(), &budget, 1, |page| {
            pages.push(page);
            if name == "cancel" {
                budget.cancel();
            }
            Ok(())
        });
        if result.as_ref().err().map(|e| e.stage.as_str()) != Some(stage)
            || (name == "cancel" && pages.as_slice() != std::slice::from_ref(&last.expected))
            || (name != "cancel" && !pages.is_empty())
        {
            return Err(failure(format!("unexpected {name} outcome: {result:?}")));
        }
        let next_ns = last.time(view)?;
        let mut warm = Vec::with_capacity(FOLLOW_UP);
        for _ in 0..FOLLOW_UP {
            warm.push(last.time(view)?);
        }
        checks[name] = json!({
            "stage":stage, "usage":meter.used(), "nextNs":next_ns, "warmNs":warm,
        });
    }
    Ok(checks)
}

fn run(db: &RecordReader, spec: Spec, texts: usize, limit: usize, enabled: bool) -> Result<Value> {
    let cache = DiskStatementCache::new(16, limit);
    let mut view = DiskQuery::from_reader(db);
    if enabled {
        view = view.with_cache(&cache);
    }
    let mut times = Vec::with_capacity(TOTAL);
    for i in 0..TOTAL {
        times.push(Request::new(spec, texts, i).time(&view)?);
    }
    // Freeze the measured counters before any additional correctness checks.
    let stats = enabled.then(|| {
        let s = cache.stats();
        json!({"entries":s.entries, "bytes":s.bytes, "maxEntries":s.max_entries,"maxBytes":s.max_bytes,
            "hits":s.hits,"misses":s.misses,"evictions":s.evictions,"skipped":s.skipped})
    });
    let recovery = recover(&view, &Request::new(spec, texts, TOTAL - 1))?;
    let mode = if enabled { "cached" } else { "plain" };
    Ok(json!({
        "mode":mode, "firstNs":times[0], "fillNs":&times[1..FILL], "steadyNs":&times[FILL..],
        "cache":stats, "recovery":recovery,
    }))
}

// Replay every distinct input sequence outside the timing blocks. Compare
// exact debits per call, not just their totals or rounded averages.
fn replay(db: &RecordReader, spec: Spec, texts: usize, limit: usize) -> Result<Value> {
    let cache = DiskStatementCache::new(16, limit);
    let plain = DiskQuery::from_reader(db);
    let cached = DiskQuery::from_reader(db).with_cache(&cache);
    let mut totals = [0; 2];
    for i in 0..TOTAL {
        let req = Request::new(spec, texts, i);
        let (result, usage) = req.metered(&plain);
        let (other, cached_usage) = req.metered(&cached);
        if usage != cached_usage || result? != req.expected || other? != req.expected {
            return Err(failure(format!("replay mismatch at {i}")));
        }
        totals[0] += usage.0;
        totals[1] += usage.1;
    }
    Ok(json!({"calls":TOTAL,"usage":totals}))
}

fn bindings(db: &RecordReader, spec: Spec) -> Result<Value> {
    let cache = DiskStatementCache::default();
    let plain = DiskQuery::from_reader(db);
    let cached = DiskQuery::from_reader(db).with_cache(&cache);
    let mut request = Request::new(spec, 1, 0);
    let mut extra = request.params.clone();
    extra.insert("unused".into(), json!(42));
    let mut checked = json!({});
    for (name, params, stage, hit) in [
        ("prime", key(json!(2)), None, true),
        ("min", key(json!(i64::MIN)), None, false),
        ("max", key(json!(i64::MAX)), None, false),
        ("null", key(Value::Null), None, false),
        ("missing", Params::new(), Some("bind"), false),
        ("wrongType", key(json!("2")), Some("bind"), false),
        (
            "overflow",
            key(json!(i64::MAX as u64 + 1)),
            Some("bind"),
            false,
        ),
        ("extra", extra, None, true),
    ] {
        request.params = params;
        let a = request.metered(&plain);
        if a != request.metered(&cached)
            || a.0.as_ref().err().map(|e| e.stage.as_str()) != stage
            || a.0.as_ref().is_ok_and(|out| {
                out.columns != request.expected.columns
                    || if hit {
                        out.rows != request.expected.rows
                    } else {
                        !out.rows.is_empty()
                    }
            })
        {
            return Err(failure(format!("binding mismatch: {name}")));
        }
        checked[name] = json!({"stage":stage,"usage":a.1});
    }
    if cache.stats().hits != 7 {
        return Err(failure("expected seven warm bindings"));
    }
    // A multi-row oracle exercises order, parallel edges, a self-loop and
    // the first random endpoints for the requested K0 distribution.
    let ordered = Request {
        query: "MATCH (:V {id:$id})-[:E]->(v:V) RETURN v.id AS id, v.score AS score LIMIT 104"
            .into(),
        params: key(json!(1)),
        expected: Output {
            columns: vec!["id".into(), "score".into()],
            rows: (1..=104)
                .map(|n| {
                    let id = spec.endpoints(n).1;
                    vec![json!(id), json!(graph::score(id))]
                })
                .collect(),
        },
    };
    let reference = ordered.metered(&plain);
    for _ in 0..2 {
        if ordered.metered(&cached) != reference {
            return Err(failure("ordered traversal costs or output changed"));
        }
    }
    if reference.0? != ordered.expected || cache.stats().hits != 8 {
        return Err(failure("expected ordered K0 traversal and reuse"));
    }
    checked["ordered"] = json!({"stage":null,"usage":reference.1});
    Ok(checked)
}

// Independent uncached diagnostic. Keep additional clocks and the in-memory
// batch handoff out of the A/B measurements. No external consumer is involved.
fn diagnostic(db: &RecordReader, spec: Spec) -> Result<Value> {
    let mut timings = Vec::with_capacity(SAMPLES);
    for i in 0..SAMPLES {
        let r = Request::new(spec, 1, i);
        let budget = Budget::default();
        let graph = db.catalogue();
        let begin = Instant::now();
        let Parsed::Single(statement) = pavodb_language::parse_compound(&r.query)? else {
            return Err(failure("expected single statement"));
        };
        let parsed = Instant::now();
        let bound = pavodb_binder::plan_with_budget(&statement, graph, &r.params, &budget)?;
        let bound_at = Instant::now();
        let plan = StreamMatch::compile(&bound, graph, &r.params, &budget)?;
        let StreamAccess::Primary(label, id) = plan.access(db.property_indexes()) else {
            return Err(failure("expected primary lookup"));
        };
        let planned = Instant::now();
        let row = db.get_by_primary_key(label, id, &budget)?;
        let read = Instant::now();
        let mut output = None;
        let mut consumer = Duration::ZERO;
        plan.project_batches(
            &budget,
            || Ok(row.into_iter().map(Ok)),
            usize::MAX,
            |batch| {
                let transfer = Instant::now();
                output = Some(batch);
                consumer = transfer.elapsed();
                Ok(())
            },
        )?;
        let projection = read.elapsed().saturating_sub(consumer);
        if output.as_ref() != Some(&r.expected) {
            return Err(failure("diagnostic output changed"));
        }
        timings.push([
            ns(parsed - begin),
            ns(bound_at - parsed),
            ns(planned - bound_at),
            ns(read - planned),
            ns(projection),
            ns(consumer),
        ]);
    }
    Ok(json!({"fields":["parse","bind","plan","lookup","project","consumer"],"rawNs":timings}))
}

fn main() -> Result<()> {
    let args = std::env::args_os().collect::<Vec<_>>();
    let [_, path, scale, distribution] = args.as_slice() else {
        return Err(failure("usage: statement_cache FILE SCALE DISTRIBUTION"));
    };
    let spec =
        Spec::parse(&scale.to_string_lossy(), &distribution.to_string_lossy()).map_err(failure)?;
    let options = StoreOptions::new(StoreOptions::MAX_GRAPH_BYTES)?.with_max_open_records(0);
    let start = Instant::now();
    let db = RecordReader::open_with_options(path, options)?;
    let info = db.info();
    if !db.has_indexes()
        || info.nodes != spec.nodes
        || info.edges != spec.edges
        || info.epoch != 2
        || info.high_water_mark != spec.nodes + spec.edges
    {
        return Err(failure("expected indexed K0 fixture"));
    }
    db.verify_indexes(&Budget::new(usize::MAX, usize::MAX))?;
    let open_ns = ns(start.elapsed());
    let mut cases = json!({});
    for (name, texts, limit) in [
        ("single", 1, BYTES),
        ("rotate8", 8, BYTES),
        ("rotate32", 32, BYTES),
        ("unique", TOTAL, BYTES),
        ("byteLimit", 1, 1),
    ] {
        let mut runs = Vec::with_capacity(PAIRS * 2);
        for i in 0..PAIRS {
            let cached_first = i % 2 == 1;
            for enabled in [cached_first, !cached_first] {
                runs.push(run(&db, spec, texts, limit, enabled)?);
            }
        }
        let replay = replay(&db, spec, texts, limit)?;
        cases[name] = json!({"runs":runs, "replay":replay});
    }
    let bindings = bindings(&db, spec)?;
    let diagnostic = diagnostic(&db, spec)?;
    let payload = json!({
        "format":1, "input":spec.describe(), "openNs":open_ns, "cases":cases,
        "bindings":bindings, "diagnostic":diagnostic,
    });
    println!("{payload}");
    Ok(())
}
