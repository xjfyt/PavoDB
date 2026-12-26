//! One sample per input shape. Only import_batch is timed.
//! The graph and input rows are synthetic and never written to a file.
#![forbid(unsafe_code)]

use pavodb::{
    Budget, BulkEdge, BulkNode, Database, ImportMode, ImportStatus, Params, Result, Value, json,
};
use std::time::Instant;

const ROWS: usize = 4096;

fn node(id: usize) -> BulkNode<'static> {
    BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(id))]),
    }
}

fn graph(nodes: usize) -> Result<Database> {
    let db = Database::memory();
    let mut s = db.session();
    s.execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
    s.execute("CREATE REL TABLE E(FROM V TO V)", Params::new())?;
    s.bulk_insert((0..nodes).map(node), [], &Budget::default())?;
    Ok(db)
}

fn edges(pair: impl Fn(usize) -> (usize, usize)) -> Vec<BulkEdge<'static>> {
    (1..=ROWS)
        .map(|i| {
            let (a, b) = pair(i);
            BulkEdge {
                label: "E",
                source: ("V", json!(a)),
                target: ("V", json!(b)),
                properties: Params::new(),
            }
        })
        .collect()
}

fn sample(
    db: &Database,
    name: &str,
    rows: &[BulkEdge],
    inserted: usize,
    mode: ImportMode,
) -> Result<Value> {
    let position = db.import_position("load")?;
    let budget = Budget::default();
    let start = Instant::now();
    let report = db.import_batch("load", position + 1, &[], rows, mode, &budget)?;
    let elapsed = start.elapsed();
    let (expected_status, expected_position) = match mode {
        ImportMode::Preview => (ImportStatus::Ready, position),
        ImportMode::Commit => (ImportStatus::Committed, position + 1),
    };
    assert_eq!(report.status, expected_status);
    assert_eq!(report.position, expected_position);
    assert_eq!(report.inserted, inserted);
    assert_eq!(report.unchanged, rows.len() - inserted);
    assert_eq!(report.updated, 0);
    assert!(report.rejections.is_empty());
    assert_eq!(db.import_position("load")?, expected_position);
    Ok(json!({
        "case": name, "rows": rows.len(), "inserted": inserted, "position": expected_position,
        "elapsedNs": elapsed.as_nanos(),
    }))
}

fn main() -> Result<()> {
    use ImportMode::{Commit, Preview};
    let chain = edges(|i| (i - 1, i));
    let star = edges(|i| (0, i));
    let inward = edges(|i| (i, 0));
    let mut results = Vec::new();
    {
        let db = graph(ROWS + 1)?;
        for (name, batch) in [("chain", &chain), ("out_star", &star), ("in_star", &inward)] {
            results.push(sample(&db, name, batch, ROWS, Preview)?);
        }
        results.push(sample(&db, "first_commit", &star, ROWS, Commit)?);
        results.push(sample(&db, "two_existing", &star[ROWS - 2..], 0, Preview)?);
        results.push(sample(&db, "all_existing", &star, 0, Preview)?);
    }
    // Leave 45,903 unrelated nodes in place and establish the receipt table
    // first. Crossing the batch boundary must not revalidate all those rows.
    let db = graph(50_000)?;
    let r = db.import_batch(
        "load",
        1,
        &[node(0)],
        &[],
        ImportMode::Commit,
        &Budget::default(),
    )?;
    assert_eq!((r.status, r.unchanged), (ImportStatus::Committed, 1));
    results.push(sample(
        &db,
        "append_4095",
        &chain[..ROWS - 1],
        ROWS - 1,
        Preview,
    )?);
    results.push(sample(&db, "append_4096", &chain, ROWS, Preview)?);
    results.push(sample(&db, "append_commit", &chain, ROWS, Commit)?);
    println!("{}", json!({"version": 1, "samples": results}));
    Ok(())
}
