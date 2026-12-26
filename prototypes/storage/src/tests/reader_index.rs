use super::RecordReader;
use crate::{Store, tests::Fixture};
use pavodb_contracts::{
    Budget,
    Direction::{self, Both, In, Out},
    Field, Props, Result, Schema, json,
};

const TEXT: &str = "0\0方向";
fn fixture(reverse: bool) -> Result<Fixture> {
    let file = Fixture::new();
    let store = Store::create_new(&file.0)?;
    let mut tx = store.begin()?;
    let graph = tx.graph();
    for (name, ty) in [("A", "STRING"), ("B", "STRING"), ("I", "INT64")] {
        graph.create_table(
            Schema {
                constraints: Default::default(),
                name: name.into(),
                primary_key: Some("k".into()),
                fields: vec![Field {
                    name: "k".into(),
                    ty: ty.into(),
                }],
                endpoints: vec![],
            },
            false,
        )?;
    }
    graph.create_table(
        Schema {
            constraints: Default::default(),
            name: "E".into(),
            primary_key: None,
            fields: vec![],
            endpoints: vec![("A".into(), "A".into())],
        },
        false,
    )?;
    for (label, key) in [
        ("A", json!(if reverse { "0" } else { TEXT })),
        ("A", json!(if reverse { TEXT } else { "0" })),
        ("B", json!(TEXT)),
        ("I", json!(i64::MIN)),
    ] {
        graph.insert_node_id(label, Props::from_iter([("k".into(), key)]))?;
    }
    for (src, dst) in [(2, 1), (1, 1), (1, 2), (2, 2), (1, 2)] {
        let (a, b) = if reverse { (dst, src) } else { (src, dst) };
        graph.insert_edge_id("E", a, b, Props::new())?;
    }
    tx.commit()?;
    Ok(file)
}

fn edges(reader: &RecordReader, node: u64, dir: Direction, after: u64) -> Result<Vec<u64>> {
    reader
        .adjacent_edges(node, dir, after, &Budget::default())?
        .map(|row| Ok(row?["_id"].as_u64().unwrap()))
        .collect()
}

#[test]
fn typed_seek_and_merged_ranges_agree_with_unindexed_scans() -> Result<()> {
    let file = fixture(false)?;
    let mut reader = RecordReader::open(&file.0)?;
    assert_eq!(reader.catalogue().tables.len(), 4);
    assert!(reader.catalogue().nodes.is_empty());
    let budget = Budget::default();
    for indexed in [true, false] {
        if !indexed {
            reader.indexes = None;
        }
        assert_eq!(reader.has_indexes(), indexed);
        for (label, key, want) in [
            ("A", json!(TEXT), Some(1)),
            ("A", json!("0"), Some(2)),
            ("B", json!(TEXT), Some(3)),
            ("I", json!(i64::MIN), Some(4)),
            ("I", json!("0"), None),
            ("I", json!(0.0), None),
            ("I", json!(u64::MAX), None),
            ("A", json!(0), None),
            ("B", json!("0"), None),
            ("A", json!(null), None),
            ("E", json!(0), None),
            ("missing", json!(0), None),
        ] {
            assert_eq!(
                reader
                    .get_by_primary_key(label, &key, &budget)?
                    .map(|row| row["_id"].as_u64().unwrap()),
                want
            );
        }
        assert_eq!(edges(&reader, 1, Out, 0)?, [6, 7, 9]);
        assert_eq!(edges(&reader, 1, In, 0)?, [5, 6]);
        assert_eq!(edges(&reader, 1, Both, 0)?, [5, 6, 7, 9]);
        assert_eq!(edges(&reader, 1, Both, 6)?, [7, 9]);
        assert_eq!(edges(&reader, 2, Both, 0)?, [5, 7, 8, 9]);
        assert!(edges(&reader, 1, Both, u64::MAX)?.is_empty());
        assert!(edges(&reader, u64::MAX, Both, 0)?.is_empty());
    }
    Ok(())
}

