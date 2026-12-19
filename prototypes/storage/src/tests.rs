use super::{Store, storage};
use pavodb_contracts::{Direction, Field, Graph, Props, Result, Schema, json};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) struct Fixture(pub(super) PathBuf);

impl Fixture {
    pub(super) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("pavo-{}-{id}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path.join("db.pavo"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_dir(self.0.parent().unwrap());
    }
}

pub(super) fn seed(graph: &mut Graph) -> Result<(u64, u64)> {
    graph.create_table(
        Schema {
            constraints: Default::default(),
            name: "V".into(),
            fields: vec![Field {
                name: "id".into(),
                ty: "INT64".into(),
            }],
            primary_key: Some("id".into()),
            endpoints: vec![],
        },
        false,
    )?;
    graph.create_table(
        Schema {
            constraints: Default::default(),
            name: "E".into(),
            fields: vec![],
            primary_key: None,
            endpoints: vec![("V".into(), "V".into())],
        },
        false,
    )?;
    let mut add = |id: i64| -> Result<u64> {
        let props = Props::from_iter([("id".to_owned(), json!(id))]);
        Ok(graph.insert_node("V", props)?["_id"].as_u64().unwrap())
    };
    let a = add(i64::MAX)?;
    let b = add(2)?;
    for dst in [a, b, b] {
        graph.insert_edge("E", a, dst, Props::new())?;
    }
    Ok((a, b))
}

#[test]
fn rollback_releases_writer_and_preserves_directory() -> Result<()> {
    let store = Store::memory();
    let mut tx = store.begin()?;
    seed(tx.graph())?;
    assert_eq!(tx.view().nodes.len(), 2);
    let other = store.clone();
    std::thread::spawn(move || {
        assert!(matches!(other.begin(), Err(e) if e.stage == "transaction"));
        assert!(other.snapshot().unwrap().tables.is_empty());
    })
    .join()
    .unwrap();
    drop(tx);
    let next = store.begin()?;
    assert!(next.view().tables.is_empty());
    Ok(())
}

#[test]
fn commit_reopen_rebuilds_both_indexes_and_pins_old_readers() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::open(&fixture.0)?;
    let old = store.snapshot()?;
    let mut tx = store.begin()?;
    let (a, b) = seed(tx.graph())?;
    tx.commit()?;
    assert!(old.nodes.is_empty());
    let pinned = store.snapshot()?;
    assert_eq!(pinned.nodes.len(), 2);
    drop(store);
    let store = Store::open(&fixture.0)?;
    let snap = store.snapshot()?;
    assert_eq!(snap.lookup("V", &json!(i64::MAX)).unwrap()["_id"], json!(a));
    assert_eq!(snap.neighbors(a, Direction::Out).count(), 3);
    assert_eq!(snap.neighbors(a, Direction::Both).count(), 3);
    assert_eq!(snap.neighbors(b, Direction::In).count(), 2);
    let mut tx = store.begin()?;
    assert!(tx.graph().delete(a, false).is_err());
    tx.graph().delete(a, true)?;
    tx.commit()?;
    assert_eq!(pinned.edges.len(), 3);
    assert_eq!(snap.edges.len(), 3);
    drop(store);
    let snap = Store::open(&fixture.0)?.snapshot()?;
    assert!(snap.edges.is_empty());
    assert_eq!(snap.nodes.len(), 1);
    assert!(snap.lookup("V", &json!(i64::MAX)).is_none());
    Ok(())
}

#[test]
fn outstanding_writer_keeps_ownership_of_the_file() -> Result<()> {
    let fixture = Fixture::new();
    let mut tx = Store::open(&fixture.0)?.begin()?;
    seed(tx.graph())?;
    assert!(Store::open(&fixture.0).is_err());
    drop(tx);
    assert!(Store::open(&fixture.0)?.snapshot()?.tables.is_empty());
    Ok(())
}

