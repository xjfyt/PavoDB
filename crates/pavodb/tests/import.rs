use pavodb::{
    Budget, BulkEdge, BulkNode, Database, ImportMode::*, ImportStatus::*, Params, Result,
    StoreOptions, json,
};
mod support;
use support::Temp;

fn schema(db: &Database) -> Result<()> {
    for ddl in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, value STRING, UNIQUE(value))",
        "CREATE REL TABLE E(FROM V TO V, weight INT64)",
    ] {
        db.session().execute(ddl, Params::new())?;
    }
    Ok(())
}
fn node(id: i64, v: &str) -> BulkNode<'static> {
    BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(id)), ("value".into(), json!(v))]),
    }
}
fn edge(weight: i64) -> BulkEdge<'static> {
    BulkEdge {
        label: "E",
        source: ("V", json!(1)),
        target: ("V", json!(2)),
        properties: Params::from_iter([("weight".into(), json!(weight))]),
    }
}
fn read(db: &Database) -> Result<pavodb::Value> {
    let rows = db
        .session()
        .execute(
            "MATCH (a:V)-[r:E]->(b:V) RETURN a.id,a.value,r.weight,b.id,b.value",
            Params::new(),
        )?
        .rows;
    Ok(json!(rows))
}

#[test]
fn preview_commit_replay_and_correction() -> Result<()> {
    let b = &Budget::default();
    let db = Database::memory();
    schema(&db)?;
    let nodes = [node(1, "A"), node(2, "B")];
    let first = |m| db.import_batch("erp", 1, &nodes, &[edge(1)], m, b);
    let p = first(Preview)?;
    assert_eq!((p.status, p.inserted, p.position), (Ready, 3, 0));
    assert_eq!(db.import_position("erp")?, 0);
    assert_eq!(read(&db)?, json!([]));
    assert_eq!(first(Commit)?.status, Committed);
    assert_eq!(read(&db)?, json!([[1, "A", 1, 2, "B"]]));
    let r = db.import_batch(
        "erp",
        2,
        &[node(1, "C"), node(2, "B")],
        &[edge(11)],
        Commit,
        b,
    )?;
    assert_eq!(
        (r.status, r.updated, r.unchanged, r.position),
        (Committed, 2, 1, 2)
    );
    assert_eq!(db.import_position("other")?, 0);
    assert_eq!(
        db.import_batch("other", 1, &[node(1, "C")], &[], Commit, b)?
            .unchanged,
        1
    );
    assert_eq!(first(Commit)?.status, Duplicate);
    assert_eq!(first(Preview)?.position, 2);
    for n in [0, 1, 2, 4] {
        assert_eq!(
            db.import_batch("erp", n, &nodes, &[], Commit, b)?.status,
            Rejected
        );
    }
    for mode in [Preview, Commit] {
        let r = db.import_batch("erp", 3, &[node(1, "B")], &[], mode, b)?;
        assert_eq!(r.status, Rejected);
        assert_eq!(r.rejections[0].error.stage, "constraint");
    }
    assert_eq!(read(&db)?, json!([[1, "C", 11, 2, "B"]]));
    assert_eq!(db.import_position("erp")?, 2);
    Ok(())
}

#[test]
fn rejection_list_and_no_partial_visibility() -> Result<()> {
    let b = &Budget::default();
    let db = Database::memory();
    schema(&db)?;
    let mut bad = edge(2);
    bad.target.1 = json!("2");
    let mut mistyped = node(3, "C");
    mistyped.properties.insert("id".into(), json!("3"));
    for mode in [Preview, Commit] {
        let r = db.import_batch(
            "x",
            1,
            &[node(1, "A"), mistyped.clone(), node(2, "B"), node(2, "C")],
            &[edge(1), bad.clone()],
            mode,
            b,
        )?;
        assert_eq!(r.status, Rejected);
        assert_eq!(
            r.rejections
                .iter()
                .map(|e| (e.group, e.row))
                .collect::<Vec<_>>(),
            [("node", Some(2)), ("node", Some(4)), ("edge", Some(2))]
        );
        assert_eq!(db.import_position("x")?, 0);
        assert!(
            db.session()
                .execute("MATCH (n:V) RETURN n.id", Params::new())?
                .rows
                .is_empty()
        );
    }
    db.session()
        .bulk_insert([node(1, "A"), node(2, "B")], [edge(1), edge(2)], b)?;
    assert_eq!(
        db.import_batch("x", 1, &[], &[edge(3)], Commit, b)?.status,
        Rejected
    );
    let b = Budget::new(3, 10000);
    let err = db
        .import_batch("x", 1, &[node(1, "D")], &[], Commit, &b)
        .unwrap_err();
    assert_eq!(err.stage, "budget");
    assert_eq!(db.import_position("x")?, 0);
    Ok(())
}

