use super::*;

const LABEL: &str = "属性";
const SPEC: &[(&str, &str)] = &[(LABEL, "name"), (LABEL, "amount"), (LABEL, "ready")];

fn fixture() -> Result<Fixture> {
    let f = Fixture::new();
    let mut tx = create(&f)?.begin()?;
    let g = tx.graph();
    g.create_table(
        serde_json::from_value(json!({
            "name":LABEL, "primary_key":"id", "endpoints":[],
            "fields":[{"name":"id","ty":"INT64"},{"name":"amount","ty":"INT64"},
                {"name":"ready","ty":"BOOLEAN"},{"name":"name","ty":"STRING"},
                {"name":"price","ty":"DOUBLE"}]
        }))
        .unwrap(),
        false,
    )?;
    for (id, name, amount, ready) in [
        (1, json!(""), json!(i64::MIN), json!(true)),
        (2, json!("a\0中文"), json!(1), json!(false)),
        (3, json!("a\0中文"), json!(1), json!(true)),
        (4, json!("a"), json!(i64::MAX), json!(null)),
        (5, json!(null), json!(null), json!(null)),
    ] {
        g.insert_node_id(
            LABEL,
            Props::from_iter([
                ("id".into(), json!(id)),
                ("amount".into(), amount),
                ("name".into(), name),
                ("ready".into(), ready),
            ]),
        )?;
    }
    tx.commit()?;
    Ok(f)
}

fn set(f: &Fixture, fields: &[(&str, &str)]) -> Result<()> {
    RecordReader::replace_property_indexes(
        &f.0,
        StoreOptions::default(),
        fields,
        &Budget::default(),
    )
}

fn keys(r: &RecordReader, field: &str, key: Value, after: u64) -> Result<Vec<u64>> {
    r.seek_property(LABEL, field, &key, after, &Budget::default())?
        .map(|row| Ok(row?["id"].as_u64().unwrap()))
        .collect()
}

#[test]
fn typed_postings_and_stats_follow_committed_updates_and_deletes() -> Result<()> {
    let f = fixture()?;
    let b = Budget::default();
    let r = RecordReader::open(&f.0)?;
    assert!(r.property_indexes().next().is_none());
    assert!(keys(&r, "amount", json!(1), 0).is_err());
    drop(r);
    set(&f, SPEC)?;
    for _ in 0..2 {
        rebuild(&f, &b)?;
        let r = RecordReader::open(&f.0)?;
        r.verify_indexes(&b)?;
        assert_eq!(
            r.property_indexes().collect::<Vec<_>>(),
            [
                (LABEL, "name", 4, 3),
                (LABEL, "amount", 4, 3),
                (LABEL, "ready", 3, 2)
            ]
        );
        assert_eq!(keys(&r, "amount", json!(i64::MIN), 0)?, [1]);
        assert_eq!(keys(&r, "amount", json!(i64::MAX), 0)?, [4]);
        assert_eq!(keys(&r, "amount", json!(1), 0)?, [2, 3]);
        assert_eq!(keys(&r, "name", json!(""), 0)?, [1]);
        assert_eq!(keys(&r, "name", json!("a"), 0)?, [4]);
        assert_eq!(keys(&r, "name", json!("a\0中文"), 0)?, [2, 3]);
        assert_eq!(keys(&r, "name", json!("a\0中文"), 5)?, [3]);
        assert_eq!(keys(&r, "ready", json!(false), 0)?, [2]);
        assert!(keys(&r, "ready", json!(true), u64::MAX)?.is_empty());
        for v in [json!(null), json!(1.0), json!("1"), json!(true)] {
            assert_eq!(keys(&r, "amount", v, 0).unwrap_err().stage, "bind");
        }
    }
    let mut tx = Store::open_existing(&f.0)?.begin()?;
    let g = tx.graph();
    g.update(4, "amount", json!(1))?;
    g.update(5, "name", json!(null))?;
    g.update(5, "price", json!(1.0))?;
    g.delete(6, false)?;
    g.delete(7, false)?;
    g.update(8, "ready", json!(false))?;
    g.insert_node_id(
        LABEL,
        Props::from_iter([("id".into(), json!(3)), ("name".into(), json!("a"))]),
    )?;
    tx.commit()?;
    let r = RecordReader::open(&f.0)?;
    r.verify_indexes(&b)?;
    assert_eq!(
        r.property_indexes().collect::<Vec<_>>(),
        [
            (LABEL, "name", 2, 2),
            (LABEL, "amount", 2, 1),
            (LABEL, "ready", 3, 2)
        ]
    );
    assert_eq!(keys(&r, "amount", json!(1), 0)?, [1, 2]);
    assert_eq!(keys(&r, "name", json!("a"), 0)?, [3]);
    assert!(keys(&r, "name", json!("a\0中文"), 0)?.is_empty());
    assert_eq!(keys(&r, "ready", json!(false), 0)?, [2, 5]);
    drop(r);
    set(&f, &[])?;
    let r = RecordReader::open(&f.0)?;
    assert!(r.property_indexes().next().is_none() && r.has_indexes());
    r.verify_indexes(&b)
}

