//! Read-only cases for a verified splitmix64-spokes-v1 fixture. The caller
//! measures process limits, system I/O and the file digest independently.
#![forbid(unsafe_code)]

use pavodb::{
    Budget, BulkEdge, BulkNode, DiskImport, Error, ImportStatus, Params, RecordReader, Result,
    StoreOptions, Value, json,
};
use std::{env, time::Instant};

const SOURCE: &str = "disk-import-fixture";

fn node(id: u64) -> BulkNode<'static> {
    BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(id))]),
    }
}

fn edge(a: u64, z: u64) -> BulkEdge<'static> {
    BulkEdge {
        label: "E",
        source: ("V", json!(a)),
        target: ("V", json!(z)),
        properties: Params::new(),
    }
}

enum Expected {
    Ready(usize, usize),
    Rejected(&'static str, Option<usize>, &'static str),
}

fn sample(
    preview: &DiskImport<'_>,
    name: &str,
    nodes: &[BulkNode],
    edges: &[BulkEdge],
    expected: Expected,
) -> Result<Value> {
    let (budget, usage) = Budget::default().metered();
    let start = Instant::now();
    let r = preview.preview_batch(SOURCE, 1, nodes, edges, &budget)?;
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let (steps, bytes) = usage.used();
    let matches = match expected {
        Expected::Ready(inserted, unchanged) => {
            r.status == ImportStatus::Ready
                && (r.inserted, r.unchanged) == (inserted, unchanged)
                && r.rejections.is_empty()
        }
        Expected::Rejected(group, row, message) => {
            r.status == ImportStatus::Rejected
                && (r.inserted, r.unchanged) == (0, 0)
                && matches!(&r.rejections[..], [e] if (e.group,e.row) == (group,row) && e.error.message.contains(message))
        }
    };
    if !matches || r.position != 0 || r.updated != 0 {
        return Err(Error::new(
            "workload",
            format!("unexpected result for {name}: {r:?}"),
        ));
    }
    let rejection = r.rejections.first().map(|e| {
        json!({
            "group":e.group, "row":e.row, "stage":e.error.stage, "message":e.error.message
        })
    });
    Ok(json!({
        "case":name, "rows":nodes.len() + edges.len(),
        "status":if rejection.is_some() {"rejected"} else {"ready"},
        "inserted":r.inserted, "unchanged":r.unchanged, "updated":r.updated,
        "rejected":r.rejections.len(), "firstRejection":rejection,
        "elapsedMs":ms, "steps":steps, "budgetBytes":bytes,
    }))
}

fn main() -> Result<()> {
    use Expected::*;
    let args = env::args_os().collect::<Vec<_>>();
    let [_, path] = args.as_slice() else {
        return Err(Error::new("workload", "usage: disk_import GRAPH_PATH"));
    };
    let options = StoreOptions::new(StoreOptions::MAX_GRAPH_BYTES)?.with_max_open_records(0);
    let reader = RecordReader::open_with_options(path, options)?;
    let info = reader.info();
    let n = info.nodes;
    if !matches!(n, 10_000 | 100_000 | 1_000_000)
        || info.edges != 10 * n
        || info.epoch != 2
        || info.high_water_mark != n + info.edges
        || !reader.has_indexes()
    {
        return Err(Error::new(
            "workload",
            "expected indexed splitmix64-spokes-v1 fixture",
        ));
    }
    let (audit, usage) = Budget::new(usize::MAX, usize::MAX).metered();
    let start = Instant::now();
    let preview = DiskImport::new(&reader, &audit)?;
    let audit_ms = start.elapsed().as_secs_f64() * 1000.0;
    let (audit_steps, audit_bytes) = usage.used();
    let mut rows = (n + 1..=n + 4096).map(node).collect::<Vec<_>>();
    let prefix = &rows[..4095];
    let mut correction = node(1);
    correction.properties.insert("score".into(), json!(-1));
    let mut cases = vec![
        sample(&preview, "existing", &[node(1)], &[], Ready(0, 1))?,
        sample(&preview, "nodes", prefix, &[], Ready(4095, 0))?,
        sample(
            &preview,
            "same-batch",
            prefix,
            &[edge(n, n + 4095)],
            Ready(4096, 0),
        )?,
        sample(
            &preview,
            "over-limit",
            &rows,
            &[edge(n, n + 4096)],
            Rejected("batch", None, "4096"),
        )?,
        sample(
            &preview,
            "missing-tail",
            prefix,
            &[edge(n, n + 4096)],
            Rejected("edge", Some(1), "missing endpoint"),
        )?,
        sample(
            &preview,
            "parallel",
            &[],
            &[edge(1, 2)],
            Rejected("edge", Some(1), "parallel"),
        )?,
        sample(&preview, "self", &[], &[edge(1, 1)], Ready(0, 1))?,
        sample(
            &preview,
            "correction",
            &[correction],
            &[],
            Rejected("node", Some(1), "corrections"),
        )?,
    ];
    rows[4095] = node(n + 1);
    cases.push(sample(
        &preview,
        "duplicate-tail",
        &rows,
        &[],
        Rejected("node", Some(4096), "duplicate"),
    )?);
    drop(rows);
    let star = (1..=4096).map(|dst| edge(n, dst)).collect::<Vec<_>>();
    cases.push(sample(&preview, "edges", &[], &star, Ready(4096, 0))?);
    let cancelled = Budget::default();
    cancelled.cancel();
    for (stage, budget) in [("budget", Budget::new(1, 1024)), ("cancelled", cancelled)] {
        let result = preview.preview_batch(SOURCE, 1, &[], &star, &budget);
        if !matches!(result, Err(e) if e.stage == stage) {
            return Err(Error::new("workload", format!("expected {stage}")));
        }
        cases.push(json!({"case":stage, "rows":star.len(), "error":stage}));
    }
    let position = preview.import_position(SOURCE, &Budget::default())?;
    if position != 0 {
        return Err(Error::new("workload", "source position changed"));
    }
    let result = json!({
        "format":1, "nodes":n, "edges":info.edges, "position":position,
        "auditMs":audit_ms, "auditSteps":audit_steps, "auditBudgetBytes":audit_bytes, "cases":cases,
    });
    println!("{result}");
    Ok(())
}