#[test]
fn edge_preparation_keeps_linear_work_and_propagates_budget_errors() -> Result<()> {
    let db = Database::memory();
    let mut session = db.session();
    session.execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
    session.execute("CREATE REL TABLE E(FROM V TO V)", Params::new())?;
    let nodes = (0..=128).map(|id| BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(id))]),
    });
    session.bulk_insert(nodes, [], &Budget::default())?;
    for endpoints in [|i| (i - 1, i), |i| (0, i), |i| (i, 0)] {
        let edges: Vec<_> = (1..=128)
            .map(|i| {
                let (src, dst) = endpoints(i);
                BulkEdge {
                    label: "E",
                    source: ("V", json!(src)),
                    target: ("V", json!(dst)),
                    properties: Params::new(),
                }
            })
            .collect();
        // One digest step and two for binding a relationship with one
        // endpoint pair. The graph has no existing edges to scan.
        let work = 3 * edges.len();
        let run = |mode, steps, bytes| {
            db.import_batch("linear", 1, &[], &edges, mode, &Budget::new(steps, bytes))
        };
        assert_eq!(run(Commit, work - 1, 1 << 20).unwrap_err().stage, "budget");
        assert_eq!(run(Commit, work, 128 * 400).unwrap_err().stage, "budget");
        let r = run(Preview, work, 1 << 20)?;
        assert_eq!((r.status, r.inserted), (Ready, edges.len()));
        assert_eq!(db.import_position("linear")?, 0);
    }
    assert_eq!(
        session
            .execute("MATCH ()-[:E]->() RETURN count(*)", Params::new())?
            .rows,
        vec![vec![json!(0)]]
    );
    Ok(())
}

#[test]
fn full_star_import_and_correction_fit_one_scan_of_existing_edges() -> Result<()> {
    let db = Database::memory();
    let mut session = db.session();
    session.execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
    session.execute(
        "CREATE REL TABLE E(FROM V TO V, weight INT64)",
        Params::new(),
    )?;
    let nodes = (0..=4096).map(|id| BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(id))]),
    });
    session.bulk_insert(nodes, [], &Budget::default())?;
    let star = |offset: i64| {
        (1..=4096)
            .map(|i| BulkEdge {
                source: ("V", json!(0)),
                target: ("V", json!(i)),
                ..edge(i + offset)
            })
            .collect::<Vec<_>>()
    };
    let first = star(0);
    for (mode, expected) in [(Preview, Ready), (Commit, Committed)] {
        let r = db.import_batch("star", 1, &[], &first, mode, &Budget::default())?;
        assert_eq!((r.status, r.inserted), (expected, 4096));
    }
    let mut second = star(100);
    second.reverse();
    // Two targets have one inbound edge each. Six preparation steps per row
    // plus two visits suffice, without scanning 4094 unrelated edges.
    let probe = |steps| {
        db.import_batch(
            "star",
            2,
            &[],
            &second[..2],
            Preview,
            &Budget::new(steps, 4096),
        )
    };
    assert_eq!(probe(13).unwrap_err().stage, "budget");
    assert_eq!(probe(14)?.updated, 2);
    assert_eq!(db.import_position("star")?, 1);
    let r = db.import_batch(
        "star",
        2,
        &[],
        &second,
        Commit,
        &Budget::new(50_000, 8 << 20),
    )?;
    assert_eq!((r.status, r.updated), (Committed, 4096));
    assert_eq!(
        db.import_batch("star", 2, &[], &second, Commit, &Budget::default())?
            .status,
        Duplicate
    );
    let rows = session
        .execute(
            "MATCH (:V {id:0})-[r:E]->(b:V) RETURN b.id,r.weight ORDER BY b.id",
            Params::new(),
        )?
        .rows;
    assert_eq!(rows.len(), 4096);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row, &[json!(i + 1), json!(i + 101)]);
    }
    Ok(())
}

