use pavodb::{
    Budget, BulkEdge, BulkNode, Database, DiskImport, ImportMode::*, ImportStatus::*, Params,
    RecordReader, Result, StoreOptions, json,
};
use std::{fs, path::Path};

mod support;
use support::Temp;

fn create(file: &Path) -> Result<Database> {
    let db = Database::create_new(file)?;
    let mut s = db.session();
    for ddl in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score DOUBLE, note STRING)",
        "CREATE NODE TABLE W(code STRING PRIMARY KEY)",
        "CREATE REL TABLE E(FROM V TO V, FROM V TO W, weight DOUBLE)",
        "CREATE REL TABLE F(FROM V TO V, weight DOUBLE)",
    ] {
        s.execute(ddl, Params::new())?;
    }
    Ok(db)
}

fn node(id: i64) -> BulkNode<'static> {
    BulkNode {
        label: "V",
        properties: Params::from_iter([("id".into(), json!(id))]),
    }
}

fn text(code: &str) -> BulkNode<'static> {
    BulkNode {
        label: "W",
        properties: Params::from_iter([("code".into(), json!(code))]),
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

fn reader(file: &Path) -> Result<RecordReader> {
    // The same policy would reject any resident open with one or more rows.
    RecordReader::open_with_options(file, StoreOptions::default().with_max_open_records(0))
}

#[test]
fn typed_keys_directions_and_batch_local_endpoints_match_resident_preview() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("typed.pavo");
    let b = &Budget::default();
    let db = create(&path)?;
    let mut old = node(1);
    old.properties.insert("score".into(), json!(42.0));
    old.properties.insert("note".into(), json!("保留"));
    db.session().bulk_insert(
        [old, node(2), text("2")],
        [
            edge(1, 1),
            edge(1, 2),
            BulkEdge {
                label: "F",
                ..edge(2, 1)
            },
        ],
        b,
    )?;
    let mut same = node(1);
    same.properties.insert("score".into(), json!(42));
    let nodes = [node(3), same, text("3"), text("2")];
    let edges = [
        edge(2, 1),
        edge(1, 1),
        edge(1, 2),
        BulkEdge {
            label: "F",
            ..edge(2, 1)
        },
        BulkEdge {
            target: ("W", json!("2")),
            ..edge(1, 2)
        },
        BulkEdge {
            target: ("W", json!("3")),
            ..edge(3, 3)
        },
        edge(3, 3),
    ];
    let expected = db.import_batch("a", 1, &nodes, &edges, Preview, b)?;
    assert_eq!(
        (expected.status, expected.inserted, expected.unchanged),
        (Ready, 6, 5)
    );
    drop(db);
    let original = fs::read(&path).unwrap();
    let file = reader(&path)?;
    let dry = DiskImport::new(&file, b)?;
    for _ in 0..2 {
        assert_eq!(dry.preview_batch("a", 1, &nodes, &edges, b)?, expected);
        assert_eq!(dry.import_position("a", b)?, 0);
        assert_eq!(
            dry.preview_batch("a", 2, &nodes, &edges, b)?.status,
            Rejected
        );
    }
    assert!(!file.catalogue().tables.contains_key("PavoImportV1"));
    drop(file);
    assert_eq!(fs::read(&path).unwrap(), original);
    Ok(())
}

#[test]
fn errors_keep_group_and_input_order_in_both_scan_directions() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("errors.pavo");
    let db = create(&path)?;
    let b = &Budget::default();
    // The second parallel edge is separated from the first by other keys.
    db.session().bulk_insert(
        (1..=4).map(node),
        [edge(1, 2), edge(2, 1), edge(1, 3), edge(3, 2), edge(1, 2)],
        b,
    )?;
    let mut mistyped = node(6);
    mistyped.properties.insert("id".into(), json!("6"));
    let nodes = [node(5), mistyped, node(5)];
    let outgoing = [edge(1, 3), edge(1, 2), edge(1, 4), edge(1, 4), edge(1, 6)];
    let incoming = [edge(3, 2), edge(1, 2), edge(4, 2), edge(4, 2), edge(6, 2)];
    let a = db.import_batch("a", 1, &nodes, &outgoing, Preview, b)?;
    let c = db.import_batch("a", 1, &nodes, &incoming, Preview, b)?;
    assert_eq!(a, c);
    assert_eq!(
        (a.status, a.inserted, a.unchanged, a.updated),
        (Rejected, 0, 0, 0)
    );
    assert_eq!(
        a.rejections
            .iter()
            .map(|e| (e.group, e.row))
            .collect::<Vec<_>>(),
        [
            ("node", Some(2)),
            ("node", Some(3)),
            ("edge", Some(2)),
            ("edge", Some(4)),
            ("edge", Some(5))
        ]
    );
    assert_eq!(a.rejections[2].error.message, "ambiguous parallel edges");
    drop(db);
    let original = fs::read(&path).unwrap();
    let file = reader(&path)?;
    let dry = DiskImport::new(&file, b)?;
    for edges in [&outgoing, &incoming] {
        assert_eq!(dry.preview_batch("a", 1, &nodes, edges, b)?, a);
    }
    drop(file);
    assert_eq!(fs::read(&path).unwrap(), original);
    Ok(())
}

