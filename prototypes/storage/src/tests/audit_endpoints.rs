use super::*;
use crate::{Store, StoreOptions, disk, index, storage, tests::Fixture};
use pavodb_contracts::{Props, json};
use redb::ReadableTable;

fn fixture() -> Result<Fixture> {
    let f = Fixture::new();
    let mut tx = Store::create_new(&f.0)?.begin()?;
    let g = tx.graph();
    for name in ["源", "终"] {
        let schema = json!({
            "name":name, "primary_key":"id", "endpoints":[],
            "fields":[{"name":"id","ty":"INT64"},{"name":"v","ty":"STRING"}]
        });
        g.create_table(serde_json::from_value(schema).unwrap(), false)?;
    }
    g.create_table(
        serde_json::from_value(json!({
            "name":"E", "primary_key":null, "fields":[],
            "endpoints":[["源","终"],["源","源"]]
        }))
        .unwrap(),
        false,
    )?;
    for (id, name, value) in [
        (1, "源", "a"),
        (2, "终", "deleted"),
        (3, "终", "长于起点\0"),
        (4, "源", "a"),
    ] {
        g.insert_node_id(
            name,
            Props::from_iter([("id".into(), json!(id)), ("v".into(), json!(value))]),
        )?;
    }
    g.delete(2, false)?;
    for (a, b) in [(1, 3), (1, 3), (1, 1), (4, 3)] {
        g.insert_edge_id("E", a, b, Props::new())?;
    }
    tx.commit()?;
    RecordReader::replace_property_indexes(
        &f.0,
        StoreOptions::default(),
        &[("源", "v"), ("终", "v")],
        &Budget::default(),
    )?;
    Ok(f)
}

// scan() deliberately materializes the endpoints independently on each row.
fn uncached(r: &RecordReader, b: &Budget) -> Result<()> {
    let mut audit = index::Audit::new(r.indexes.as_ref().unwrap(), r.catalogue(), b);
    for kind in [RecordKind::Node, RecordKind::Edge] {
        for result in r.scan(kind, 0, b)? {
            let row = result?;
            audit.check(kind == RecordKind::Node, row["_id"].as_u64().unwrap(), &row)?;
        }
    }
    audit.finish()
}

fn profiled(r: &RecordReader, b: &Budget) -> Result<()> {
    r.verify_indexes_profiled(b).map(|_| ())
}

fn bill(
    r: &RecordReader,
    verify: fn(&RecordReader, &Budget) -> Result<()>,
    steps: usize,
    bytes: usize,
) -> (Result<()>, usize, usize) {
    let b = Budget::new(steps, bytes);
    let result = verify(r, &b);
    // Failed charges are atomic. Drain each remaining counter by powers of two.
    let used = |limit: usize, charge: fn(&Budget, usize) -> Result<()>| {
        let mut n = limit;
        let mut bit = limit.next_power_of_two();
        while bit != 0 {
            if charge(&b, bit).is_ok() {
                n -= bit;
            }
            bit >>= 1;
        }
        n
    };
    (
        result,
        used(steps, Budget::tick),
        used(bytes, Budget::charge),
    )
}

fn primary_walk_fixture(shuffle: bool) -> Result<Fixture> {
    let f = Fixture::new();
    let mut tx = Store::create_new(&f.0)?.begin()?;
    let g = tx.graph();
    for (name, ty) in [("N", "INT64"), ("字", "STRING")] {
        let schema = json!({
            "name":name, "primary_key":"key", "endpoints":[],
            "fields":[{"name":"key","ty":ty}]
        });
        g.create_table(serde_json::from_value(schema).unwrap(), false)?;
    }
    // Nonnegative keys come first in the signed integer's byte encoding.
    // Keep node IDs and the first two live keys identical in both orders.
    let mut rows = [
        ("N", json!(0)),
        ("N", json!(1)),
        ("N", json!(2)),
        ("N", json!(i64::MAX)),
        ("N", json!(i64::MIN)),
        ("N", json!(-1)),
        ("字", json!("")),
        ("字", json!("a\0b")),
        ("字", json!("雪")),
    ];
    if shuffle {
        rows.swap(3, 7);
    }
    for (label, key) in rows {
        g.insert_node_id(label, Props::from_iter([("key".into(), key)]))?;
    }
    g.delete(2, false)?;
    tx.commit()?;
    Ok(f)
}

