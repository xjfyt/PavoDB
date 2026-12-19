use super::{Fixture, properties_table, seed};
use crate::{Disk, Store, StoreOptions, disk, records, storage};
use pavodb_contracts::{Graph, Props, Result, json};
use std::fs;
use std::sync::Arc;

#[test]
fn limits_are_checked_without_touching_files() -> Result<()> {
    let default = StoreOptions::default();
    assert_eq!(default.max_graph_bytes(), 256 * 1024 * 1024);
    assert_eq!(Store::memory().options(), default);
    for size in [0, StoreOptions::MAX_GRAPH_BYTES + 1, u64::MAX] {
        let err = StoreOptions::new(size).unwrap_err();
        assert_eq!(err.stage, "storage");
    }
    assert_eq!(StoreOptions::new(1)?.max_graph_bytes(), 1);
    let options = StoreOptions::new(StoreOptions::MAX_GRAPH_BYTES)?;
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(options.max_graph_bytes(), 4 * 1024 * 1024 * 1024);
        let size = default.max_graph_bytes() + 1;
        let stamp = serde_json::to_vec(&[1, 1, 1, 1, 0, size]).unwrap();
        assert!(records::decode(&stamp, default).is_err());
        assert_eq!(records::decode(&stamp, options)?[5], size);
    }
    let file = Fixture::new();
    assert!(Store::open_existing_with_options(&file.0, options).is_err());
    assert!(Store::open_read_only_with_options(&file.0, options).is_err());
    assert!(!file.0.exists());
    Ok(())
}

#[test]
fn exact_capacity_counts_catalog_nodes_and_edges_and_is_not_persistent() -> Result<()> {
    let source = Fixture::new();
    let mut tx = Store::open(&source.0)?.begin()?;
    seed(tx.graph())?;
    let bytes = tx.commit_with_stats()?.encoded_bytes as u64;
    let exact = StoreOptions::new(bytes)?;
    let small = StoreOptions::new(bytes - 1)?;
    let original = fs::read(&source.0).unwrap();
    assert!(
        matches!(Store::open_read_only_with_options(&source.0, small), Err(e)
            if e.stage == "storage" && e.message.contains("max_graph_bytes"))
    );
    assert_eq!(fs::read(&source.0).unwrap(), original);
    assert!(Store::open_existing_with_options(&source.0, small).is_err());
    assert!(Store::open_with_options(&source.0, small).is_err());
    let snapshot = Store::open_read_only_with_options(&source.0, exact)?.snapshot()?;

    // An import replacing the entire graph must obey the destination policy.
    let target = Fixture::new();
    let store = Store::create_new_with_options(&target.0, small)?;
    assert_eq!(store.clone().options(), small);
    let mut tx = store.begin()?;
    *tx.graph() = (*snapshot).clone();
    assert!(matches!(tx.commit(), Err(e) if e.stage == "storage"));
    assert!(store.snapshot()?.tables.is_empty());
    drop(store);
    let store = Store::open_existing_with_options(&target.0, exact)?;
    assert!(store.snapshot()?.tables.is_empty());
    let mut tx = store.begin()?;
    *tx.graph() = (*snapshot).clone();
    assert_eq!(tx.commit_with_stats()?.encoded_bytes as u64, bytes);
    drop(store);
    let store = Store::open_read_only(&target.0)?;
    assert_eq!(store.options(), StoreOptions::default());
    assert_eq!(store.snapshot()?, snapshot);
    Ok(())
}

#[test]
fn incremental_limits_include_untouched_bytes_and_release_the_writer() -> Result<()> {
    let file = Fixture::new();
    let mut tx = Store::open(&file.0)?.begin()?;
    properties_table(tx.graph())?;
    for (id, text) in [(1, "a"), (2, "longer")] {
        tx.graph().insert_node_id(
            "P",
            Props::from_iter([("id".into(), json!(id)), ("text".into(), json!(text))]),
        )?;
    }
    let bytes = tx.commit_with_stats()?.encoded_bytes as u64;
    let options = StoreOptions::new(bytes)?;
    let store = Store::open_with_options(&file.0, options)?;
    let original = store.snapshot()?;

    // One extra escaped byte. The changed row fits, the whole file does not.
    let mut tx = store.begin()?;
    tx.graph().update(1, "text", json!("\n"))?;
    let err = tx.commit().unwrap_err();
    assert_eq!(err.stage, "storage");
    assert!(err.message.contains("max_graph_bytes"));
    assert!(Arc::ptr_eq(&store.snapshot()?, &original));
    drop(store);

    let store = Store::open_existing_with_options(&file.0, options)?;
    assert_eq!(store.snapshot()?, original);
    // A growing row before a shrinking row is legal when their final sum fits.
    let mut tx = store.begin()?;
    tx.graph().update(1, "text", json!("longer"))?;
    tx.graph().update(2, "text", json!("a"))?;
    assert_eq!(tx.commit_with_stats()?.changed_records, 2);
    let mut tx = store.begin()?;
    tx.graph().delete(2, false)?;
    tx.graph().update(1, "text", json!("longer!"))?;
    tx.commit()?;
    drop(store);
    let reopened = Store::open_read_only_with_options(&file.0, options)?.snapshot()?;
    assert_eq!(reopened.nodes.len(), 1);
    assert_eq!(reopened.nodes[&1]["text"], "longer!");
    assert_eq!(original.nodes[&1]["text"], "a");
    Ok(())
}

