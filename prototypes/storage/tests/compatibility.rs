//! Exercise the public API against independent v1 and v2 record fixtures.
//! Inspect current writer output without using the current PavoDB decoder.
#[path = "../examples/compatibility/mod.rs"]
mod compatibility;
use compatibility::*;
use pavodb_contracts::{Budget, Graph, Props, json};
use pavodb_storage::{PointWriter, RecordReader, Store, StoreOptions};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixtures(PathBuf);

impl Fixtures {
    fn new() -> Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "pavodb-fmt-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        create(&root)?;
        Ok(Self(root))
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_graph(g: &Graph) -> Result<()> {
    g.validate()?;
    assert_eq!((g.epoch, g.next_id()), (2, 7));
    assert_eq!(g.tables.len(), 2);
    assert_eq!((g.nodes.len(), g.edges.len()), (2, 1));
    let first = g.lookup("V", &json!(i64::MAX)).unwrap();
    assert_eq!(first["_id"], 1);
    assert_eq!(first["name"], "云🦚");
    assert_eq!(first["score"], 10);
    assert!(g.lookup("V", &json!(i64::MAX.to_string())).is_none());
    let second = g.lookup("V", &json!(-4)).unwrap();
    assert_eq!(second["_id"], 2);
    assert!(second["name"].is_null());
    assert_eq!(second["score"], 20);
    assert_eq!(g.edges.get(&3), Some(&serde_json::from_str(EDGE)?));
    Ok(())
}

fn clone_graph(source: &Path, target: &Path) -> Result<()> {
    let snapshot = Store::open_read_only(source)?.snapshot()?;
    check_graph(&snapshot)?;
    let mut tx = Store::create_new(target)?.begin()?;
    *tx.graph() = (*snapshot).clone();
    tx.commit()?;
    assert_eq!(Store::open_read_only(target)?.snapshot()?, snapshot);
    RecordReader::open(target)?.verify_indexes(&Budget::default())?;
    Ok(())
}

fn inspect_new_writer(path: &Path) -> Result<()> {
    let data = fs::read(path)?;
    assert_eq!(&data[..24], V2);
    let payload = path.with_extension("inspect");
    fs::write(&payload, &data[24..])?;
    let db = Database::open(payload)?;
    let tx = db.begin_read()?;
    let catalog = tx.open_table(CATALOG)?;
    assert_eq!(catalog.get("V")?.unwrap().value(), V.as_bytes());
    assert_eq!(catalog.get("E")?.unwrap().value(), E.as_bytes());
    let nodes = tx.open_table(NODES)?;
    assert_eq!(nodes.get(1)?.unwrap().value(), FIRST.as_bytes());
    assert_eq!(nodes.get(2)?.unwrap().value(), SECOND.as_bytes());
    assert_eq!(
        tx.open_table(EDGES)?.get(3)?.unwrap().value(),
        EDGE.as_bytes()
    );
    let indexed = format!("{STAMP}\n");
    assert_eq!(
        tx.open_table(META)?.get("v2")?.unwrap().value(),
        indexed.as_bytes()
    );
    let seal: TableDefinition<u8, &[u8]> = TableDefinition::new("ix1_stamp");
    assert_eq!(
        tx.open_table(seal)?.get(0)?.unwrap().value(),
        indexed.as_bytes()
    );
    let primary: TableDefinition<&[u8], u64> = TableDefinition::new("ix1_primary");
    let keys = tx.open_table(primary)?;
    for (key, id) in [(i64::MAX, 1), (-4, 2)] {
        let encoded = [&1u64.to_be_bytes()[..], b"V\x01", &key.to_be_bytes()].concat();
        assert_eq!(keys.get(encoded.as_slice())?.unwrap().value(), id);
    }
    for (name, vertex) in [("ix1_out", 1), ("ix1_in", 2)] {
        let adj: TableDefinition<(u64, u64), ()> = TableDefinition::new(name);
        assert!(tx.open_table(adj)?.get((vertex, 3))?.is_some());
    }
    Ok(())
}

fn apply_confirmed_insert(path: &Path) -> Result<()> {
    let mut tx = Store::open_existing(path)?.begin()?;
    let props = Props::from_iter([
        ("id".into(), json!(73)),
        ("score".into(), json!(30)),
        ("name".into(), json!("delta")),
    ]);
    // Deleted IDs 4..7 in the synthetic history must not be allocated again.
    assert_eq!(tx.graph().insert_node_id("V", props)?, 8);
    tx.commit()?;
    RecordReader::open(path)?.verify_indexes(&Budget::default())?;
    Ok(())
}

#[test]
fn upgrade_to_new_file_and_replay_after_rollback() -> Result<()> {
    let f = Fixtures::new()?;
    for source in ["v1", "v2"] {
        let path = f.0.join(format!("{source}.pavo"));
        let old = fs::read(&path)?;
        let candidate = f.0.join(format!("candidate-{source}.pavo"));
        clone_graph(&path, &candidate)?;
        inspect_new_writer(&candidate)?;
        assert!(clone_graph(&path, &candidate).is_err());
        // With no acknowledged changes the preserved source is enough.
        assert_eq!(
            Store::open_read_only(&candidate)?.snapshot()?,
            Store::open_read_only(&path)?.snapshot()?
        );
        apply_confirmed_insert(&candidate)?;
        let current = Store::open_read_only(&candidate)?.snapshot()?;
        assert_ne!(current, Store::open_read_only(&path)?.snapshot()?);
        // After an acknowledged change do not serve the stale source. Apply the
        // retained business operation to a third copy and compare every record.
        let fallback = f.0.join(format!("fallback-{source}.pavo"));
        clone_graph(&path, &fallback)?;
        apply_confirmed_insert(&fallback)?;
        assert_eq!(Store::open_read_only(&fallback)?.snapshot()?, current);
        assert_eq!(fs::read(path)?, old);
    }
    Ok(())
}

#[test]
fn legacy_is_immutable_and_v2_requires_explicit_index_transition() -> Result<()> {
    let f = Fixtures::new()?;
    let legacy = f.0.join("v1.pavo");
    let plain = f.0.join("v2.pavo");
    let original = fs::read(&legacy)?;
    let before = fs::read(&plain)?;
    assert_eq!(
        Store::open_read_only(&legacy)?.snapshot()?,
        Store::open_read_only(&plain)?.snapshot()?
    );
    for open in [Store::open, Store::open_read_only, Store::open_existing] {
        let store = open(&legacy)?;
        assert!(store.is_read_only());
        assert!(matches!(store.begin(), Err(e) if e.stage=="transaction"));
    }
    let b = Budget::default();
    assert!(RecordReader::open(&legacy).is_err());
    assert!(RecordReader::rebuild_indexes(&legacy, StoreOptions::default(), &b).is_err());
    assert!(PointWriter::open(&legacy, &b).is_err());
    assert_eq!(fs::read(&legacy)?, original);
    assert!(!RecordReader::open(&plain)?.has_indexes());
    assert!(PointWriter::open(&plain, &b).is_err());
    // Use independent copies for both supported transitions.
    let write = f.0.join("full-write.pavo");
    fs::write(&write, before)?;
    apply_confirmed_insert(&write)?;
    RecordReader::rebuild_indexes(&plain, StoreOptions::default(), &b)?;
    inspect_new_writer(&plain)?;
    PointWriter::open(&plain, &b)?.set_i64("V", &json!(-4), "score", 21, &b)?;
    let reader = RecordReader::open(&plain)?;
    reader.verify_indexes(&b)?;
    assert_eq!(
        reader.get_by_primary_key("V", &json!(-4), &b)?.unwrap()["score"],
        21
    );
    Ok(())
}

#[test]
fn reject_unknown_header_before_any_repair_or_write() -> Result<()> {
    let f = Fixtures::new()?;
    let mut wrong_marker = fs::read(f.0.join("v2.pavo"))?;
    wrong_marker[16] = 0;
    let mut forged = fs::read(f.0.join("v1.pavo"))?;
    forged[8] = 2;
    let b = Budget::default();
    for bad in [
        fs::read(f.0.join("unknown.pavo"))?,
        wrong_marker,
        forged,
        V2.to_vec(),
    ] {
        let path = f.0.join("invalid.pavo");
        fs::write(&path, &bad)?;
        for open in [
            Store::open,
            Store::open_existing,
            Store::create_new,
            Store::open_read_only,
        ] {
            assert!(matches!(open(&path),Err(e) if e.stage=="storage"));
            assert_eq!(fs::read(&path)?, bad);
        }
        assert!(RecordReader::open(&path).is_err());
        assert!(RecordReader::rebuild_indexes(&path, StoreOptions::default(), &b).is_err());
        assert!(PointWriter::open(&path, &b).is_err());
        assert_eq!(fs::read(path)?, bad);
    }
    Ok(())
}
