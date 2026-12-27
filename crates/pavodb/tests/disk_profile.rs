//! A measured read must be the read the application actually consumed.
mod support;
use pavodb::{
    Budget, Database, DiskProfile, DiskQuery, DiskReads, DiskStatementCache, Error, Params,
    PointWriter, RecordReader, Result, StoreOptions, json,
};
use std::path::Path;

const ALL: &str = "MATCH (n:V) RETURN n.score AS score";
const HIT: &str = "MATCH (n:V {id:$key}) RETURN n.score AS score";
const HOPS: &str = "MATCH (:V {id:1})-[:E]->(:V)-[:E]->(n:V) RETURN n.id AS id";

fn fixture(db: &Path) -> Result<()> {
    {
        let mut s = Database::create_new(db)?.session();
        for q in [
            "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64, tag STRING)",
            "CREATE REL TABLE E(FROM V TO V)",
            "CREATE (:V {id:1,score:10,tag:'X'}),(:V {id:2,score:20,tag:'Y'}),(:V {id:3,score:30,tag:'Y'}),(:V {id:4,score:40})",
            "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)-[:E]->(b),(a)-[:E]->(b)",
            "MATCH (a:V {id:2}),(b:V {id:3}) CREATE (a)-[:E]->(b)",
            "MATCH (a:V {id:4}) CREATE (a)-[:E]->(a)",
        ] {
            s.execute(q, Params::new())?;
        }
    }
    RecordReader::replace_property_indexes(
        db,
        StoreOptions::default(),
        &[("V", "tag")],
        &Budget::default(),
    )
}

fn key(n: i64) -> Params {
    Params::from_iter([("key".into(), json!(n))])
}

#[test]
fn cached_reads_rebind_every_parameter_and_charge_the_same_successes_and_errors() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("cached.pavo");
    fixture(&db)?;
    let disk = DiskQuery::open(&db)?;
    let cache = DiskStatementCache::default();
    let view = disk.with_cache(&cache);
    let mut extra = key(1);
    extra.insert("unused".into(), json!([1, 2]));
    for params in [
        key(1),
        key(3),
        key(i64::MAX),
        key(i64::MIN),
        Params::from_iter([("key".into(), json!(null))]),
        Params::from_iter([("key".into(), json!("2"))]),
        Params::from_iter([("key".into(), json!(u64::MAX))]),
        Params::new(),
        extra,
    ] {
        let mut a = DiskProfile::default();
        let mut b = DiskProfile::default();
        let expected = disk.profile(HIT, params.clone(), &Budget::default(), &mut a);
        let actual = view.profile(HIT, params, &Budget::default(), &mut b);
        assert_eq!(actual, expected);
        assert_eq!(a, b);
    }
    assert_eq!((cache.stats().misses, cache.stats().hits), (1, 8));
    for query in [
        HIT,
        HOPS,
        "MATCH (n:V) WHERE n.score > $key RETURN n.id ORDER BY n.score DESC LIMIT 2",
        "MATCH (n:V) RETURN count(*)",
    ] {
        let mut a = DiskProfile::default();
        let mut b = DiskProfile::default();
        let rows = disk.profile(query, key(1), &Budget::default(), &mut a)?;
        view.explain(query, key(1), &Budget::default())?;
        assert_eq!(
            view.profile(query, key(1), &Budget::new(a.steps, a.bytes), &mut b)?,
            rows
        );
        assert_eq!(a, b);
        for (steps, bytes) in [(a.steps - 1, a.bytes), (a.steps, a.bytes - 1)] {
            let mut reference = DiskProfile::default();
            let expected = disk
                .profile(query, key(1), &Budget::new(steps, bytes), &mut reference)
                .unwrap_err();
            assert_eq!(expected.stage, "budget");
            assert_eq!(
                view.profile(query, key(1), &Budget::new(steps, bytes), &mut b)
                    .unwrap_err(),
                expected
            );
            assert_eq!(b, reference);
        }
        assert_eq!(view.execute(query, key(1), &Budget::default())?, rows);
    }
    assert_eq!(cache.stats().entries, 4);
    assert_eq!(cache.stats().skipped, 0);
    Ok(())
}

