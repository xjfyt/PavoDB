//! Compare independent and cumulative previews with commits on a disposable copy.
use pavodb::{
    Budget, BulkEdge, BulkNode, Database, DiskImport, ImportBatch, ImportMode::*, ImportReport,
    ImportStatus::*, Params, RecordReader, Result, StoreOptions, json,
};
use std::{fs, path::Path};

mod support;
use support::Temp;

const FEED: &str = "feed:甲";

fn node(id: i64) -> BulkNode<'static> {
    BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(id))]),
    }
}

fn edge(src: i64, dst: i64) -> BulkEdge<'static> {
    BulkEdge {
        label: "E",
        source: ("V", json!(src)),
        target: ("V", json!(dst)),
        properties: Params::new(),
    }
}

fn unique(id: i64, value: &str) -> BulkNode<'static> {
    BulkNode {
        label: "U",
        properties: Params::from_iter([("id".into(), json!(id)), ("code".into(), json!(value))]),
    }
}

fn batch<'a>(
    sequence: u64,
    nodes: &'a [BulkNode<'a>],
    edges: &'a [BulkEdge<'a>],
) -> ImportBatch<'a> {
    ImportBatch {
        sequence,
        nodes,
        edges,
    }
}

struct Views<'a> {
    resident: Database,
    disk: DiskImport<'a>,
}

struct Predictions {
    resident: ImportReport,
    disk: ImportReport,
}

impl Predictions {
    fn matching(self) -> ImportReport {
        assert_eq!(self.resident, self.disk);
        self.resident
    }
}

impl Views<'_> {
    fn preview(&self, seq: u64, nodes: &[BulkNode], edges: &[BulkEdge]) -> Result<Predictions> {
        let pos = self.resident.import_position(FEED)?;
        let resident =
            self.resident
                .import_batch(FEED, seq, nodes, edges, Preview, &Budget::default())?;
        let disk = self
            .disk
            .preview_batch(FEED, seq, nodes, edges, &Budget::default())?;
        for report in [&resident, &disk] {
            let accepted = match report.status {
                Ready => nodes.len() + edges.len(),
                Rejected | Duplicate => 0,
                Committed => panic!("preview unexpectedly committed"),
            };
            assert_eq!(report.position, pos);
            assert_eq!(
                report.inserted + report.updated + report.unchanged,
                accepted
            );
            assert_eq!(report.rejections.is_empty(), report.status != Rejected);
        }
        assert_eq!(disk.updated, 0);
        assert_eq!(self.resident.import_position(FEED)?, pos);
        assert_eq!(self.disk.import_position(FEED, &Budget::default())?, pos);
        Ok(Predictions { resident, disk })
    }
}

fn inspect<T>(path: &Path, check: impl FnOnce(&Views<'_>) -> Result<T>) -> Result<T> {
    let records =
        RecordReader::open_with_options(path, StoreOptions::default().with_max_open_records(0))?;
    check(&Views {
        resident: Database::open_read_only(path)?,
        disk: DiskImport::new(&records, &Budget::default())?,
    })
}

fn with_seed(check: impl FnOnce(&Views<'_>, &Path) -> Result<()>) -> Result<()> {
    let dir = Temp::new();
    let seed = dir.0.join("seed.pavo");
    let copy = dir.0.join("reference.pavo");
    let db = Database::create_new(&seed)?;
    let mut session = db.session();
    for ddl in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, note STRING)",
        "CREATE NODE TABLE U(id INT64 PRIMARY KEY, code STRING, UNIQUE(code))",
        "CREATE REL TABLE E(FROM V TO V)",
    ] {
        session.execute(ddl, Params::new())?;
    }
    let first = db.import_batch(FEED, 1, &[node(0)], &[], Commit, &Budget::default())?;
    assert_eq!((first.status, first.position), (Committed, 1));
    session.bulk_insert([], [edge(0, 0), edge(0, 0)], &Budget::default())?;
    drop(session);
    drop(db);

    let original = fs::read(&seed).unwrap();
    fs::copy(&seed, &copy).unwrap();
    inspect(&seed, |views| check(views, &copy))?;
    inspect(&seed, |views| {
        let replay = views.preview(1, &[node(0)], &[])?.matching();
        assert_eq!((replay.status, replay.position), (Duplicate, 1));
        Ok(())
    })?;
    assert!(fs::read(&seed).unwrap() == original, "seed bytes changed");
    Ok(())
}