#[test]
fn shared_incoming_bucket_keeps_sources_labels_and_parallel_edges_distinct() -> Result<()> {
    let db = Database::memory();
    schema(&db)?;
    let mut session = db.session();
    session.execute(
        "CREATE REL TABLE F(FROM V TO V, weight INT64)",
        Params::new(),
    )?;
    let link = |src: i64, dst: i64, label: &'static str, weight| BulkEdge {
        source: ("V", json!(src)),
        target: ("V", json!(dst)),
        label,
        ..edge(weight)
    };
    let rows = |n: i64| {
        [
            link(2, 0, "E", n + 1),
            link(1, 0, "F", n + 2),
            link(3, 0, "E", n + 3),
            link(0, 0, "E", n + 4),
            link(1, 0, "E", n + 5),
        ]
    };
    let seed = rows(0)
        .into_iter()
        .chain((1..=2).flat_map(|src| (0..8).map(move |k| link(src, 4, "E", k))));
    session.bulk_insert(
        (0..=4).map(|i| node(i, &i.to_string())),
        seed,
        &Budget::default(),
    )?;
    // Five incoming IDs shared by sources 1 and 2. The self-loop and
    // source 3 each use their own outgoing bucket, despite overlap.
    let run = |steps| {
        db.import_batch(
            "common",
            1,
            &[],
            &rows(10),
            Commit,
            &Budget::new(steps, 1 << 20),
        )
    };
    assert_eq!(run(36).unwrap_err().stage, "budget");
    assert_eq!(db.import_position("common")?, 0);
    let report = run(37)?;
    assert_eq!((report.status, report.updated), (Committed, 5));
    let weights = || {
        db.session()
            .execute(
                "MATCH ()-[r]->(:V {id:0}) RETURN r.weight ORDER BY id(r)",
                Params::new(),
            )
            .map(|out| json!(out.rows))
    };
    assert_eq!(weights()?, json!([[11], [12], [13], [14], [15]]));
    session.bulk_insert([], [link(2, 0, "E", 30)], &Budget::default())?;
    for mode in [Preview, Commit] {
        let r = db.import_batch("common", 2, &[], &rows(20), mode, &Budget::default())?;
        assert_eq!(r.status, Rejected);
        assert_eq!(r.rejections.len(), 1);
        assert_eq!(r.rejections[0].row, Some(1));
        assert_eq!(r.rejections[0].error.message, "ambiguous parallel edges");
        assert_eq!(db.import_position("common")?, 1);
        assert_eq!(weights()?, json!([[11], [12], [13], [14], [15], [30]]));
    }
    Ok(())
}

#[test]
fn no_op_does_not_materialize_unspecified_large_properties() -> Result<()> {
    let db = Database::memory();
    let mut s = db.session();
    s.execute(
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, value STRING)",
        Params::new(),
    )?;
    s.execute(
        "CREATE REL TABLE E(FROM V TO V, value STRING)",
        Params::new(),
    )?;
    let large = "a".repeat(1 << 20);
    let rel = BulkEdge {
        properties: Params::from_iter([("value".into(), json!(large))]),
        ..edge(0)
    };
    s.bulk_insert([node(1, &large), node(2, "b")], [rel], &Budget::default())?;
    let key = BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(1))]),
    };
    let rel = BulkEdge {
        properties: Params::new(),
        ..edge(0)
    };
    for mode in [Preview, Commit] {
        let r = db.import_batch(
            "no-op",
            1,
            std::slice::from_ref(&key),
            std::slice::from_ref(&rel),
            mode,
            &Budget::new(100, 4096),
        )?;
        assert_eq!((r.unchanged, r.updated, r.inserted), (2, 0, 0));
    }
    assert_eq!(db.import_position("no-op")?, 1);
    let values = s.execute(
        "MATCH (a:V)-[r:E]->() RETURN a.value,r.value",
        Params::new(),
    )?;
    assert_eq!(values.rows, vec![vec![json!(large), json!(large)]]);
    Ok(())
}

