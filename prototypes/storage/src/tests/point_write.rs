use super::*;
use crate::{RecordKind, Store, tests::Fixture};
use pavodb_contracts::{Direction, Props, Schema, json};
use redb::{TableDefinition, TableHandle};
use std::fs;
use std::process::{self, Command};

#[path = "point_io.rs"]
mod point_io;

fn seed(path: &Path, constrained: bool) -> Result<()> {
    let mut tx = Store::create_new(path)?.begin()?;
    let g = tx.graph();
    let mut node: Schema = serde_json::from_value(json!({
        "name":"V","fields":[{"name":"id","ty":"STRING"},{"name":"score","ty":"INT64"},
        {"name":"label","ty":"STRING"},{"name":"ready","ty":"BOOLEAN"}],
        "primary_key":"id","endpoints":[]
    }))
    .unwrap();
    if constrained {
        node.constraints.unique.push(vec!["score".into()]);
    }
    g.create_table(node, false)?;
    g.create_table(
        serde_json::from_value(json!({
            "name":"E", "fields":[], "primary_key":null, "endpoints":[["V","V"]]
        }))
        .unwrap(),
        false,
    )?;
    for (key, value) in [("根", json!(10)), ("b", json!(20)), ("x", Value::Null)] {
        g.insert_node_id(
            "V",
            Props::from_iter([
                ("id".into(), json!(key)),
                ("score".into(), value),
                ("label".into(), json!("Y")),
                ("ready".into(), json!(true)),
            ]),
        )?;
    }
    for (src, dst) in [(1, 2), (1, 2), (1, 1), (2, 1)] {
        g.insert_edge_id("E", src, dst, Props::new())?;
    }
    tx.commit()
}

fn fixture() -> Result<Fixture> {
    let f = Fixture::new();
    seed(&f.0, false)?;
    indexes(&f, "label")?;
    Ok(f)
}

fn indexes(f: &Fixture, field: &str) -> Result<()> {
    RecordReader::replace_property_indexes(
        &f.0,
        StoreOptions::default(),
        &[("V", field)],
        &Budget::default(),
    )
}

fn edit(f: &Fixture, change: impl FnOnce(&WriteTransaction) -> Result<()>) -> Result<()> {
    let db = disk::open_maintenance(&f.0)?;
    let tx = db.begin_write().map_err(storage)?;
    change(&tx)?;
    tx.commit().map_err(storage)
}

fn score(reader: &RecordReader, key: &str) -> Result<i64> {
    Ok(reader
        .get_by_primary_key("V", &json!(key), &Budget::default())?
        .unwrap()["score"]
        .as_i64()
        .unwrap())
}

fn reopen(path: &Path, expected: i64) -> Result<()> {
    let budget = Budget::default();
    let store = Store::open_read_only(path)?;
    let graph = store.snapshot()?;
    assert_eq!(graph.lookup("V", &json!("b")).unwrap()["score"], expected);
    assert_eq!(graph.neighbors(1, Direction::Both).count(), 4);
    drop(store);
    let reader = RecordReader::open(path)?;
    assert_eq!(score(&reader, "b")?, expected);
    assert_eq!(
        reader
            .scan(RecordKind::Edge, 0, &budget)?
            .collect::<Result<Vec<_>>>()?
            .len(),
        4
    );
    reader.verify_indexes(&budget)
}

