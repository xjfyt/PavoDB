//! Compare independent previews against a sequence committed only on a disposable copy.
use pavodb::{
    Budget, BulkEdge, BulkNode, Database, DiskImport, ImportMode::*, ImportReport, ImportStatus::*,
    Params, RecordReader, Result, StoreOptions, json,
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
            assert_eq!(submit(&fork, 2, head, &[])?.matching(), first);
            let final_batch = submit(&fork, 3, tail, &edges)?.matching();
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
    let unique = |id: i64, value: &str| BulkNode {
        label: "U",
        properties: Params::from_iter([("id".into(), json!(id)), ("code".into(), json!(value))]),
    };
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