#[test]
fn foreign_empty_truncated_and_future_files_are_never_initialized() {
    let fixture = Fixture::new();
    for bytes in [
        b"".as_slice(),
        b"opaque foreign file with payload",
        b"PavoDB\r\n\x01\0\0\0\0\0\0\0",
        b"PavoDB\r\n\xff\0\0\0\0\0\0\0payload",
    ] {
        fs::write(&fixture.0, bytes).unwrap();
        assert!(matches!(Store::open(&fixture.0), Err(e) if e.stage == "storage"));
        assert_eq!(fs::read(&fixture.0).unwrap(), bytes);
    }
}

#[test]
fn publication_io_error_requires_reopen() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::open(&fixture.0)?;
    let old = store.snapshot()?;
    let mut tx = store.begin()?;
    seed(tx.graph())?;
    let err = tx
        .publish(|| Err(storage("injected commit failure")))
        .unwrap_err();
    assert_eq!(err.stage, "storage");
    drop(tx);
    assert!(store.snapshot().is_err());
    // A failed snapshot inside begin() must release the lease on every attempt.
    for _ in 0..2 {
        assert!(matches!(store.begin(), Err(e) if e.stage == "storage"));
    }
    assert!(old.tables.is_empty());
    drop(store);
    assert!(Store::open(&fixture.0)?.snapshot()?.tables.is_empty());
    Ok(())
}

#[test]
fn unsupported_header_over_real_database_never_reaches_redb() -> Result<()> {
    let fixture = Fixture::new();
    let mut tx = Store::open(&fixture.0)?.begin()?;
    seed(tx.graph())?;
    tx.commit()?;
    let mut original = fs::read(&fixture.0).unwrap();
    original[8..16].copy_from_slice(&3_u64.to_le_bytes());
    fs::write(&fixture.0, &original).unwrap();
    assert!(matches!(Store::open(&fixture.0), Err(e) if e.stage == "storage"));
    assert_eq!(fs::read(&fixture.0).unwrap(), original);
    Ok(())
}

#[test]
fn delta_counts_changes_and_preserves_deleted_watermark() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::open(&fixture.0)?;
    let mut tx = store.begin()?;
    let (a, b) = seed(tx.graph())?;
    assert_eq!(tx.commit_with_stats()?.changed_records, 7);
    let pinned = store.snapshot()?;
    let mut tx = store.begin()?;
    tx.graph().delete(b, true)?;
    let stats = tx.commit_with_stats()?;
    assert_eq!(stats.changed_records, 3);
    assert_eq!(stats.encoded_bytes, 0);
    let mut tx = store.begin()?;
    let new = tx
        .graph()
        .insert_node("V", Props::from_iter([("id".to_owned(), json!(17))]))?;
    let deleted = new["_id"].as_u64().unwrap();
    tx.graph().delete(deleted, false)?;
    assert_eq!(tx.commit_with_stats()?, super::CommitStats::default());
    assert_eq!(pinned.edges.len(), 3);
    drop(store);
    let store = Store::open(&fixture.0)?;
    assert_eq!(store.snapshot()?.edges.len(), 1);
    let mut tx = store.begin()?;
    let edge = tx.graph().insert_edge("E", a, a, Props::new())?;
    assert_eq!(edge["_id"], deleted + 1);
    let stats = tx.commit_with_stats()?;
    assert_eq!(stats.changed_records, 1);
    assert_eq!(
        stats.encoded_bytes,
        serde_json::to_vec(&edge).unwrap().len()
    );
    drop(store);
    assert_eq!(
        Store::open_read_only(&fixture.0)?.snapshot()?.edges.len(),
        2
    );
    Ok(())
}

#[test]
fn read_only_never_creates_and_prevents_writers() -> Result<()> {
    let fixture = Fixture::new();
    assert!(Store::open_read_only(&fixture.0).is_err());
    assert!(!fixture.0.exists());
    let store = Store::open(&fixture.0)?;
    assert!(!store.is_read_only());
    assert!(Store::open_read_only(&fixture.0).is_err());
    drop(store);
    let bytes = fs::read(&fixture.0).unwrap();
    assert_eq!(&bytes[8..16], &2u64.to_le_bytes());
    let ro = Store::open_read_only(&fixture.0)?;
    assert!(ro.is_read_only());
    assert!(matches!(ro.begin(),Err(e) if e.stage=="transaction"));
    assert!(Store::open(&fixture.0).is_err());
    let another = Store::open_read_only(&fixture.0)?;
    assert!(another.snapshot()?.nodes.is_empty());
    drop((ro, another));
    assert_eq!(fs::read(&fixture.0).unwrap(), bytes);
    Ok(())
}