#[test]
fn full_disk_append_and_receipt_reopen_or_roll_back_together() -> Result<()> {
    let tmp = Temp::new();
    let path = tmp.0.join("full-import.pavo");
    let full = (1..=4096)
        .map(|i| BulkEdge {
            source: ("V", json!(i - 1)),
            target: ("V", json!(i)),
            ..edge(i)
        })
        .collect::<Vec<_>>();
    let apply =
        |db: &Database, mode| db.import_batch("disk", 2, &[], &full, mode, &Budget::default());
    {
        let db = Database::create_new(&path)?;
        schema(&db)?;
        db.session().bulk_insert(
            (0..=4096).map(|i| node(i, &i.to_string())),
            [],
            &Budget::default(),
        )?;
        let first = db.import_batch("disk", 1, &[node(0, "0")], &[], Commit, &Budget::default())?;
        assert_eq!(first.status, Committed);
        assert_eq!(apply(&db, Preview)?.inserted, 4096);
        let mut invalid = full.clone();
        invalid[4095].target.1 = json!(4097);
        let bad = db.import_batch("disk", 2, &[], &invalid, Commit, &Budget::default())?;
        assert_eq!(bad.status, Rejected);
        assert_eq!(bad.rejections[0].row, Some(4096));
    }
    {
        let db = Database::open_existing(&path)?;
        assert_eq!(db.import_position("disk")?, 1);
        assert_eq!(read(&db)?, json!([]));
        let r = apply(&db, Commit)?;
        assert_eq!((r.status, r.position, r.inserted), (Committed, 2, 4096));
    }
    {
        let db = Database::open_existing(&path)?;
        assert_eq!(apply(&db, Commit)?.status, Duplicate);
        assert_eq!(db.import_position("disk")?, 2);
        assert_eq!(
            db.session()
                .execute("MATCH ()-[:E]->() RETURN count(*)", Params::new())?
                .rows,
            vec![vec![json!(4096)]]
        );
    }
    Ok(())
}

#[test]
fn edge_import_preserves_input_order_and_rejects_only_requested_ambiguities() -> Result<()> {
    let db = Database::memory();
    let mut session = db.session();
    for ddl in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, value STRING)",
        "CREATE NODE TABLE W(code STRING PRIMARY KEY)",
        "CREATE REL TABLE E(FROM V TO V, FROM V TO W, weight INT64)",
        "CREATE REL TABLE F(FROM V TO V, weight INT64)",
    ] {
        session.execute(ddl, Params::new())?;
    }
    let b = &Budget::default();
    session.bulk_insert([node(1, "A"), node(2, "B")], [edge(1), edge(2)], b)?;
    let other = BulkNode {
        label: "W",
        properties: Params::from_iter([("code".into(), json!("2"))]),
    };
    let rows = [
        BulkEdge {
            source: ("V", json!(2)),
            target: ("V", json!(1)),
            ..edge(3)
        },
        BulkEdge {
            label: "F",
            ..edge(4)
        },
        BulkEdge {
            target: ("W", json!("2")),
            ..edge(5)
        },
        BulkEdge {
            target: ("V", json!(1)),
            ..edge(6)
        },
    ];
    let r = db.import_batch("x", 1, &[other], &rows, Commit, b)?;
    assert_eq!((r.status, r.inserted), (Committed, 5));
    let read_edges = || {
        db.session()
            .execute(
                "MATCH (a:V)-[r]->() RETURN id(r),r.weight ORDER BY id(r)",
                Params::new(),
            )
            .map(|out| out.rows)
    };
    let original = read_edges()?;
    assert_eq!(original.len(), 6);
    for (i, row) in original.iter().enumerate() {
        assert_eq!(row[1], i + 1);
    }
    let new_loop = BulkEdge {
        source: ("V", json!(2)),
        ..edge(7)
    };
    let unseen = BulkEdge {
        source: ("V", json!(2)),
        target: ("W", json!("2")),
        ..edge(11)
    };
    let invalid_weight = |e: BulkEdge<'static>| BulkEdge {
        properties: Params::from_iter([("weight".into(), json!("invalid"))]),
        ..e
    };
    let bad = [
        rows[1].clone(),
        edge(8),
        new_loop.clone(),
        rows[1].clone(),
        BulkEdge {
            target: ("V", json!("2")),
            ..edge(9)
        },
        new_loop,
        BulkEdge {
            source: ("PavoImportV1", json!("format")),
            ..edge(10)
        },
        invalid_weight(unseen.clone()),
        unseen,
        invalid_weight(rows[2].clone()),
        rows[2].clone(),
        edge(12),
    ];
    for mode in [Preview, Commit] {
        let r = db.import_batch("x", 2, &[], &bad, mode, b)?;
        assert_eq!(r.status, Rejected);
        assert_eq!(
            r.rejections
                .iter()
                .map(|e| (e.group, e.row, e.error.message.as_str()))
                .collect::<Vec<_>>(),
            [
                ("edge", Some(2), "ambiguous parallel edges"),
                ("edge", Some(4), "duplicate business key in batch"),
                ("edge", Some(5), "missing endpoint"),
                ("edge", Some(6), "duplicate business key in batch"),
                ("edge", Some(7), "reserved endpoint"),
                ("edge", Some(8), "weight expects INT64"),
                ("edge", Some(10), "weight expects INT64"),
                ("edge", Some(11), "duplicate business key in batch"),
                ("edge", Some(12), "ambiguous parallel edges"),
            ]
        );
        assert_eq!(db.import_position("x")?, 1);
        assert_eq!(read_edges()?, original);
    }
    let r = db.import_batch("x", 2, &[], &rows, Commit, b)?;
    assert_eq!((r.status, r.unchanged), (Committed, 4));
    assert_eq!(read_edges()?, original);
    Ok(())
}

