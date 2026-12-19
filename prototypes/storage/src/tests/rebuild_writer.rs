use super::*;
use crate::{
    RecordReader, Store, disk,
    tests::{Fixture, seed},
};
use redb::{ReadableTable, ReadableTableMetadata};

fn exercise(test: impl FnOnce(Writer<'_>, &Graph) -> Result<()>) -> Result<()> {
    let f = Fixture::new();
    let mut tx = Store::create_new(&f.0)?.begin()?;
    seed(tx.graph())?;
    tx.commit()?;
    let g = Store::open_read_only(&f.0)?.snapshot()?;
    {
        let db = disk::open_maintenance(&f.0)?;
        let tx = db.begin_write().map_err(storage)?;
        test(Writer::empty(&tx)?, &g)?;
        tx.abort().map_err(storage)?;
    }
    RecordReader::open(&f.0)?.verify_indexes(&Budget::default())
}

#[test]
fn rebuild_batches_use_fixed_storage_or_immediate_writes() -> Result<()> {
    for (count, fail_reserve) in [(1, false), (u64::MAX, false), (u64::MAX, true)] {
        exercise(|writer, g| {
            let mut w = Offline::new(writer, count, usize::MAX);
            assert_eq!(w.limit, if count == 1 { 0 } else { REBUILD_ROWS });
            let b = Budget::new(0, 0);
            w.insert(g, true, &g.nodes[&1], &b)?;
            assert_eq!(w.edges.capacity(), 0);
            if fail_reserve {
                // Force try_reserve_exact's deterministic capacity error, without OOM.
                w.limit = usize::MAX;
            }
            for edge in g.edges.values() {
                w.insert(g, false, edge, &b)?;
            }
            let immediate = count == 1 || fail_reserve;
            assert_eq!(w.edges.capacity() == 0, immediate);
            assert_eq!(
                w.writer.outgoing.len().map_err(storage)?,
                if immediate { 3 } else { 0 }
            );
            w.flush(&b)?;
            for table in [&w.writer.outgoing, &w.writer.incoming] {
                assert_eq!(table.len().map_err(storage)?, 3);
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn rebuild_batches_never_ignore_a_duplicate_or_retry_partial_writes() -> Result<()> {
    for outgoing in [true, false] {
        exercise(|writer, g| {
            let mut w = Offline::new(writer, 3, 2);
            let b = Budget::default();
            w.insert(g, false, &g.edges[&3], &b)?;
            if outgoing {
                w.writer.outgoing.insert((1, 4), ()).map_err(storage)?;
            } else {
                w.writer.incoming.insert((2, 4), ()).map_err(storage)?;
            }
            assert_eq!(
                w.insert(g, false, &g.edges[&4], &b).unwrap_err(),
                inconsistent()
            );
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn rebuild_batches_honor_cancellation_before_full_batch_and_final_tail() -> Result<()> {
    for tail in [true, false] {
        exercise(|writer, g| {
            let mut w = Offline::new(writer, 3, 2);
            let b = Budget::default();
            w.insert(g, false, &g.edges[&3], &b)?;
            if tail {
                w.insert(g, false, &g.edges[&4], &b)?;
                w.insert(g, false, &g.edges[&5], &b)?;
                assert!(w.writer.outgoing.get((1, 4)).map_err(storage)?.is_some());
                assert!(w.writer.incoming.get((2, 5)).map_err(storage)?.is_none());
                b.cancel();
                assert_eq!(w.seal([0; 6], &b).unwrap_err().stage, "cancelled");
            } else {
                b.cancel();
                assert_eq!(
                    w.insert(g, false, &g.edges[&4], &b).unwrap_err().stage,
                    "cancelled"
                );
                assert_eq!(w.writer.outgoing.len().map_err(storage)?, 0);
                assert_eq!(w.writer.incoming.len().map_err(storage)?, 0);
            }
            Ok(())
        })?;
    }
    Ok(())
}