#[test]
fn shared_syntax_never_shares_a_read_plan_or_a_callers_budget() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("shared.pavo");
    fixture(&db)?;
    let cache = DiskStatementCache::default();
    let q = "MATCH (v:V {tag:$tag}) RETURN v.score";
    let tags = || Params::from_iter([("tag".into(), json!("X"))]);
    {
        let disk = DiskQuery::open(&db)?;
        let view = disk.with_cache(&cache);
        assert_eq!(
            view.explain(q, tags(), &Budget::default())?.rows[0][0],
            "PropertySeek"
        );
        std::thread::scope(|scope| -> Result<()> {
            let jobs = (1..=4)
                .map(|id| {
                    let view = &view;
                    scope.spawn(move || -> Result<()> {
                        for _ in 0..8 {
                            let mut report = DiskProfile::default();
                            let out =
                                view.profile(HIT, key(id), &Budget::default(), &mut report)?;
                            assert_eq!(out.rows, [[json!(10 * id)]]);
                            assert_eq!(report.rows, 1);
                            assert_eq!(report.operators[0].reads.unwrap().logical, 1);
                        }
                        Ok(())
                    })
                })
                .collect::<Vec<_>>();
            for job in jobs {
                job.join().unwrap()?;
            }
            Ok(())
        })?;
    }
    assert_eq!(cache.stats().entries, 2);
    assert_eq!(cache.stats().hits + cache.stats().misses, 33);
    RecordReader::replace_property_indexes(&db, StoreOptions::default(), &[], &Budget::default())?;
    let disk = DiskQuery::open(&db)?;
    let hits = cache.stats().hits;
    assert_eq!(
        disk.with_cache(&cache)
            .explain(q, tags(), &Budget::default())?
            .rows[0][0],
        "NodeScan"
    );
    assert_eq!(cache.stats().hits, hits + 1);
    Ok(())
}

#[test]
fn syntax_cache_bounds_are_independent_and_lru_is_by_exact_text() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("capacity.pavo");
    fixture(&db)?;
    let disk = DiskQuery::open(&db)?;
    let cache = DiskStatementCache::new(2, usize::MAX);
    let run = |c: &DiskStatementCache, text: &str| {
        disk.with_cache(c).execute(text, key(1), &Budget::default())
    };
    let first = run(&cache, HIT)?;
    let bytes = cache.stats().bytes;
    assert!(bytes > HIT.len());
    let other = format!(" {HIT}");
    run(&cache, &other)?;
    run(&cache, HIT)?;
    run(&cache, ALL)?;
    run(&cache, HIT)?;
    run(&cache, &other)?;
    let s = cache.stats();
    assert_eq!((s.entries, s.hits, s.misses, s.evictions), (2, 2, 4, 2));
    for (n, cap) in [(0, usize::MAX), (16, 0), (16, bytes - 1)] {
        let tiny = DiskStatementCache::new(n, cap);
        assert_eq!(run(&tiny, HIT)?, first);
        assert_eq!((tiny.stats().skipped, tiny.stats().bytes), (1, 0));
    }
    let exact = DiskStatementCache::new(usize::MAX, bytes);
    run(&exact, HIT)?;
    assert_eq!(run(&exact, &other)?, first);
    assert_eq!(run(&exact, HIT)?, first);
    let s = exact.stats();
    assert_eq!(
        (s.entries, s.bytes, s.hits, s.skipped, s.evictions),
        (1, bytes, 1, 1, 0)
    );
    run(&exact, &HIT.replace("score AS score", "score AS SCORE"))?;
    assert_eq!(exact.stats().evictions, 1);
    assert!(exact.stats().bytes <= bytes);
    let hot = DiskStatementCache::new(1, usize::MAX);
    run(&hot, HIT)?;
    let complex = "MATCH (n:V) RETURN n.score AS score LIMIT CASE WHEN true THEN 1 ELSE 2 END";
    assert_eq!(run(&hot, complex)?, first);
    run(&hot, HIT)?;
    assert_eq!(
        (hot.stats().hits, hot.stats().skipped, hot.stats().evictions),
        (1, 1, 0)
    );
    Ok(())
}