#[test]
fn generous_limit_never_accepts_an_inconsistent_stamp() -> Result<()> {
    let options = StoreOptions::new(StoreOptions::MAX_GRAPH_BYTES)?;
    for change in [0, 1, 2, 3] {
        let file = Fixture::new();
        let store = Store::create_new(&file.0)?;
        let mut tx = store.begin()?;
        seed(tx.graph())?;
        let bytes = tx.commit_with_stats()?.encoded_bytes as u64;
        let mut stamp = [2, 5, 2, 2, 3, bytes];
        match change {
            0 => stamp[5] -= 1,
            1 => stamp[5] += 1,
            2 => stamp[4] -= 1,
            _ => stamp[5] = u64::MAX,
        }
        let Some(Disk::Writable(db)) = &store.0.disk else {
            panic!("expected writable fixture")
        };
        let write = db.begin_write().map_err(storage)?;
        let encoded = serde_json::to_vec(&stamp).unwrap();
        write
            .open_table(records::META)
            .map_err(storage)?
            .insert(records::KEY, encoded.as_slice())
            .map_err(storage)?;
        write.commit().map_err(storage)?;
        drop(store);
        let original = fs::read(&file.0).unwrap();
        assert!(
            matches!(Store::open_read_only_with_options(&file.0, options), Err(e)
                if e.stage == "storage" && e.message.contains("inconsistent"))
        );
        assert_eq!(fs::read(&file.0).unwrap(), original);
    }
    Ok(())
}

#[test]
fn a_custom_v2_limit_does_not_change_the_v1_reader() -> Result<()> {
    let file = Fixture::new();
    let mut graph = Graph::default();
    seed(&mut graph)?;
    disk::make_legacy(&file.0, &graph)?;
    let options = StoreOptions::new(1)?;
    let store = Store::open_read_only_with_options(&file.0, options)?;
    assert_eq!(store.options(), options);
    assert_eq!(*store.snapshot()?, graph);
    assert!(store.is_read_only());
    Ok(())
}

#[test]
fn full_open_record_limit_is_separate_from_writes_and_logical_bytes() -> Result<()> {
    let f = Fixture::new();
    let disabled = StoreOptions::new(4096)?;
    assert_eq!(disabled.max_open_records(), None);
    let zero = disabled.with_max_open_records(0);
    let store = Store::create_new_with_options(&f.0, zero)?;
    drop(store);
    let store = Store::open_existing_with_options(&f.0, zero)?;
    let mut tx = store.begin()?;
    seed(tx.graph())?;
    tx.commit()?;
    let expected = store.snapshot()?;
    assert_eq!((expected.nodes.len(), expected.edges.len()), (2, 3));
    drop(store);
    let before = fs::read(&f.0).unwrap();
    for cap in [0, 2, 4] {
        let policy = disabled.with_max_open_records(cap);
        assert_eq!(policy.max_open_records(), Some(cap));
        assert_eq!(policy.max_graph_bytes(), 4096);
        assert!(
            matches!(Store::open_read_only_with_options(&f.0, policy), Err(e)
            if e.stage == "budget" && e.message.contains("needs 5 records"))
        );
    }
    assert_eq!(fs::read(&f.0).unwrap(), before);
    assert!(matches!(Store::open_existing_with_options(&f.0, zero), Err(e) if e.stage == "budget"));
    assert!(matches!(Store::open_with_options(&f.0, zero), Err(e) if e.stage == "budget"));
    for options in [
        disabled.with_max_open_records(5),
        disabled,
        StoreOptions::default(),
    ] {
        assert_eq!(
            Store::open_read_only_with_options(&f.0, options)?.snapshot()?,
            expected
        );
    }
    let legacy = Fixture::new();
    disk::make_legacy(&legacy.0, &expected)?;
    assert!(
        matches!(Store::open_read_only_with_options(&legacy.0, disabled.with_max_open_records(u64::MAX)), Err(e)
        if e.stage == "storage" && e.message.contains("requires v2"))
    );
    assert_eq!(Store::open_read_only(&legacy.0)?.snapshot()?, expected);
    Ok(())
}