// Reopen the reference between batches. Returned reports are from before the
// attempted commit; only a successful resident commit may advance the cursor.
fn submit(copy: &Path, seq: u64, nodes: &[BulkNode], edges: &[BulkEdge]) -> Result<Predictions> {
    let plans = inspect(copy, |v| v.preview(seq, nodes, edges))?;
    let mut expected = plans.resident.clone();
    if expected.status == Ready {
        assert_eq!(seq, expected.position + 1);
        expected.status = Committed;
        expected.position = seq;
    }
    let result = Database::open_existing(copy)?.import_batch(
        FEED,
        seq,
        nodes,
        edges,
        Commit,
        &Budget::default(),
    )?;
    assert_eq!(result, expected);
    let reopened = Database::open_read_only(copy)?;
    assert_eq!(reopened.import_position(FEED)?, result.position);
    assert_eq!(reopened.import_position("unrelated")?, 0);
    Ok(plans)
}

fn rejected(r: &ImportReport, group: &str, row: Option<usize>, reason: &str) {
    assert_eq!(r.status, Rejected);
    assert_eq!(r.rejections.len(), 1);
    let rule = &r.rejections[0];
    assert_eq!(rule.error.stage, "import");
    assert_eq!((rule.group, rule.row), (group, row));
    assert!(rule.error.message.contains(reason), "{rule:?}");
}

#[test]
fn cumulative_preview_matches_commits_including_retries_and_late_rejections() -> Result<()> {
    with_seed(|seed, copy| {
        let original = [node(0)];
        let first = [node(1), unique(1, "A")];
        let missing = [edge(0, 1), edge(1, 99)];
        let conflict = [node(2), unique(2, "A")];
        let correction = [unique(1, "B")];
        let outgoing = [edge(1, 2), edge(0, 0)];
        let repeated = [node(3), node(3)];
        let inputs = [
            batch(1, &original, &[]),     // committed replay
            batch(2, &first, &missing),   // last edge rejects all rows
            batch(3, &first, &[]),        // still a gap
            batch(2, &[], &missing[..1]), // node 1 did not leak
            batch(2, &first, &[]),
            batch(3, &[], &missing[..1]),    // now node 1 is visible
            batch(4, &first, &missing[..1]), // unchanged, but advances
            batch(5, &conflict, &[]),        // UNIQUE at validation
            batch(5, &[], &outgoing[..1]),   // node 2 did not leak
            batch(5, &correction, &[]),      // frees A
            batch(6, &conflict, &[]),
            batch(2, &first, &[]),      // projected replay after correction
            batch(2, &correction, &[]), // receipt with other rows
            batch(7, &repeated, &[]),
            batch(7, &[], &outgoing),      // ambiguous parallel edges
            batch(7, &[], &outgoing[..1]), // first edge did not leak
        ];
        let preview = || {
            seed.resident
                .preview_import_batches(FEED, &inputs, &Budget::default())
        };
        let projected = preview()?;
        assert_eq!(projected.len(), inputs.len());
        assert_eq!(projected[1].report.rejections[0].row, Some(2));
        assert_eq!(projected[6].report.unchanged, 3);
        assert_eq!(projected[7].report.rejections[0].error.stage, "constraint");
        assert_eq!(projected[9].report.updated, 1);
        assert_eq!(projected[11].report.status, Duplicate);
        assert_eq!(projected[15].report.inserted, 1);
        let reference = Database::open_existing(copy)?;
        for (input, item) in inputs.iter().zip(&projected) {
            let mut actual = reference.import_batch(
                FEED,
                input.sequence,
                input.nodes,
                input.edges,
                Commit,
                &Budget::default(),
            )?;
            assert_eq!(item.sequence, input.sequence);
            assert_eq!(item.projected_position, actual.position);
            if actual.status == Committed {
                actual.status = Ready;
            }
            actual.position = 1;
            assert_eq!(item.report, actual);
        }
        assert_eq!(reference.import_position(FEED)?, 7);
        assert_eq!(seed.resident.import_position(FEED)?, 1);
        assert_eq!(preview()?, projected);
        Ok(())
    })
}