#[test]
fn primary_walk_matches_point_lookups_across_labels_and_deletions() -> Result<()> {
    for shuffle in [false, true] {
        let f = primary_walk_fixture(shuffle)?;
        let r = RecordReader::open(&f.0)?;
        let (ok, steps, bytes) = bill(&r, uncached, 32, 4096);
        ok?;
        assert_eq!(steps, 8);
        for (s, n) in [(steps, bytes), (steps - 1, bytes), (steps, bytes - 1)] {
            let direct = bill(&r, uncached, s, n);
            assert_eq!(bill(&r, RecordReader::verify_indexes, s, n), direct);
            assert_eq!(bill(&r, profiled, s, n), direct);
        }
    }
    Ok(())
}

#[test]
fn primary_walk_rejects_duplicate_and_replaced_keys_with_unchanged_ids() -> Result<()> {
    // Preserve node and index counts, raw lengths, and physical IDs. Even if
    // the cursor finds the right node ID, it must also match the entire key.
    for (shuffle, id, key) in [
        (false, 3, json!(0)),
        (false, 9, json!("金")),
        (true, 9, json!("金")),
    ] {
        let f = primary_walk_fixture(shuffle)?;
        {
            let db = disk::open_maintenance(&f.0)?;
            let tx = db.begin_write().map_err(storage)?;
            {
                let mut nodes = tx.open_table(records::NODES).map_err(storage)?;
                let raw = nodes.get(id).map_err(storage)?.unwrap().value().to_vec();
                let mut row: Value = serde_json::from_slice(&raw).unwrap();
                row["key"] = key;
                let changed = serde_json::to_vec(&row).unwrap();
                assert_eq!(changed.len(), raw.len());
                nodes.insert(id, changed.as_slice()).map_err(storage)?;
            }
            tx.commit().map_err(storage)?;
        }
        let r = RecordReader::open(&f.0)?;
        let direct = bill(&r, uncached, 32, 4096);
        assert_eq!(
            direct.0,
            Err(storage(format!("primary index disagrees with node {id}")))
        );
        assert_eq!(bill(&r, RecordReader::verify_indexes, 32, 4096), direct);
        assert_eq!(bill(&r, profiled, 32, 4096), direct);
    }
    Ok(())
}

#[test]
fn index_audit_matches_every_uncached_work_and_byte_boundary() -> Result<()> {
    let f = fixture()?;
    let r = RecordReader::open(&f.0)?;
    let (result, steps, bytes) = bill(&r, uncached, 128, 4096);
    result?;
    for (work, materialized) in (0..=steps + 1)
        .map(|s| (s, bytes))
        .chain((0..=bytes + 1).map(|n| (steps, n)))
    {
        let want = bill(&r, uncached, work, materialized);
        assert_eq!(want.0.is_ok(), work >= steps && materialized >= bytes);
        assert_eq!(
            bill(
                &r,
                |reader, budget| reader.verify_batched(budget, 0),
                work,
                materialized
            ),
            want,
            "direct work={work}, bytes={materialized}"
        );
        assert_eq!(
            bill(&r, RecordReader::verify_indexes, work, materialized),
            want,
            "work={work}, bytes={materialized}"
        );
        assert_eq!(
            bill(&r, profiled, work, materialized),
            want,
            "profiled work={work}, bytes={materialized}"
        );
    }
    Ok(())
}

#[test]
fn escaped_and_property_edges_share_the_checked_row_budget() -> Result<()> {
    for properties in [false, true] {
        let f = fixture()?;
        let mut tx = Store::open_existing(&f.0)?.begin()?;
        // The quote forces an escape even when encoded in canonical v2 JSON.
        let label = "E\"";
        let mut schema = tx.graph().tables["E"].clone();
        schema.name = label.into();
        let mut fields = Props::new();
        if properties {
            schema.fields.push(pavodb_contracts::Field {
                name: "cost".into(),
                ty: "INT64".into(),
            });
            fields.insert("cost".into(), json!(42));
        }
        tx.graph().create_table(schema, false)?;
        let id = tx.graph().insert_edge_id(label, 1, 3, fields)?;
        tx.commit()?;
        RecordReader::rebuild_indexes(&f.0, StoreOptions::default(), &Budget::default())?;
        let r = RecordReader::open(&f.0)?;
        let raw = r.edges.get(id).map_err(storage)?.unwrap();
        assert_eq!(r.field_limits.edges, 4 + usize::from(properties));
        assert!(r.catalogue().plain_v2_edge(id, raw.value()).is_none());
        let (ok, work, bytes) = bill(&r, uncached, 128, 4096);
        ok?;
        for (w, n) in [(work, bytes), (work - 1, bytes), (work, bytes - 1)] {
            let reference = bill(&r, uncached, w, n);
            assert_eq!(reference.0.is_ok(), (w, n) == (work, bytes));
            assert_eq!(bill(&r, RecordReader::verify_indexes, w, n), reference);
            assert_eq!(bill(&r, profiled, w, n), reference);
        }
        let report = r.verify_indexes_profiled(&Budget::new(work, bytes))?;
        assert_eq!((report.nodes, report.edges), (3, 5));
    }
    Ok(())
}

