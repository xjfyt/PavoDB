//! Compare complete and graph-local maintenance on the same committed snapshot.
#![forbid(unsafe_code)]
use pavodb_knowledge::*;
use serde_json::{Value, json};
use std::time::Instant;

const GRAPHS: usize = 16;
const WARMUP: usize = 5;
const SUB: &str = "<http://www.w3.org/2000/01/rdf-schema#subPropertyOf>";

fn fact(i: usize, s: &str, p: &str, o: &str) -> Fact {
    Fact {
        graph: Some(format!("<urn:partition:{i:02}>")),
        subject: format!("<urn:{s}>"),
        predicate: if p == "sub" {
            SUB.into()
        } else {
            format!("<urn:{p}>")
        },
        object: format!("<urn:{o}>"),
    }
}

fn revision(i: usize, version: u64) -> Revision {
    let mut facts = vec![
        fact(i, "p", "sub", "left"),
        fact(i, "p", "sub", "right"),
        fact(i, "right", "sub", "root"),
        fact(i, "root", "sub", "right"),
        fact(i, "s", "p", "o"),
        fact(i, "s", "p", "o"),
    ];
    if version % 2 == 1 {
        facts.push(fact(i, "left", "sub", "root"));
    }
    let assertions = facts
        .into_iter()
        .enumerate()
        .map(|(n, fact)| Assertion {
            id: format!("a{n}"),
            locator: format!("revision-{version}/line-{n}"),
            qualifiers: Default::default(),
            valid: Interval::default(),
            fact,
        })
        .collect();
    Revision {
        origin: Origin {
            dataset: "proof".into(),
            system: "synthetic".into(),
            document: i.to_string(),
        },
        revision: version,
        body: Some(Document {
            assertions,
            ..Document::default()
        }),
    }
}

fn budget() -> Budget {
    Budget::new(40_000_000, 512 << 20)
}

fn measured<T>(f: impl FnOnce() -> Result<T>) -> Result<(T, u64)> {
    let start = Instant::now();
    Ok((f()?, start.elapsed().as_nanos() as u64))
}

fn stats(raw: Vec<u64>) -> Value {
    let mut sorted = raw.clone();
    sorted.sort_unstable();
    let p = |level: usize| sorted[(sorted.len() * level).div_ceil(100) - 1];
    json!({"p50":p(50), "p95":p(95), "p99":p(99), "max":p(100), "raw":raw})
}

fn run(count: usize) -> Result<Value> {
    let mut owner = Knowledge::memory("proof-refresh-v1")?;
    let view = View {
        principal: "reader".into(),
        known_at: 2000,
        valid_at: 2000,
    };
    let rules = RuleSet::rdfs();
    let mut batch = Batch::new("initial", 1);
    for i in 0..GRAPHS {
        let rev = revision(i, 1);
        batch.access.push(Access {
            origin: rev.origin.clone(),
            revision: 1,
            audience: Audience::Public,
        });
        batch.revisions.push(rev);
    }
    owner.append(batch, &budget())?;
    let mut index = owner.build_index(&view, &rules, &budget())?;
    let (mut refreshed, mut full, mut inferred) = (Vec::new(), Vec::new(), Vec::new());
    let mut reused = 0;
    let mut recomputed = 0;
    for step in 0..WARMUP + count {
        let graph = step % GRAPHS;
        let version = 2 + (step / GRAPHS) as u64;
        let mut batch = Batch::new(format!("change-{step}"), (step + 2) as i64);
        batch.revisions.push(revision(graph, version));
        owner.append(batch, &budget())?;
        assert_eq!(
            index.inference(&owner, &view, &rules).unwrap_err().stage,
            "stale"
        );

        let mut refresh =
            || measured(|| index.refresh_with_report(&owner, &view, &rules, &budget()));
        let rebuild = || measured(|| owner.build_index(&view, &rules, &budget()));
        // Alternate the order of the two full-view operations on successive snapshots.
        let ((report, refresh_ns), (other, build_ns)) = if step % 2 == 0 {
            (refresh()?, rebuild()?)
        } else {
            let other = rebuild()?;
            (refresh()?, other)
        };
        let report = report.expect("one committed revision");
        assert_eq!((report.reused, report.recomputed), (GRAPHS - 1, 1));
        let (reference, infer_ns) = measured(|| owner.infer(&view, &rules, &budget()))?;
        assert_eq!(index.coverage(), other.coverage());
        assert_eq!(index.inference(&owner, &view, &rules)?, &reference);
        assert_eq!(other.inference(&owner, &view, &rules)?, &reference);
        assert_eq!(
            index.communities(&owner, &view, &rules)?,
            other.communities(&owner, &view, &rules)?
        );
        let conclusion = reference
            .find(&fact(graph, "s", "root", "o"))
            .expect("surviving path");
        // One or two diamond branches, each with two independent input assertions.
        assert_eq!(
            conclusion.proofs.len(),
            if version % 2 == 1 { 4 } else { 2 }
        );
        if step >= WARMUP {
            refreshed.push(refresh_ns);
            full.push(build_ns);
            inferred.push(infer_ns);
            reused += report.reused;
            recomputed += report.recomputed;
        }
    }
    Ok(json!({
        "version":1, "graphs":GRAPHS, "warmup":WARMUP, "checked":count,
        "reused":reused, "recomputed":recomputed, "checkpoint":owner.head(),
        "refreshNs":stats(refreshed), "buildNs":stats(full), "inferenceOnlyNs":stats(inferred)
    }))
}

fn main() -> Result<()> {
    println!("{}", run(1000)?);
    Ok(())
}

#[test]
fn change_every_graph_and_restore_a_branch() -> Result<()> {
    let report = run(GRAPHS * 2)?;
    assert_eq!(report["reused"], GRAPHS * 2 * (GRAPHS - 1));
    assert_eq!(report["recomputed"], GRAPHS * 2);
    assert_eq!(report["checkpoint"]["seq"], 1 + WARMUP + GRAPHS * 2);
    Ok(())
}
