//! Synthetic supplier registry with alternating grants, catch-up and cold rebuild.
#![forbid(unsafe_code)]

use pavodb_knowledge::*;
use serde_json::json;
use std::{collections::BTreeSet, fs, path::PathBuf, time::Instant};

const ROUNDS: u64 = 25;
const PAGE: usize = 4;
const QUERIES: usize = 8;
const K: usize = 10;

fn origin(n: usize) -> Origin {
    Origin {
        dataset: "supplier".into(),
        system: "synthetic".into(),
        document: format!("certificate-{n}"),
    }
}

fn vector(seed: &mut u32) -> Vec<f64> {
    (0..16)
        .map(|_| {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            f64::from(*seed) / 2147483648. - 1.
        })
        .collect()
}

fn access(n: usize, revision: u64, public: bool) -> Access {
    Access {
        origin: origin(n),
        revision,
        audience: if public {
            Audience::Public
        } else {
            Audience::Only(BTreeSet::from(["staff".into()]))
        },
    }
}

fn corpus(seed: &mut u32, suppliers: usize) -> Batch {
    let mut batch = Batch::new("certify", 1);
    for n in 0..suppliers {
        let doc = Document {
            text: if n == 1 {
                "sapphire".into()
            } else {
                format!("certificate {n}")
            },
            vector: vector(seed),
            assertions: vec![Assertion {
                id: "certificate".into(),
                locator: "p1".into(),
                fact: Fact {
                    subject: format!("<urn:supplier:{n}>"),
                    predicate: "<urn:issuedBy>".into(),
                    object: format!("<urn:issuer:{}>", n / 8),
                    graph: None,
                },
                qualifiers: Default::default(),
                valid: Interval::default(),
            }],
        };
        batch.revisions.push(Revision {
            origin: origin(n),
            revision: 1,
            body: Some(doc),
        });
        batch.access.push(access(n, 1, n % 8 != 0));
    }
    batch
}

fn refresh(
    cache: &mut RefreshIndex,
    source: &Knowledge,
    replica: &mut Knowledge,
    documents: usize,
) -> Result<(Coverage, Vec<Checkpoint>)> {
    let gap = source.head().seq - replica.head().seq;
    let mut replay = vec![replica.head().clone()];
    for _ in 0..(gap as usize).div_ceil(PAGE) + 4 {
        let before = replica.head().seq;
        let status = cache.advance(source, Some(replica), PAGE, &Budget::default())?;
        let expected = (before + PAGE as u64).min(source.head().seq);
        assert_eq!(replica.head().seq, expected);
        assert_eq!(status.replica.as_ref(), Some(replica.head()));
        assert_eq!(status.authoritative.as_ref(), Some(source.head()));
        if expected > before {
            replay.push(replica.head().clone());
        }
        if status.ready {
            replica.require_head(source.head())?;
            assert_eq!(status.replica_lag, Some(0));
            assert_eq!(status.projected_documents, Some(documents));
            let coverage = status.coverage.unwrap();
            assert_eq!(&coverage.checkpoint, source.head());
            assert_eq!(coverage.documents, documents);
            assert_eq!(coverage.dimension, Some(16));
            assert_eq!(
                [
                    coverage.lexical,
                    coverage.vector,
                    coverage.reasoning,
                    coverage.communities
                ],
                [source.head().seq; 4]
            );
            return Ok((coverage, replay));
        }
    }
    panic!("refresh did not complete on the expected schedule")
}

fn by_name() -> Search {
    Search {
        query: Some("sapphire".into()),
        top_k: 1,
        ..Search::default()
    }
}

fn check_access(
    cache: &mut RefreshIndex,
    source: &Knowledge,
    scope: &SearchScope,
    public: bool,
) -> Result<()> {
    let hits = cache.search(source, scope, &by_name(), &Budget::default())?;
    assert_eq!(hits.len(), usize::from(public));
    if public {
        assert_eq!(hits[0].origin, origin(1));
    }
    assert_eq!(
        cache
            .inference(source, scope)?
            .conclusions
            .iter()
            .any(|c| c.fact.subject == "<urn:supplier:1>"),
        public
    );
    assert_eq!(
        cache
            .communities(source, scope)?
            .iter()
            .any(|c| c.members.contains("<urn:supplier:1>")),
        public
    );
    Ok(())
}