#[test]
fn index_audit_reads_real_high_ids_and_falls_back_on_large_catalogues() -> Result<()> {
    use pavodb_contracts::Graph;
    use std::collections::BTreeMap;
    let f = Fixture::new();
    let mut schema = Graph::default();
    crate::tests::seed(&mut schema)?;
    let max = u64::MAX;
    let nodes = BTreeMap::from([
        (1, json!({"_id":1, "_label":"V", "id":1})),
        (max, json!({"_id":max, "_label":"V", "id":2})),
    ]);
    let edges = BTreeMap::from(
        [(2, 1, max), (3, max, 1), (4, max, max)]
            .map(|(id, src, dst)| (id, json!({"_id":id, "_label":"E", "_src":src, "_dst":dst}))),
    );
    let mut tx = Store::create_new(&f.0)?.begin()?;
    *tx.graph() = Graph::from_records(schema.epoch, max, schema.tables, nodes, edges)?;
    tx.commit()?;
    for large_catalogue in [false, true] {
        if large_catalogue {
            let mut tx = Store::open_existing(&f.0)?.begin()?;
            let g = tx.graph();
            for i in g.tables.len()..=LABELS {
                let mut copy = g.tables["V"].clone();
                copy.name = format!("Other{i}");
                g.create_table(copy, false)?;
            }
            tx.commit()?;
        }
        RecordReader::rebuild_indexes(&f.0, StoreOptions::default(), &Budget::default())?;
        let r = RecordReader::open(&f.0)?;
        assert_eq!(CheckedNodes::new(&r).pages.is_empty(), large_catalogue);
        let want = bill(&r, uncached, 128, 4096);
        assert_eq!(bill(&r, RecordReader::verify_indexes, 128, 4096), want);
        want.0?;
    }
    Ok(())
}

#[test]
fn sparse_pages_have_exact_ids_and_fall_back_to_the_same_snapshot() -> Result<()> {
    let f = fixture()?;
    let r = RecordReader::open(&f.0)?;
    let source = &r.catalogue().tables["源"];
    let target = &r.catalogue().tables["终"];
    let mut c = CheckedNodes::new(&r);
    let end = (PAGE_LEN * PAGES) as u64;
    let bytes = r.nodes.get(1).map_err(storage)?.unwrap().value().len();
    c.remember(1, source, bytes);
    c.remember(end, target, records::MAX_RECORD);
    c.remember(end + 1, source, 9);
    c.remember(u64::MAX, source, 10);
    assert_eq!(c.lookup(1), Some(("源", bytes)));
    assert_eq!(c.lookup(end), Some(("终", records::MAX_RECORD)));
    for hole in [0, 2, 3, PAGE_LEN as u64 + 1, end + 1, u64::MAX] {
        assert_eq!(c.lookup(hole), None);
    }
    assert_eq!(c.pages.iter().filter(|p| !p.is_empty()).count(), 2);
    let b = Budget::default();
    assert!(matches!(c.label(1, &b)?, Cow::Borrowed("源")));
    assert!(matches!(c.label(3, &b)?, Cow::Owned(name) if name == "终"));
    assert_eq!(c.label(2, &b).unwrap_err(), inconsistent());
    b.cancel();
    for id in [1, 2, 3] {
        assert_eq!(c.label(id, &b).unwrap_err().stage, "cancelled");
    }
    let mut high = CheckedNodes::new(&r);
    high.remember(u64::MAX - 2, source, bytes);
    high.remember(u64::MAX, target, 7);
    assert_eq!(high.lookup(u64::MAX), Some(("终", 7)));
    assert_eq!(high.lookup(1), None);
    Ok(())
}

