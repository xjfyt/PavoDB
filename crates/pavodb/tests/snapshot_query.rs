//! Query a read snapshot while its owner is accepting synchronous writes.
mod support;

use pavodb::{
    Budget, Database, DiskProfile, DiskQuery, DiskStatementCache, Params, PointWriter,
    RecordReader, Result, SnapshotQuery, StoreOptions, json,
};
use std::path::Path;

fn fixture(path: &Path) -> Result<PointWriter> {
    {
        let mut s = Database::create_new(path)?.session();
        for q in [
            "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64, tag STRING)",
            "CREATE REL TABLE E(FROM V TO V)",
            "CREATE (:V {id:1,score:10,tag:'A'}),(:V {id:2,score:20,tag:'B'}),(:V {id:3,score:30,tag:'B'})",
            "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)-[:E]->(b),(a)-[:E]->(b)",
            "MATCH (a:V {id:2}),(b:V {id:3}) CREATE (a)-[:E]->(b)",
        ] {
            s.execute(q, Params::new())?;
        }
    }
    let opt = StoreOptions::default().with_max_open_records(0);
    RecordReader::replace_property_indexes(path, opt, &[("V", "tag")], &Budget::default())?;
    PointWriter::open_with_options(path, opt, &Budget::default())
}

const ALL: &str = "MATCH (n:V) RETURN n.score AS score";
const BY_TAG: &str = "MATCH (n:V {tag:$tag}) RETURN n.score AS score";
const TWO_HOPS: &str = "MATCH (:V {id:1})-[:E]->(:V)-[:E]->(n:V) RETURN n.score AS score";

fn check(view: &SnapshotQuery<'_>, second: i64, third: i64) -> Result<()> {
    let b = Budget::default();
    let tags = || Params::from_iter([("tag".into(), json!("B"))]);
    assert_eq!(view.explain(BY_TAG, tags(), &b)?.rows[0][0], "PropertySeek");
    assert_eq!(
        view.execute(BY_TAG, tags(), &b)?.rows,
        [[json!(second)], [json!(third)]]
    );
    assert_eq!(
        view.explain(TWO_HOPS, Params::new(), &b)?.rows[0][0],
        "PrimaryKeySeek"
    );
    assert_eq!(
        view.execute(TWO_HOPS, Params::new(), &b)?.rows,
        [[json!(third)], [json!(third)]]
    );
    Ok(())
}

#[test]
fn paused_scan_and_indexed_reads_keep_one_revision_across_a_batch_commit() -> Result<()> {
    let temp = support::Temp::new();
    let file = temp.0.join("并发查询.pavo");
    let writer = fixture(&file)?;
    assert!(DiskQuery::open(&file).is_err());
    {
        let snapshot = writer.snapshot()?;
        let view = DiskQuery::from_snapshot(&snapshot);
        check(&view, 20, 30)?;
        let mut rows = Vec::new();
        view.execute_batches(ALL, Params::new(), &Budget::default(), 1, |batch| {
            assert_eq!(batch.columns, ["score"]);
            assert_eq!(batch.rows.len(), 1);
            rows.extend(batch.rows);
            if rows.len() == 1 {
                // Both replacements target as-yet unread rows.
                let stats = std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            writer.set_i64_batch(
                                "V",
                                "score",
                                &[(json!(2), 21), (json!(3), 31)],
                                &Budget::default(),
                            )
                        })
                        .join()
                        .unwrap()
                })?;
                assert_eq!(stats.changed_records, 2);
                check(&DiskQuery::from_snapshot(&writer.snapshot()?), 21, 31)?;
            }
            Ok(())
        })?;
        assert_eq!(rows, [[json!(10)], [json!(20)], [json!(30)]]);
        check(&view, 20, 30)?;
    }
    let current = writer.snapshot()?;
    let view = DiskQuery::from_snapshot(&current);
    writer.set_i64("V", &json!(3), "score", 32, &Budget::default())?;
    check(&view, 21, 31)?;
    check(&DiskQuery::from_snapshot(&writer.snapshot()?), 21, 32)?;
    drop(current);
    drop(writer);
    let disk = DiskQuery::open(&file)?;
    assert_eq!(
        disk.execute(ALL, Params::new(), &Budget::default())?.rows,
        [[json!(10)], [json!(21)], [json!(32)]]
    );
    Ok(())
}