fn compare(
    cache: &mut RefreshIndex,
    source: &Knowledge,
    scope: &SearchScope,
    public: bool,
    seed: &mut u32,
    suppliers: usize,
) -> Result<usize> {
    let mut q = Search {
        vector: Some(vector(seed)),
        top_k: K,
        ..Search::default()
    };
    let exact = source.search_exact(&scope.view, &q, &Budget::default())?;
    q.ef = Some(64);
    let ranked = cache.search(source, scope, &q, &Budget::default())?;
    for hits in [&exact, &ranked] {
        assert_eq!(hits.len(), K);
        let mut ids = BTreeSet::new();
        for h in hits {
            let n = h
                .origin
                .document
                .strip_prefix("certificate-")
                .unwrap()
                .parse::<usize>()
                .unwrap();
            assert!(ids.insert(n) && n < suppliers && n % 8 != 0 && (public || n != 1));
            assert!(h.cosine.is_some_and(f64::is_finite));
            assert_eq!((h.origin.clone(), h.revision), (origin(n), 1));
        }
    }
    let mut matches = 0;
    for h in ranked {
        if let Some(r) = exact.iter().find(|r| h.origin == r.origin) {
            assert_eq!(h.cosine, r.cosine);
            matches += 1;
        }
    }
    Ok(matches)
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(args.next().ok_or("expected a new directory")?);
    let count = args.next().unwrap_or_else(|| "128".into());
    let suppliers = match count.to_str() {
        Some("128") => 128,
        Some("1280") => 1280,
        _ => return Err("expected 128 or 1280 suppliers".into()),
    };
    if args.next().is_some() {
        return Err("expected a new directory and optional supplier count".into());
    }
    let visible = suppliers - suppliers / 8;
    fs::create_dir(&root)?;
    let mut seed = 42;
    let file = root.join("authority.pavo");
    let follower = root.join("replica.pavo");
    let mut source = Knowledge::create_new(&file, "suppliers")?;
    let mut replica = Knowledge::create_new(&follower, "suppliers")?;
    let scope = SearchScope {
        view: View {
            principal: "guest".into(),
            known_at: 1,
            valid_at: 1,
        },
        rules: RuleSet::rdfs(),
        model: "synthetic/v1".into(),
    };
    let first = source.append(corpus(&mut seed, suppliers), &Budget::default())?;
    assert!(first.written);
    assert_eq!(first.checkpoint.seq, 1);
    assert_eq!(&first.checkpoint, source.head());
    let mut receipts = vec![first];
    let backup = source.copy_to(root.join("backup"))?;
    let mut cache = RefreshIndex::new(&source, scope.clone())?;
    let (initial, _) = refresh(&mut cache, &source, &mut replica, visible)?;
    check_access(&mut cache, &source, &scope, true)?;
    let mut samples = vec![];
    let mut queries = 0;
    let mut matches = 0;
    for i in 1..=ROUNDS {
        let public = i % 2 == 0;
        let mut grant = Batch::new(format!("grant-{i}"), (1 + i) as i64);
        grant.access.push(access(1, 1 + i, public));
        let receipt = source.append(grant, &Budget::default())?;
        let start = Instant::now();
        assert!(receipt.written);
        assert_eq!(receipt.checkpoint.seq, i + 1);
        assert_eq!(&receipt.checkpoint, source.head());
        assert_eq!(
            cache
                .search(&source, &scope, &by_name(), &Budget::default())
                .unwrap_err()
                .stage,
            "stale"
        );
        let (coverage, _) = refresh(
            &mut cache,
            &source,
            &mut replica,
            visible - usize::from(!public),
        )?;
        let lag_ns = start.elapsed().as_nanos();
        receipts.push(receipt);
        check_access(&mut cache, &source, &scope, public)?;
        let mut overlaps = vec![];
        for _ in 0..QUERIES {
            let overlap = compare(&mut cache, &source, &scope, public, &mut seed, suppliers)?;
            overlaps.push(overlap);
            matches += overlap;
            queries += 1;
        }
        samples.push(
            json!({"seq":coverage.checkpoint.seq,"documents":coverage.documents,
            "windowNs":lag_ns,"overlap":overlaps}),
        );
    }
    let expected = source.head().clone();
    drop((source, replica, cache));
    let start = Instant::now();
    let source = Knowledge::open_read_only(&file, &Budget::default())?;
    source.require_head(&expected)?;
    let mut recovered = Knowledge::open_existing(&backup, &Budget::default())?;
    recovered.require_head(&initial.checkpoint)?;
    let mut cache = RefreshIndex::new(&source, scope.clone())?;
    let (coverage, replay) = refresh(&mut cache, &source, &mut recovered, visible - 1)?;
    check_access(&mut cache, &source, &scope, false)?;
    let recovery_ns = start.elapsed().as_nanos();
    // Retry the last acknowledged event outside the recovery timing window.
    let last = source.changes(&receipts[receipts.len() - 2].checkpoint, 1)?;
    let duplicate = recovered.replay(&last[0], &Budget::default())?;
    assert!(!duplicate.written);
    assert_eq!(duplicate.checkpoint, expected);
    recovered.require_head(&expected)?;
    drop((source, recovered, cache));
    println!(
        "{}",
        json!({
            "version":2,"suppliers":suppliers,"seed":42,"k":K,"ef":64,"page":PAGE,
            "initial":initial,"receipts":receipts,"samples":samples,
            "queries":queries,"matches":matches,"denominator":queries*K,
            "replay":replay,"duplicateReplay":duplicate,
            "recoveryNs":recovery_ns,"recovered":coverage,
            "sourceBytes":fs::metadata(file)?.len(),"replicaBytes":fs::metadata(follower)?.len(),
            "restoredBytes":fs::metadata(backup)?.len()
        })
    );
    Ok(())
}
