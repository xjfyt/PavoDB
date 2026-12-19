use super::*;
use crate::{Disk, RecordReader, Store, StoreOptions, tests::Fixture};
use pavodb_contracts::{Budget, Direction, Props, Schema, json};

#[path = "property_indexes.rs"]
mod property_indexes;

fn node(id: i64) -> Props {
    Props::from_iter([("key".into(), json!(id))])
}

fn create(f: &Fixture) -> Result<Store> {
    let store = Store::create_new(&f.0)?;
    let mut tx = store.begin()?;
    let g = tx.graph();
    for schema in [
        json!({"name":"N","fields":[{"name":"key","ty":"INT64"}],"primary_key":"key","endpoints":[]}),
        json!({"name":"R","fields":[],"primary_key":null,"endpoints":[["N","N"]]}),
    ] {
        g.create_table(serde_json::from_value::<Schema>(schema).unwrap(), false)?;
    }
    g.insert_node_id("N", node(1))?;
    g.insert_node_id("N", node(2))?;
    g.insert_edge_id("R", 1, 2, Props::new())?;
    tx.commit()?;
    Ok(store)
}

fn raw_write(store: &Store, edit: impl FnOnce(&WriteTransaction) -> Result<()>) -> Result<()> {
    let Some(Disk::Writable(db)) = &store.0.disk else {
        panic!("expected file")
    };
    let tx = db.begin_write().map_err(storage)?;
    edit(&tx)?;
    tx.commit().map_err(storage)
}

#[test]
fn legacy_rewrite_invalidates_equal_stamp_and_next_write_rebuilds() -> Result<()> {
    for retain_tables in [true, false] {
        let f = Fixture::new();
        let store = create(&f)?;
        raw_write(&store, |tx| {
            // A legacy writer doesn't maintain ix1_* and always replaces the
            // JSON array. Simulate a replacement with identical totals and IDs.
            let mut meta = tx.open_table(records::META).map_err(storage)?;
            let stamp = meta
                .get(records::KEY)
                .map_err(storage)?
                .unwrap()
                .value()
                .to_vec();
            assert_eq!(stamp.last(), Some(&INDEXED_END));
            let old =
                serde_json::to_vec(&records::decode(&stamp, StoreOptions::default())?).unwrap();
            assert_eq!(old, stamp[..stamp.len() - 1]);
            meta.insert(records::KEY, old.as_slice()).map_err(storage)?;
            for (def, id, field, new) in [
                (records::NODES, 1, "key", 9),
                (records::EDGES, 3, "_src", 2),
            ] {
                let mut table = tx.open_table(def).map_err(storage)?;
                let old = table.get(id).map_err(storage)?.unwrap().value().to_vec();
                let mut v: Value = serde_json::from_slice(&old).unwrap();
                v[field] = json!(new);
                let bytes = serde_json::to_vec(&v).unwrap();
                assert_eq!(bytes.len(), old.len());
                table.insert(id, bytes.as_slice()).map_err(storage)?;
            }
            if !retain_tables {
                tx.delete_table(PRIMARY).map_err(storage)?;
                tx.delete_table(IN).map_err(storage)?;
                tx.delete_table(OUT).map_err(storage)?;
                tx.delete_table(STAMP).map_err(storage)?;
            }
            Ok(())
        })?;
        drop(store);
        for indexed in [false, true] {
            if indexed {
                let mut tx = Store::open_existing(&f.0)?.begin()?;
                tx.graph().insert_node_id("N", node(4))?;
                tx.commit()?;
            }
            let r = RecordReader::open(&f.0)?;
            assert_eq!(r.has_indexes(), indexed);
            let b = Budget::new(500, 50000);
            assert_eq!(r.verify_indexes(&b).is_ok(), indexed);
            assert!(r.get_by_primary_key("N", &json!(1), &b)?.is_none());
            assert_eq!(r.get_by_primary_key("N", &json!(9), &b)?.unwrap()["_id"], 1);
            assert!(r.adjacent_edges(1, Direction::Out, 0, &b)?.next().is_none());
            assert_eq!(
                r.adjacent_edges(2, Direction::Out, 0, &b)?
                    .next()
                    .unwrap()?["_id"],
                3
            );
        }
    }
    Ok(())
}