#[test]
fn pinned_cursors_and_indexed_properties_span_commits_and_full_reopen() -> Result<()> {
    let f = fixture()?;
    let b = Budget::default();
    let writer = PointWriter::open(&f.0, &b)?;
    assert!(PointWriter::open(&f.0, &b).is_err());
    assert!(RecordReader::open(&f.0).is_err());
    assert!(Store::open_existing(&f.0).is_err());
    let pinned = writer.snapshot()?;
    let mut cursor = pinned.checked_neighbors(1, Direction::Out, 0, &b)?;
    assert_eq!(cursor.next().unwrap()?.1["score"], 20);
    let old_info = pinned.info();
    let changed = std::thread::scope(|scope| {
        scope
            .spawn(|| writer.set_i64("V", &json!("b"), "score", 21, &b))
            .join()
            .unwrap()
    })?;
    assert_eq!(changed.changed_records, 1);
    assert!(changed.encoded_bytes > 0);
    assert_eq!(score(&*writer.snapshot()?, "b")?, 21);
    assert_eq!(
        writer.set_i64("V", &json!("b"), "score", 21, &b)?,
        CommitStats::default()
    );
    writer.set_i64("V", &json!("b"), "score", -9, &b)?;
    assert_eq!(score(&pinned, "b")?, 20);
    assert_eq!(cursor.next().unwrap()?.1["score"], 20);
    assert_eq!(cursor.next().unwrap()?.1["score"], 10);
    assert!(cursor.next().is_none());
    drop(cursor);
    let current = writer.snapshot()?;
    assert_eq!(old_info, current.info());
    assert!(std::ptr::eq(pinned.catalogue(), current.catalogue()));
    assert!(!Arc::ptr_eq(&pinned.version, &current.version));
    assert_eq!(
        current
            .checked_neighbors(1, Direction::Out, 4, &b)?
            .next()
            .unwrap()?
            .1["score"],
        -9
    );
    let rows = current
        .seek_property("V", "label", &json!("Y"), 1, &b)?
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(rows[0]["score"], -9);
    assert_eq!(rows.len(), 2);
    current.verify_indexes(&b)?;
    pinned.verify_indexes(&b)?;
    drop((pinned, current));
    drop(writer);
    reopen(&f.0, -9)?;
    let mut ordinary = Store::open_existing(&f.0)?.begin()?;
    ordinary.graph().update(2, "score", json!(33))?;
    ordinary.commit()?;
    reopen(&f.0, 33)
}

#[test]
fn invalid_target_types_constraints_and_unavailable_keys_fail_closed() -> Result<()> {
    let f = fixture()?;
    let b = Budget::default();
    let writer = PointWriter::open(&f.0, &b)?;
    for (label, key, field, value) in [
        ("V", json!("b"), "id", 1),
        ("V", json!("b"), "_id", 1),
        ("V", json!("b"), "absent", 1),
        ("V", json!("b"), "label", 1),
        ("V", json!("b"), "ready", 1),
        ("E", json!("b"), "score", 1),
        ("missing", json!("b"), "score", 20),
        ("V", json!("x"), "score", 20),
        ("V", json!("missing"), "score", 20),
        ("V", json!(2), "score", 20),
        ("V", json!("b"), "score", 100),
    ] {
        assert!(writer.set_i64(label, &key, field, value, &b).is_err());
    }
    drop(writer);
    indexes(&f, "score")?;
    let writer = PointWriter::open(&f.0, &b)?;
    assert_eq!(
        writer
            .set_i64("V", &json!("b"), "score", 21, &b)
            .unwrap_err()
            .stage,
        "unsupported"
    );
    drop(writer);
    reopen(&f.0, 20)?;
    let f = Fixture::new();
    seed(&f.0, true)?;
    assert!(matches!(PointWriter::open(&f.0, &b), Err(e) if e.stage == "unsupported"));
    reopen(&f.0, 20)
}

#[test]
fn budget_after_staging_aborts_without_publishing_or_blocking_the_next_writer() -> Result<()> {
    let f = fixture()?;
    let cancelled = Budget::default();
    cancelled.cancel();
    assert!(matches!(PointWriter::open(&f.0, &cancelled), Err(e) if e.stage == "cancelled"));
    assert!(
        matches!(PointWriter::open(&f.0, &Budget::new(5, 8192)), Err(e) if e.stage == "budget")
    );
    let options = StoreOptions::new(10)?;
    assert!(PointWriter::open_with_options(&f.0, options, &Budget::default()).is_err());
    let writer = PointWriter::open(&f.0, &Budget::default())?;
    let update = |b: &Budget| writer.set_i64("V", &json!("b"), "score", 21, b);
    assert_eq!(update(&cancelled).unwrap_err().stage, "cancelled");
    assert_eq!(update(&Budget::new(100, 1)).unwrap_err().stage, "budget");
    // Field check, key lookup, row decode and staging succeed. The final
    // pre-commit work charge fails after redb has received a replacement.
    assert_eq!(update(&Budget::new(4, 8192)).unwrap_err().stage, "budget");
    assert_eq!(score(&*writer.snapshot()?, "b")?, 20);
    assert_eq!(update(&Budget::default())?.changed_records, 1);
    drop(writer);
    reopen(&f.0, 21)
}

