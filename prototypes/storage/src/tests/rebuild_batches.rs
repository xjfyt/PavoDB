use super::*;
use crate::{
    Store,
    tests::{Fixture, seed},
};
use pavodb_contracts::{Direction, Field, json};
use std::collections::BTreeMap;

#[path = "sparse_audit.rs"]
mod sparse_audit;

const HIGH: u64 = u64::MAX - 1;
const EDGES: [(u64, u64, u64); 7] = [
    (2, HIGH, 1),
    (3, 1, 4),
    (7, HIGH, HIGH),
    (8, 1, HIGH),
    (90, HIGH, 1),
    (91, 4, 4),
    (u64::MAX, HIGH, 4),
];

fn fixture() -> Result<Fixture> {
    let f = Fixture::new();
    let mut schema = Graph::default();
    seed(&mut schema)?;
    schema.tables.get_mut("V").unwrap().fields.push(Field {
        name: "city".into(),
        ty: "STRING".into(),
    });
    let nodes = BTreeMap::from(
        [(1, 1, "A"), (4, 2, "A"), (HIGH, 3, "北京")]
            .map(|(id, key, city)| (id, json!({"_id":id,"_label":"V","id":key,"city":city}))),
    );
    let edges = BTreeMap::from(
        EDGES.map(|(id, src, dst)| (id, json!({"_id":id,"_label":"E","_src":src,"_dst":dst}))),
    );
    let mut tx = Store::create_new(&f.0)?.begin()?;
    *tx.graph() = Graph::from_records(schema.epoch, u64::MAX, schema.tables, nodes, edges)?;
    tx.commit()?;
    Ok(f)
}

#[test]
fn walk_requires_complete_edge_range_and_both_record_counts() -> Result<()> {
    let f = fixture()?;
    let mut reader = RecordReader::open(&f.0)?;
    let span = reader.edge_span()?;
    assert_eq!(span, Some(2..=u64::MAX));
    let walk = |r: &RecordReader, ids| r.walk(&Budget::default(), ids, |_, _, _| Ok(()));
    walk(&reader, span.clone())?;
    for incomplete in [None, Some(3..=u64::MAX), Some(2..=HIGH)] {
        assert!(walk(&reader, incomplete).is_err());
    }
    reader.info.nodes -= 1;
    assert!(walk(&reader, span.clone()).is_err());
    reader.info.nodes += 1;
    reader.info.edges += 1;
    assert!(walk(&reader, span).is_err());
    Ok(())
}

// Exercise actual staging and synchronous commit with a small batch size.
fn rebuild(f: &Fixture, fields: Option<&[(&str, &str)]>, b: &Budget, rows: usize) -> Result<()> {
    let db = disk::open_maintenance(&f.0)?;
    let mut tx = db.begin_write().map_err(storage)?;
    tx.set_durability(Durability::Immediate).map_err(storage)?;
    let read = db.begin_read().map_err(storage)?;
    let r = RecordReader::from_records(&read, StoreOptions::default())?;
    r.stage_rebuild(&tx, fields, b, rows)?;
    drop(r);
    drop(read);
    b.check()?;
    tx.commit().map_err(storage)
}

fn limits(f: &Fixture) -> Result<(usize, usize)> {
    let r = RecordReader::open(&f.0)?;
    traversal_limits(&r, &EDGES.map(|(_, src, dst)| (src, dst)))
}

fn traversal_limits(r: &RecordReader, links: &[(u64, u64)]) -> Result<(usize, usize)> {
    let mut work = r.info.nodes as usize + links.len();
    let mut bytes = r.entity_bytes as usize;
    for &(src, dst) in links {
        for id in [Some(dst), (src != dst).then_some(src)]
            .into_iter()
            .flatten()
        {
            work += 1;
            bytes += r.nodes.get(id).map_err(storage)?.unwrap().value().len();
        }
    }
    Ok((work, bytes))
}