#[test]
fn failures_do_not_populate_cache_and_callbacks_can_reenter_it() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("nested.pavo");
    fixture(&db)?;
    let disk = DiskQuery::open(&db)?;
    let cache = DiskStatementCache::default();
    let view = disk.with_cache(&cache);
    for q in [
        "bad syntax",
        "MATCH (n:V) SET n.score=1",
        HIT,
        "MATCH (n:V) RETURN n UNION MATCH (n:V) RETURN n",
    ] {
        assert!(view.execute(q, Params::new(), &Budget::default()).is_err());
    }
    let cancel = Budget::default();
    let ack = Budget::default();
    let err = view
        .explain_with(HIT, key(1), &ack, |_| {
            ack.cancel();
            Ok(())
        })
        .unwrap_err();
    assert_eq!(err.stage, "cancelled");
    let error = view
        .execute_batches(HIT, key(1), &cancel, 1, |_| {
            cancel.cancel();
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.stage, "cancelled");
    let before = cache.stats();
    assert_eq!((before.entries, before.bytes, before.skipped), (0, 0, 0));
    assert!(view.execute(HIT, key(1), &cancel).is_err());
    assert_eq!(cache.stats(), before);
    for _ in 0..2 {
        view.execute_batches(HIT, key(1), &Budget::default(), 1, |batch| {
            assert_eq!(batch.rows, [[json!(10)]]);
            let nested = view.execute(HIT, key(2), &Budget::default())?;
            assert_eq!(nested.rows, [[json!(20)]]);
            Ok(())
        })?;
    }
    assert_eq!((cache.stats().entries, cache.stats().hits), (1, 2));
    drop(disk);
    // Reuse across catalogues cannot resurrect a table or a bound plan.
    let empty = temp.0.join("other.pavo");
    Database::create_new(&empty)?
        .session()
        .execute("CREATE NODE TABLE U(id INT64 PRIMARY KEY)", Params::new())?;
    let other = DiskQuery::open(empty)?;
    let error = other
        .with_cache(&cache)
        .execute(HIT, key(1), &Budget::default())
        .unwrap_err();
    assert_eq!(error.stage, "bind");
    assert_eq!(cache.stats().hits, 3);
    Ok(())
}

