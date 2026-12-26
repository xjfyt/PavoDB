//! Synthetic supplier registry with alternating grants, catch-up and cold rebuild.
#![forbid(unsafe_code)]

use pavodb_knowledge::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::PathBuf, time::Instant};

const ROUNDS: u64 = 25;
const PAGE: usize = 4;
const QUERIES: usize = 8;
const K: usize = 10;
const QUERY_SEED: u32 = 20261226;
const WIDTHS: [usize; 3] = [16, 64, 256];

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
    mut timings: Option<&mut Vec<RefreshTiming>>,
) -> Result<(Coverage, Vec<Checkpoint>)> {
    let gap = source.head().seq - replica.head().seq;
    let mut replay = vec![replica.head().clone()];
    for _ in 0..(gap as usize).div_ceil(PAGE) + 4 {
        let before = replica.head().seq;
        let status = if let Some(steps) = timings.as_mut() {
            let (status, timing) =
                cache.advance_with_timing(source, Some(replica), PAGE, &Budget::default())?;
            steps.push(timing);
            status
        } else {
            cache.advance(source, Some(replica), PAGE, &Budget::default())?
        };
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

fn stage_times(steps: &[RefreshTiming], commit_ns: u128, stale_ns: u128) -> Value {
    let [replay, project, search, infer, finish] = steps else {
        panic!("expected exactly one catch-up page and four construction phases")
    };
    assert_eq!(replay.phase, RefreshPhase::Replay);
    assert_eq!(project.phase, RefreshPhase::Project);
    assert_eq!(search.phase, RefreshPhase::Search);
    assert_eq!(infer.phase, RefreshPhase::Infer);
    assert_eq!(finish.phase, RefreshPhase::Communities);
    let index = search.search.unwrap();
    json!({
        "commitNs":commit_ns, "staleNs":stale_ns,
        "replayNs":replay.elapsed.as_nanos(), "projectNs":project.elapsed.as_nanos(),
        "searchNs":search.elapsed.as_nanos(), "inferNs":infer.elapsed.as_nanos(),
        "finishNs":finish.elapsed.as_nanos(),
        "extractNs":index.extract.as_nanos(), "embeddingsNs":index.embeddings.as_nanos(),
        "lexicalNs":index.lexical.as_nanos(), "hnswNs":index.hnsw.as_nanos(),
        "finalizeNs":index.finalize.as_nanos(),
        "communitiesNs":finish.communities.unwrap().as_nanos(),
        "publishNs":finish.publish.unwrap().as_nanos(),
    })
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

fn identities(hits: &[SearchHit], suppliers: usize, public: bool) -> Vec<usize> {
    assert_eq!(hits.len(), K);
    let mut ids = Vec::with_capacity(K);
    for h in hits {
        let n = h
            .origin
            .document
            .strip_prefix("certificate-")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        assert!(n < suppliers && n % 8 != 0 && (public || n != 1));
        assert!(!ids.contains(&n));
        assert_eq!((h.origin.clone(), h.revision), (origin(n), 1));
        assert!(h.cosine.is_some_and(f64::is_finite));
        assert_eq!(h.cosine, Some(h.score));
        ids.push(n);
    }
    ids
}

fn intersection(exact: &[SearchHit], ranked: &[SearchHit]) -> usize {
    let mut matches = 0;
    for h in ranked {
        if let Some(r) = exact.iter().find(|r| h.origin == r.origin) {
            assert_eq!(h, r);
            matches += 1;
        }
    }
    matches
}

struct Comparison<'a> {
    cache: &'a mut RefreshIndex,
    source: &'a Knowledge,
    scope: &'a SearchScope,
    public: bool,
    suppliers: usize,
}

impl Comparison<'_> {
    fn cached(&mut self, q: &Search, budget: &Budget) -> Result<Vec<SearchHit>> {
        if q.ef.is_some() {
            self.cache.search(self.source, self.scope, q, budget)
        } else {
            self.cache.search_exact(self.source, self.scope, q, budget)
        }
    }

    fn compare(&mut self, vector: Vec<f64>, profile: Option<&mut Vec<Value>>) -> Result<usize> {
        let mut q = Search {
            vector: Some(vector),
            top_k: K,
            ..Search::default()
        };
        // The authority reconstructs its projection independently of the cache.
        let budget = Budget::default();
        let start = profile.as_ref().map(|_| Instant::now());
        let exact = self.source.search_exact(&self.scope.view, &q, &budget)?;
        let authority_ns = start.map(|s| s.elapsed().as_nanos());
        let expected = identities(&exact, self.suppliers, self.public);
        let Some(profile) = profile else {
            q.ef = Some(64);
            let ranked = self.cached(&q, &Budget::default())?;
            identities(&ranked, self.suppliers, self.public);
            return Ok(intersection(&exact, &ranked));
        };

        // Rotate the three widths and the cached exact scan. Each occupies
        // each position twice per grant. Time calls only, not verification.
        let mut timed = Vec::with_capacity(WIDTHS.len() + 1);
        for i in 0..=WIDTHS.len() {
            let slot = (profile.len() + i) % (WIDTHS.len() + 1);
            q.ef = WIDTHS.get(slot).copied();
            let b = Budget::default();
            let start = Instant::now();
            let hits = self.cached(&q, &b)?;
            timed.push((q.ef, start.elapsed().as_nanos(), hits));
        }

        // Keep the extra accounting atomics outside all four timing windows.
        let mut measurements = Vec::with_capacity(timed.len());
        let documents = self.suppliers - self.suppliers / 8 - usize::from(!self.public);
        let mut baseline = None;
        for (ef, elapsed, hits) in timed {
            q.ef = ef;
            let (metered, usage) = Budget::default().metered();
            assert_eq!(self.cached(&q, &metered)?, hits);
            let (steps, charged) = usage.used();
            assert!(steps > 0 && charged > 0);
            let ids = identities(&hits, self.suppliers, self.public);
            let count = intersection(&exact, &hits);
            if ef == Some(64) {
                baseline = Some(count);
            }
            if ef.is_none_or(|width| width >= documents) {
                assert_eq!(hits, exact);
            }
            measurements.push(json!({
                "ef":ef, "ns":elapsed, "ids":ids, "steps":steps, "chargedBytes":charged,
            }));
        }
        profile.push(json!({
            "authorityNs":authority_ns.unwrap(), "expected":expected, "runs":measurements,
        }));
        Ok(baseline.unwrap())
    }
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
    let profile = match args.next() {
        None => false,
        Some(flag) if flag == "--profile" && args.next().is_none() => true,
        _ => return Err("expected a new directory, supplier count and optional --profile".into()),
    };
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
    // Keep the v2 stream intact. v3 uses exactly the same query sequence
    // across corpus sizes, independent of the number of document vectors.
    let mut digest = Sha256::new();
    if profile {
        seed = QUERY_SEED;
    }
    assert!(first.written);
    assert_eq!(first.checkpoint.seq, 1);
    assert_eq!(&first.checkpoint, source.head());
    let mut receipts = vec![first];
    let backup = source.copy_to(root.join("backup"))?;
    let mut cache = RefreshIndex::new(&source, scope.clone())?;
    let (initial, _) = refresh(&mut cache, &source, &mut replica, visible, None)?;
    check_access(&mut cache, &source, &scope, true)?;
    let mut samples = vec![];
    let mut queries = 0;
    let mut matches = 0;
    for i in 1..=ROUNDS {
        let public = i % 2 == 0;
        let mut grant = Batch::new(format!("grant-{i}"), (1 + i) as i64);
        grant.access.push(access(1, 1 + i, public));
        let budget = Budget::default();
        let commit_start = profile.then(Instant::now);
        let receipt = source.append(grant, &budget)?;
        let start = Instant::now();
        assert!(receipt.written);
        assert_eq!(receipt.checkpoint.seq, i + 1);
        assert_eq!(&receipt.checkpoint, source.head());
        let stale_start = profile.then(Instant::now);
        assert_eq!(
            cache
                .search(&source, &scope, &by_name(), &Budget::default())
                .unwrap_err()
                .stage,
            "stale"
        );
        if profile {
            assert_eq!(
                cache
                    .search_exact(&source, &scope, &by_name(), &Budget::default())
                    .unwrap_err()
                    .stage,
                "stale"
            );
            assert_eq!(cache.inference(&source, &scope).unwrap_err().stage, "stale");
            assert_eq!(
                cache.communities(&source, &scope).unwrap_err().stage,
                "stale"
            );
        }
        let stale_ns = stale_start.map(|s| s.elapsed().as_nanos());
        let mut steps = Vec::new();
        let (coverage, _) = refresh(
            &mut cache,
            &source,
            &mut replica,
            visible - usize::from(!public),
            profile.then_some(&mut steps),
        )?;
        let lag_ns = start.elapsed().as_nanos();
        receipts.push(receipt);
        check_access(&mut cache, &source, &scope, public)?;
        if profile {
            assert_eq!(
                cache.inference(&source, &scope)?,
                &source.infer(&scope.view, &scope.rules, &Budget::default())?
            );
        }
        let mut comparison = Comparison {
            cache: &mut cache,
            source: &source,
            scope: &scope,
            public,
            suppliers,
        };
        let mut overlaps = vec![];
        let mut trials = vec![];
        for _ in 0..QUERIES {
            let q = vector(&mut seed);
            if profile {
                for x in &q {
                    digest.update(x.to_le_bytes());
                }
            }
            let overlap = comparison.compare(q, profile.then_some(&mut trials))?;
            overlaps.push(overlap);
            matches += overlap;
            queries += 1;
        }
        let mut sample = json!({"seq":coverage.checkpoint.seq,"documents":coverage.documents,
            "windowNs":lag_ns,"overlap":overlaps});
        if let (Some(commit), Some(stale)) = (commit_start, stale_ns) {
            sample["stages"] = stage_times(&steps, start.duration_since(commit).as_nanos(), stale);
            sample["trials"] = Value::Array(trials);
        }
        samples.push(sample);
    }
    let expected = source.head().clone();
    drop((source, replica, cache));
    let start = Instant::now();
    let source = Knowledge::open_read_only(&file, &Budget::default())?;
    source.require_head(&expected)?;
    let mut recovered = Knowledge::open_existing(&backup, &Budget::default())?;
    recovered.require_head(&initial.checkpoint)?;
    let mut cache = RefreshIndex::new(&source, scope.clone())?;
    let (coverage, replay) = refresh(&mut cache, &source, &mut recovered, visible - 1, None)?;
    check_access(&mut cache, &source, &scope, false)?;
    let recovery_ns = start.elapsed().as_nanos();
    // Retry the last acknowledged event outside the recovery timing window.
    let last = source.changes(&receipts[receipts.len() - 2].checkpoint, 1)?;
    let duplicate = recovered.replay(&last[0], &Budget::default())?;
    assert!(!duplicate.written);
    assert_eq!(duplicate.checkpoint, expected);
    recovered.require_head(&expected)?;
    drop((source, recovered, cache));
    let mut report = json!({
            "version":2,"suppliers":suppliers,"seed":42,"k":K,"ef":64,"page":PAGE,
            "initial":initial,"receipts":receipts,"samples":samples,
            "queries":queries,"matches":matches,"denominator":queries*K,
            "replay":replay,"duplicateReplay":duplicate,
            "recoveryNs":recovery_ns,"recovered":coverage,
            "sourceBytes":fs::metadata(file)?.len(),"replicaBytes":fs::metadata(follower)?.len(),
            "restoredBytes":fs::metadata(backup)?.len()
    });
    if profile {
        report["version"] = json!(3);
        report["widths"] = json!(WIDTHS);
        report["querySeed"] = json!(QUERY_SEED);
        report["querySha256"] = json!(format!("{:x}", digest.finalize()));
    }
    println!("{report}");
    Ok(())
}