#[test]
fn exclusive_lease_and_lost_ack_pin_old_reads_but_seal_new_ones() -> Result<()> {
    let f = fixture()?;
    let b = Budget::default();
    let writer = PointWriter::open(&f.0, &b)?;
    let old = writer.snapshot()?;
    let lease = writer.writer.lock().unwrap();
    let (tx, _) = writer
        .stage("V", "score", std::iter::once((&json!("b"), 21)), &b)?
        .unwrap();
    let err = publish_after_commit(&writer.current, || {
        tx.commit().map_err(storage)?;
        std::thread::scope(|scope| {
            scope
                .spawn(|| -> Result<()> {
                    assert_eq!(
                        writer
                            .set_i64("V", &json!("b"), "score", 22, &b)
                            .unwrap_err()
                            .stage,
                        "transaction"
                    );
                    assert!(writer.current.try_read().is_ok());
                    assert_eq!(score(&*writer.snapshot()?, "b")?, 20);
                    Ok(())
                })
                .join()
                .unwrap()
        })?;
        Err(storage("injected lost acknowledgment"))
    })
    .unwrap_err();
    assert!(err.message.contains("commit outcome uncertain"));
    drop(lease);
    assert!(writer.snapshot().is_err());
    assert!(writer.set_i64("V", &json!("b"), "score", 22, &b).is_err());
    assert_eq!(score(&old, "b")?, 20);
    drop(old);
    drop(writer);
    reopen(&f.0, 21)
}

#[test]
fn corrupt_committed_page_cannot_be_promoted_to_a_writable_open() -> Result<()> {
    let f = Fixture::new();
    seed(&f.0, false)?;
    let mut raw = fs::read(&f.0).unwrap();
    // Change one scalar in the only committed node page. The JSON and its
    // encoded length remain valid. Only the storage checksum can detect it.
    let needle = br#""score":20"#;
    let offsets = raw
        .windows(needle.len())
        .enumerate()
        .filter_map(|(i, s)| (s == needle).then_some(i))
        .collect::<Vec<_>>();
    assert_eq!(offsets.len(), 1);
    raw[offsets[0] + needle.len() - 1] = b'1';
    fs::write(&f.0, &raw).unwrap();
    let modified = fs::metadata(&f.0).unwrap().modified().ok();
    assert!(RecordReader::open(&f.0).is_err());
    let budget = Budget::default();
    assert!(PointWriter::open(&f.0, &budget).is_err());
    assert!(fs::read(&f.0).unwrap() == raw);
    assert!(PointWriter::open_profiled(&f.0, StoreOptions::default(), &budget).is_err());
    assert!(fs::read(&f.0).unwrap() == raw);
    assert_eq!(fs::metadata(&f.0).unwrap().modified().ok(), modified);
    Ok(())
}

#[test]
fn unindexed_v2_rejected_without_writing_until_explicit_rebuild() -> Result<()> {
    let f = Fixture::new();
    seed(&f.0, false)?;
    edit(&f, |tx| {
        // Reproduce a v2 file that has never had any derived tables.
        let mut meta = tx.open_table(records::META).map_err(storage)?;
        let mut raw = meta
            .get(records::KEY)
            .map_err(storage)?
            .unwrap()
            .value()
            .to_vec();
        assert_eq!(raw.pop(), Some(b'\n'));
        meta.insert(records::KEY, raw.as_slice()).map_err(storage)?;
        drop(meta);
        let indexes: Vec<_> = tx
            .list_tables()
            .map_err(storage)?
            .filter(|table| table.name().starts_with("ix1_"))
            .collect();
        assert_eq!(indexes.len(), 4);
        for table in indexes {
            assert!(tx.delete_table(table).map_err(storage)?);
        }
        Ok(())
    })?;
    let budget = Budget::default();
    let options = StoreOptions::default();
    let before = fs::read(&f.0).unwrap();
    let modified = fs::metadata(&f.0).unwrap().modified().ok();
    assert!(!RecordReader::open(&f.0)?.has_indexes());
    for error in [
        PointWriter::open(&f.0, &budget).err(),
        PointWriter::open_with_options(&f.0, options, &budget).err(),
        PointWriter::open_profiled(&f.0, options, &budget).err(),
    ] {
        let error = error.expect("accepted a v2 file without indexes");
        assert_eq!(error.stage, "storage");
        assert!(error.message.contains("requires current v2 indexes"));
    }
    assert!(fs::read(&f.0).unwrap() == before);
    assert_eq!(fs::metadata(&f.0).unwrap().modified().ok(), modified);
    RecordReader::rebuild_indexes(&f.0, options, &budget)?;
    PointWriter::open(&f.0, &budget)?.set_i64("V", &json!("b"), "score", 21, &budget)?;
    reopen(&f.0, 21)
}