fn verify(f: &Fixture) -> Result<()> {
    let r = RecordReader::open(&f.0)?;
    let b = Budget::default();
    r.verify_indexes(&b)?;
    assert_eq!(
        r.property_indexes().collect::<Vec<_>>(),
        [("V", "city", 3, 2)]
    );
    assert_eq!(
        r.get_by_primary_key("V", &json!(3), &b)?.unwrap()["_id"],
        HIGH
    );
    let ids = |direction, after| -> Result<Vec<u64>> {
        r.adjacent_edges(HIGH, direction, after, &b)?
            .map(|edge| Ok(edge?["_id"].as_u64().unwrap()))
            .collect()
    };
    assert_eq!(ids(Direction::Out, 0)?, [2, 7, 90, u64::MAX]);
    assert_eq!(ids(Direction::In, 0)?, [7, 8]);
    assert_eq!(ids(Direction::Both, 0)?, [2, 7, 8, 90, u64::MAX]);
    assert_eq!(ids(Direction::Both, 90)?, [u64::MAX]);
    assert!(ids(Direction::Both, u64::MAX)?.is_empty());
    Ok(())
}

#[test]
fn rebuild_batches_preserve_sparse_full_width_ids_properties_and_exact_bill() -> Result<()> {
    let f = fixture()?;
    let original = Store::open_read_only(&f.0)?.snapshot()?;
    let (work, bytes) = limits(&f)?;
    // Simulate a legacy writer that invalidated, but did not erase, all derived tables.
    {
        let db = disk::open_maintenance(&f.0)?;
        let tx = db.begin_write().map_err(storage)?;
        {
            let mut meta = tx.open_table(records::META).map_err(storage)?;
            let mut old = meta
                .get(records::KEY)
                .map_err(storage)?
                .unwrap()
                .value()
                .to_vec();
            assert_eq!(old.pop(), Some(b'\n'));
            meta.insert(records::KEY, old.as_slice()).map_err(storage)?;
        }
        tx.commit().map_err(storage)?;
    }
    assert!(!RecordReader::open(&f.0)?.has_indexes());
    rebuild(&f, Some(&[("V", "city")]), &Budget::new(work, bytes), 2)?;
    verify(&f)?;
    for rows in [0, 1, 2, 3, 4, 6, 7, 8, index::REBUILD_ROWS] {
        let b = Budget::new(work, bytes);
        rebuild(&f, None, &b, rows)?;
        assert_eq!(b.tick(1).unwrap_err().stage, "budget");
        assert_eq!(b.charge(1).unwrap_err().stage, "budget");
        verify(&f)?;
    }
    assert_eq!(Store::open_read_only(&f.0)?.snapshot()?, original);
    Ok(())
}

#[test]
fn failed_rebuild_batches_preserve_previous_definition_and_both_directions() -> Result<()> {
    let f = fixture()?;
    let (work, bytes) = limits(&f)?;
    rebuild(&f, Some(&[("V", "city")]), &Budget::default(), 2)?;
    for rows in [0, 2, 3, 7] {
        for b in [Budget::new(work - 1, bytes), Budget::new(work, bytes - 1)] {
            let err = rebuild(&f, Some(&[]), &b, rows).unwrap_err();
            assert_eq!(err.stage, "budget");
            verify(&f)?;
        }
    }
    Ok(())
}

#[test]
fn rebuild_batches_reject_missing_endpoint_even_in_a_same_size_final_row() -> Result<()> {
    let f = fixture()?;
    let b = Budget::default();
    rebuild(&f, Some(&[("V", "city")]), &b, 2)?;
    let set_source = |src| -> Result<()> {
        let db = disk::open_maintenance(&f.0)?;
        let tx = db.begin_write().map_err(storage)?;
        {
            let mut table = tx.open_table(records::EDGES).map_err(storage)?;
            let raw = table
                .get(u64::MAX)
                .map_err(storage)?
                .unwrap()
                .value()
                .to_vec();
            let mut edge: Value = serde_json::from_slice(&raw).unwrap();
            edge["_src"] = json!(src);
            let changed = serde_json::to_vec(&edge).unwrap();
            assert_eq!(changed.len(), raw.len());
            table
                .insert(u64::MAX, changed.as_slice())
                .map_err(storage)?;
        }
        tx.commit().map_err(storage)
    };
    set_source(HIGH - 1)?;
    let error = rebuild(&f, Some(&[]), &b, 2).unwrap_err();
    assert_eq!(error.stage, "storage");
    // Restore only the entity. All previously committed keys must still match.
    set_source(HIGH)?;
    verify(&f)
}