#[test]
fn schema_errors_match_resident_and_accepted_rows_do_not_escape_a_batch() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("schema.pavo");
    let b = &Budget::default();
    let db = create(&path)?;
    db.session().execute(
        "CREATE NODE TABLE N(id INT64 PRIMARY KEY, note STRING NOT NULL)",
        Params::new(),
    )?;
    db.session().bulk_insert([node(0), text("0")], [], b)?;
    let mut unknown = node(1);
    unknown.properties.insert("other".into(), json!(true));
    let nodes = [
        BulkNode {
            label: "N",
            ..node(1)
        },
        BulkNode {
            label: "V",
            properties: Params::new(),
        },
        unknown,
        BulkNode {
            label: "Absent",
            ..node(0)
        },
        node(i64::MIN),
    ];
    let edges = [
        edge(i64::MIN, 0),
        BulkEdge {
            source: ("W", json!("0")),
            ..edge(0, 0)
        },
        edge(0, 1),
        BulkEdge {
            properties: Params::from_iter([("other".into(), json!(1))]),
            ..edge(0, i64::MIN)
        },
    ];
    let expected = db.import_batch("x", 1, &nodes, &edges, Preview, b)?;
    assert_eq!(
        expected
            .rejections
            .iter()
            .map(|r| (r.group, r.row, r.error.stage.as_str()))
            .collect::<Vec<_>>(),
        [
            ("node", Some(1), "constraint"),
            ("node", Some(2), "import"),
            ("node", Some(3), "bind"),
            ("node", Some(4), "bind"),
            ("edge", Some(2), "constraint"),
            ("edge", Some(3), "import"),
            ("edge", Some(4), "bind"),
        ]
    );
    drop(db);
    let file = reader(&path)?;
    let dry = DiskImport::new(&file, b)?;
    assert_eq!(dry.preview_batch("x", 1, &nodes, &edges, b)?, expected);
    let valid = dry.preview_batch("x", 1, &nodes[4..], &edges[..1], b)?;
    assert_eq!((valid.status, valid.inserted), (Ready, 2));
    let retry = dry.preview_batch("x", 1, &[], &edges[..1], b)?;
    assert_eq!(retry.status, Rejected);
    assert_eq!(retry.rejections[0].error.message, "missing endpoint");
    Ok(())
}

#[test]
fn replay_uses_durable_receipts_not_current_values_or_provisional_rows() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("journal.pavo");
    let db = create(&path)?;
    let b = &Budget::default();
    let nodes = [node(1), node(2)];
    let mut old = edge(1, 2);
    old.properties.insert("weight".into(), json!(0.0));
    let edges = [old];
    let source = "北:🦚";
    assert_eq!(
        db.import_batch(source, 1, &nodes, &edges, Commit, b)?
            .status,
        Committed
    );
    let mut newer = node(1);
    newer.properties.insert("note".into(), json!("updated"));
    let mut minus = edge(1, 2);
    minus.properties.insert("weight".into(), json!(-0.0));
    let corrected = [newer];
    let weights = [minus];
    assert_eq!(
        db.import_batch(source, 2, &corrected, &weights, Commit, b)?
            .updated,
        2
    );
    assert_eq!(
        db.import_batch("other", 1, &nodes, &[], Commit, b)?
            .unchanged,
        2
    );
    drop(db);
    let original = fs::read(&path).unwrap();
    let file = reader(&path)?;
    let dry = DiskImport::new(&file, b)?;
    assert_eq!(dry.import_position(source, b)?, 2);
    assert_eq!(dry.import_position("other", b)?, 1);
    assert_eq!(dry.import_position("unused", b)?, 0);
    assert!(dry.import_position(" ", b).is_err());
    let replay = dry.preview_batch(source, 1, &nodes, &edges, b)?;
    assert_eq!(
        (replay.status, replay.position, replay.inserted),
        (Duplicate, 2, 0)
    );
    let reuse = dry.preview_batch(source, 1, &nodes, &[], b)?;
    assert_eq!(reuse.status, Rejected);
    assert_eq!(reuse.rejections[0].row, None);
    let no_op = dry.preview_batch(source, 3, &corrected, &weights, b)?;
    assert_eq!(
        (no_op.status, no_op.unchanged, no_op.position),
        (Ready, 2, 2)
    );
    let mut clear = node(1);
    clear.properties.insert("note".into(), json!(null));
    let rejected = dry.preview_batch(source, 3, &[clear, node(3)], &edges, b)?;
    assert_eq!(
        (rejected.status, rejected.position, rejected.inserted),
        (Rejected, 2, 0)
    );
    assert_eq!(rejected.rejections.len(), 2);
    assert!(
        rejected
            .rejections
            .iter()
            .all(|r| r.error.message.contains("corrections"))
    );
    assert_eq!(dry.import_position(source, b)?, 2);
    drop(file);
    assert_eq!(fs::read(&path).unwrap(), original);
    Ok(())
}

