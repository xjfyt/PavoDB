//! Create synthetic graphs or sample the first full audit on a read-only handle.
#![forbid(unsafe_code)]

#[path = "sparse/fixture.rs"]
mod fixture;

use fixture::{Shape, Spec};
use pavodb_contracts::{Budget, Value, json};
use pavodb_storage::{IndexAudit, RecordKind, RecordReader, Store};
use std::path::Path;
use std::time::Instant;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// A plain scan reads both endpoint rows independently. Add one encoded
// primary key (header, one-byte label and INT64) per node for the audit.
fn reference(r: &RecordReader, spec: Spec) -> Result<(usize, usize)> {
    let (b, used) = Budget::new(usize::MAX, usize::MAX).metered();
    for kind in [RecordKind::Node, RecordKind::Edge] {
        let mut rows = r.scan(kind, 0, &b)?;
        for i in 0..spec.count() {
            let (_, expected) = match kind {
                RecordKind::Node => spec.node(i),
                RecordKind::Edge => spec.row(i),
            };
            if rows.next().transpose()? != Some(expected) {
                return Err("unexpected synthetic row".into());
            }
        }
        if rows.next().transpose()?.is_some() {
            return Err("extra synthetic row".into());
        }
    }
    let (steps, bytes) = used.used();
    Ok((steps, bytes + 18 * spec.count() as usize))
}

fn check_profile(a: &IndexAudit, spec: Spec) -> Result<()> {
    let n = spec.count();
    let split = spec.base / 4;
    let hits = if spec.shape == Shape::Wide {
        2 * split - 1
    } else {
        2 * n
    };
    // The public verifier keeps direct lookups below one 262,144-row batch.
    // Larger fixtures fit the 786,432-element packed array unless an ID spills.
    let (packed, wide, direct) = if n < 1 << 18 {
        (0, 0, n)
    } else if matches!(spec.shape, Shape::WideSingleton | Shape::WideSpaced) {
        (0, n, 0)
    } else if matches!(spec.shape, Shape::Offset | Shape::Wide) {
        (split, n - split, 0)
    } else {
        (n, 0, 0)
    };
    if (a.nodes, a.edges, a.property_keys) != (n, n, 0)
        || (a.endpoint_checks, a.endpoint_hits) != (2 * n, hits)
        || (a.dense_edges, a.packed_edges, a.wide_edges, a.direct_edges)
            != (0, packed, wide, direct)
        || a.node_pass + a.edge_pass + a.finish > a.elapsed
    {
        return Err(format!("inconsistent audit {a:?}").into());
    }
    Ok(())
}

fn run(prepare: bool, spec: Spec, path: &Path) -> Result<Value> {
    if prepare {
        spec.create(path)?;
    }
    let started = Instant::now();
    let r = RecordReader::open(path)?;
    let open = started.elapsed();
    let info = r.info();
    let n = spec.count();
    if (info.nodes, info.edges, info.high_water_mark) != (n, n, u64::MAX) {
        return Err("wrong fixture size or watermark".into());
    }
    let mut report = json!({
        "format":1, "shape":spec.shape.name(), "base":spec.base,
        "nodes":n, "edges":n, "logicalBytes":info.logical_bytes,
        "mode":if prepare { "prepare" } else { "sample" },
    });
    // Do not meter the timed pass. Collect usage and validate shape separately.
    if !prepare {
        let a = r.verify_indexes_profiled(&Budget::new(usize::MAX, usize::MAX))?;
        check_profile(&a, spec)?;
        report["paths"] = json!({
            "endpointChecks":a.endpoint_checks,"endpointHits":a.endpoint_hits,
            "packed":a.packed_edges,"wide":a.wide_edges,
            "direct":a.direct_edges,"dense":a.dense_edges,
        });
        report["ns"] = json!({
            "open":open.as_nanos(),"audit":a.elapsed.as_nanos(),
            "nodePass":a.node_pass.as_nanos(),"edgePass":a.edge_pass.as_nanos(),
            "finish":a.finish.as_nanos(),
        });
        let split = spec.base / 4;
        for i in [0, 1, spec.base / 8, split - 1, split, n - 1] {
            // Edge identities alone cannot tell permuted from singleton.
            let (id, expected) = spec.node(i);
            if r.get(RecordKind::Node, id, &Budget::default())? != Some(expected) {
                return Err("wrong fixture node".into());
            }
            let (id, expected) = spec.row(i);
            if r.get(RecordKind::Edge, id, &Budget::default())? != Some(expected) {
                return Err("wrong fixture shape".into());
            }
        }
    }
    let (b, used) = Budget::new(usize::MAX, usize::MAX).metered();
    r.verify_indexes(&b)?;
    if used.used().0 != 4 * n as usize || (prepare && used.used() != reference(&r, spec)?) {
        return Err("unexpected audit budget".into());
    }
    report["usage"] = json!(used.used());
    Ok(report)
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let usage = "expected prepare|sample singleton|permuted|rare|spaced|offset|wide|wide-singleton|wide-spaced BASE FILE";
    let prepare = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("prepare") => true,
        Some("sample") => false,
        _ => return Err(usage.into()),
    };
    let shape = args.next().ok_or(usage)?;
    let shape = Shape::ALL
        .into_iter()
        .find(|s| shape == s.name())
        .ok_or(usage)?;
    let base: u64 = args.next().ok_or(usage)?.to_str().ok_or(usage)?.parse()?;
    let path = args.next().ok_or(usage)?;
    if args.next().is_some() || !base.is_power_of_two() || !(128..=524288).contains(&base) {
        return Err("expected a power of two from 128 to 524288 and one file name".into());
    }
    println!("{}", run(prepare, Spec { shape, base }, Path::new(&path))?);
    Ok(())
}