#[test]
fn seeks_bound_work_and_stop_on_first_error() -> Result<()> {
    let file = fixture(false)?;
    let mut reader = RecordReader::open(&file.0)?;
    // Index + node cost two steps; scanning through the fourth node would fail.
    let seek =
        |r: &RecordReader| r.get_by_primary_key("I", &json!(i64::MIN), &Budget::new(2, 1024));
    assert!(seek(&reader)?.is_some());
    assert_eq!(
        reader
            .get_by_primary_key("A", &json!("absent"), &Budget::new(100, 1))
            .unwrap_err()
            .stage,
        "budget"
    );
    // A miss still has to pay the range setup cost.
    assert!(
        matches!(reader.adjacent_edges(404, In, 0, &Budget::new(0, 1024)),
        Err(e) if e.stage == "budget")
    );
    // Opening the range, one edge and its two endpoints fit, but a second edge does not.
    let budget = Budget::new(4, 1024);
    let mut iter = reader.adjacent_edges(1, Both, 0, &budget)?;
    assert_eq!(iter.next().unwrap()?["_id"], 5);
    assert_eq!(iter.next().unwrap().unwrap_err().stage, "budget");
    assert!(iter.next().is_none());
    drop(iter);
    for indexed in [true, false] {
        if !indexed {
            reader.indexes = None;
        }
        let budget = Budget::default();
        let mut stream = reader.adjacent_edges(1, Out, 0, &budget)?;
        budget.cancel();
        assert_eq!(stream.next().unwrap().unwrap_err().stage, "cancelled");
        assert!(stream.next().is_none());
        assert_eq!(
            reader
                .get_by_primary_key("A", &json!("0"), &budget)
                .unwrap_err()
                .stage,
            "cancelled"
        );
    }
    assert_eq!(seek(&reader).unwrap_err().stage, "budget");
    Ok(())
}

#[test]
fn hits_must_agree_with_records_and_actual_endpoints() -> Result<()> {
    let file = fixture(false)?;
    let other = fixture(true)?;
    let mut reader = RecordReader::open(&file.0)?;
    let mut bad = RecordReader::open(&other.0)?;
    // Inject mismatched index tables without corrupting any on-disk bytes.
    reader.indexes = bad.indexes.take();
    let budget = Budget::default();
    assert_eq!(
        reader
            .get_by_primary_key("A", &json!(TEXT), &budget)
            .unwrap_err()
            .stage,
        "storage"
    );
    for direction in [Both, Out, In] {
        assert_eq!(
            edges(&reader, 1, direction, 0).unwrap_err().stage,
            "storage"
        );
    }
    drop(reader);
    Ok(())
}

#[test]
fn detached_deletes_and_reused_keys_update_seeks_after_reopen() -> Result<()> {
    let file = fixture(false)?;
    let mut tx = Store::open_existing(&file.0)?.begin()?;
    tx.graph().delete(1, true)?;
    let id = tx
        .graph()
        .insert_node_id("A", Props::from_iter([("k".into(), json!(TEXT))]))?;
    tx.commit()?;
    let reader = RecordReader::open(&file.0)?;
    assert!(reader.has_indexes());
    assert_eq!(
        reader
            .get_by_primary_key("A", &json!(TEXT), &Budget::default())?
            .unwrap()["_id"],
        id
    );
    assert!(edges(&reader, 1, Both, 0)?.is_empty());
    assert_eq!(edges(&reader, 2, Both, 0)?, [8]);
    Ok(())
}

#[test]
fn checked_neighbors_preserve_direction_and_reuse_validated_records() -> Result<()> {
    let file = fixture(false)?;
    let mut tx = Store::open_existing(&file.0)?.begin()?;
    tx.graph().create_table(
        Schema {
            constraints: Default::default(),
            name: "AB".into(),
            primary_key: None,
            fields: vec![],
            endpoints: vec![("A".into(), "B".into())],
        },
        false,
    )?;
    tx.graph().insert_edge_id("AB", 1, 3, Props::new())?;
    tx.graph().insert_edge_id("AB", 2, 3, Props::new())?;
    tx.commit()?;
    let mut reader = RecordReader::open(&file.0)?;
    // Two incoming edges from different labels than the anchor. Only one
    // start-node check is needed, and no duplicate lookup of either neighbor.
    let budget = Budget::new(1 + 1 + 2 * 2, 2048);
    let rows = reader
        .checked_neighbors(3, In, 0, &budget)?
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1["_id"], 1);
    assert_eq!(rows[1].1["_id"], 2);
    assert!(budget.tick(1).is_err());
    for indexed in [true, false] {
        if !indexed {
            reader.indexes = None;
        }
        let budget = Budget::default();
        let ids = |id, dir, after| -> Result<Vec<(u64, u64)>> {
            reader
                .checked_neighbors(id, dir, after, &budget)?
                .map(|row| {
                    let (edge, other) = row?;
                    Ok((
                        edge["_id"].as_u64().unwrap(),
                        other["_id"].as_u64().unwrap(),
                    ))
                })
                .collect()
        };
        assert_eq!(ids(1, Both, 0)?, [(5, 2), (6, 1), (7, 2), (9, 2), (10, 3)]);
        assert_eq!(ids(1, Out, 9)?, [(10, 3)]);
        assert_eq!(ids(3, In, 10)?, [(11, 2)]);
        assert!(ids(3, Out, 0)?.is_empty());
    }
    Ok(())
}