#[test]
fn measured_access_agrees_with_explanation_including_empty_and_missed_keys() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("计划.pavo");
    fixture(&db)?;
    let disk = DiskQuery::open(&db)?;
    let mut report = DiskProfile::default();
    let tag = "MATCH (n:V {tag:$tag}) RETURN n.id AS id";
    for (q, params, access, logical, nodes, matched, rows) in [
        (HIT, key(2), "PrimaryKeySeek", 1, 1, 1, 1),
        (HIT, key(988554331), "PrimaryKeySeek", 1, 0, 0, 0),
        (
            tag,
            Params::from_iter([("tag".into(), json!("Y"))]),
            "PropertySeek",
            2,
            2,
            2,
            2,
        ),
        (
            tag,
            Params::from_iter([("tag".into(), json!("Z"))]),
            "PropertySeek",
            0,
            0,
            0,
            0,
        ),
        (
            "MATCH (n:V) WHERE n.score>10 RETURN n.id AS id SKIP 1 LIMIT 1",
            Params::new(),
            "NodeScan",
            3,
            3,
            2,
            1,
        ),
        (
            "MATCH (n:V) WHERE n.score>10 RETURN n.id AS id ORDER BY n.score DESC LIMIT 1",
            Params::new(),
            "NodeScan",
            4,
            4,
            3,
            1,
        ),
        (
            "MATCH (n:V) RETURN count(n.tag)",
            Params::new(),
            "NodeScan",
            4,
            4,
            4,
            1,
        ),
        (
            "MATCH (n:V) RETURN n.id AS id LIMIT 0",
            Params::new(),
            "Empty",
            0,
            0,
            0,
            0,
        ),
    ] {
        let expected = disk.execute(q, params.clone(), &Budget::default())?;
        let plan = disk.explain(q, params.clone(), &Budget::default())?;
        let actual = disk.profile(q, params.clone(), &Budget::default(), &mut report)?;
        let mut fresh = DiskProfile::default();
        disk.profile(q, params, &Budget::default(), &mut fresh)?;
        assert_eq!(report, fresh, "stale profile after resuming with {q}");
        assert_eq!(actual, expected);
        assert!(report.complete);
        assert!(report.timing.is_none());
        assert_eq!(report.operators[0].operator, access);
        assert_eq!(report.operators.len(), plan.rows.len());
        for (step, expected) in report.operators.iter().zip(&plan.rows) {
            assert_eq!(
                json!([step.operator, step.detail, step.estimated_reads]),
                json!(expected)
            );
        }
        assert_eq!(
            report.operators[0].reads,
            Some(DiskReads {
                calls: usize::from(access != "Empty"),
                logical,
                node_records: nodes,
                edge_records: 0,
            })
        );
        assert!(report.operators.iter().skip(1).all(|p| p.reads.is_none()));
        assert_eq!(
            (report.matched_rows, report.rows, report.batches),
            (matched, rows, 1),
            "{q}"
        );
        assert!(!report.to_json().to_string().contains("988554331"));
    }
    Ok(())
}

#[test]
fn per_hop_counters_do_not_hide_parallel_edges_or_repeat_the_root() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("hop.pavo");
    fixture(&db)?;
    let disk = DiskQuery::open(&db)?;
    let mut report = DiskProfile::with_timing();
    let out = disk.profile(HOPS, Params::new(), &Budget::default(), &mut report)?;
    assert_eq!(out.rows, [[json!(3)], [json!(3)]]);
    let counters: Vec<_> = report
        .operators
        .iter()
        .filter_map(|op| op.reads)
        .map(|r| (r.calls, r.logical, r.node_records, r.edge_records))
        .collect();
    // Check the anchor only once within each individual neighbor cursor.
    assert_eq!(counters, [(1, 1, 1, 0), (1, 2, 3, 2), (2, 2, 4, 2)]);
    let timing = report.timing.unwrap();
    assert!(timing.first_row.unwrap() <= timing.last_row.unwrap());
    assert!(timing.last_row.unwrap() <= timing.elapsed && timing.consumer <= timing.elapsed);
    let skip = disk.profile(HIT, key(777), &Budget::default(), &mut report)?;
    assert!(skip.rows.is_empty());
    assert!(report.timing.unwrap().first_row.is_none());
    assert!(report.timing.unwrap().last_row.is_none());
    disk.profile(
        "MATCH (:V {id:4})<-[:E]-(n:V) RETURN n.id",
        Params::new(),
        &Budget::default(),
        &mut report,
    )?;
    assert_eq!(report.operators[1].reads.unwrap().node_records, 1);
    disk.profile(
        "MATCH (:V {id:3})-[:E]->(n:V) RETURN n.id",
        Params::new(),
        &Budget::default(),
        &mut report,
    )?;
    assert_eq!(
        report.operators[1].reads,
        Some(DiskReads {
            calls: 1,
            ..DiskReads::default()
        })
    );
    Ok(())
}