#[test]
fn ready_series_can_exceed_the_commit_capacity_without_advancing_receipts() -> Result<()> {
    with_seed(|_, copy| {
        let original = fs::read(copy).unwrap();
        let before = RecordReader::open(copy)?.info();
        let options = StoreOptions::new(before.logical_bytes)?;
        let nodes = [node(1)];
        let edges = [edge(0, 1)];
        let inputs = [batch(2, &nodes, &[]), batch(3, &[], &edges)];
        let check_original = |db: &Database| -> Result<()> {
            assert_eq!(db.import_position(FEED)?, 1);
            assert_eq!(
                db.session()
                    .execute("MATCH (v:V) RETURN v.id", Params::new())?
                    .rows,
                [[json!(0)]]
            );
            Ok(())
        };
        {
            let db = Database::open_read_only_with_options(copy, options)?;
            let plan = db.preview_import_batches(FEED, &inputs, &Budget::default())?;
            assert_eq!(plan.len(), 2);
            for item in &plan {
                assert_eq!(item.report.status, Ready);
                assert_eq!((item.report.position, item.report.inserted), (1, 1));
                assert_eq!(item.projected_position, item.sequence);
            }
            check_original(&db)?;
        }
        assert!(
            fs::read(copy).unwrap() == original,
            "preview changed file bytes"
        );
        {
            let db = Database::open_existing_with_options(copy, options)?;
            let error = db
                .import_batch(FEED, 2, &nodes, &[], Commit, &Budget::default())
                .unwrap_err();
            assert_eq!(error.stage, "storage");
            assert!(error.message.contains("max_graph_bytes"));
            check_original(&db)?;
        }
        assert_eq!(RecordReader::open(copy)?.info(), before);
        check_original(&Database::open_read_only_with_options(copy, options)?)
    })
}

#[test]
fn cumulative_preview_uses_one_quota_and_ignores_pending_writes() -> Result<()> {
    let db = Database::memory();
    let mut writer = db.session();
    writer.execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
    writer.begin(false)?;
    writer.execute("CREATE (:V {id:1})", Params::new())?;
    let rows = [node(1), node(2)];
    let batches = [batch(1, &rows[..1], &[]), batch(2, &rows[1..], &[])];
    let (metered, usage) = Budget::default().metered();
    let first = db.preview_import_batches(FEED, &batches[..1], &metered)?;
    assert_eq!(first[0].report.inserted, 1);
    let cancelled = Budget::default();
    cancelled.cancel();
    for (limit, stage) in [
        (Budget::new(usage.used().0, usize::MAX), "budget"),
        (Budget::new(usize::MAX, 0), "budget"),
        (cancelled, "cancelled"),
    ] {
        assert_eq!(
            db.preview_import_batches(FEED, &batches, &limit)
                .unwrap_err()
                .stage,
            stage
        );
    }
    let ready = db.preview_import_batches(FEED, &batches, &Budget::default())?;
    assert_eq!(ready[1].projected_position, 2);
    assert!(
        ready
            .iter()
            .all(|r| r.report.position == 0 && r.report.inserted == 1)
    );
    writer.commit()?;
    assert_eq!(db.import_position(FEED)?, 0);
    assert_eq!(
        writer.execute("MATCH (n) RETURN n.id", Params::new())?.rows,
        [[json!(1)]]
    );
    Ok(())
}