#[test]
fn probe_holds_exclusive_lock_and_cancellation_prevents_promotion() -> Result<()> {
    let f = fixture()?;
    let before = fs::read(&f.0).unwrap();
    let budget = Budget::default();
    let result = disk::open_point_writer(&f.0, &budget, |_| {
        assert!(RecordReader::open(&f.0).is_err());
        assert!(Store::open_existing(&f.0).is_err());
        budget.cancel();
        Ok(())
    });
    assert!(matches!(result, Err(e) if e.stage == "cancelled"));
    assert!(fs::read(&f.0).unwrap() == before);
    reopen(&f.0, 20)
}

#[test]
#[cfg(unix)]
fn writable_open_keeps_the_locked_file_when_its_path_is_replaced() -> Result<()> {
    let original = fixture()?;
    let moved = Fixture::new();
    let db = disk::open_point_writer(&original.0, &Budget::default(), |_| {
        fs::rename(&original.0, &moved.0).map_err(storage)?;
        fs::write(&original.0, b"replacement").map_err(storage)?;
        Ok(())
    })?;
    let contender = fs::File::open(&moved.0).map_err(storage)?;
    assert!(contender.try_lock_shared().is_err());
    assert_eq!(fs::read(&original.0).unwrap(), b"replacement");
    drop(db);
    contender.try_lock_shared().map_err(storage)?;
    drop(contender);
    reopen(&moved.0, 20)
}

#[test]
fn point_open_charges_one_catalogue_and_one_index_audit() -> Result<()> {
    let f = fixture()?;
    let (budget, expected) = Budget::default().metered();
    {
        let db = disk::open_reader(&f.0)?;
        let tx = db.begin_read().map_err(storage)?;
        let catalogue = tx.open_table(records::CATALOG).map_err(storage)?;
        for row in catalogue.iter().map_err(storage)? {
            budget.tick(1)?;
            budget.charge(row.map_err(storage)?.1.value().len())?;
        }
    }
    RecordReader::open(&f.0)?.verify_indexes(&budget)?;
    let (steps, bytes) = expected.used();
    let (tight, actual) = Budget::new(steps, bytes).metered();
    let (_writer, _audit) = PointWriter::open_profiled(&f.0, StoreOptions::default(), &tight)?;
    assert_eq!(actual.used(), expected.used());
    Ok(())
}

#[test]
fn unknown_v2_index_marker_is_rejected_before_writable_open() -> Result<()> {
    let f = fixture()?;
    edit(&f, |tx| {
        let mut meta = tx.open_table(records::META).map_err(storage)?;
        let mut raw = meta
            .get(records::KEY)
            .map_err(storage)?
            .unwrap()
            .value()
            .to_vec();
        raw.push(b'\t');
        meta.insert(records::KEY, raw.as_slice()).map_err(storage)?;
        Ok(())
    })?;
    let before = fs::read(&f.0).unwrap();
    assert!(matches!(PointWriter::open(&f.0, &Budget::default()),
        Err(e) if e.stage == "storage" && e.message.contains("unknown v2 index format")));
    assert!(fs::read(&f.0).unwrap() == before);
    Ok(())
}

