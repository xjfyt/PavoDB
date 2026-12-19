use super::graph::{BATCH, Spec, score};
use super::{ensure, options};
use pavodb::{
    Budget, BulkEdge, BulkNode, Database, Params, RecordKind, RecordReader, Result, Value, json,
};
use std::path::Path;
use std::time::Instant;

pub fn prepare(path: &Path, spec: Spec) -> Result<Value> {
    ensure(
        spec.nodes <= 100_000,
        "large requires the bounded legacy fixture generator",
    )?;
    let started = Instant::now();
    let mut session = Database::create_new_with_options(path, options()?)?.session();
    session.begin(false)?;
    for statement in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64)",
        "CREATE REL TABLE E(FROM V TO V)",
    ] {
        session.execute(statement, Params::new())?;
    }
    session.commit()?;
    let schema_ms = started.elapsed().as_secs_f64() * 1000.0;
    let nodes = Instant::now();
    for base in (0..spec.nodes).step_by(BATCH as usize) {
        let end = (base + BATCH).min(spec.nodes);
        let input = (base + 1..=end).map(|id| BulkNode {
            label: "V",
            properties: Params::from_iter([
                ("id".into(), json!(id)),
                ("score".into(), json!(score(id))),
            ]),
        });
        let ids = session.bulk_insert(input, [], &Budget::default())?;
        ensure(
            ids.nodes.into_iter().eq(base + 1..=end) && ids.edges.is_empty(),
            "node import lost identity order",
        )?;
    }
    let node_seconds = nodes.elapsed().as_secs_f64();
    let edges = Instant::now();
    for base in (0..spec.edges).step_by(BATCH as usize) {
        let end = (base + BATCH).min(spec.edges);
        let input = (base + 1..=end).map(|n| {
            let (a, b) = spec.endpoints(n);
            BulkEdge {
                label: "E",
                source: ("V", json!(a)),
                target: ("V", json!(b)),
                properties: Params::new(),
            }
        });
        let ids = session.bulk_insert([], input, &Budget::default())?;
        let offset = base + spec.nodes;
        ensure(
            ids.edges.into_iter().eq(offset + 1..=spec.nodes + end) && ids.nodes.is_empty(),
            "edge import lost identity order",
        )?;
    }
    let edge_seconds = edges.elapsed().as_secs_f64();
    drop(session);
    Ok(json!({
        "durability":"immediate", "import":"Session.bulk_insert", "schemaMs":schema_ms,
        "nodeTransactions":spec.nodes.div_ceil(BATCH), "edgeTransactions":spec.edges.div_ceil(BATCH),
        "nodeSeconds":node_seconds, "edgeSeconds":edge_seconds,
        "nodesPerSecond":spec.nodes as f64/node_seconds,
        "edgesPerSecond":spec.edges as f64/edge_seconds,
        "elapsedMs":started.elapsed().as_secs_f64()*1000.0,
    }))
}

pub fn check(reader: &RecordReader, spec: Spec) -> Result<()> {
    let info = reader.info();
    ensure(
        reader.has_indexes()
            && info.nodes == spec.nodes
            && info.edges == spec.edges
            && info.high_water_mark == spec.nodes + spec.edges
            && info.epoch == 2,
        "expected fully indexed synthetic fixture",
    )
}

/// Separate full verification from limited queries. Compare every physical row
/// with the generator, then check derived indexes against the actual records.
pub fn verify(path: &Path, spec: Spec) -> Result<Value> {
    let started = Instant::now();
    let reader = RecordReader::open_with_options(path, options()?)?;
    let open_ms = started.elapsed().as_secs_f64() * 1000.0;
    check(&reader, spec)?;
    let scan = Instant::now();
    let budget = Budget::new(usize::MAX, usize::MAX);
    let mut count = 0u64;
    for row in reader.scan(RecordKind::Node, 0, &budget)? {
        let node = row?;
        count += 1;
        ensure(
            node["_label"] == "V"
                && node["_id"] == count
                && node["id"] == count
                && node["score"] == score(count),
            "incorrect node, order or typed property",
        )?;
    }
    ensure(count == spec.nodes, "missing nodes")?;
    let mut count = 0u64;
    for row in reader.scan(RecordKind::Edge, 0, &budget)? {
        let edge = row?;
        count += 1;
        let (from, to) = spec.endpoints(count);
        ensure(
            edge["_label"] == "E"
                && edge["_id"] == spec.nodes + count
                && edge["_src"] == from
                && edge["_dst"] == to,
            "incorrect edge, order or endpoints",
        )?;
    }
    ensure(count == spec.edges, "missing edges")?;
    let scan_ms = scan.elapsed().as_secs_f64() * 1000.0;
    let index = Instant::now();
    reader.verify_indexes(&budget)?;
    Ok(json!({
        "openMs":open_ms, "fullScanMs":scan_ms, "verifyIndexMs":index.elapsed().as_secs_f64()*1000.0,
        "logicalBytes":reader.info().logical_bytes, "hasIndexes":reader.has_indexes(),
    }))
}