#[test]
fn journal_cannot_be_modified_through_queries_or_bulk() -> Result<()> {
    let db = Database::memory();
    schema(&db)?;
    let b = &Budget::default();
    let input = || db.import_batch("x", 1, &[node(1, "A")], &[], Commit, b);
    assert_eq!(input()?.status, Committed);
    let mut s = db.session();
    for q in [
        "MATCH (n:PavoImportV1) SET n.digest='oops'",
        "MATCH (n:PavoImportV1) DELETE n",
        "CREATE REL TABLE F(FROM V TO PavoImportV1)",
    ] {
        assert_eq!(s.execute(q, Params::new()).unwrap_err().stage, "import");
    }
    let receipt = BulkNode {
        label: "PavoImportV1",
        properties: Params::from_iter([("ticket".into(), json!("2:x"))]),
    };
    assert!(s.bulk_insert([receipt.clone()], [], b).is_err());
    s.begin(false)?;
    s.bulk_insert([receipt], [], b)?;
    assert!(s.commit().is_err());
    assert_eq!(input()?.status, Duplicate);
    assert_eq!(db.import_position("x")?, 1);
    let conflict = Database::memory();
    conflict.session().execute(
        "CREATE NODE TABLE PavoImportV1(id STRING PRIMARY KEY)",
        Params::new(),
    )?;
    assert!(conflict.import_position("x").is_err());
    Ok(())
}

#[test]
fn capacity_failure_at_each_batch_and_lost_ack_recover_on_reopen() -> Result<()> {
    const CHILD: &str = "PAVODB_TEST_IMPORT_EXIT";
    if let Some(file) = std::env::var_os(CHILD) {
        let db = Database::open_existing(file)?;
        let n = db.import_position("x")? + 1;
        let value = "a".repeat(5000 * n as usize);
        let result = db.import_batch(
            "x",
            n,
            &[node(1, &value), node(2, "B")],
            &[edge(n as i64)],
            Commit,
            &Budget::default(),
        )?;
        assert_eq!(result.status, Committed);
        // Simulate a process exiting after commit but before acknowledgement/drop.
        std::process::exit(17);
    }
    let path = std::env::temp_dir().join(format!(
        "pavo-import-{}-{}.pavo",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    schema(&Database::create_new(&path)?)?;
    let b = &Budget::default();
    for n in 1..=3u64 {
        let value = "a".repeat(5000 * n as usize);
        let apply = |db: &Database| {
            db.import_batch(
                "x",
                n,
                &[node(1, &value), node(2, "B")],
                &[edge(n as i64)],
                Commit,
                b,
            )
        };
        {
            let db = Database::open_existing_with_options(&path, StoreOptions::new(n * 5000 - 1)?)?;
            assert_eq!(apply(&db).unwrap_err().stage, "storage");
        }
        {
            let db = Database::open_existing(&path)?;
            assert_eq!(db.import_position("x")?, n - 1);
            if n == 1 {
                assert_eq!(read(&db)?, json!([]));
            } else {
                assert_eq!(
                    read(&db)?,
                    json!([[1, "a".repeat(5000 * (n - 1) as usize), n - 1, 2, "B"]])
                );
            }
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "capacity_failure_at_each_batch_and_lost_ack_recover_on_reopen",
            ])
            .env(CHILD, &path)
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(17), "{child:?}");
        let db = Database::open_existing(&path)?;
        assert_eq!(apply(&db)?.status, Duplicate);
        assert_eq!(db.import_position("x")?, n);
        assert_eq!(read(&db)?, json!([[1, value, n, 2, "B"]]));
    }
    std::fs::remove_file(path).unwrap();
    Ok(())
}