#[test]
fn unknown_layout_and_equal_count_stale_indexes_are_not_accepted() -> Result<()> {
    let b = Budget::default();
    for case in 0..6 {
        let f = fixture()?;
        edit(&f, |tx| {
            match case {
                0 => {
                    tx.open_table(TableDefinition::<u64, u64>::new("ix_future"))
                        .map_err(storage)?;
                }
                1 => {
                    tx.open_table(records::META)
                        .map_err(storage)?
                        .insert("future", &[1u8][..])
                        .map_err(storage)?;
                }
                2 => {
                    tx.open_table(TableDefinition::<u8, &[u8]>::new("ix1_stamp"))
                        .map_err(storage)?
                        .insert(2, &[1u8][..])
                        .map_err(storage)?;
                }
                3 | 4 => {
                    let name = if case == 3 { "ix1_in" } else { "ix1_out" };
                    let mut table = tx
                        .open_table(TableDefinition::<(u64, u64), ()>::new(name))
                        .map_err(storage)?;
                    let endpoint = if case == 3 { 2 } else { 1 };
                    table.remove((endpoint, 4)).map_err(storage)?.unwrap();
                    table.insert((3, 4), ()).map_err(storage)?;
                }
                _ => {
                    let mut table = tx.open_table(records::NODES).map_err(storage)?;
                    let raw = table.get(2).map_err(storage)?.unwrap().value().to_vec();
                    let mut row: Value = serde_json::from_slice(&raw).unwrap();
                    row["label"] = json!("Z");
                    let new = serde_json::to_vec(&row).unwrap();
                    assert_eq!(new.len(), raw.len());
                    table.insert(2, new.as_slice()).map_err(storage)?;
                }
            }
            Ok(())
        })?;
        // Only the first three failures are detected by the layout check.
        let before = (case < 3).then(|| fs::read(&f.0).unwrap());
        assert!(
            PointWriter::open(&f.0, &b).is_err(),
            "accepted bad layout {case}"
        );
        if let Some(bytes) = before {
            assert!(
                fs::read(&f.0).unwrap() == bytes,
                "changed bad layout {case}"
            );
        }
        assert_eq!(score(&RecordReader::open(&f.0)?, "b")?, 20);
    }
    let missing = Fixture::new();
    assert!(PointWriter::open(&missing.0, &b).is_err());
    assert!(!missing.0.exists());
    disk::make_legacy(&missing.0, &Default::default())?;
    assert!(PointWriter::open(&missing.0, &b).is_err());
    Ok(())
}

#[test]
fn same_width_legacy_rewrite_requires_explicit_index_recovery() -> Result<()> {
    let f = fixture()?;
    let b = Budget::default();
    let before = RecordReader::open(&f.0)?.info();
    edit(&f, |tx| {
        let mut meta = tx.open_table(records::META).map_err(storage)?;
        let stamp = meta
            .get(records::KEY)
            .map_err(storage)?
            .unwrap()
            .value()
            .to_vec();
        let legacy =
            serde_json::to_vec(&records::decode(&stamp, StoreOptions::default())?).unwrap();
        meta.insert(records::KEY, legacy.as_slice())
            .map_err(storage)?;
        let mut table = tx.open_table(records::NODES).map_err(storage)?;
        let raw = table.get(2).map_err(storage)?.unwrap().value().to_vec();
        let mut row: Value = serde_json::from_slice(&raw).unwrap();
        row["score"] = json!(22);
        row["label"] = json!("Z");
        let new = serde_json::to_vec(&row).unwrap();
        assert_eq!(new.len(), raw.len());
        table.insert(2, new.as_slice()).map_err(storage)?;
        Ok(())
    })?;
    assert_eq!(RecordReader::open(&f.0)?.info(), before);
    let bytes = fs::read(&f.0).unwrap();
    assert!(PointWriter::open(&f.0, &b).is_err());
    assert!(fs::read(&f.0).unwrap() == bytes);
    assert_eq!(score(&RecordReader::open(&f.0)?, "b")?, 22);
    indexes(&f, "label")?;
    let writer = PointWriter::open(&f.0, &b)?;
    writer.set_i64("V", &json!("b"), "score", 23, &b)?;
    drop(writer);
    reopen(&f.0, 23)
}

#[test]
fn point_process_exit_before_or_after_durable_commit_recovers_whole_record() -> Result<()> {
    const MODE: &str = "PAVODB_TEST_POINT_EXIT";
    if let Some(mode) = std::env::var_os(MODE) {
        let path = Path::new("db.pavo");
        seed(path, false)?;
        let b = Budget::default();
        let writer = PointWriter::open(path, &b)?;
        let mode = mode.to_string_lossy();
        let mut updates = vec![(json!("b"), 21)];
        if mode.starts_with("batch-") {
            updates.push((json!("根"), 11));
        }
        let (tx, _) = writer
            .stage("V", "score", updates.iter().map(|(k, v)| (k, *v)), &b)?
            .unwrap();
        if mode.ends_with("before") {
            process::exit(73);
        }
        tx.commit().map_err(storage)?;
        process::exit(74);
    }
    for (mode, exit, expected, first) in [
        ("before", 73, 20, 10),
        ("after", 74, 21, 10),
        ("batch-before", 73, 20, 10),
        ("batch-after", 74, 21, 11),
    ] {
        let f = Fixture::new();
        let status = Command::new(std::env::current_exe().unwrap())
            .arg("point_process_exit_before_or_after_durable_commit_recovers_whole_record")
            .env(MODE, mode)
            .current_dir(f.0.parent().unwrap())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(exit));
        let (recovery_budget, recovery_cost) = Budget::default().metered();
        let recovered = PointWriter::open(&f.0, &recovery_budget)?;
        assert_eq!(score(&*recovered.snapshot()?, "b")?, expected);
        assert_eq!(score(&*recovered.snapshot()?, "根")?, first);
        recovered.close()?;
        let (clean_budget, clean_cost) = Budget::default().metered();
        drop(PointWriter::open(&f.0, &clean_budget)?);
        assert_eq!(recovery_cost.used(), clean_cost.used());
        reopen(&f.0, expected)?;
    }
    Ok(())
}

