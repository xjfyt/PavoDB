use super::*;
use crate::{Disk, RecordReader, Store, StoreOptions, tests::Fixture};
use pavodb_contracts::{Budget, Direction, Props, Schema, json};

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
    }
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