#[test]
fn audit_batches_cover_tail_sparse_ids_and_each_direction() -> Result<()> {
    for (name, endpoint, column) in [("ix1_in", 4, "_dst"), ("ix1_out", HIGH, "_src")] {
        let f = fixture()?;
        rebuild(&f, Some(&[("V", "city")]), &Budget::default(), 2)?;
        {
            let r = RecordReader::open(&f.0)?;
            for rows in [0, 1, 2, 3, 4, 6, 7, 8] {
                r.verify_batched(&Budget::default(), rows)?;
                let b = Budget::default();
                b.cancel();
                assert_eq!(r.verify_batched(&b, rows).unwrap_err().stage, "cancelled");
                assert_eq!(
                    r.verify_batched(&Budget::new(9, 8192), rows)
                        .unwrap_err()
                        .stage,
                    "budget"
                );
            }
        }
        // Keep the count identical, the row valid and the seal unchanged.
        // Only the last relationship has a wrong key in one direction.
        {
            let db = disk::open_maintenance(&f.0)?;
            let tx = db.begin_write().map_err(storage)?;
            {
                let mut table = tx
                    .open_table(redb::TableDefinition::<(u64, u64), ()>::new(name))
                    .map_err(storage)?;
                table
                    .remove((endpoint, u64::MAX))
                    .map_err(storage)?
                    .unwrap();
                table.insert((1, u64::MAX), ()).map_err(storage)?;
            }
            tx.commit().map_err(storage)?;
        }
        let r = RecordReader::open(&f.0)?;
        for rows in [0, 1, 2, 3, 4, 6, 7, 8] {
            let e = r.verify_batched(&Budget::default(), rows).unwrap_err();
            assert_eq!(e.stage, "storage");
            assert!(e.message.contains(column) && e.message.contains(&u64::MAX.to_string()));
        }
    }
    Ok(())
}

// A three-word batch ends after the first self-loop and two parallel edges.
// With a six-word batch the wide endpoint or offset appears *before* flush.
fn audit_endpoints(other: u64) -> [(u64, u64); 7] {
    [
        (1, 1),
        (SHORT, 1),
        (SHORT, 1),
        (1, other),
        (other, 1),
        (SHORT, SHORT),
        (1, SHORT),
    ]
}

fn audit_fixture(ids: [u64; 7], other: u64) -> Result<Fixture> {
    let f = Fixture::new();
    let mut schema = Graph::default();
    seed(&mut schema)?;
    let nodes =
        BTreeMap::from([1, SHORT, other].map(|id| (id, json!({"_id":id,"_label":"V","id":id}))));
    let edges = ids
        .into_iter()
        .zip(audit_endpoints(other))
        .map(|(id, (src, dst))| (id, json!({"_id":id,"_label":"E","_src":src,"_dst":dst})))
        .collect::<BTreeMap<_, _>>();
    let mut tx = Store::create_new(&f.0)?.begin()?;
    *tx.graph() = Graph::from_records(
        schema.epoch,
        ids[6].max(other).max(SHORT),
        schema.tables,
        nodes,
        edges,
    )?;
    tx.commit()?;
    Ok(f)
}

const SHORT: u64 = (1 << 22) - 1;
const DENSE: [u64; 7] = [3, 4, 5, 6, 7, 8, 9];
const WIDE: u64 = (1 << 24) - 1;