#[test]
fn integer_primary_key_cannot_be_disguised_as_a_same_width_field() -> Result<()> {
    let f = Fixture::new();
    let mut tx = Store::create_new(&f.0)?.begin()?;
    crate::tests::seed(tx.graph())?;
    tx.commit()?;
    let b = Budget::default();
    let writer = PointWriter::open(&f.0, &b)?;
    let key = json!(i64::MAX);
    let err = writer
        .set_i64("V", &key, "id", i64::MAX - 1, &b)
        .unwrap_err();
    assert_eq!(err.stage, "unsupported");
    let pinned = writer.snapshot()?;
    assert_eq!(pinned.get_by_primary_key("V", &key, &b)?.unwrap()["_id"], 1);
    pinned.verify_indexes(&b)
}

#[test]
fn reject_large_catalogue_before_parsing_schemas_or_building_a_graph() -> Result<()> {
    let f = fixture()?;
    edit(&f, |tx| {
        let oversized = vec![b' '; (1 << 20) + 1];
        tx.open_table(records::CATALOG)
            .map_err(storage)?
            .insert("V", oversized.as_slice())
            .map_err(storage)?;
        Ok(())
    })?;
    assert!(matches!(PointWriter::open(&f.0, &Budget::default()),
        Err(e) if e.stage=="unsupported" && e.message.contains("1 MiB")));
    Ok(())
}

const SEAL: TableDefinition<u8, &[u8]> = TableDefinition::new("ix1_stamp");

fn replace_stamp(tx: &WriteTransaction, stamp: &[u8]) -> Result<()> {
    tx.open_table(records::META)
        .map_err(storage)?
        .insert(records::KEY, stamp)
        .map_err(storage)?;
    tx.open_table(SEAL)
        .map_err(storage)?
        .insert(0, stamp)
        .map_err(storage)?;
    Ok(())
}

#[test]
fn prior_index_writer_leaving_inactive_postings_requires_explicit_clear() -> Result<()> {
    let f = fixture()?;
    edit(&f, |tx| {
        let mut stamp = tx
            .open_table(records::META)
            .map_err(storage)?
            .get(records::KEY)
            .map_err(storage)?
            .unwrap()
            .value()
            .to_vec();
        // Older indexed writers issue a bare LF. Their seal may still carry
        // old property definitions, and a table of obsolete postings remains.
        assert_eq!(stamp.pop(), Some(b' '));
        assert_eq!(stamp.last(), Some(&b'\n'));
        replace_stamp(tx, &stamp)
    })?;
    let b = Budget::default();
    let reader = RecordReader::open(&f.0)?;
    assert!(reader.has_indexes());
    assert!(reader.property_indexes().next().is_none());
    reader.verify_indexes(&b)?;
    drop(reader);
    assert!(PointWriter::open(&f.0, &b).is_err());
    RecordReader::replace_property_indexes(&f.0, StoreOptions::default(), &[], &b)?;
    let writer = PointWriter::open(&f.0, &b)?;
    writer.set_i64("V", &json!("b"), "score", 25, &b)?;
    drop(writer);
    reopen(&f.0, 25)
}