#[test]
fn legacy_is_read_only_and_never_promoted_in_place() -> Result<()> {
    let fixture = Fixture::new();
    let mut graph = Graph::default();
    seed(&mut graph)?;
    super::disk::make_legacy(&fixture.0, &graph)?;
    let bytes = fs::read(&fixture.0).unwrap();
    for read_only in [true, false] {
        let legacy = if read_only {
            Store::open_read_only(&fixture.0)?
        } else {
            Store::open(&fixture.0)?
        };
        assert!(legacy.is_read_only());
        assert_eq!(*legacy.snapshot()?, graph);
        assert!(matches!(legacy.begin(),Err(e) if e.stage=="transaction"));
        drop(legacy);
        assert_eq!(fs::read(&fixture.0).unwrap(), bytes);
    }
    let mut bad = bytes;
    bad[8..16].copy_from_slice(&2u64.to_le_bytes());
    fs::write(&fixture.0, &bad).unwrap();
    assert!(Store::open(&fixture.0).is_err());
    assert_eq!(fs::read(&fixture.0).unwrap(), bad);
    Ok(())
}

fn properties_table(graph: &mut Graph) -> Result<()> {
    graph.create_table(
        Schema {
            constraints: Default::default(),
            name: "P".into(),
            fields: vec![
                Field {
                    name: "id".into(),
                    ty: "INT64".into(),
                },
                Field {
                    name: "value".into(),
                    ty: "DOUBLE".into(),
                },
                Field {
                    name: "text".into(),
                    ty: "STRING".into(),
                },
            ],
            primary_key: Some("id".into()),
            endpoints: vec![],
        },
        false,
    )
}

#[test]
fn property_only_update_is_persisted_without_other_records() -> Result<()> {
    let fixture = Fixture::new();
    let mut tx = Store::open(&fixture.0)?.begin()?;
    properties_table(tx.graph())?;
    for i in 1..=200 {
        tx.graph().insert_node(
            "P",
            Props::from_iter([("id".into(), json!(i)), ("value".into(), json!(0.0))]),
        )?;
    }
    tx.commit()?;
    let mut tx = Store::open(&fixture.0)?.begin()?;
    tx.graph().nodes.get_mut(&137).unwrap()["value"] = json!(-0.0);
    tx.graph().nodes.get_mut(&56).unwrap()["text"] = json!("🦚");
    assert_eq!(tx.commit_with_stats()?.changed_records, 2);
    let view = Store::open_read_only(&fixture.0)?.snapshot()?;
    assert!(
        view.nodes[&137]["value"]
            .as_f64()
            .unwrap()
            .is_sign_negative()
    );
    assert_eq!(view.nodes[&56]["text"], json!("🦚"));
    assert_eq!(view.nodes.len(), 200);
    Ok(())
}

#[test]
fn failed_staging_aborts_partial_catalog_and_data_writes() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::open(&fixture.0)?;
    let mut tx = store.begin()?;
    properties_table(tx.graph())?;
    tx.graph()
        .insert_node("P", Props::from_iter([("id".into(), json!(1))]))?;
    tx.graph().insert_node(
        "P",
        Props::from_iter([
            ("id".into(), json!(2)),
            ("text".into(), json!("x".repeat(8 * 1024 * 1024))),
        ]),
    )?;
    assert!(matches!(tx.commit(),Err(e) if e.stage=="storage" && e.message.contains("8 MiB")));
    assert!(store.snapshot()?.tables.is_empty());
    let mut tx = store.begin()?;
    seed(tx.graph())?;
    tx.commit()?;
    drop(store);
    let view = Store::open_read_only(&fixture.0)?.snapshot()?;
    assert_eq!(view.tables.len(), 2);
    assert!(!view.tables.contains_key("P"));
    assert_eq!(view.nodes.len(), 2);
    Ok(())
}

