//! Synthetic supplier registry with alternating grants, catch-up and cold rebuild.
#![forbid(unsafe_code)]

use pavodb_knowledge::*;
use serde_json::json;
use std::{collections::BTreeSet, fs, path::PathBuf, time::Instant};

const DOCS: usize = 128;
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

fn corpus(seed: &mut u32) -> Batch {
    let mut batch = Batch::new("certify", 1);
    for n in 0..DOCS {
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
) -> Result<Coverage> {
    let gap = source.head().seq - replica.head().seq;
    for _ in 0..(gap as usize).div_ceil(PAGE) + 4 {
        let status = cache.advance(source, Some(replica), PAGE, &Budget::default())?;
        if status.ready {
            replica.require_head(source.head())?;
            let coverage = status.coverage.unwrap();
            assert_eq!(&coverage.checkpoint, source.head());
            return Ok(coverage);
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
            assert!(ids.insert(n) && n < DOCS && n % 8 != 0 && (public || n != 1));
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
    let root = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("expected a new directory")?,
    );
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
    source.append(corpus(&mut seed), &Budget::default())?;
    let backup = source.copy_to(root.join("backup"))?;
    let mut cache = RefreshIndex::new(&source, scope.clone())?;
    refresh(&mut cache, &source, &mut replica)?;
    check_access(&mut cache, &source, &scope, true)?;
    let mut samples = vec![];
    for i in 1..=ROUNDS {
        let public = i % 2 == 0;
        let mut grant = Batch::new(format!("grant-{i}"), (1 + i) as i64);
        grant.access.push(access(1, 1 + i, public));
        assert!(source.append(grant, &Budget::default())?.written);
        let start = Instant::now();
        assert_eq!(
            cache
                .search(&source, &scope, &by_name(), &Budget::default())
                .unwrap_err()
                .stage,
            "stale"
        );
        let coverage = refresh(&mut cache, &source, &mut replica)?;
        let lag_ns = start.elapsed().as_nanos();
        check_access(&mut cache, &source, &scope, public)?;
        let mut overlaps = vec![];
        for _ in 0..QUERIES {
            overlaps.push(compare(&mut cache, &source, &scope, public, &mut seed)?);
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
    assert_eq!(recovered.head().seq, 1);
    let mut cache = RefreshIndex::new(&source, scope.clone())?;
    let coverage = refresh(&mut cache, &source, &mut recovered)?;
    check_access(&mut cache, &source, &scope, false)?;
    let recovery_ns = start.elapsed().as_nanos();
    drop((source, recovered, cache));
    println!(
        "{}",
        json!({
            "version":1,"seed":42,"k":K,"ef":64,"page":PAGE,"samples":samples,
            "recoveryNs":recovery_ns,"recovered":coverage,
            "sourceBytes":fs::metadata(file)?.len(),"replicaBytes":fs::metadata(follower)?.len(),
            "restoredBytes":fs::metadata(backup)?.len()
        })
    );
    Ok(())
}