fn substitute_key(f: &Fixture, name: &str, old: (u64, u64), new: (u64, u64)) -> Result<()> {
    let db = disk::open_maintenance(&f.0)?;
    let tx = db.begin_write().map_err(storage)?;
    {
        let mut table = tx
            .open_table(redb::TableDefinition::<(u64, u64), ()>::new(name))
            .map_err(storage)?;
        table.remove(old).map_err(storage)?.unwrap();
        assert!(table.insert(new, ()).map_err(storage)?.is_none());
    }
    tx.commit().map_err(storage)
}

#[test]
fn audit_handles_compact_keys_including_wide_fallback_without_losing_the_tail() -> Result<()> {
    let max = u64::MAX;
    let first = max - (1 << 20) - 3;
    let gaps = [first, first + 1, max - 4, max - 3, max - 2, max - 1, max];
    // WIDE is the last dense watermark. WIDE + 1 forces packed keys
    // to flush the first three entries before the fourth needs full width.
    for (ids, other) in [(DENSE, 2), (DENSE, WIDE), (DENSE, WIDE + 1), (gaps, 2)] {
        for (name, column) in [("ix1_out", "_src"), ("ix1_in", "_dst")] {
            // Last representable offset, first overflow and final partial batch.
            for id in [ids[2], ids[3], ids[6]] {
                let f = audit_fixture(ids, other)?;
                let endpoint = {
                    let r = RecordReader::open(&f.0)?;
                    let (steps, bytes) = traversal_limits(&r, &audit_endpoints(other))?;
                    // Each integer primary key encodes a header, "V" and one i64.
                    let bytes = bytes + 3 * (9 + 1 + 8);
                    for rows in [0, 1, 2, 3, index::REBUILD_ROWS] {
                        let budget = Budget::new(steps, bytes);
                        r.verify_batched(&budget, rows)?;
                        assert_eq!(budget.tick(1).unwrap_err().stage, "budget");
                        assert_eq!(budget.charge(1).unwrap_err().stage, "budget");
                    }
                    r.get(RecordKind::Edge, id, &Budget::default())?.unwrap()[column]
                        .as_u64()
                        .unwrap()
                };
                // Keep the count and all low endpoint bits unchanged.
                substitute_key(&f, name, (endpoint, id), (endpoint + (1 << 24), id))?;
                let r = RecordReader::open(&f.0)?;
                for rows in [0, 1, 2, 3, index::REBUILD_ROWS] {
                    let e = r.verify_batched(&Budget::default(), rows).unwrap_err();
                    assert_eq!(e.stage, "storage");
                    assert!(e.message.contains(column) && e.message.contains(&id.to_string()));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn audit_rejects_substituted_edge_ids_in_dense_streams() -> Result<()> {
    for name in ["ix1_out", "ix1_in"] {
        for replacement in [(2, 4), (1, 2), (1, u64::MAX)] {
            let f = audit_fixture(DENSE, 2)?;
            substitute_key(&f, name, (1, 3), replacement)?;
            let r = RecordReader::open(&f.0)?;
            assert_eq!(
                r.verify_indexes(&Budget::default()).unwrap_err().stage,
                "storage"
            );
        }
    }
    Ok(())
}

#[test]
fn profiled_audit_accounts_for_every_edge_and_charges_the_same_budget() -> Result<()> {
    for (rows, other, counts) in [
        (0, 2, [0, 0, 0, 7]),
        (1, 2, [0, 7, 0, 0]),
        (2, 2, [7, 0, 0, 0]),
        (2, WIDE + 1, [0, 3, 4, 0]),
        (index::REBUILD_ROWS, WIDE + 1, [0, 0, 0, 7]),
    ] {
        let f = audit_fixture(DENSE, other)?;
        let r = RecordReader::open(&f.0)?;
        let (budget, ordinary) = Budget::default().metered();
        r.verify_batched(&budget, rows)?;
        let (steps, bytes) = ordinary.used();
        let mut a = IndexAudit::default();
        let (budget, measured) = Budget::new(steps, bytes).metered();
        r.audit_with(&budget, rows, Some(&mut a))?;
        assert_eq!(measured.used(), ordinary.used());
        assert_eq!((a.nodes, a.edges, a.property_keys), (3, 7, 0));
        assert_eq!(
            [a.dense_edges, a.packed_edges, a.wide_edges, a.direct_edges],
            counts
        );
        // Two loops count once each. SHORT and WIDE fall outside the stamp pages.
        assert_eq!(a.endpoint_checks, 12);
        assert_eq!(a.endpoint_hits, if other == 2 { 8 } else { 6 });
        assert!(a.node_pass + a.edge_pass + a.finish <= a.elapsed);
        assert_eq!(
            r.audit_with(&Budget::new(steps - 1, bytes), rows, Some(&mut a))
                .unwrap_err()
                .stage,
            "budget"
        );
    }
    let f = audit_fixture(DENSE, 2)?;
    substitute_key(&f, "ix1_out", (1, 3), (2, 3))?;
    let r = RecordReader::open(&f.0)?;
    assert_eq!(
        r.verify_indexes_profiled(&Budget::default())
            .unwrap_err()
            .stage,
        "storage"
    );
    Ok(())
}

#[test]
fn packed_audit_matches_point_checks_across_pages_batches_and_endpoints() -> Result<()> {
    // Two 768-edge batches and a five-edge tail. Every full batch has one
    // outgoing and two incoming runs, each long enough to cross leaf pages.
    const N: u64 = 1541;
    let f = Fixture::new();
    let mut schema = Graph::default();
    let (a, b) = seed(&mut schema)?;
    let id = |i: u64| u64::MAX - 2 * (N - 1 - i);
    let dst = |i: u64| if i & 1 == 0 { a } else { b };
    let edges = (0..N)
        .map(|i| {
            (
                id(i),
                json!({"_id":id(i),"_label":"E","_src":a,"_dst":dst(i)}),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut tx = Store::create_new(&f.0)?.begin()?;
    *tx.graph() = Graph::from_records(schema.epoch, u64::MAX, schema.tables, schema.nodes, edges)?;
    tx.commit()?;
    {
        let r = RecordReader::open(&f.0)?;
        let (budget, reference) = Budget::default().metered();
        r.verify_batched(&budget, 0)?;
        let (steps, bytes) = reference.used();
        let (budget, measured) = Budget::new(steps, bytes).metered();
        let mut report = IndexAudit::default();
        r.audit_with(&budget, 256, Some(&mut report))?;
        assert_eq!(report.packed_edges, N);
        assert_eq!(measured.used(), reference.used());
        for rows in [0, 256] {
            for limit in [Budget::new(steps - 1, bytes), Budget::new(steps, bytes - 1)] {
                assert_eq!(r.verify_batched(&limit, rows).unwrap_err().stage, "budget");
            }
            let cancelled = Budget::default();
            cancelled.cancel();
            assert_eq!(
                r.verify_batched(&cancelled, rows).unwrap_err().stage,
                "cancelled"
            );
        }
    }
    for (name, column) in [("ix1_out", "_src"), ("ix1_in", "_dst")] {
        for i in [767, 768, 1536, N - 3, N - 1] {
            let node = if column == "_src" { a } else { dst(i) };
            let key = (node, id(i));
            let wrong = if i == 767 {
                // An early extra key must not obscure the later missing edge.
                (node, id(3) - 1)
            } else if i == N - 3 {
                // Change only the middle ID in both tail runs. Each run
                // keeps the same node, count, first key and last key.
                (node, id(i) + 1)
            } else {
                (if node == a { b } else { a }, id(i))
            };
            substitute_key(&f, name, key, wrong)?;
            let r = RecordReader::open(&f.0)?;
            let expected = r.verify_batched(&Budget::default(), 0).unwrap_err();
            assert_eq!(expected.stage, "storage");
            assert!(
                expected.message.contains(column) && expected.message.contains(&id(i).to_string())
            );
            assert_eq!(
                r.verify_batched(&Budget::default(), 256).unwrap_err(),
                expected
            );
            drop(r);
            substitute_key(&f, name, wrong, key)?;
        }
    }
    Ok(())
}