#[test]
fn series_limits_count_even_rejections_and_duplicates() -> Result<()> {
    let db = Database::memory();
    db.session()
        .execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
    let rows: Vec<_> = (0..4096).map(node).collect();
    let edges = [edge(0, 1)];
    let full = batch(1, &rows, &[]);
    let empty = batch(1, &[], &[]);
    let run =
        |batches: &[ImportBatch]| db.preview_import_batches(FEED, batches, &Budget::default());
    assert_eq!(run(&[]).unwrap_err().stage, "import");
    assert_eq!(run(&[empty; 65]).unwrap_err().stage, "import");
    let mut mixed = [empty; 64];
    mixed[0] = batch(1, &rows, &edges);
    let rejected = run(&mixed)?;
    assert_eq!(rejected.len(), 64);
    assert!(
        rejected
            .iter()
            .all(|r| r.report.status == Rejected && r.projected_position == 0)
    );
    let mut retries = vec![full; 16];
    let at_limit = run(&retries)?;
    assert_eq!(at_limit[0].report.inserted, 4096);
    assert!(
        at_limit[1..]
            .iter()
            .all(|r| r.report.status == Duplicate && r.projected_position == 1)
    );
    retries.push(batch(2, &[], &edges));
    assert_eq!(run(&retries).unwrap_err().stage, "import");
    assert_eq!(db.import_position(FEED)?, 0);
    Ok(())
}

#[test]
fn splitting_the_same_4097_rows_changes_only_independent_endpoint_visibility() -> Result<()> {
    with_seed(|seed, copy| {
        let nodes: Vec<_> = (1..=4096).map(node).collect();
        let edges = [edge(0, 4096)];
        let too_many = seed.preview(2, &nodes, &edges)?.matching();
        rejected(&too_many, "batch", None, "4096");
        for split in [4095, 4096] {
            let (head, tail) = nodes.split_at(split);
            let first = seed.preview(2, head, &[])?.matching();
            assert_eq!(
                (first.status, first.inserted, first.position),
                (Ready, split, 1)
            );
            // A skipped sequence is diagnosed before row validation.
            let gap = seed.preview(3, tail, &edges)?.matching();
            rejected(&gap, "batch", None, "contiguous sequence");
            let last = seed.preview(2, tail, &edges)?.matching();
            if tail.is_empty() {
                rejected(&last, "edge", Some(1), "missing endpoint");
            } else {
                assert_eq!((last.status, last.inserted), (Ready, 2));
            }

            let fork = copy.with_file_name(format!("split-{split}.pavo"));
            fs::copy(copy, &fork).unwrap();
            let series = seed.resident.preview_import_batches(
                FEED,
                &[batch(2, head, &[]), batch(3, tail, &edges)],
                &Budget::default(),
            )?;
            assert_eq!(series[0].report, first);
            assert_eq!(series[0].projected_position, 2);
            assert_eq!(series[1].projected_position, 3);
            assert_eq!(submit(&fork, 2, head, &[])?.matching(), first);
            let final_batch = submit(&fork, 3, tail, &edges)?.matching();
            assert_eq!(
                series[1].report,
                ImportReport {
                    position: 1,
                    ..final_batch.clone()
                }
            );
            assert_eq!(
                (
                    final_batch.status,
                    final_batch.inserted,
                    final_batch.position
                ),
                (Ready, 4097 - split, 2)
            );
            let mut session = Database::open_read_only(&fork)?.session();
            assert_eq!(
                session
                    .execute("MATCH (v:V) RETURN count(v)", Params::new())?
                    .rows,
                [[json!(4097)]]
            );
            let q = "MATCH (a:V)-[:E]->(b:V) WHERE b.id = 4096 RETURN a.id,b.id";
            assert_eq!(
                session.execute(q, Params::new())?.rows,
                [[json!(0), json!(4096)]]
            );
        }
        Ok(())
    })
}