#[test]
fn counters_do_not_change_quota_boundaries_or_include_other_uses_of_the_handle() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("limits.pavo");
    fixture(&db)?;
    let disk = DiskQuery::open(&db)?;
    let mut baseline = DiskProfile::default();
    disk.profile_batches(
        ALL,
        Params::new(),
        &Budget::default(),
        1,
        &mut baseline,
        |_| Ok(()),
    )?;
    assert_eq!((baseline.rows, baseline.batches), (4, 4));
    let (s, b) = (baseline.steps, baseline.bytes);
    for (steps, bytes, expected) in [
        (s, b, None),
        (s - 1, b, Some("budget")),
        (s, b - 1, Some("budget")),
    ] {
        let mut profile = DiskProfile::default();
        let mut ordinary = Vec::new();
        let mut measured = Vec::new();
        let old = disk.execute_batches(ALL, Params::new(), &Budget::new(steps, bytes), 1, |p| {
            ordinary.push(p);
            Ok(())
        });
        let new = disk.profile_batches(
            ALL,
            Params::new(),
            &Budget::new(steps, bytes),
            1,
            &mut profile,
            |p| {
                measured.push(p);
                Ok(())
            },
        );
        assert_eq!(old, new);
        assert_eq!(new.err().as_ref().map(|e| e.stage.as_str()), expected);
        assert_eq!(ordinary, measured);
        assert_eq!(profile.complete, expected.is_none());
        assert!(profile.steps <= steps && profile.bytes <= bytes);
    }
    let budget = Budget::new(s + 5, b);
    budget.tick(1)?;
    let mut own = DiskProfile::default();
    disk.profile_batches(ALL, Params::new(), &budget, 1, &mut own, |_| budget.tick(1))?;
    assert_eq!(own, baseline);
    assert_eq!(budget.tick(1).unwrap_err().stage, "budget");
    Ok(())
}

#[test]
fn cancelled_or_failed_reads_remain_incomplete_and_reuse_clears_old_counters() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("cancel.pavo");
    fixture(&db)?;
    let disk = DiskQuery::open(&db)?;
    let mut r = DiskProfile::with_timing();
    for stage in ["consumer", "cancelled"] {
        let b = Budget::default();
        let e = disk
            .profile_batches(ALL, Params::new(), &b, 1, &mut r, |_| {
                if stage == "consumer" {
                    return Err(Error::new(stage, "closed"));
                }
                b.cancel();
                Ok(())
            })
            .unwrap_err();
        assert_eq!(e.stage, stage);
        assert!(!r.complete);
        assert_eq!((r.batches, r.rows, r.matched_rows), (1, 1, 1));
        assert_eq!(r.operators[0].reads.unwrap().logical, 1);
    }
    for (q, stage) in [(HIT, "bind"), ("CREATE (:V {id:99})", "transaction")] {
        let error = disk
            .profile(q, Params::new(), &Budget::default(), &mut r)
            .unwrap_err();
        assert_eq!(error.stage, stage);
        assert!(!r.complete && r.operators.is_empty());
        assert_eq!((r.rows, r.batches), (0, 0));
    }
    assert_eq!(
        disk.profile(ALL, Params::new(), &Budget::default(), &mut r)?
            .rows
            .len(),
        4
    );
    assert!(r.complete && r.timing.is_some());
    Ok(())
}