#[test]
fn failed_capacity_check_rolls_back_edited_indexes_and_primary_reuse_works() -> Result<()> {
    let f = Fixture::new();
    drop(create(&f)?);
    let bytes = RecordReader::open(&f.0)?.info().logical_bytes;
    let mut tx = Store::open_existing_with_options(&f.0, StoreOptions::new(bytes)?)?.begin()?;
    tx.graph().insert_node_id("N", node(3))?;
    assert!(tx.commit().is_err());
    let b = Budget::new(500, 50000);
    let r = RecordReader::open(&f.0)?;
    assert!(r.has_indexes());
    assert!(r.get_by_primary_key("N", &json!(3), &b)?.is_none());
    drop(r);
    let mut tx = Store::open_existing(&f.0)?.begin()?;
    tx.graph().delete(1, true)?;
    let new = tx.graph().insert_node_id("N", node(1))?;
    tx.graph().insert_edge_id("R", 2, new, Props::new())?;
    tx.commit()?;
    let r = RecordReader::open(&f.0)?;
    assert_eq!(
        r.get_by_primary_key("N", &json!(1), &b)?.unwrap()["_id"],
        new
    );
    assert!(
        r.adjacent_edges(1, Direction::Both, 0, &b)?
            .next()
            .is_none()
    );
    assert_eq!(
        r.adjacent_edges(new, Direction::In, 0, &b)?
            .next()
            .unwrap()?["_src"],
        2
    );
    Ok(())
}

#[test]
fn index_mismatch_is_rejected_on_seek_open_and_write() -> Result<()> {
    for alter_stamp in [true, false] {
        let f = Fixture::new();
        let store = create(&f)?;
        raw_write(&store, |tx| {
            if alter_stamp {
                tx.open_table(STAMP)
                    .map_err(storage)?
                    .remove(0)
                    .map_err(storage)?;
            } else {
                tx.open_table(OUT)
                    .map_err(storage)?
                    .remove((1, 3))
                    .map_err(storage)?;
            }
            Ok(())
        })?;
        drop(store);
        assert!(RecordReader::open(&f.0).is_err());
        let mut tx = Store::open_existing(&f.0)?.begin()?;
        tx.graph().insert_node_id("N", node(3))?;
        assert!(tx.commit().is_err());
        assert_eq!(Store::open_read_only(&f.0)?.snapshot()?.nodes.len(), 2);
        rebuild(&f, &Budget::default())?;
        RecordReader::open(&f.0)?.verify_indexes(&Budget::default())?;
    }
    Ok(())
}

fn rebuild(f: &Fixture, b: &Budget) -> Result<()> {
    RecordReader::rebuild_indexes(&f.0, StoreOptions::default(), b)
}

#[test]
fn same_size_swaps_require_full_verification_and_rebuild_is_atomic() -> Result<()> {
    for index in ["primary", "_src", "_dst"] {
        let f = Fixture::new();
        let store = create(&f)?;
        raw_write(&store, |tx| {
            match index {
                "primary" => {
                    let key = primary_key("N", &json!(1), &Budget::default())?;
                    tx.open_table(PRIMARY)
                        .map_err(storage)?
                        .insert(key.as_slice(), 2)
                        .map_err(storage)?;
                }
                _ => {
                    let (def, current, other) = if index == "_src" {
                        (OUT, 1, 2)
                    } else {
                        (IN, 2, 1)
                    };
                    let mut table = tx.open_table(def).map_err(storage)?;
                    table.remove((current, 3)).map_err(storage)?;
                    table.insert((other, 3), ()).map_err(storage)?;
                }
            }
            Ok(())
        })?;
        drop(store);
        let detect = || -> Result<()> {
            let r = RecordReader::open(&f.0)?;
            assert!(r.has_indexes());
            let error = r.verify_indexes(&Budget::default()).unwrap_err();
            assert!(error.message.contains(index), "{error}");
            Ok(())
        };
        detect()?;
        refuse_unrelated_write(&f)?;
        // Stop midway, after replacing tables and staging the first key.
        assert_eq!(
            rebuild(&f, &Budget::new(1, 4096)).unwrap_err().stage,
            "budget"
        );
        detect()?;
        let before = Store::open_read_only(&f.0)?.snapshot()?;
        rebuild(&f, &Budget::default())?;
        RecordReader::open(&f.0)?.verify_indexes(&Budget::default())?;
        assert_eq!(Store::open_read_only(&f.0)?.snapshot()?, before);
    }
    Ok(())
}