#[test]
fn combined_batch_limits_tail_failure_and_cancellation_do_not_change_file() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("bounds.pavo");
    let db = create(&path)?;
    db.session()
        .bulk_insert([node(0)], [], &Budget::default())?;
    let nodes = (1..=4096).map(node).collect::<Vec<_>>();
    let edges = [edge(0, 1)];
    let resident = |n| db.import_batch("x", 1, &nodes[..n], &edges, Preview, &Budget::default());
    let cases = [resident(4094)?, resident(4095)?, resident(4096)?];
    drop(db);
    let original = fs::read(&path).unwrap();
    let file = reader(&path)?;
    let cancelled = Budget::default();
    cancelled.cancel();
    assert!(matches!(DiskImport::new(&file, &cancelled), Err(e) if e.stage == "cancelled"));
    assert!(matches!(DiskImport::new(&file, &Budget::new(0, 1000)), Err(e) if e.stage == "budget"));
    let dry = DiskImport::new(&file, &Budget::default())?;
    for bad in [Budget::new(0, 1 << 20), Budget::new(1 << 20, 1)] {
        assert_eq!(
            dry.preview_batch("x", 1, &nodes[..1], &[], &bad)
                .unwrap_err()
                .stage,
            "budget"
        );
    }
    assert_eq!(
        dry.preview_batch("x", 1, &nodes, &[], &cancelled)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    let b = &Budget::default();
    assert_eq!(dry.preview_batch("x", 1, &nodes[..1], &[], b)?.inserted, 1);
    for (n, expected) in (4094..=4096).zip(cases) {
        let r = dry.preview_batch("x", 1, &nodes[..n], &edges, &Budget::default())?;
        assert_eq!(r, expected);
        assert_eq!(r.inserted, if n == 4096 { 0 } else { n + 1 });
    }
    let mut bad = nodes;
    bad[4095] = node(1);
    let r = dry.preview_batch("x", 1, &bad, &[], b)?;
    assert_eq!((r.status, r.rejections[0].row), (Rejected, Some(4096)));
    assert_eq!(dry.import_position("x", b)?, 0);
    drop(file);
    assert_eq!(fs::read(&path).unwrap(), original);
    Ok(())
}

#[test]
fn audited_snapshot_skips_unrelated_payload_and_coalesces_shared_endpoints() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("star.pavo");
    let db = create(&path)?;
    let mut wide = node(999);
    wide.properties
        .insert("note".into(), json!("x".repeat(1 << 20)));
    let star: Vec<_> = (1..=128).map(|n| edge(0, n)).collect();
    db.session().bulk_insert(
        (0..=128).map(node).chain([wide]),
        star.clone(),
        &Budget::default(),
    )?;
    drop(db);
    let file = reader(&path)?;
    let dry = DiskImport::new(&file, &Budget::default())?;
    // Enough for one full outgoing pass, but not repeated walks of the
    // shared source or materialization of the unreferenced 1 MiB node.
    let budget = || Budget::new(10_000, 768 * 1024);
    let r = dry.preview_batch("x", 1, &[], &star, &budget())?;
    assert_eq!((r.status, r.unchanged), (Ready, 128));
    assert_eq!(
        dry.preview_batch("x", 1, &[node(999)], &[], &budget())
            .unwrap_err()
            .stage,
        "budget"
    );
    assert_eq!(dry.import_position("x", &budget())?, 0);
    Ok(())
}