#[test]
fn failed_tail_does_not_leak_rows_or_consume_a_sequence() -> Result<()> {
    with_seed(|seed, copy| {
        let first = [node(1)];
        let bad = [edge(0, 1), edge(1, 99)];
        let failed = submit(copy, 2, &first, &bad)?.matching();
        assert_eq!(failed, seed.preview(2, &first, &bad)?.matching());
        rejected(&failed, "edge", Some(2), "missing endpoint");
        let gap = submit(copy, 3, &first, &[])?.matching();
        rejected(&gap, "batch", None, "contiguous sequence");
        let orphan = submit(copy, 2, &[], &bad[..1])?.matching();
        rejected(&orphan, "edge", Some(1), "missing endpoint");

        let retry = submit(copy, 2, &first, &bad[..1])?.matching();
        assert_eq!(
            (retry.status, retry.inserted, retry.position),
            (Ready, 2, 1)
        );
        let again = submit(copy, 3, &first, &bad[..1])?.matching();
        assert_eq!(
            (again.status, again.unchanged, again.position),
            (Ready, 2, 2)
        );
        assert_eq!(seed.preview(2, &first, &bad[..1])?.matching(), retry);
        let repeated = submit(copy, 4, &[node(2), node(2)], &[])?.matching();
        rejected(&repeated, "node", Some(2), "duplicate business key");
        let parallel = submit(copy, 4, &[node(2)], &[edge(1, 2), edge(0, 0)])?.matching();
        rejected(&parallel, "edge", Some(2), "ambiguous parallel edges");
        let replay = submit(copy, 2, &first, &bad[..1])?.matching();
        assert_eq!((replay.status, replay.position), (Duplicate, 3));
        let changed = submit(copy, 2, &first, &bad)?.matching();
        rejected(&changed, "batch", None, "sequence reused");
        let db = Database::open_read_only(copy)?;
        let q = "MATCH (v:V) RETURN v.id ORDER BY v.id";
        assert_eq!(
            db.session().execute(q, Params::new())?.rows,
            [[json!(0)], [json!(1)]]
        );
        let q = "MATCH (a:V)-[:E]->(b:V) RETURN a.id,b.id ORDER BY a.id,b.id";
        assert_eq!(
            db.session().execute(q, Params::new())?.rows,
            [
                [json!(0), json!(0)],
                [json!(0), json!(0)],
                [json!(0), json!(1)]
            ]
        );
        Ok(())
    })
}

#[test]
fn corrections_and_extra_keys_need_the_full_graph_but_replay_needs_only_a_receipt() -> Result<()> {
    with_seed(|seed, copy| {
        let rows = [node(1), unique(1, "A")];
        let plans = submit(copy, 2, &rows, &[])?;
        assert_eq!((plans.resident.status, plans.resident.inserted), (Ready, 2));
        rejected(&plans.disk, "node", Some(2), "additional UNIQUE");

        let mut update = node(1);
        update.properties.insert("note".into(), json!("corrected"));
        let updates = [update];
        let independent = seed.preview(2, &updates, &[])?.matching();
        assert_eq!((independent.status, independent.inserted), (Ready, 1));
        let plans = submit(copy, 3, &updates, &[])?;
        assert_eq!((plans.resident.status, plans.resident.updated), (Ready, 1));
        rejected(&plans.disk, "node", Some(1), "corrections");

        let conflict = submit(copy, 4, &[unique(2, "A")], &[])?;
        rejected(&conflict.disk, "node", Some(1), "additional UNIQUE");
        assert_eq!(conflict.resident.status, Rejected);
        assert_eq!(conflict.resident.rejections.len(), 1);
        assert_eq!(conflict.resident.rejections[0].row, None);
        assert_eq!(conflict.resident.rejections[0].error.stage, "constraint");
        let fixed = submit(copy, 4, &[unique(2, "B")], &[])?;
        rejected(&fixed.disk, "node", Some(1), "additional UNIQUE");
        assert_eq!((fixed.resident.status, fixed.resident.position), (Ready, 3));
        let replay = submit(copy, 2, &rows, &[])?.matching();
        assert_eq!((replay.status, replay.position), (Duplicate, 4));
        let db = Database::open_read_only(copy)?;
        let q = "MATCH (v:V {id:1}) RETURN v.note";
        assert_eq!(
            db.session().execute(q, Params::new())?.rows,
            [[json!("corrected")]]
        );
        let q = "MATCH (u:U) RETURN u.id,u.code ORDER BY u.id";
        assert_eq!(
            db.session().execute(q, Params::new())?.rows,
            [[json!(1), json!("A")], [json!(2), json!("B")]]
        );
        Ok(())
    })
}