#[test]
fn touched_page_preserves_unmodified_payloads_and_pinned_readers() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::open(&fixture.0)?;
    let mut write = store.begin()?;
    properties_table(write.graph())?;
    for i in 1..=600 {
        let props = Props::from_iter([
            ("id".into(), json!(i)),
            ("text".into(), json!("a".repeat(2048))),
        ]);
        write.graph().insert_node("P", props)?;
    }
    write.commit()?;
    let old = store.snapshot()?;
    let mut write = store.begin()?;
    write.graph().update(256, "text", json!("changed"))?;
    assert_eq!(write.view().nodes.unshared_pages(&old.nodes).count(), 256);
    for i in 1..=600 {
        assert_eq!(
            std::ptr::eq(&write.view().nodes[&i], &old.nodes[&i]),
            i != 256
        );
    }
    assert_eq!(write.commit_with_stats()?.changed_records, 1);
    assert_eq!(old.nodes[&256]["text"].as_str().unwrap().len(), 2048);
    let mid = store.snapshot()?;
    let mut write = store.begin()?;
    for i in 256..512 {
        write.graph().delete(i, false)?;
    }
    write.graph().update(600, "value", json!(7))?;
    let added = write
        .graph()
        .insert_node("P", Props::from_iter([("id".into(), json!(257))]))?;
    assert_eq!(added["_id"], 601);
    assert_eq!(write.commit_with_stats()?.changed_records, 258);
    assert_eq!(mid.nodes[&256]["text"], json!("changed"));
    assert_eq!(mid.lookup("P", &json!(257)).unwrap()["_id"], 257);
    drop(store);
    let final_graph = Store::open_read_only(&fixture.0)?.snapshot()?;
    assert_eq!(final_graph.nodes.len(), 345);
    assert!(final_graph.nodes.get(&256).is_none());
    assert_eq!(final_graph.lookup("P", &json!(257)).unwrap()["_id"], 601);
    assert!(final_graph.lookup("P", &json!("257")).is_none());
    assert_eq!(final_graph.nodes[&600]["value"], json!(7.0));
    Ok(())
}

#[test]
fn invalid_record_or_index_does_not_publish() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::open(&fixture.0)?;
    let mut write = store.begin()?;
    let (a, b) = seed(write.graph())?;
    properties_table(write.graph())?;
    let p = write
        .graph()
        .insert_node("P", Props::from_iter([("id".into(), json!(1))]))?;
    let id = p["_id"].as_u64().unwrap();
    write.commit()?;
    let original = store.snapshot()?;
    // Both endpoints are legal. A swapped endpoint must still fail the
    // membership check even when the adjacency cardinality is unchanged.
    let mut write = store.begin()?;
    write.graph().edges.get_mut(&3).unwrap()["_src"] = json!(b);
    assert!(write.commit().is_err());
    let mut write = store.begin()?;
    write.graph().nodes.get_mut(&a).unwrap()["id"] = json!(25);
    assert!(write.commit().is_err());
    let mut write = store.begin()?;
    let row = write
        .graph()
        .nodes
        .get_mut(&id)
        .unwrap()
        .as_object_mut()
        .unwrap();
    row.remove("text");
    row.insert("wrong".to_owned(), json!(null));
    assert!(write.commit().is_err());
    let mut write = store.begin()?;
    write.graph().nodes.get_mut(&id).unwrap()["value"] = json!(7);
    assert!(write.commit().is_err());
    assert!(std::sync::Arc::ptr_eq(&original, &store.snapshot()?));
    drop(store);
    assert_eq!(original, Store::open_read_only(&fixture.0)?.snapshot()?);
    Ok(())
}

