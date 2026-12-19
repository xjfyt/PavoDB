//! A fixed read transaction and synchronous auto-commit writes on two threads.
use super::graph::{Spec, score};
use super::samples::{Series, WARMUP, summarize};
use super::{ensure, failure, options};
use pavodb::{Database, DiskQuery, Params, Prepared, Result, Session, Value, json};
use std::collections::BTreeSet;
use std::fs::File;
use std::path::Path;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

const SELECT: &str = "MATCH (v:V {id:$id}) RETURN v.score AS score";

fn key(id: u64) -> Params {
    Params::from_iter([("id".into(), json!(id))])
}

fn probe(session: &mut Session, read: &Prepared, id: u64, expected: u64) -> Result<()> {
    let out = session.run(read, key(id))?;
    ensure(
        out.columns == ["score"] && out.rows == [[json!(expected)]],
        "snapshot returned the wrong score",
    )
}

fn shortest(session: &mut Session, spec: Spec) -> Result<Value> {
    if spec.nodes > 10_000 {
        return Ok(Value::Null);
    }
    // Node 2 has one outgoing edge. Enumerate its target's direct neighbors
    // independently, without relying on the storage or traversal algorithms.
    let next = spec.endpoints(spec.hub + 1).1;
    let mut reachable = BTreeSet::from([next]);
    for i in 1..=spec.edges {
        let (a, b) = spec.endpoints(i);
        if a == next {
            reachable.insert(b);
        }
    }
    let out = session.execute(
        "MATCH (:V {id:2})-[:E*SHORTEST 1..2]->(b:V) RETURN b.id AS id ORDER BY id",
        Params::new(),
    )?;
    let expected = reachable.iter().map(|id| [json!(id)]).collect::<Vec<_>>();
    ensure(
        out.columns == ["id"] && out.rows == expected,
        "shortest path endpoints differ from independent traversal",
    )?;
    Ok(json!({"start":2,"maxHops":2,"targets":reachable.len()}))
}

// Never update the caller's original file. The driver records these copy bytes
// separately as well as in the total process I/O counters.
pub(super) fn copy(source: &Path, dest: &Path) -> Result<u64> {
    let mut input = File::open(source).map_err(failure)?;
    input.try_lock_shared().map_err(failure)?;
    let mut output = File::create_new(dest).map_err(failure)?;
    let bytes = std::io::copy(&mut input, &mut output).map_err(failure)?;
    output.sync_all().map_err(failure)?;
    Ok(bytes)
}

pub fn run(path: &Path, spec: Spec, samples: usize) -> Result<Value> {
    let scratch = path.with_added_extension("writer");
    let copied = copy(path, &scratch)?;
    let start = Instant::now();
    let database = Database::open_existing_with_options(&scratch, options()?)?;
    let open_ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut observer = database.session();
    let shortest = shortest(&mut observer, spec)?;
    let mut reader = database.session();
    let mut writer = database.session();
    let read = reader.prepare(SELECT)?;
    let write = writer.prepare("MATCH (v:V {id:$id}) SET v.score=$value")?;
    let id = spec.nodes;
    let base = score(id);
    reader.begin(true)?;
    probe(&mut reader, &read, id, base)?;

    let start = Instant::now();
    let mut latest = base;
    let (writes, reads) = std::thread::scope(|scope| -> Result<_> {
        let (start_read, next) = sync_channel(0);
        let pinned = read.clone();
        let thread = scope.spawn(move || -> Result<_> {
            let mut reads = Series::default();
            for i in next {
                let started = Instant::now();
                let checked = probe(&mut reader, &pinned, id, base);
                let elapsed = started.elapsed();
                reads.record(i, elapsed, checked.map(|_| Some(elapsed)));
            }
            // Last write has committed by now. The pinned transaction still
            // observes the original row until it releases its read snapshot.
            probe(&mut reader, &pinned, id, base)?;
            reader.commit()?;
            Ok(reads)
        });
        let mut writes = Series::default();
        for i in 0..WARMUP + samples {
            let value = base + i as u64 + 1;
            let mut params = key(id);
            params.insert("value".into(), json!(value));
            start_read.send(i).map_err(failure)?;
            let started = Instant::now();
            let committed = writer.run(&write, params);
            let elapsed = started.elapsed();
            let verified = committed.and_then(|_| {
                latest = value;
                probe(&mut observer, &read, id, value)?;
                Ok(None)
            });
            writes.record(i, elapsed, verified);
        }
        drop(start_read);
        let reads = thread
            .join()
            .map_err(|_| failure("reader thread panicked"))??;
        Ok((writes, reads))
    })?;
    let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
    drop((observer, writer, database));

    let reopened = Instant::now();
    let disk = DiskQuery::open_with_options(&scratch, options()?)?;
    let last = disk.execute(SELECT, key(id), &pavodb::Budget::default())?;
    ensure(
        last.rows == [[json!(latest)]],
        "last commit missing after reopening writer copy",
    )?;
    let reopen_ms = reopened.elapsed().as_secs_f64() * 1000.0;
    drop(disk);
    std::fs::remove_file(&scratch).map_err(failure)?;
    let mut result = summarize(json!({"pinnedRead":reads.report(), "shortWrite":writes.report()}));
    result["writerCopyBytes"] = json!(copied);
    result["residentOpenMs"] = json!(open_ms);
    result["transactionWallMs"] = json!(wall_ms);
    result["cleanReopenAndCheckMs"] = json!(reopen_ms);
    result["smallShortest"] = shortest;
    Ok(result)
}
