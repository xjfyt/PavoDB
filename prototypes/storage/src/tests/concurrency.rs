use super::{Fixture, Store, seed, storage};
use pavodb_contracts::{Direction, Result};
use std::sync::Arc;
use std::thread;

// Drive a real redb commit through the same publication hook as commit_with_stats.
// Pin a second reader inside that hook without using a sleep to guess when I/O starts.
#[test]
fn readers_pin_the_previous_commit_while_sync_is_in_flight() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::create_new(&fixture.0)?;
    let mut initial = store.begin()?;
    let (a, b) = seed(initial.graph())?;
    initial.commit()?;
    let old = store.snapshot()?;
    let mut tx = store.begin()?;
    tx.graph().delete(b, true)?;
    let disk = store.0.disk.as_ref().unwrap();
    let (txn, _) = disk.stage(&old, tx.view(), store.options())?;
    tx.graph().forget_changes();
    let mut pinned = None;
    tx.publish(|| {
        pinned = Some(thread::scope(|scope| {
            scope
                .spawn(|| {
                    assert!(matches!(store.begin(), Err(e) if e.stage == "transaction"));
                    // Fail immediately if the writer takes the publication lock
                    // across I/O rather than deadlocking this test.
                    assert!(store.0.current.try_read().is_ok());
                    store.snapshot()
                })
                .join()
                .unwrap()
        })?);
        txn.commit().map_err(storage)?;
        // The writer hasn't published yet even if redb has flushed.
        assert!(Arc::ptr_eq(&old, &store.snapshot()?));
        Ok(())
    })?;
    drop(tx);
    let pinned = pinned.unwrap();
    assert!(Arc::ptr_eq(&old, &pinned));
    assert_eq!(pinned.neighbors(a, Direction::Out).count(), 3);
    let latest = store.snapshot()?;
    assert_eq!(latest.neighbors(a, Direction::Out).count(), 1);
    assert_eq!(latest.nodes.len(), 1);
    drop(store);
    assert_eq!(latest, Store::open_read_only(&fixture.0)?.snapshot()?);
    Ok(())
}

#[test]
fn lost_ack_seals_clones_even_when_reopen_finds_the_commit() -> Result<()> {
    let fixture = Fixture::new();
    let store = Store::create_new(&fixture.0)?;
    let old = store.snapshot()?;
    let mut tx = store.begin()?;
    seed(tx.graph())?;
    let disk = store.0.disk.as_ref().unwrap();
    let (txn, _) = disk.stage(&old, tx.view(), store.options())?;
    let other = store.clone();
    let err = tx
        .publish(|| {
            txn.commit().map_err(storage)?;
            Err(storage("injected failure after flush"))
        })
        .unwrap_err();
    assert!(err.message.contains("commit outcome uncertain"));
    drop(tx);
    assert!(other.snapshot().is_err());
    assert!(matches!(store.begin(), Err(e) if e.stage == "storage"));
    assert!(old.tables.is_empty());
    drop((store, other));
    let recovered = Store::open_existing(&fixture.0)?.snapshot()?;
    assert_eq!(recovered.nodes.len(), 2);
    assert_eq!(recovered.edges.len(), 3);
    Ok(())
}

#[cfg(panic = "unwind")]
#[test]
fn unwind_during_sync_seals_before_releasing_the_writer() -> Result<()> {
    let store = Store::memory();
    let old = store.snapshot()?;
    let mut tx = store.begin()?;
    seed(tx.graph())?;
    let panic = thread::spawn(move || tx.publish(|| panic!("injected sync panic"))).join();
    assert!(panic.is_err());
    assert!(store.snapshot().is_err());
    assert!(matches!(store.begin(), Err(e) if e.stage == "storage"));
    assert!(old.tables.is_empty());
    Ok(())
}

#[test]
fn rolled_back_and_rejected_writers_leave_the_same_snapshot_for_the_next_writer() -> Result<()> {
    let store = Store::memory();
    let old = store.snapshot()?;
    for reject in [false, true] {
        let other = store.clone();
        thread::spawn(move || -> Result<()> {
            let mut tx = other.begin()?;
            let (a, _) = seed(tx.graph())?;
            if reject {
                tx.graph().nodes.get_mut(&a).unwrap()["_id"] = 0.into();
                assert!(tx.commit().is_err());
            }
            Ok(())
        })
        .join()
        .unwrap()?;
        assert!(Arc::ptr_eq(&old, &store.snapshot()?));
    }
    let mut tx = store.begin()?;
    seed(tx.graph())?;
    tx.commit()?;
    assert!(old.nodes.is_empty());
    assert_eq!(store.snapshot()?.nodes.len(), 2);
    Ok(())
}