fn refuse_unrelated_write(f: &Fixture) -> Result<()> {
    let owner = Store::open_existing(&f.0)?;
    let before = owner.snapshot()?;
    for _ in 0..2 {
        let mut tx = owner.begin()?;
        tx.graph().insert_node_id("N", node(999))?;
        assert_eq!(tx.commit().unwrap_err().stage, "storage");
        assert_eq!(owner.snapshot()?, before);
    }
    Ok(())
}

#[test]
fn resident_audit_rejects_duplicate_or_unrelated_edge_id_at_equal_count() -> Result<()> {
    for (table, wrong_endpoint) in [(OUT, 2), (IN, 1)] {
        for wrong_id in [3, 999] {
            let f = Fixture::new();
            let store = create(&f)?;
            let mut writer = store.begin()?;
            let id = writer.graph().insert_edge_id("R", 1, 1, Props::new())?;
            writer.commit()?;
            raw_write(&store, |tx| {
                let mut index = tx.open_table(table).map_err(storage)?;
                assert!(index.remove((1, id)).map_err(storage)?.is_some());
                assert!(
                    index
                        .insert((wrong_endpoint, wrong_id), ())
                        .map_err(storage)?
                        .is_none()
                );
                Ok(())
            })?;
            drop(store);
            refuse_unrelated_write(&f)?;
            assert!(
                RecordReader::open(&f.0)?
                    .verify_indexes(&Budget::default())
                    .is_err()
            );
            rebuild(&f, &Budget::default())?;
            RecordReader::open(&f.0)?.verify_indexes(&Budget::default())?;
        }
    }
    Ok(())
}

#[test]
fn resident_audit_rejects_missing_and_surplus_keys_in_either_direction() -> Result<()> {
    for (table, endpoint) in [(OUT, 1), (IN, 2)] {
        for surplus in [true, false] {
            let f = Fixture::new();
            let store = create(&f)?;
            raw_write(&store, |tx| {
                let mut index = tx.open_table(table).map_err(storage)?;
                if surplus {
                    index.insert((endpoint, 999), ()).map_err(storage)?;
                } else {
                    index.remove((endpoint, 3)).map_err(storage)?;
                }
                Ok(())
            })?;
            drop(store);
            assert!(RecordReader::open(&f.0).is_err());
            refuse_unrelated_write(&f)?;
            rebuild(&f, &Budget::default())?;
            RecordReader::open(&f.0)?.verify_indexes(&Budget::default())?;
        }
    }
    Ok(())
}

#[test]
fn resident_adjacency_order_matches_numeric_keys_across_pages_and_holes() -> Result<()> {
    let f = Fixture::new();
    let store = create(&f)?;
    let mut writer = store.begin()?;
    let graph = writer.graph();
    for n in 3..=260 {
        graph.insert_node_id("N", node(n))?;
    }
    graph.delete(255, false)?;
    let mut deleted = vec![];
    for i in 0..640 {
        let (from, to) = match i % 37 {
            0 => (261, 261),
            1 => (261, 1),
            2 => (2, 1),
            _ => (1, 261),
        };
        let id = graph.insert_edge_id("R", from, to, Props::new())?;
        if i % 5 == 0 {
            deleted.push(id);
        }
    }
    for id in deleted {
        graph.delete(id, false)?;
    }
    for (outgoing, field) in [(true, "_src"), (false, "_dst")] {
        let mut keys: Vec<_> = graph
            .edges
            .iter()
            .map(|(&id, edge)| (edge[field].as_u64().unwrap(), id))
            .collect();
        keys.sort_unstable();
        assert!(graph.ordered_adjacency_keys(outgoing).eq(keys));
    }
    writer.commit()?;
    drop(store);
    let mut writer = Store::open_existing(&f.0)?.begin()?;
    writer.graph().insert_node_id("N", node(999))?;
    writer.commit()?;
    RecordReader::open(&f.0)?.verify_indexes(&Budget::default())
}