#[test]
fn audit_and_pinned_query_share_one_owner_and_distinct_measurements() -> Result<()> {
    let temp = support::Temp::new();
    let db = temp.0.join("pin.pavo");
    fixture(&db)?;
    let audit = {
        let reader = RecordReader::open(&db)?;
        assert_eq!(
            reader
                .verify_indexes_profiled(&Budget::new(0, 1024))
                .unwrap_err()
                .stage,
            "budget"
        );
        reader.verify_indexes_profiled(&Budget::default())?
    };
    assert_eq!((audit.nodes, audit.edges, audit.property_keys), (4, 4, 3));
    assert_eq!((audit.endpoint_checks, audit.endpoint_hits), (7, 7));
    assert_eq!(audit.dense_edges, 4);
    assert_eq!(
        audit.packed_edges + audit.wide_edges + audit.direct_edges,
        0
    );
    assert!(audit.elapsed >= audit.node_pass + audit.edge_pass + audit.finish);
    let (writer, opened) =
        PointWriter::open_profiled(&db, StoreOptions::default(), &Budget::default())?;
    assert_eq!(opened.dense_edges, audit.dense_edges);
    let old = writer.snapshot()?;
    let mut report = DiskProfile::default();
    let mut rows = Vec::new();
    DiskQuery::from_snapshot(&old).profile_batches(
        ALL,
        Params::new(),
        &Budget::default(),
        1,
        &mut report,
        |page| {
            if rows.is_empty() {
                writer.set_i64("V", &json!(2), "score", 21, &Budget::default())?;
            }
            rows.extend(page.rows);
            Ok(())
        },
    )?;
    assert_eq!(rows[1][0], 20);
    assert_eq!((report.rows, report.batches), (4, 4));
    let new = writer.snapshot()?;
    let view = DiskQuery::from_snapshot(&new);
    assert_eq!(
        view.profile(HIT, key(2), &Budget::default(), &mut report)?
            .rows[0][0],
        21
    );
    assert_eq!(report.operators[0].reads.unwrap().logical, 1);
    Ok(())
}

#[test]
fn prepared_two_hop_pages_rebind_the_key_and_limits_after_errors() -> Result<()> {
    let temp = support::Temp::new();
    let path = temp.0.join("prepared-pages.pavo");
    {
        let mut s = Database::create_new(&path)?.session();
        for q in [
            "CREATE NODE TABLE V(id INT64 PRIMARY KEY)",
            "CREATE REL TABLE E(FROM V TO V)",
            "CREATE REL TABLE F(FROM V TO V)",
            "CREATE (:V {id:1}), (:V {id:2}), (:V {id:3})",
            "MATCH (a:V {id:1}),(b:V {id:2}),(c:V {id:3})
             CREATE (a)-[:E]->(c), (b)-[:E]->(a), (a)-[:E]->(a),
                    (a)-[:F]->(b), (a)-[:E]->(b), (a)-[:E]->(b)",
        ] {
            s.execute(q, Params::new())?;
        }
    }
    let mut resident = Database::open_read_only(&path)?.session();
    let disk = DiskQuery::open(&path)?;
    let query = "MATCH (:V {id:$id})-[:E]->(:V)-[:E]->(c:V)
                 RETURN c.id SKIP $skip LIMIT $take";
    let plan = resident.prepare(query)?;
    let args = |id, skip, take| {
        Params::from_iter([
            ("id".into(), json!(id)),
            ("skip".into(), json!(skip)),
            ("take".into(), json!(take)),
        ])
    };
    let (budget, usage) = Budget::default().metered();
    let page = resident.run_with_budget(&plan, args(1, 0, 1), &budget)?;
    assert_eq!(json!(page.rows), json!([[3]]));
    let (steps, bytes) = usage.used();
    let small = Budget::new(steps, bytes);
    assert_eq!(
        resident
            .run_with_budget(&plan, args(1, 0, 6), &small)
            .unwrap_err()
            .stage,
        "budget"
    );
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        resident
            .run_with_budget(&plan, args(1, 0, 1), &cancelled)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    assert_eq!(
        resident.run(&plan, Params::new()).unwrap_err().stage,
        "bind"
    );
    let mut report = DiskProfile::default();
    for (params, expected) in [
        (args(1, 2, 2), json!([[2], [2]])),
        (args(1, 99, 0), json!([])),
        (args(1, 99, 1), json!([])),
        (args(99, 0, 1), json!([])),
        (args(2, 1, 2), json!([[1], [2]])),
        (args(1, 0, 6), json!([[3], [1], [2], [2], [1], [1]])),
    ] {
        let output = resident.run(&plan, params.clone())?;
        assert_eq!(json!(output.rows), expected);
        let page = disk.profile(query, params, &Budget::default(), &mut report)?;
        assert_eq!(output, page);
        assert!(report.complete);
        assert_eq!(report.rows, output.rows.len());
    }
    Ok(())
}
