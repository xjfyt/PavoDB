use super::*;

#[path = "../../examples/sparse/fixture.rs"]
mod fixture;
use fixture::{Shape, Spec};

const BASE: u64 = 256;
const ROWS: usize = 32;

#[test]
fn sparse_switches_preserve_exact_limits_and_charges() -> Result<()> {
    // The example uses the public batch size. Keep its reported paths tied
    // to this limit. Here 96 packed slots force multiple runs and a tail.
    assert_eq!(index::REBUILD_ROWS, 1 << 18);
    for shape in Shape::ALL {
        let spec = Spec { shape, base: BASE };
        let f = Fixture::new();
        spec.create(&f.0)?;
        let r = RecordReader::open(&f.0)?;
        let links: Vec<_> = (0..spec.count())
            .map(|i| {
                let (_, src, dst) = spec.edge(i);
                (src, dst)
            })
            .collect();
        let (steps, entity_bytes) = traversal_limits(&r, &links)?;
        let bytes = entity_bytes + spec.count() as usize * 18;
        assert_eq!(steps, 4 * spec.count() as usize);
        let split = BASE / 4;
        let first = spec.edge(0).0;
        if shape == Shape::Offset {
            assert_eq!(spec.edge(split - 1).0 - first, (1 << 20) - 1);
            assert_eq!(spec.edge(split).0 - first, 1 << 20);
        }
        if shape == Shape::Wide {
            assert_eq!(spec.edge(split - 1).1, SHORT);
            assert_eq!(spec.edge(split).1, SHORT + 1);
        }
        for limit in [(steps, bytes), (steps - 1, bytes), (steps, bytes - 1)] {
            let run = |rows| {
                let (b, meter) = Budget::new(limit.0, limit.1).metered();
                let mut a = IndexAudit::default();
                let outcome = r.audit_with(&b, rows, Some(&mut a));
                (outcome, meter.used(), a)
            };
            let (direct, paid, _) = run(0);
            let (result, charged, a) = run(ROWS);
            assert_eq!(direct, result, "{}", shape.name());
            assert_eq!(paid, charged);
            if limit != (steps, bytes) {
                assert_eq!(result.unwrap_err().stage, "budget");
                continue;
            }
            result?;
            assert_eq!(charged, limit);
            let n = spec.count();
            let packed = if spec.edge(0).1 > SHORT {
                0
            } else if matches!(shape, Shape::Offset | Shape::Wide) {
                split
            } else {
                n
            };
            assert_eq!((a.dense_edges, a.direct_edges), (0, 0));
            assert_eq!((a.packed_edges, a.wide_edges), (packed, n - packed));
            assert_eq!(a.endpoint_checks, 2 * n);
            assert_eq!(
                a.endpoint_hits,
                if shape == Shape::Wide {
                    2 * split - 1
                } else {
                    2 * n
                }
            );
        }
    }
    Ok(())
}

#[test]
fn an_extra_key_in_the_first_gap_cannot_hide_a_later_missing_edge() -> Result<()> {
    // Preserve both table lengths. A cursor encountering the stray key must
    // still check the next real one, including when a later batch goes wide.
    let split = BASE / 4;
    for (shape, missing) in [
        (Shape::Rare, [1, 129]),
        (Shape::Spaced, [2 * (BASE / 8), BASE + 4]),
        (Shape::Offset, [split - 1, split]),
        (Shape::Wide, [split, BASE + 4]),
    ] {
        let spec = Spec { shape, base: BASE };
        let f = Fixture::new();
        spec.create(&f.0)?;
        let (first, from, to) = spec.edge(0);
        assert!(first + 1 < spec.edge(1).0);
        for i in missing {
            let (id, src, dst) = spec.edge(i);
            for (table, column, actual, stray) in
                [("ix1_out", "_src", src, from), ("ix1_in", "_dst", dst, to)]
            {
                let old = (actual, id);
                let new = (stray, first + 1);
                substitute_key(&f, table, old, new)?;
                {
                    let r = RecordReader::open(&f.0)?;
                    let check = |rows| r.verify_batched(&Budget::default(), rows).unwrap_err();
                    let expected = check(0);
                    assert_eq!(expected.stage, "storage");
                    assert_eq!(
                        expected.message,
                        format!("adjacency index {column} disagrees with edge {id}")
                    );
                    assert_eq!(check(ROWS), expected, "{shape:?}, missing edge {i}");
                }
                substitute_key(&f, table, new, old)?;
            }
        }
        RecordReader::open(&f.0)?.verify_batched(&Budget::default(), ROWS)?;
    }
    Ok(())
}