#[test]
fn maintenance_rejects_duplicate_entities_without_publishing_partial_indexes() -> Result<()> {
    let f = Fixture::new();
    let store = create(&f)?;
    raw_write(&store, |tx| {
        let mut table = tx.open_table(records::NODES).map_err(storage)?;
        let old = table.get(2).map_err(storage)?.unwrap().value().to_vec();
        let mut row: Value = serde_json::from_slice(&old).unwrap();
        row["key"] = json!(1);
        let bytes = serde_json::to_vec(&row).unwrap();
        assert_eq!(bytes.len(), old.len());
        table.insert(2, bytes.as_slice()).map_err(storage)?;
        Ok(())
    })?;
    drop(store);
    assert_eq!(
        rebuild(&f, &Budget::default()).unwrap_err().stage,
        "storage"
    );
    let reader = RecordReader::open(&f.0)?;
    assert!(reader.verify_indexes(&Budget::default()).is_err());
    assert!(
        reader
            .get_by_primary_key("N", &json!(2), &Budget::default())
            .is_err()
    );
    Ok(())
}

#[test]
fn maintenance_requires_known_v2_and_exclusive_access_and_obeys_cancellation() -> Result<()> {
    let f = Fixture::new();
    let b = Budget::default();
    assert!(rebuild(&f, &b).is_err() && !f.0.exists());
    let store = create(&f)?;
    assert!(rebuild(&f, &b).is_err());
    drop(store);
    let r = RecordReader::open(&f.0)?;
    assert!(rebuild(&f, &b).is_err());
    b.cancel();
    assert_eq!(r.verify_indexes(&b).unwrap_err().stage, "cancelled");
    drop(r);
    assert_eq!(rebuild(&f, &b).unwrap_err().stage, "cancelled");
    assert!(
        RecordReader::rebuild_indexes(&f.0, StoreOptions::new(1)?, &Budget::default()).is_err()
    );
    RecordReader::open(&f.0)?.verify_indexes(&Budget::default())?;
    let legacy = Fixture::new();
    crate::disk::make_legacy(&legacy.0, &Graph::default())?;
    let bytes = std::fs::read(&legacy.0).unwrap();
    assert!(rebuild(&legacy, &Budget::default()).is_err());
    assert_eq!(std::fs::read(&legacy.0).unwrap(), bytes);
    Ok(())
}

#[test]
fn bulk_overflow_and_large_text_key_can_be_searched_after_commit() -> Result<()> {
    let f = Fixture::new();
    let store = create(&f)?;
    let mut tx = store.begin()?;
    let graph = tx.graph();
    // Overflow the bounded change journal, forcing the sorted page merge.
    for i in 3..=4100 {
        graph.insert_node_id("N", node(i))?;
    }
    let text = json!("a".repeat(1024 * 1024));
    graph.create_table(
        serde_json::from_value(json!({
            "name":"L", "fields":[{"name":"k","ty":"STRING"}], "primary_key":"k", "endpoints":[]
        }))
        .unwrap(),
        false,
    )?;
    let id = graph.insert_node_id("L", Props::from_iter([("k".into(), text.clone())]))?;
    tx.commit()?;
    drop(store);
    let reader = RecordReader::open(&f.0)?;
    for key in [1, 256, 4097, 4100] {
        let row = reader.get_by_primary_key("N", &json!(key), &Budget::new(2, 1024))?;
        assert_eq!(row.unwrap()["key"], key);
    }
    assert_eq!(
        reader
            .get_by_primary_key("L", &text, &Budget::new(2, 1024))
            .unwrap_err()
            .stage,
        "budget"
    );
    let row = reader.get_by_primary_key("L", &text, &Budget::new(2, 3 * 1024 * 1024))?;
    assert_eq!(row.unwrap()["_id"], id);
    Ok(())
}