#[test]
fn constraints_and_reserved_sources_fail_closed() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("constraints.pavo");
    let db = create(&path)?;
    let b = &Budget::default();
    db.session().execute(
        "CREATE NODE TABLE U(id INT64 PRIMARY KEY, code STRING, UNIQUE(code))",
        Params::new(),
    )?;
    let unique = BulkNode {
        label: "U",
        properties: Params::from_iter([("id".into(), json!(1)), ("code".into(), json!("a"))]),
    };
    drop(db);
    {
        let file = reader(&path)?;
        let dry = DiskImport::new(&file, b)?;
        let r = dry.preview_batch("x", 1, &[node(1), unique], &[], b)?;
        assert_eq!((r.status, r.rejections[0].row), (Rejected, Some(2)));
        assert!(r.rejections[0].error.message.contains("UNIQUE"));
        assert_eq!(dry.preview_batch("x", 1, &[node(1)], &[], b)?.status, Ready);
        let reserved = BulkNode {
            label: "PavoImportV1",
            ..node(1)
        };
        let r = dry.preview_batch("x", 1, &[reserved], &[], b)?;
        assert_eq!(r.rejections[0].error.message, "reserved import table");
    }
    for name in ["PavoImportV1", "PavoKnowledgeMeta", "PavoKnowledgeCommit"] {
        Database::open_existing(&path)?.session().execute(
            &format!("CREATE NODE TABLE {name}(id INT64 PRIMARY KEY)"),
            Params::new(),
        )?;
        if name == "PavoImportV1" {
            let file = reader(&path)?;
            let dry = DiskImport::new(&file, b)?;
            assert!(
                dry.import_position("x", b)
                    .unwrap_err()
                    .message
                    .contains("not an import journal")
            );
        }
    }
    let file = reader(&path)?;
    let dry = DiskImport::new(&file, b)?;
    assert!(
        dry.import_position("x", b)
            .unwrap_err()
            .message
            .contains("knowledge")
    );
    Ok(())
}

#[test]
fn isolated_pairs_and_invalid_labels_skip_unrelated_hub_payloads() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("pairs.pavo");
    let db = create(&path)?;
    let b = Budget::default();
    let mut wide = node(8);
    wide.properties
        .insert("note".into(), json!("x".repeat(1 << 20)));
    let mut target = node(4);
    target
        .properties
        .insert("note".into(), json!("y".repeat(64 * 1024)));
    let other = |a, b| BulkEdge {
        label: "F",
        ..edge(a, b)
    };
    // Both a matching source and a matching destination have an unrelated
    // neighbor whose payload alone exceeds the entire preview budget.
    db.session().bulk_insert(
        [node(1), node(2), node(3), target, wide, text("A")],
        [
            edge(1, 8),
            edge(8, 2),
            edge(1, 2),
            edge(8, 3),
            edge(8, 4),
            edge(1, 4),
            edge(3, 3),
            edge(3, 3),
            other(3, 3),
            other(3, 3),
        ],
        &b,
    )?;
    let input = [
        edge(1, 2),
        BulkEdge {
            label: "Absent",
            ..edge(1, 2)
        },
        BulkEdge {
            source: ("W", json!("A")),
            ..edge(1, 2)
        },
        BulkEdge {
            source: ("W", json!("missing")),
            ..edge(1, 2)
        },
        BulkEdge {
            label: "V",
            ..edge(8, 2)
        },
    ];
    let expected = db.import_batch("p", 1, &[], &input, Preview, &b)?;
    assert_eq!(expected.rejections.len(), 4);
    let mixed = [other(1, 4), edge(1, 4)];
    let ready = db.import_batch("p", 1, &[], &mixed, Preview, &b)?;
    assert_eq!(
        (ready.status, ready.inserted, ready.unchanged),
        (Ready, 1, 1)
    );
    let parallel = [other(3, 3), edge(3, 3)];
    let rejected = db.import_batch("p", 1, &[], &parallel, Preview, &b)?;
    assert_eq!(rejected.rejections.len(), 2);
    drop(db);
    let f = reader(&path)?;
    let dry = DiskImport::new(&f, &b)?;
    let small = || Budget::new(128, 64 * 1024);
    assert_eq!(dry.preview_batch("p", 1, &[], &input, &small())?, expected);
    // Reading and retaining node 4 and checking one intersecting edge
    // charge its payload three times. A second cursor would charge it again.
    let once = Budget::new(128, 224 * 1024);
    assert_eq!(dry.preview_batch("p", 1, &[], &mixed, &once)?, ready);
    assert_eq!(
        dry.preview_batch("p", 1, &[], &parallel, &small())?,
        rejected
    );
    let hit = dry.preview_batch("p", 1, &[], &[edge(1, 2)], &small())?;
    assert_eq!((hit.status, hit.unchanged), (Ready, 1));
    let miss = dry.preview_batch("p", 1, &[], &[edge(1, 3)], &small())?;
    assert_eq!((miss.status, miss.inserted), (Ready, 1));
    Ok(())
}