#[test]
fn snapshot_reads_survive_shared_cache_eviction_and_cross_thread_cancellation() -> Result<()> {
    let temp = support::Temp::new();
    let writer = fixture(&temp.0.join("eviction.pavo"))?;
    let cache = DiskStatementCache::new(1, usize::MAX);
    let old = writer.snapshot()?;
    let view = DiskQuery::from_snapshot(&old).with_cache(&cache);
    let tags = || Params::from_iter([("tag".into(), json!("B"))]);
    let mut full = DiskProfile::default();
    let before = view.profile(BY_TAG, tags(), &Budget::default(), &mut full)?;
    assert_eq!(before.rows, [[json!(20)], [json!(30)]]);

    let cancel = Budget::default();
    let commit_and_read = || -> Result<()> {
        writer.set_i64("V", &json!(3), "score", 31, &Budget::default())?;
        let new = writer.snapshot()?;
        let current = DiskQuery::from_snapshot(&new).with_cache(&cache);
        cancel.cancel();
        // The same-width update leaves the exact charge unchanged.
        let budget = Budget::new(full.steps, full.bytes);
        let mut report = DiskProfile::default();
        let after = current.profile(BY_TAG, tags(), &budget, &mut report)?;
        assert_eq!(after.rows, [[json!(20)], [json!(31)]]);
        assert_eq!(report, full);
        // Evict the syntax while its first reader is still in the callback.
        current.execute(ALL, Params::new(), &Budget::default())?;
        Ok(())
    };
    let mut stopped = DiskProfile::default();
    let err = std::thread::scope(|scope| {
        view.profile_batches(BY_TAG, tags(), &cancel, 1, &mut stopped, |batch| {
            assert_eq!(batch.rows, [[json!(20)]]);
            let (tx, rx) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let _ = tx.send(commit_and_read());
            });
            rx.recv_timeout(std::time::Duration::from_secs(30))
                .expect("another reader must be able to use the cache during the callback")
        })
    })
    .unwrap_err();
    assert_eq!(err.stage, "cancelled");
    assert!(!stopped.complete);
    assert_eq!((stopped.rows, stopped.batches), (1, 1));
    assert_eq!(stopped.operators[0].reads.unwrap().logical, 1);
    assert!(stopped.steps < full.steps && stopped.bytes < full.bytes);
    let s = cache.stats();
    assert_eq!((s.entries, s.hits, s.misses, s.evictions), (1, 2, 2, 1));

    assert_eq!(view.execute(BY_TAG, tags(), &Budget::default())?, before);
    let new = writer.snapshot()?;
    let current = DiskQuery::from_snapshot(&new).with_cache(&cache);
    let after = current.execute(BY_TAG, tags(), &Budget::default())?;
    assert_eq!(after.rows, [[json!(20)], [json!(31)]]);
    let s = cache.stats();
    assert_eq!((s.entries, s.hits, s.misses, s.evictions), (1, 3, 3, 2));
    Ok(())
}

#[test]
fn write_rejection_cancellation_and_budget_exhaustion_leave_the_snapshot_usable() -> Result<()> {
    let temp = support::Temp::new();
    let writer = fixture(&temp.0.join("abort.pavo"))?;
    let snapshot = writer.snapshot()?;
    let view = DiskQuery::from_snapshot(&snapshot);
    let write = "MATCH (n:V) SET n.score=99";
    let b = Budget::default();
    assert_eq!(
        view.execute(write, Params::new(), &b).unwrap_err().stage,
        "transaction"
    );
    assert_eq!(
        view.explain(write, Params::new(), &b).unwrap_err().stage,
        "transaction"
    );
    assert_eq!(
        view.execute(ALL, Params::new(), &Budget::new(0, 1024))
            .unwrap_err()
            .stage,
        "budget"
    );
    let mut seen = 0;
    let err = view
        .execute_batches(ALL, Params::new(), &b, 1, |_| {
            seen += 1;
            b.cancel();
            Ok(())
        })
        .unwrap_err();
    assert_eq!(err.stage, "cancelled");
    assert_eq!(seen, 1);
    assert_eq!(
        view.explain(ALL, Params::new(), &b).unwrap_err().stage,
        "cancelled"
    );
    check(&view, 20, 30)?;
    Ok(())
}