#[test]
fn counts_follow_real_legacy_scans_including_filtered_records() -> Result<()> {
    let file = fixture(false)?;
    let mut reader = RecordReader::open(&file.0)?;
    for indexed in [true, false] {
        if !indexed {
            reader.indexes = None;
        }
        let b = Budget::default();
        let counts = crate::ReadCounts::default();
        let access = reader.access(&b, Some(&counts));
        assert!(access.get_by_primary_key("I", &json!("no"))?.is_none());
        assert_eq!(counts.totals(), (0, 0, 0));
        assert!(access.get_by_primary_key("I", &json!(9))?.is_none());
        assert_eq!(counts.totals(), if indexed { (1, 0, 0) } else { (4, 4, 0) });
        let hops = crate::ReadCounts::default();
        let edges = reader
            .access(&b, Some(&hops))
            .checked_neighbors(1, Out, 0)?
            .map(|entry| Ok(entry?.0["_id"].as_u64().unwrap()))
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(edges, [6, 7, 9]);
        assert_eq!(hops.totals(), if indexed { (3, 4, 3) } else { (5, 6, 5) });
        let both = crate::ReadCounts::default();
        let merged = reader
            .access(&b, Some(&both))
            .checked_neighbors(1, Both, 0)?
            .map(|entry| Ok(entry?.0["_id"].as_u64().unwrap()))
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(merged, [5, 6, 7, 9]);
        assert_eq!(both.totals(), if indexed { (5, 5, 4) } else { (5, 6, 5) });
        assert_eq!(counts.totals(), if indexed { (1, 0, 0) } else { (4, 4, 0) });
    }
    Ok(())
}

#[test]
fn pair_intersection_checks_direction_loops_limits_and_continuation() -> Result<()> {
    let file = fixture(false)?;
    let mut r = RecordReader::open(&file.0)?;
    let b = Budget::default();
    let ids = |start, end, after| {
        r.edges_between(start, end, after, &b)?
            .map(|row| Ok(row?["_id"].as_u64().unwrap()))
            .collect::<Result<Vec<_>>>()
    };
    assert_eq!(ids(1, 2, 0)?, [7, 9]);
    assert_eq!(ids(1, 2, 7)?, [9]);
    assert_eq!(ids(2, 1, 0)?, [5]);
    assert_eq!(ids(2, 2, 0)?, [8]);
    assert_eq!(ids(1, 1, 0)?, [6]);
    assert!(ids(1, 1, 6)?.is_empty());
    assert!(ids(1, 2, u64::MAX)?.is_empty());
    assert!(ids(1, 4, 0)?.is_empty());
    let small = Budget::new(1, usize::MAX);
    let mut cursor = r.edges_between(1, 2, 0, &small)?;
    assert_eq!(cursor.next().unwrap().unwrap_err().stage, "budget");
    assert!(cursor.next().is_none());
    drop(cursor);
    let mut cursor = r.edges_between(1, 2, 0, &b)?;
    cursor.next().unwrap()?;
    b.cancel();
    assert_eq!(cursor.next().unwrap().unwrap_err().stage, "cancelled");
    assert!(cursor.next().is_none());
    drop(cursor);
    r.indexes = None;
    assert!(r.edges_between(1, 2, 0, &Budget::default()).is_err());
    Ok(())
}