fn edit(f: &Fixture, kind: RecordKind, id: u64, change: impl FnOnce(&mut Value)) -> Result<()> {
    let db = disk::open_maintenance(&f.0)?;
    let tx = db.begin_write().map_err(storage)?;
    {
        let table = if kind == RecordKind::Node {
            records::NODES
        } else {
            records::EDGES
        };
        let mut t = tx.open_table(table).map_err(storage)?;
        let raw = t.get(id).map_err(storage)?.unwrap().value().to_vec();
        let mut row = serde_json::from_slice(&raw).unwrap();
        change(&mut row);
        let updated = serde_json::to_vec(&row).unwrap();
        assert_eq!(updated.len(), raw.len());
        t.insert(id, updated.as_slice()).map_err(storage)?;
    }
    tx.commit().map_err(storage)
}

#[test]
fn index_audit_and_rebuild_reject_same_length_invalid_entities_before_index_lookup() -> Result<()> {
    let f = fixture()?;
    let check = || -> Result<()> {
        let r = RecordReader::open(&f.0)?;
        let want = bill(&r, uncached, 128, 4096);
        assert_eq!(want.0.as_ref().unwrap_err().stage, "storage");
        assert_eq!(bill(&r, RecordReader::verify_indexes, 128, 4096), want);
        assert_eq!(bill(&r, profiled, 128, 4096), want);
        drop(r);
        // Rebuild ignores all old adjacency keys; the records alone must be rejected.
        assert_eq!(
            RecordReader::rebuild_indexes(&f.0, StoreOptions::default(), &Budget::default()),
            want.0
        );
        Ok(())
    };
    // Deleted ID, relationship as endpoint, reversed pair and wrong self-loop type.
    for (src, dst) in [(1, 2), (1, 5), (3, 1), (3, 3)] {
        edit(&f, RecordKind::Edge, 5, |row| {
            row["_src"] = json!(src);
            row["_dst"] = json!(dst);
        })?;
        check()?;
    }
    edit(&f, RecordKind::Edge, 5, |row| row["_src"] = json!(1))?;
    RecordReader::open(&f.0)?.verify_indexes(&Budget::default())?;
    edit(&f, RecordKind::Node, 1, |row| row["_id"] = json!(9))?;
    check()
}

#[test]
fn full_walk_detects_shared_node_and_edge_ids_even_between_holes() -> Result<()> {
    for shared in [1, 3, 4] {
        let f = fixture()?;
        {
            let db = disk::open_maintenance(&f.0)?;
            let tx = db.begin_write().map_err(storage)?;
            {
                let mut edges = tx.open_table(records::EDGES).map_err(storage)?;
                // Node 2 was deleted. One genuine edge fills that hole, the
                // other collides with a live node. Both records remain valid
                // in isolation and the declared counts and bytes are unchanged.
                for (old, new) in [(5, 2), (6, shared)] {
                    let raw = edges
                        .remove(old)
                        .map_err(storage)?
                        .unwrap()
                        .value()
                        .to_vec();
                    let mut row: Value = serde_json::from_slice(&raw).unwrap();
                    row["_id"] = json!(new);
                    let changed = serde_json::to_vec(&row).unwrap();
                    assert_eq!(changed.len(), raw.len());
                    edges.insert(new, changed.as_slice()).map_err(storage)?;
                }
            }
            tx.commit().map_err(storage)?;
        }
        let r = RecordReader::open(&f.0)?;
        let want = bill(&r, uncached, 128, 4096);
        assert_eq!(want.0, Err(inconsistent()));
        assert_eq!(bill(&r, RecordReader::verify_indexes, 128, 4096), want);
        assert_eq!(bill(&r, profiled, 128, 4096), want);
        drop(r);
        assert_eq!(
            RecordReader::rebuild_indexes(&f.0, StoreOptions::default(), &Budget::default()),
            Err(inconsistent())
        );
    }
    Ok(())
}

#[test]
fn full_walk_rejects_oversized_values_before_charging_or_decoding() -> Result<()> {
    let f = fixture()?;
    {
        let db = disk::open_maintenance(&f.0)?;
        let tx = db.begin_write().map_err(storage)?;
        {
            let mut edges = tx.open_table(records::EDGES).map_err(storage)?;
            let mut raw = edges.get(8).map_err(storage)?.unwrap().value().to_vec();
            // Only JSON whitespace changes. The original row and keys agree.
            raw.resize(records::MAX_RECORD + 1, b' ');
            edges.insert(8, raw.as_slice()).map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
    }
    let expected = Err(storage("v2 record exceeds 8 MiB"));
    let budget = || Budget::new(128, 4096);
    assert_eq!(
        RecordReader::open(&f.0)?.verify_indexes(&budget()),
        expected
    );
    assert_eq!(
        RecordReader::rebuild_indexes(&f.0, StoreOptions::default(), &budget()),
        expected
    );
    Ok(())
}
