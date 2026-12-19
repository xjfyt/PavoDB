//! The on-demand writer is a separate operation. Keep the resident benchmark,
//! its opening failures, denominators and execution model unchanged.
use super::graph::{Spec, score};
use super::samples::{Series, WARMUP, summarize};
use super::{concurrent, data, ensure, failure, options};
use pavodb::{Budget, DiskQuery, Params, RecordKind, RecordReader, Result, Value, json};
use pavodb_storage::PointWriter;
use std::path::Path;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

fn budget() -> Budget {
    Budget::new(10_000, 4 << 20)
}

fn check(row: &Value, id: u64, expected: u64) -> Result<()> {
    ensure(
        row["_label"] == "V" && row["id"] == id && row["_id"] == id && row["score"] == expected,
        "unexpected point snapshot score or identity",
    )
}

fn probe(reader: &RecordReader, id: u64, expected: u64) -> Result<Value> {
    let row = reader
        .get_by_primary_key("V", &json!(id), &budget())?
        .ok_or_else(|| failure("missing point key"))?;
    check(&row, id, expected)?;
    Ok(row)
}

pub fn run(path: &Path, spec: Spec, samples: usize) -> Result<Value> {
    let scratch = path.with_added_extension("point");
    let copied = concurrent::copy(path, &scratch)?;
    let size = || {
        std::fs::metadata(&scratch)
            .map(|m| m.len())
            .map_err(failure)
    };
    let start = Instant::now();
    let writer =
        PointWriter::open_with_options(&scratch, options()?, &Budget::new(usize::MAX, usize::MAX))?;
    let open_ms = start.elapsed().as_secs_f64() * 1000.0;
    let pinned = writer.snapshot()?;
    data::check(&pinned, spec)?;
    let info = pinned.info();
    let id = spec.nodes;
    let base = score(id);
    let width = probe(&pinned, id, base)?.to_string().len();
    let before = size()?;
    let mut latest = base;
    let start = Instant::now();
    let (writes, reads, pinned_bytes) = std::thread::scope(|scope| -> Result<_> {
        let (start_read, next) = sync_channel(0);
        let thread = scope.spawn(move || -> Result<_> {
            let cursor_budget = budget();
            // The rendezvous ensures the cursor exists before the first update.
            let mut cursor = pinned.scan(RecordKind::Node, id - 1, &cursor_budget)?;
            let mut reads = Series::default();
            for i in next {
                let started = Instant::now();
                let checked = probe(&pinned, id, base);
                let elapsed = started.elapsed();
                reads.record(i, elapsed, checked.map(|_| Some(elapsed)));
            }
            probe(&pinned, id, base)?;
            let old = cursor
                .next()
                .ok_or_else(|| failure("pinned cursor lost node"))??;
            check(&old, id, base)?;
            ensure(cursor.next().is_none(), "extra pinned node")?;
            Ok(reads)
        });
        let mut writes = Series::default();
        let key = json!(id);
        for i in 0..WARMUP + samples {
            let value = base + i as u64 + 1;
            let limit = budget();
            start_read.send(i).map_err(failure)?;
            let started = Instant::now();
            let committed = writer.set_i64("V", &key, "score", value as i64, &limit);
            let elapsed = started.elapsed();
            let verified = committed.and_then(|stats| {
                latest = value;
                ensure(
                    stats.changed_records == 1 && stats.encoded_bytes == width,
                    "expected one same-width mutation",
                )?;
                let current = writer.snapshot()?;
                ensure(current.info() == info, "mutation changed metadata")?;
                probe(&current, id, value)?;
                Ok(None)
            });
            writes.record(i, elapsed, verified);
        }
        let pinned_bytes = size()?;
        drop(start_read);
        let reads = thread
            .join()
            .map_err(|_| failure("point reader panicked"))??;
        Ok((writes, reads, pinned_bytes))
    })?;
    let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
    drop(writer);
    let closed_bytes = size()?;

    let reopened = Instant::now();
    let disk = DiskQuery::open_with_options(&scratch, options()?)?;
    let last = disk.execute(
        "MATCH (v:V {id:$id}) RETURN v.score AS score",
        Params::from_iter([("id".into(), json!(id))]),
        &budget(),
    )?;
    ensure(last.rows == [[json!(latest)]], "final disk score mismatch")?;
    drop(disk);
    let reopen_ms = reopened.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    let reader = RecordReader::open_with_options(&scratch, options()?)?;
    ensure(reader.info() == info, "metadata changed after reopen")?;
    reader.verify_indexes(&Budget::new(usize::MAX, usize::MAX))?;
    drop(reader);
    let audit_ms = start.elapsed().as_secs_f64() * 1000.0;
    std::fs::remove_file(&scratch).map_err(failure)?;

    let mut result = summarize(json!({"pinnedRead":reads.report(), "shortWrite":writes.report()}));
    result["point"] = json!({
        "api":"PointWriter.set_i64", "durability":"immediate", "key":id, "initialScore":base,
        "finalScore":latest, "recordBytes":width, "logicalBytes":info.logical_bytes,
        "pinnedCursorVerified":true, "indexesVerifiedAfterClose":true,
        "privateBytesBeforeWrites":before, "privateBytesWhilePinned":pinned_bytes,
        "privateBytesAfterClose":closed_bytes, "writerOpenAndAuditMs":open_ms,
        "postIndexVerifyMs":audit_ms,
    });
    result["writerCopyBytes"] = json!(copied);
    result["transactionWallMs"] = json!(wall_ms);
    result["cleanReopenAndCheckMs"] = json!(reopen_ms);
    Ok(result)
}
