use super::{Store, storage};
use pavodb_contracts::{Direction, Field, Graph, Props, Result, Schema, json};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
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

fn seed(graph: &mut Graph) -> Result<(u64, u64)> {
    graph.create_table(
        Schema {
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
    original[8..16].copy_from_slice(&2_u64.to_le_bytes());
    fs::write(&fixture.0, &original).unwrap();
    assert!(matches!(Store::open(&fixture.0), Err(e) if e.stage == "storage"));
    assert_eq!(fs::read(&fixture.0).unwrap(), original);
    Ok(())
}