#[test]
fn explicit_create_and_existing_modes_never_fall_back() -> Result<()> {
    let fixture = Fixture::new();
    assert!(Store::open_existing(&fixture.0).is_err());
    assert!(!fixture.0.exists());
    let store = Store::create_new(&fixture.0)?;
    assert!(Store::open_existing(&fixture.0).is_err());
    let mut tx = store.begin()?;
    seed(tx.graph())?;
    tx.commit()?;
    drop(store);
    let bytes = fs::read(&fixture.0).unwrap();
    assert!(Store::create_new(&fixture.0).is_err());
    assert_eq!(fs::read(&fixture.0).unwrap(), bytes);
    let store = Store::open_existing(&fixture.0)?;
    assert_eq!(store.snapshot()?.node_count(Some("V")), 2);
    assert!(Store::open_read_only(&fixture.0).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn explicit_modes_reject_final_symlinks() -> Result<()> {
    let target = Fixture::new();
    let link = Fixture::new();
    drop(Store::create_new(&target.0)?);
    std::os::unix::fs::symlink(&target.0, &link.0).unwrap();
    assert!(Store::open_existing(&link.0).is_err());
    assert!(Store::open_read_only(&link.0).is_err());
    assert!(Store::create_new(&link.0).is_err());
    assert!(Store::open(&link.0).is_err());
    Ok(())
}

#[test]
fn foreign_graph_and_same_page_changes_are_not_skipped() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::create_new(&fixture.0)?;
    let mut tx = store.begin()?;
    properties_table(tx.graph())?;
    for k in 1..=5 {
        tx.graph()
            .insert_node_id("P", Props::from_iter([("id".into(), json!(k))]))?;
    }
    tx.commit()?;
    let old = store.snapshot()?;
    let mut tx = store.begin()?;
    tx.graph().update(3, "text", json!(null))?;
    assert_eq!(tx.view().nodes.unshared_pages(&old.nodes).count(), 0);
    tx.graph().nodes.get_mut(&1).unwrap()["text"] = json!("raw");
    tx.graph().update(2, "text", json!("typed"))?;
    assert_eq!(tx.view().nodes.touched_since(&old.nodes).unwrap().len(), 2);
    assert_eq!(tx.commit_with_stats()?.changed_records, 2);
    let mid = store.snapshot()?;
    assert!(mid.nodes.touched_since(&old.nodes).is_none());
    let mut bad = (*old).clone();
    bad.nodes.get_mut(&4).unwrap()["_id"] = json!(0);
    let mut tx = store.begin()?;
    *tx.graph() = bad.fork_for_write();
    assert!(tx.commit().is_err());
    let mut replacement = (*mid).clone();
    replacement.update(5, "text", json!("new"))?;
    let mut tx = store.begin()?;
    *tx.graph() = replacement.fork_for_write();
    assert_eq!(tx.commit_with_stats()?.changed_records, 1);
    drop(store);
    let reopened = Store::open_read_only(&fixture.0)?.snapshot()?;
    assert_eq!(reopened.nodes[&1]["text"], "raw");
    assert_eq!(reopened.nodes[&2]["text"], "typed");
    assert_eq!(reopened.nodes[&5]["text"], "new");
    Ok(())
}

#[test]
fn repeated_scalar_update_keeps_page_but_signed_zero_detaches() -> Result<()> {
    let store = Store::memory();
    let mut tx = store.begin()?;
    properties_table(tx.graph())?;
    let id = tx.graph().insert_node_id(
        "P",
        Props::from_iter([("id".into(), json!(1)), ("value".into(), json!(0))]),
    )?;
    tx.commit()?;
    let old = store.snapshot()?;
    let mut tx = store.begin()?;
    tx.graph().update(id, "value", json!(0))?;
    assert!(std::ptr::eq(&tx.view().nodes[&id], &old.nodes[&id]));
    tx.graph().update(id, "value", json!(-0.0))?;
    tx.commit()?;
    assert!(
        store.snapshot()?.nodes[&id]["value"]
            .as_f64()
            .unwrap()
            .is_sign_negative()
    );
    Ok(())
}

#[test]
fn rebuilt_indexes_cannot_reassign_committed_identities_or_change_schemas() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::create_new(&fixture.0)?;
    let mut tx = store.begin()?;
    let (a, b) = seed(tx.graph())?;
    let mut alt_edge = tx.view().tables["E"].clone();
    alt_edge.name = "Other".into();
    tx.graph().create_table(alt_edge, false)?;
    tx.commit()?;
    let original = store.snapshot()?;
    // The graph passes standalone validation after each edit. The transition
    // relative to the previously committed graph is what must be rejected.
    for change in ["primary", "source", "label", "label-rebuilt", "schema"] {
        let mut tx = store.begin()?;
        let g = tx.graph();
        match change {
            "primary" => g.nodes.get_mut(&a).unwrap()["id"] = json!(33),
            "source" => g.edges.get_mut(&3).unwrap()["_src"] = json!(b),
            "label" | "label-rebuilt" => g.edges.get_mut(&3).unwrap()["_label"] = json!("Other"),
            "schema" => {
                let mut removed = g.tables.remove("Other").unwrap();
                removed.name = "Replaced".into();
                g.tables.insert(removed.name.clone(), removed);
            }
            _ => unreachable!(),
        }
        if change != "label" {
            g.rebuild()?;
        }
        g.validate()?;
        assert!(tx.commit().is_err(), "{change}");
        assert!(std::sync::Arc::ptr_eq(&original, &store.snapshot()?));
    }
    drop(store);
    assert_eq!(original, Store::open_read_only(&fixture.0)?.snapshot()?);
    Ok(())
}