#[test]
fn valid_noncanonical_row_cannot_be_normalized_by_a_point_write() -> Result<()> {
    let f = fixture()?;
    edit(&f, |tx| {
        let stamp = tx
            .open_table(records::META)
            .map_err(storage)?
            .get(records::KEY)
            .map_err(storage)?
            .unwrap()
            .value()
            .to_vec();
        let mut totals = records::decode(&stamp, StoreOptions::default())?;
        totals[5] += 1;
        let mut encoded = index::encode(totals)?;
        encoded.push(b' ');
        replace_stamp(tx, &encoded)?;
        let mut nodes = tx.open_table(records::NODES).map_err(storage)?;
        let mut row = nodes.get(2).map_err(storage)?.unwrap().value().to_vec();
        row.push(b' ');
        nodes.insert(2, row.as_slice()).map_err(storage)?;
        Ok(())
    })?;
    let b = Budget::default();
    let writer = PointWriter::open(&f.0, &b)?;
    let err = writer
        .set_i64("V", &json!("b"), "score", 25, &b)
        .unwrap_err();
    assert_eq!(err.stage, "unsupported");
    assert!(err.message.contains("canonical"));
    drop(writer);
    reopen(&f.0, 20)
}

#[test]
fn same_width_catalogue_change_cannot_reuse_the_audited_schema() -> Result<()> {
    let f = fixture()?;
    let b = Budget::default();
    let writer = PointWriter::open(&f.0, &b)?;
    let pinned = writer.snapshot()?;
    let tx = writer.db.begin_write().map_err(storage)?;
    {
        let mut table = tx.open_table(records::CATALOG).map_err(storage)?;
        let old = table.get("V").map_err(storage)?.unwrap().value().to_vec();
        let mut schema: Schema = serde_json::from_slice(&old).unwrap();
        schema.fields[1].name = "other".into();
        let new = serde_json::to_vec(&schema).unwrap();
        assert_ne!(new, old);
        assert_eq!(new.len(), old.len());
        table.insert("V", new.as_slice()).map_err(storage)?;
    }
    let err = publish_after_commit(&writer.current, || {
        tx.commit().map_err(storage)?;
        pinned.version.refresh(&writer.db, writer.options)
    })
    .unwrap_err();
    assert!(err.message.contains("commit outcome uncertain"));
    assert!(writer.snapshot().is_err());
    assert_eq!(score(&pinned, "b")?, 20);
    Ok(())
}