#[test]
fn equal_length_updates_still_move_postings_and_change_distinct_counts() -> Result<()> {
    let f = fixture()?;
    set(&f, &[(LABEL, "amount")])?;
    let before = RecordReader::open(&f.0)?.info();
    for (id, value, distinct, wanted) in [
        (5, 2, 4, vec![2]),
        (6, 2, 3, vec![2, 3]),
        (6, 3, 4, vec![3]),
        (6, 4, 4, vec![3]),
    ] {
        let mut writer = Store::open_existing(&f.0)?.begin()?;
        writer.graph().update(id, "amount", json!(value))?;
        assert_eq!(writer.commit_with_stats()?.changed_records, 1);
        let reader = RecordReader::open(&f.0)?;
        assert_eq!(reader.info(), before);
        assert_eq!(
            reader.property_indexes().collect::<Vec<_>>(),
            [(LABEL, "amount", 4, distinct)]
        );
        assert_eq!(keys(&reader, "amount", json!(value), 0)?, wanted);
        reader.verify_indexes(&Budget::default())?;
    }
    Ok(())
}

#[test]
fn rejected_definitions_updates_and_cancellation_leave_intact_postings() -> Result<()> {
    let f = fixture()?;
    set(&f, SPEC)?;
    for invalid in [
        &[(LABEL, "id")][..],
        &[(LABEL, "price")],
        &[("R", "id")],
        &[("unknown", "id")],
        &[(LABEL, "missing")],
        &[(LABEL, "amount"), (LABEL, "amount")],
        &[(LABEL, "amount"); 17],
    ] {
        assert!(set(&f, invalid).is_err());
    }
    assert_eq!(
        RecordReader::replace_property_indexes(
            &f.0,
            StoreOptions::default(),
            &SPEC[..1],
            &Budget::new(5, 8192)
        )
        .unwrap_err()
        .stage,
        "budget"
    );
    let size = RecordReader::open(&f.0)?.info().logical_bytes;
    let mut tx = Store::open_existing_with_options(&f.0, StoreOptions::new(size)?)?.begin()?;
    tx.graph().update(4, "name", json!("larger"))?;
    assert!(tx.commit().is_err());
    let r = RecordReader::open(&f.0)?;
    r.verify_indexes(&Budget::default())?;
    assert_eq!(r.property_indexes().count(), 3);
    assert_eq!(keys(&r, "name", json!(""), 0)?, [1]);
    let b = Budget::default();
    let value = json!(1);
    let mut it = r.seek_property(LABEL, "amount", &value, 0, &b)?;
    assert_eq!(it.next().unwrap()?["id"], 2);
    b.cancel();
    assert_eq!(it.next().unwrap().unwrap_err().stage, "cancelled");
    assert!(it.next().is_none());
    Ok(())
}