#[test]
fn permuted_changes_only_the_primary_key_order_in_the_prefix() {
    for base in [128, 262_144, 524_288] {
        let spec = Spec {
            shape: Shape::Permuted,
            base,
        };
        let original = Spec {
            shape: Shape::Singleton,
            base,
        };
        assert_eq!(spec.primary_key(0), 1);
        assert!(spec.primary_key(1) > spec.primary_key(2));
        let mut seen = vec![false; base as usize];
        for i in 0..base {
            let key = spec.primary_key(i);
            assert!((1..=base).contains(&key));
            assert!(!std::mem::replace(&mut seen[(key - 1) as usize], true));
            assert_eq!(spec.edge(i), original.edge(i));
        }
        for i in [0, 1, 2, base / 2, base - 1] {
            let (id, row) = spec.node(i);
            assert_eq!(id, i + 1);
            assert_eq!(row["_id"], id);
            assert_eq!(row["id"], spec.primary_key(i));
        }
        for i in base..spec.count() {
            assert_eq!(spec.node(i), original.node(i));
            assert_eq!(spec.edge(i), original.edge(i));
        }
    }
}

#[test]
fn wide_controls_have_the_same_ids_and_distinct_per_batch_frequencies() {
    let first = 1_u64 << 22;
    for base in [262_144, 524_288] {
        let single = Spec {
            shape: Shape::WideSingleton,
            base,
        };
        let repeated = Spec {
            shape: Shape::WideSpaced,
            base,
        };
        for start in (0..=base).step_by(262_144) {
            let tail = start == base;
            let mut counts = vec![[0u32; 2]; if tail { 2 } else { 32_768 }];
            for i in start..(start + 262_144).min(single.count()) {
                let (id, src, dst) = single.edge(i);
                assert_eq!((src, dst), (first + i, first + (i + 1) % single.count()));
                let (other, a, b) = repeated.edge(i);
                assert_eq!(id, other);
                assert_ne!(a, b);
                counts[(a - first) as usize][0] += 1;
                counts[(b - first) as usize][1] += 1;
            }
            if tail {
                assert_eq!(counts, [[3, 2], [2, 3]]);
            } else {
                assert!(counts.iter().all(|&pair| pair == [8, 8]));
            }
        }
    }
}

#[test]
fn sparse_probe_rejects_other_shapes_and_preserves_existing_files() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("pavo-sparse-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    for shape in Shape::ALL {
        let spec = Spec { shape, base: 128 };
        let path = dir.join(shape.name());
        let prepared = run(true, spec, &path)?;
        let bytes = std::fs::read(&path)?;
        assert!(run(true, spec, &path).is_err());
        let sample = run(false, spec, &path)?;
        assert_eq!(sample["usage"], prepared["usage"]);
        assert_eq!(sample["paths"]["direct"], spec.count());
        for other in Shape::ALL {
            if shape != other {
                assert!(
                    run(
                        false,
                        Spec {
                            shape: other,
                            ..spec
                        },
                        &path
                    )
                    .is_err()
                );
            }
        }
        assert_eq!(std::fs::read(&path)?, bytes);
        std::fs::remove_file(path)?;
    }
    std::fs::remove_dir(dir)?;
    Ok(())
}