#[test]
fn projected_matches_preserve_counts_and_row_order_across_rotations() -> Result<()> {
    let dir = Temp::new();
    let path = dir.0.join("disk.pavo");
    let copy = dir.0.join("resident.pavo");
    let db = create(&path)?;
    let other = |a, b| BulkEdge {
        label: "F",
        ..edge(a, b)
    };
    db.session().bulk_insert(
        [node(i64::MIN), node(0), node(1), node(i64::MAX), text("0")],
        [edge(1, 0), edge(0, 1), other(0, 1), edge(0, 1)],
        &Budget::default(),
    )?;
    let receipt = db.import_batch("a", 1, &[node(0)], &[], Commit, &Budget::default())?;
    assert_eq!(receipt.status, Committed);
    drop(db);
    let original = fs::read(&path).unwrap();
    fs::copy(&path, &copy).unwrap();
    let resident = Database::open_existing(&copy)?;
    let file = reader(&path)?;
    let dry = DiskImport::new(&file, &Budget::default())?;
    for (source, pos) in [("a", 1), ("b", 0)] {
        let check = |nodes: &[BulkNode], edges: &[BulkEdge]| -> Result<_> {
            let b = &Budget::default();
            let expected = resident.import_batch(source, pos + 1, nodes, edges, Preview, b)?;
            let got = dry.preview_batch(source, pos + 1, nodes, edges, &Budget::default())?;
            assert_eq!(got, expected, "{source} {nodes:?} {edges:?}");
            assert_eq!((got.position, got.updated), (pos, 0));
            assert_eq!(resident.import_position(source)?, pos);
            assert_eq!(dry.import_position(source, &Budget::default())?, pos);
            Ok(got)
        };
        // Old pairs are isolated, share a source, or share a target.
        for extra in [
            vec![],
            vec![edge(1, i64::MIN), edge(1, i64::MAX)],
            vec![edge(i64::MIN, 0), edge(i64::MAX, 0)],
        ] {
            let mut nodes = [node(0), text("0"), node(7), text("7")];
            let to_text = BulkEdge {
                target: ("W", json!("7")),
                ..edge(7, 7)
            };
            let mut edges = vec![
                edge(1, 0),
                other(1, 0),
                edge(0, 7),
                edge(7, 0),
                edge(7, 7),
                to_text,
            ];
            edges.extend(extra);
            let n = edges.len();
            for _ in 0..n {
                // Only V(0), W("0") and E(1 -> 0) already exist.
                let ready = check(&nodes, &edges)?;
                assert_eq!(
                    (ready.status, ready.inserted, ready.unchanged),
                    (Ready, n + 1, 3)
                );
                let mut bad = nodes.to_vec();
                bad.push(nodes[0].clone());
                let mistyped = BulkEdge {
                    target: ("W", json!(0)),
                    ..edge(1, 0)
                };
                let mut tail = edges.clone();
                tail.extend([edges[0].clone(), edge(0, 1), mistyped]);
                let report = check(&bad, &tail)?;
                assert_eq!(
                    (report.status, report.inserted, report.unchanged),
                    (Rejected, 0, 0)
                );
                let rows: Vec<_> = report.rejections.iter().map(|r| (r.group, r.row)).collect();
                assert_eq!(
                    rows,
                    [
                        ("node", Some(5)),
                        ("edge", Some(n + 1)),
                        ("edge", Some(n + 2)),
                        ("edge", Some(n + 3)),
                    ]
                );
                nodes.rotate_left(1);
                edges.rotate_left(1);
            }
        }
    }
    drop(file);
    assert_eq!(fs::read(&path).unwrap(), original);
    Ok(())
}