#[test]
fn older_writers_cannot_reactivate_stale_fields_after_equal_length_update() -> Result<()> {
    for suffix in [b"".as_slice(), b"\n"] {
        let f = fixture()?;
        set(&f, SPEC)?;
        let store = Store::open_existing(&f.0)?;
        raw_write(&store, |tx| {
            let mut meta = tx.open_table(records::META).map_err(storage)?;
            let mut raw = meta
                .get(records::KEY)
                .map_err(storage)?
                .unwrap()
                .value()
                .to_vec();
            assert!(raw.ends_with(b"\n "));
            raw.truncate(raw.len() - 2);
            raw.extend(suffix);
            meta.insert(records::KEY, raw.as_slice()).map_err(storage)?;
            tx.open_table(STAMP)
                .map_err(storage)?
                .insert(0, raw.as_slice())
                .map_err(storage)?;
            let mut table = tx.open_table(records::NODES).map_err(storage)?;
            let old = table.get(5).map_err(storage)?.unwrap().value().to_vec();
            let mut value: Value = serde_json::from_slice(&old).unwrap();
            value["amount"] = json!(3);
            let bytes = serde_json::to_vec(&value).unwrap();
            assert_eq!(bytes.len(), old.len());
            table.insert(5, bytes.as_slice()).map_err(storage)?;
            Ok(())
        })?;
        drop(store);
        let r = RecordReader::open(&f.0)?;
        assert_eq!(r.has_indexes(), !suffix.is_empty());
        assert!(r.property_indexes().next().is_none());
        drop(r);
        set(&f, SPEC)?;
        let r = RecordReader::open(&f.0)?;
        assert_eq!(keys(&r, "amount", json!(1), 0)?, [3]);
        assert_eq!(keys(&r, "amount", json!(3), 0)?, [2]);
        r.verify_indexes(&Budget::default())?;
    }
    Ok(())
}

#[test]
fn swapped_postings_and_bad_statistics_are_detected_and_repaired() -> Result<()> {
    let f = fixture()?;
    set(&f, SPEC)?;
    for stats in [false, true] {
        let store = Store::open_existing(&f.0)?;
        raw_write(&store, |tx| {
            if stats {
                let mut seal = tx.open_table(STAMP).map_err(storage)?;
                let mut defs: Value =
                    serde_json::from_slice(seal.get(1).unwrap().unwrap().value()).unwrap();
                defs[0][3] = json!(2);
                seal.insert(1, serde_json::to_vec(&defs).unwrap().as_slice())
                    .map_err(storage)?;
            } else {
                let mut rows = tx
                    .open_table(TableDefinition::<(u8, &[u8], u64), ()>::new("ixp1_rows"))
                    .map_err(storage)?;
                assert!(
                    rows.remove((0, b"".as_slice(), 4))
                        .map_err(storage)?
                        .is_some()
                );
                rows.insert((0, b"x".as_slice(), 4), ()).map_err(storage)?;
            }
            Ok(())
        })?;
        drop(store);
        let r = RecordReader::open(&f.0)?;
        assert!(r.verify_indexes(&Budget::default()).is_err());
        if !stats {
            assert!(keys(&r, "name", json!("x"), 0).is_err());
        }
        drop(r);
        refuse_unrelated_write(&f)?;
        rebuild(&f, &Budget::default())?;
        RecordReader::open(&f.0)?.verify_indexes(&Budget::default())?;
    }
    Ok(())
}

#[test]
fn postings_survive_bulk_changes_beyond_the_dirty_id_journal() -> Result<()> {
    let f = fixture()?;
    set(&f, &[(LABEL, "amount")])?;
    let mut tx = Store::open_existing(&f.0)?.begin()?;
    let ids = (10..4110)
        .map(|n| {
            tx.graph().insert_node_id(
                LABEL,
                Props::from_iter([("id".into(), json!(n)), ("amount".into(), json!(17))]),
            )
        })
        .collect::<Result<Vec<_>>>()?;
    tx.commit()?;
    let mut tx = Store::open_existing(&f.0)?.begin()?;
    for id in ids {
        tx.graph().update(id, "amount", json!(18))?;
    }
    tx.commit()?;
    let r = RecordReader::open(&f.0)?;
    assert!(keys(&r, "amount", json!(17), 0)?.is_empty());
    assert_eq!(
        keys(&r, "amount", json!(18), 0)?,
        (10..4110).collect::<Vec<_>>()
    );
    r.verify_indexes(&Budget::default())
}

#[test]
fn unknown_metadata_is_not_treated_as_an_old_writer() -> Result<()> {
    let f = fixture()?;
    let store = Store::open_existing(&f.0)?;
    raw_write(&store, |tx| {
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
    drop(store);
    assert!(Store::open_existing(&f.0).is_err());
    assert!(RecordReader::open(&f.0).is_err());
    assert!(set(&f, SPEC).is_err());
    Ok(())
}
