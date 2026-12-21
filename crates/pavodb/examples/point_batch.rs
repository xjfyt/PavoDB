//! Synthetic-only comparison. The source is locked and copied to a new file.
//! Use tools/bench/point_batch.py for process limits and evidence capture.
#![forbid(unsafe_code)]
use pavodb::{Budget, PointWriter, RecordReader, StoreOptions, Value, json};
use std::fs::File;
use std::path::Path;
use std::time::Instant;

type TestResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
const ROWS: usize = 1024;
const WIDTH: usize = 64;

fn verify(view: &RecordReader, updates: &[(Value, i64)]) -> TestResult<()> {
    let budget = Budget::default();
    for (id, expected) in updates {
        let row = view
            .get_by_primary_key("V", id, &budget)?
            .ok_or("missing node")?;
        if row["id"] != *id || row["score"] != *expected {
            return Err("value mismatch".into());
        }
    }
    Ok(())
}

fn compare(path: &Path) -> TestResult<Value> {
    let options = StoreOptions::new(StoreOptions::MAX_GRAPH_BYTES)?.with_max_open_records(0);
    let audit = || Budget::new(usize::MAX, usize::MAX);
    let start = Instant::now();
    let writer = PointWriter::open_with_options(path, options, &audit())?;
    let open_ms = start.elapsed().as_secs_f64() * 1000.;
    let pinned = writer.snapshot()?;
    let info = pinned.info();
    if !matches!(info.nodes, 10_000 | 100_000 | 1_000_000) || info.edges != 10 * info.nodes {
        return Err("expected a K0 synthetic graph".into());
    }
    // Spread keys uniformly over the node space, including the isolated node.
    let keys = (1..=PointWriter::MAX_BATCH_ROWS)
        .map(|i| (i as u64 * info.nodes / PointWriter::MAX_BATCH_ROWS as u64) as i64)
        .collect::<Vec<_>>();
    let updates = |offset: i64| {
        keys.iter()
            .map(|id| (json!(id), 1_000_000 + id + offset))
            .collect::<Vec<_>>()
    };
    let original = updates(0);
    verify(&pinned, &original)?;
    let mut rounds = Vec::new();
    for (iteration, width) in [1, WIDTH, WIDTH, 1].into_iter().enumerate() {
        let rows = updates(iteration as i64 + 1);
        let (elapsed, encoded) = std::thread::scope(|scope| -> TestResult<_> {
            let read = scope.spawn(|| verify(&pinned, &original[..ROWS]));
            let mut encoded = 0;
            let clock = Instant::now();
            for batch in rows[..ROWS].chunks(width) {
                let b = Budget::default();
                let stats = if width == 1 {
                    writer.set_i64("V", &batch[0].0, "score", batch[0].1, &b)?
                } else {
                    writer.set_i64_batch("V", "score", batch, &b)?
                };
                if stats.changed_records != width {
                    return Err("changed record count".into());
                }
                encoded += stats.encoded_bytes;
            }
            let elapsed = clock.elapsed();
            read.join().map_err(|_| "reader panicked")??;
            Ok((elapsed, encoded))
        })?;
        verify(&*writer.snapshot()?, &rows[..ROWS])?;
        verify(&pinned, &original[..ROWS])?;
        rounds.push(json!({"rows":ROWS,"width":width,"commits":ROWS/width,
            "encodedBytes":encoded,"writeNs":elapsed.as_nanos()}));
    }
    let final_rows = updates(5);
    let mut invalid = final_rows.clone();
    invalid.last_mut().ok_or("empty sample")?.1 = -1;
    if !matches!(writer.set_i64_batch("V","score",&invalid,&Budget::default()), Err(e) if e.stage == "unsupported")
    {
        return Err("invalid final value was not rejected".into());
    }
    let mut expected = original.clone();
    expected[..ROWS].clone_from_slice(&updates(4)[..ROWS]);
    verify(&*writer.snapshot()?, &expected)?;
    let stats = writer.set_i64_batch("V", "score", &final_rows, &Budget::default())?;
    if stats.changed_records != final_rows.len() {
        return Err("maximum batch".into());
    }
    verify(&*writer.snapshot()?, &final_rows)?;
    verify(&pinned, &original)?;
    drop(pinned);
    drop(writer);
    let start = Instant::now();
    let reader = RecordReader::open_with_options(path, options)?;
    if reader.info() != info {
        return Err("metadata changed".into());
    }
    verify(&reader, &final_rows)?;
    reader.verify_indexes(&audit())?;
    Ok(
        json!({"nodes":info.nodes,"edges":info.edges,"openAndAuditMs":open_ms,
        "rounds":rounds,"rejectedTailAt":invalid.len(), "reopenedRows":final_rows.len(),
        "reopenAndAuditMs":start.elapsed().as_secs_f64()*1000.}),
    )
}

fn main() -> TestResult<()> {
    let args = std::env::args_os().collect::<Vec<_>>();
    let [_, source, destination] = args.as_slice() else {
        return Err("usage: point_batch INPUT NEW_COPY".into());
    };
    {
        let mut input = File::open(source)?;
        input.try_lock_shared()?;
        let mut output = File::create_new(destination)?;
        std::io::copy(&mut input, &mut output)?;
        output.sync_all()?;
    }
    println!("{}", compare(Path::new(destination))?);
    Ok(())
}