#[test]
fn ambiguous_and_nested_entity_fields_fail_on_full_and_deferred_paths() -> Result<()> {
    for replacement in [
        r#""score":19,"score":20"#,
        r#""score":19,"sc\u006fre":20"#,
        r#""score":[20]"#,
        r#""score":{"value":20}"#,
        r#""score":20,"extra":null"#,
    ] {
        let f = fixture()?;
        edit(&f, |tx| {
            let mut nodes = tx.open_table(records::NODES).map_err(storage)?;
            let row = nodes.get(2).map_err(storage)?.unwrap().value().to_vec();
            let old = std::str::from_utf8(&row).unwrap();
            let new = old.replace(r#""score":20"#, replacement);
            assert!(new.len() > old.len());
            nodes.insert(2, new.as_bytes()).map_err(storage)?;
            let meta = tx.open_table(records::META).map_err(storage)?;
            let raw = meta.get(records::KEY).map_err(storage)?.unwrap();
            let mut totals = records::decode(raw.value(), StoreOptions::default())?;
            drop(raw);
            drop(meta);
            totals[5] += (new.len() - old.len()) as u64;
            let mut encoded = index::encode(totals)?;
            encoded.push(b' ');
            replace_stamp(tx, &encoded)
        })?;
        let b = Budget::default();
        let reader = RecordReader::open(&f.0)?;
        assert_eq!(score(&reader, "根")?, 10);
        assert_eq!(
            reader.get(RecordKind::Node, 2, &b).unwrap_err().stage,
            "storage"
        );
        assert!(reader.get(RecordKind::Edge, 4, &b).is_err());
        assert!(reader.verify_indexes(&b).is_err());
        drop(reader);
        assert!(Store::open_read_only(&f.0).is_err());
        assert!(PointWriter::open(&f.0, &b).is_err());
        assert!(RecordReader::rebuild_indexes(&f.0, StoreOptions::default(), &b).is_err());
    }
    Ok(())
}

#[test]
fn atomic_batches_keep_old_versions_and_count_only_actual_changes() -> Result<()> {
    let file = fixture()?;
    let b = Budget::default();
    let writer = PointWriter::open(&file.0, &b)?;
    let old = writer.snapshot()?;
    let updates = [(json!("根"), 11), (json!("b"), 22)];
    let changed = writer.set_i64_batch("V", "score", &updates, &b)?;
    let now = writer.snapshot()?;
    assert_eq!(changed.changed_records, 2);
    let bytes: usize = (1..=2)
        .map(|id| now.nodes.get(id).unwrap().unwrap().value().len())
        .sum();
    assert_eq!(changed.encoded_bytes, bytes);
    assert_eq!(score(&old, "根")?, 10);
    assert_eq!(score(&old, "b")?, 20);
    assert_eq!(score(&now, "根")?, 11);
    assert_eq!(score(&now, "b")?, 22);
    assert_eq!(
        writer.set_i64_batch("V", "score", &updates, &b)?,
        CommitStats::default()
    );
    assert!(Arc::ptr_eq(&now.version, &writer.snapshot()?.version));
    let mixed = [(json!("根"), 11), (json!("b"), -9)];
    assert_eq!(
        writer
            .set_i64_batch("V", "score", &mixed, &b)?
            .changed_records,
        1
    );
    assert_eq!(score(&now, "b")?, 22);
    writer.snapshot()?.verify_indexes(&b)?;
    drop((old, now));
    writer.close()?;
    reopen(&file.0, -9)?;
    assert_eq!(score(&RecordReader::open(&file.0)?, "根")?, 11);
    Ok(())
}

#[test]
fn close_reports_a_deferred_shutdown_after_a_confirmed_batch() -> Result<()> {
    let f = fixture()?;
    let budget = Budget::default();
    let writer = PointWriter::open(&f.0, &budget)?;
    let changes = [(json!("根"), 11), (json!("b"), 21)];
    let stats = writer.set_i64_batch("V", "score", &changes, &budget)?;
    assert_eq!(stats.changed_records, 2);

    // Only the test can hold a backend transaction across close. This forces
    // redb to defer shutdown without relying on disk speed or free space.
    let pending = writer.db.begin_write().map_err(storage)?;
    assert_eq!(
        writer.close().unwrap_err(),
        storage(redb::DatabaseError::TransactionInProgress)
    );
    pending.abort().map_err(storage)?;
    reopen(&f.0, 21)?;
    assert_eq!(score(&RecordReader::open(&f.0)?, "根")?, 11);
    Ok(())
}

#[test]
fn invalid_tail_or_exhaustion_never_publishes_a_batch_prefix() -> Result<()> {
    let f = fixture()?;
    let writer = PointWriter::open(&f.0, &Budget::default())?;
    let initial = writer.snapshot()?;
    let apply =
        |updates: &[(Value, i64)], b: &Budget| writer.set_i64_batch("V", "score", updates, b);
    let b = Budget::default();
    assert_eq!(apply(&[], &b).unwrap_err().stage, "bind");
    assert_eq!(
        apply(&vec![(json!("b"), 21); PointWriter::MAX_BATCH_ROWS + 1], &b)
            .unwrap_err()
            .stage,
        "bind"
    );
    for (tail, stage) in [
        ((json!("missing"), 22), "bind"),
        ((json!("根"), 10), "bind"),
        ((json!("x"), 12), "unsupported"),
        ((json!("b"), 100), "unsupported"),
        ((json!(2), 11), "bind"),
    ] {
        assert_eq!(
            apply(&[(json!("根"), 11), tail], &b).unwrap_err().stage,
            stage
        );
    }
    assert_eq!(
        apply(&[(json!("根"), 10), (json!("根"), 11)], &b)
            .unwrap_err()
            .stage,
        "bind"
    );
    let updates = [(json!("根"), 11), (json!("b"), 21)];
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(apply(&updates, &cancelled).unwrap_err().stage, "cancelled");
    for steps in 0..8 {
        assert_eq!(
            apply(&updates, &Budget::new(steps, 8192))
                .unwrap_err()
                .stage,
            "budget"
        );
    }
    assert_eq!(
        apply(&updates, &Budget::new(100, 1)).unwrap_err().stage,
        "budget"
    );
    assert!(Arc::ptr_eq(&initial.version, &writer.snapshot()?.version));
    assert_eq!(score(&initial, "根")?, 10);
    assert_eq!(score(&initial, "b")?, 20);
    drop(initial);
    drop(writer);
    reopen(&f.0, 20)?;
    let writer = PointWriter::open(&f.0, &b)?;
    assert_eq!(score(&*writer.snapshot()?, "根")?, 10);
    assert_eq!(
        writer
            .set_i64_batch("V", "score", &updates, &b)?
            .changed_records,
        2
    );
    Ok(())
}