#[test]
fn no_op_writes_preserve_the_snapshot_but_not_an_advanced_watermark() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::create_new(&fixture.0)?;
    let mut tx = store.begin()?;
    properties_table(tx.graph())?;
    let id = tx
        .graph()
        .insert_node_id("P", Props::from_iter([("id".into(), json!(1))]))?;
    tx.commit()?;
    let first = store.snapshot()?;
    let mut tx = store.begin()?;
    tx.graph().update(id, "text", json!(null))?;
    tx.graph().create_table(first.tables["P"].clone(), true)?;
    assert_eq!(tx.commit_with_stats()?, super::CommitStats::default());
    assert!(std::sync::Arc::ptr_eq(&first, &store.snapshot()?));

    let mut tx = store.begin()?;
    let discarded = tx
        .graph()
        .insert_node_id("P", Props::from_iter([("id".into(), json!(2))]))?;
    tx.graph().delete(discarded, false)?;
    assert_eq!(tx.commit_with_stats()?, super::CommitStats::default());
    assert_eq!(store.snapshot()?.next_id(), discarded);
    drop(store);
    assert_eq!(
        Store::open_read_only(&fixture.0)?.snapshot()?.next_id(),
        discarded
    );
    Ok(())
}

mod capacity;
mod concurrency;

#[test]
fn record_reader_is_lazy_and_rejects_invalid_visited_records() -> Result<()> {
    use crate::{Disk, RecordKind, RecordReader, records};
    use pavodb_contracts::Budget;
    for (table, id, damaged) in [
        (records::NODES, 2, json!({"_id":2, "_label":"V","id":null})),
        (
            records::EDGES,
            4,
            json!({"_id":4,"_label":"E","_src":1,"_dst":7}),
        ),
    ] {
        let file = Fixture::new();
        let store = Store::create_new(&file.0)?;
        let mut tx = store.begin()?;
        seed(tx.graph())?;
        tx.commit()?;
        let Some(Disk::Writable(db)) = &store.0.disk else {
            unreachable!()
        };
        let write = db.begin_write().map_err(storage)?;
        let encoded = serde_json::to_vec(&damaged).unwrap();
        write
            .open_table(table)
            .map_err(storage)?
            .insert(id, encoded.as_slice())
            .map_err(storage)?;
        write.commit().map_err(storage)?;
        drop(store);
        let r = RecordReader::open(&file.0)?;
        let budget = Budget::default();
        assert!(r.get(RecordKind::Node, 1, &budget)?.is_some());
        assert!(r.get(RecordKind::Edge, 3, &budget)?.is_some());
        // A broken target invalidates the referencing edge too.
        assert_eq!(
            r.get(RecordKind::Edge, 4, &budget).unwrap_err().stage,
            "storage"
        );
        drop(r);
        assert!(Store::open_read_only(&file.0).is_err());
    }
    let file = Fixture::new();
    assert!(RecordReader::open(&file.0).is_err());
    assert!(!file.0.exists());
    crate::disk::make_legacy(&file.0, &Graph::default())?;
    assert!(RecordReader::open(&file.0).is_err());
    Ok(())
}
