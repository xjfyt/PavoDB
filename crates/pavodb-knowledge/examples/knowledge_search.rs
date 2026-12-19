//! Local synthetic benchmark; the caller owns a fresh empty directory.
#![forbid(unsafe_code)]
use pavodb_knowledge::*;
use serde_json::{Value, json};
use std::{fs, path::Path, time::Instant};

type Check<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const WARMUP: usize = 5;
const K: usize = 10;
const DIM: usize = 16;
const EF: usize = 64;

fn budget() -> Budget {
    Budget::new(40_000_000, 512 << 20)
}
fn vector(seed: &mut u32) -> Vec<f64> {
    (0..DIM)
        .map(|_| {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            f64::from(*seed) / 2147483648. - 1.
        })
        .collect()
}
fn source(i: usize) -> Origin {
    Origin {
        dataset: "synthetic".into(),
        system: "offline".into(),
        document: format!("record-{i}"),
    }
}
fn view() -> View {
    View {
        principal: "reader".into(),
        known_at: 9,
        valid_at: 9,
    }
}
fn frame(docs: usize, seed: &mut u32) -> Batch {
    let mut batch = Batch::new("load", 1);
    for i in 0..docs {
        let text = match i {
            1 => "withdrawing pineapple".to_string(),
            2 => "revoking papaya".into(),
            _ => format!("local document {i}"),
        };
        let doc = Document {
            text,
            vector: vector(seed),
            ..Document::default()
        };
        batch.revisions.push(Revision {
            origin: source(i),
            revision: 1,
            body: Some(doc),
        });
        let audience = if i % 8 == 0 {
            Audience::Only(Default::default())
        } else {
            Audience::Public
        };
        batch.access.push(Access {
            origin: source(i),
            revision: 1,
            audience,
        });
    }
    batch
}
fn distribution(sample: Vec<u64>) -> Value {
    let mut sorted = sample.clone();
    sorted.sort_unstable();
    let p = |level: usize| sorted[(sorted.len() * level).div_ceil(100) - 1];
    json!({"p50":p(50),"p95":p(95),"p99":p(99),"max":p(100),"raw":sample})
}
fn ns(t: Instant) -> u64 {
    t.elapsed().as_nanos() as u64
}
fn update() -> Batch {
    let mut correction = Batch::new("update", 2);
    correction.revisions.push(Revision {
        origin: source(1),
        revision: 2,
        body: None,
    });
    correction.access.push(Access {
        origin: source(2),
        revision: 2,
        audience: Audience::Only(Default::default()),
    });
    correction
}

// The driver makes a new disposable copy per process. Both arms pay for the
// writable open and independent read-only verification on close.
fn writes(path: &Path, modified: bool, docs: usize) -> Check<()> {
    if !(32..=2048).contains(&docs) {
        return Err("invalid fixture size".into());
    }
    let mut owner = Knowledge::open_existing(path, &budget())?;
    assert_eq!(owner.head().stream, "bench-v1");
    assert_eq!(owner.head().seq, 1);
    let batch = &owner.changes(owner.origin_cursor(), 1)?[0].batch;
    assert_eq!(
        serde_json::to_vec(batch)?,
        serde_json::to_vec(&frame(docs, &mut 42))?
    );
    if modified {
        assert!(owner.append(update(), &budget())?.written);
    }
    let expected = owner.head().clone();
    drop(owner);
    let reopened = Knowledge::open_read_only(path, &budget())?;
    reopened.require_head(&expected)?;
    Ok(())
}
fn run(root: &Path, docs: usize, queries: usize) -> Check<Value> {
    if !(32..=2048).contains(&docs) || !(1..=10000).contains(&queries) {
        return Err("invalid sample size".into());
    }
    fs::create_dir(root)?;
    let mut seed = 42;
    let batch = frame(docs, &mut seed);
    let file = root.join("source.pavo");
    let mut owner = Knowledge::create_new(&file, "bench-v1")?;
    let start = Instant::now();
    owner.append(batch.clone(), &budget())?;
    let insert_ns = ns(start);
    let old_bytes = fs::metadata(&file)?.len();
    let snapshot = owner.copy_to(root.join("backup"))?;
    fs::copy(&snapshot, root.join("before.pavo"))?;
    let vision = view();
    let rules = RuleSet::rdfs();
    let start = Instant::now();
    let mut index = owner.build_index(&vision, &rules, &budget())?;
    let build_ns = ns(start);
    let coverage = index.coverage().clone();
    assert_eq!(coverage.documents, docs - docs.div_ceil(8));
    let dir = root.join("index");
    let start = Instant::now();
    index.save_new(&owner, &vision, &rules, &dir, &budget())?;
    let save_ns = ns(start);
    let cache_bytes = fs::metadata(dir.join("coverage.json"))?.len()
        + fs::metadata(dir.join("search.index"))?.len();
    let start = Instant::now();
    let restored = owner.open_index(&vision, &rules, &dir, &budget())?;
    let load_index_ns = ns(start);
    let mut exact_ns = vec![];
    let mut near_ns = vec![];
    let mut overlap = vec![];
    let mut exact_score_mismatches = 0;
    let mut ties = 0;
    for i in 0..(queries + WARMUP) {
        let q = Search {
            query: None,
            vector: Some(vector(&mut seed)),
            top_k: K,
            ef: None,
        };
        let hnsw = Search {
            ef: Some(EF),
            ..q.clone()
        };
        let scan = || -> Result<_> {
            let now = Instant::now();
            let hits = restored.search_exact(&owner, &vision, &rules, &q, &budget())?;
            Ok((hits, ns(now)))
        };
        let near = || -> Result<_> {
            let now = Instant::now();
            let hits = restored.search(&owner, &vision, &rules, &hnsw, &budget())?;
            Ok((hits, ns(now)))
        };
        let ((reference, t1), (candidate, t2)) = if i % 2 == 0 {
            (scan()?, near()?)
        } else {
            let a = near()?;
            (scan()?, a)
        };
        assert_eq!((reference.len(), candidate.len()), (K, K));
        for row in reference.iter().chain(&candidate) {
            assert_ne!(row.origin.document[7..].parse::<usize>()? % 8, 0);
        }
        if i < WARMUP {
            continue;
        }
        exact_ns.push(t1);
        near_ns.push(t2);
        ties += reference
            .windows(2)
            .filter(|w| w[0].cosine == w[1].cosine)
            .count();
        assert_eq!(
            candidate
                .iter()
                .map(|r| &r.origin)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            K
        );
        assert_eq!(
            reference
                .iter()
                .map(|r| &r.origin)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            K
        );
        let mut matched = 0;
        for hit in candidate {
            if let Some(r) = reference
                .iter()
                .find(|r| r.origin == hit.origin && r.revision == hit.revision)
            {
                matched += 1;
                if r.cosine != hit.cosine {
                    exact_score_mismatches += 1;
                }
            }
        }
        overlap.push(matched);
    }
    let matches: usize = overlap.iter().sum();
    assert_eq!(exact_score_mismatches, 0);
    drop(restored);
    let find = |word: &str| Search {
        query: Some(word.into()),
        top_k: 1,
        ..Search::default()
    };
    for word in ["pineapple", "papaya"] {
        assert_eq!(
            index
                .search(&owner, &vision, &rules, &find(word), &budget())?
                .len(),
            1
        );
    }
    let correction = update();
    let change_size = serde_json::to_vec(&correction)?.len();
    let start = Instant::now();
    owner.append(correction, &budget())?;
    let commit_ns = ns(start);
    let stale_start = Instant::now();
    let refreshed = fs::metadata(&file)?.len();
    assert_eq!(
        index
            .search(&owner, &vision, &rules, &find("pineapple"), &budget())
            .unwrap_err()
            .stage,
        "stale"
    );
    let rejection_ns = ns(stale_start);
    let start = Instant::now();
    assert!(
        owner
            .search_exact(&vision, &find("papaya"), &budget())?
            .is_empty()
    );
    let fallback_ns = ns(start);
    let start = Instant::now();
    assert!(index.refresh(&owner, &vision, &rules, &budget())?);
    let refresh_ns = ns(start);
    let stale_window_ns = ns(stale_start);
    for word in ["pineapple", "papaya"] {
        assert!(
            index
                .search(&owner, &vision, &rules, &find(word), &budget())?
                .is_empty()
        );
    }
    let final_coverage = index.coverage().clone();
    drop(index);
    let start = Instant::now();
    let mut replica = Knowledge::open_existing(snapshot, &budget())?;
    assert!(replica.require_head(owner.head()).is_err());
    assert_eq!(replica.catch_up(&owner, 1, &budget())?, 1);
    assert_eq!(replica.catch_up(&owner, 1, &budget())?, 0);
    replica.require_head(owner.head())?;
    let replica_ns = ns(start);
    let start = Instant::now();
    let recovered = replica.build_index(&vision, &rules, &budget())?;
    assert_eq!(recovered.coverage(), &final_coverage);
    let rebuild_ns = ns(start);
    assert!(!replica.append(batch, &budget())?.written);
    Ok(json!({
        "version":1,"seed":42,"sourceDocuments":docs,"dimension":DIM,"distance":"cosine",
        "initial":coverage,"final":final_coverage,"warmup":WARMUP,"queries":queries,"failures":0,
        "ef":EF,"k":K,"matches":matches,"denominator":queries*K,"perQueryOverlap":overlap,
        "recall":matches as f64 / (queries*K) as f64,"scoreMismatches":exact_score_mismatches,"ties":ties,
        "exactNs":distribution(exact_ns),"indexedNs":distribution(near_ns),
        "initialCommitNs":insert_ns,"buildNs":build_ns,"saveNs":save_ns,"openIndexNs":load_index_ns,
        "updateCommitNs":commit_ns,"staleRejectionNs":rejection_ns,"exactFallbackNs":fallback_ns,
        "refreshNs":refresh_ns,"observedStaleWindowNs":stale_window_ns,"backupReplayNs":replica_ns,"rebuildNs":rebuild_ns,
        "dbBeforeBytes":old_bytes,"cacheBytes":cache_bytes,"dbAfterBytes":refreshed,"updatePayloadBytes":change_size
    }))
}
fn main() -> Check<()> {
    let args = std::env::args_os().collect::<Vec<_>>();
    let [_, dir, n, q] = args.as_slice() else {
        return Err("usage: knowledge_search NEW_DIR DOCS QUERIES".into());
    };
    if q == "open" || q == "append" {
        return writes(Path::new(dir), q == "append", n.to_string_lossy().parse()?);
    }
    println!(
        "{}",
        run(
            Path::new(dir),
            n.to_string_lossy().parse()?,
            q.to_string_lossy().parse()?
        )?
    );
    Ok(())
}
