//! Historical retrieval after restoring the supplier ledger and replaying corrections.
mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;
use common::*;
use pavodb_knowledge::*;

// UTC microseconds on the first day of each month in 2026.
const JAN: i64 = 1_767_225_600_000_000;
const FEB: i64 = 1_769_904_000_000_000;
const MAR: i64 = 1_772_323_200_000_000;

fn certificate(id: &str, version: u64, end: Option<i64>) -> Revision {
    let mut r = revision(id, version, vec![fact("S", "holds", "certificate")]);
    let doc = r.body.as_mut().unwrap();
    doc.assertions[0].valid = Interval {
        start: Some(JAN),
        end,
    };
    doc.text = "licensingrecords".into();
    doc.vector = if id == "A" {
        vec![1., 0.]
    } else {
        vec![3., 4.]
    };
    r
}

#[test]
fn restored_supplier_search_tracks_principal_observation_time_and_validity() -> Result<()> {
    let tmp = support::Temp::new();
    let path = tmp.0.join("供应商.pavo");
    let budget = Budget::default();
    let rules = RuleSet::rdfs();
    let mut ledger = Knowledge::create_new(&path, "suppliers")?;
    let mut rule = fact("holds", "predicate", "eligible");
    rule.predicate = "<http://www.w3.org/2000/01/rdf-schema#subPropertyOf>".into();
    let mut first = Batch::new("A-1", JAN);
    first.revisions = vec![certificate("A", 1, None), revision("schema", 1, vec![rule])];
    first.access = vec![grant("A", 1, true), grant("schema", 1, true)];
    ledger.append(first, &budget)?;
    let mut second = Batch::new("B-1", FEB);
    second.revisions.push(certificate("B", 1, None));
    second.access.push(grant("B", 1, false));
    ledger.append(second, &budget)?;
    let backup = ledger.copy_to(tmp.0.join("snapshot"))?;

    let mut correction = Batch::new("A-2", MAR);
    correction.revisions.push(certificate("A", 2, Some(FEB)));
    ledger.append(correction, &budget)?;
    let mut withdrawal = Batch::new("B-2", MAR + 1);
    withdrawal.revisions.push(Revision {
        origin: origin("B"),
        revision: 2,
        body: None,
    });
    ledger.append(withdrawal, &budget)?;
    {
        let mut replica = Knowledge::open_existing(&backup, &budget)?;
        let changes = ledger.changes(replica.head(), 10)?;
        assert_eq!(changes.len(), 2);
        for change in changes {
            assert!(replica.replay(change, &budget)?.written);
            assert!(!replica.replay(change, &budget)?.written);
        }
    }
    drop(ledger);
    let original = Knowledge::open_read_only(&path, &budget)?;
    let recovered = Knowledge::open_read_only(&backup, &budget)?;
    recovered.require_head(original.head())?;

    let requests = [
        Search {
            query: Some("licensingrecords".into()),
            top_k: 5,
            ..Default::default()
        },
        Search {
            vector: Some(vec![1., 0.]),
            top_k: 5,
            ..Default::default()
        },
    ];
    let conclusion = fact("S", "eligible", "certificate");
    let a = (origin("A"), 1);
    let b = (origin("B"), 1);
    let corrected = (origin("A"), 2);
    // Query the instant of the retroactive cutoff, plus the last valid microsecond.
    for (valid, known, guest, staff) in [
        (FEB, JAN, vec![&a], vec![&a]),
        (FEB, FEB, vec![&a], vec![&a, &b]),
        (FEB, MAR, vec![], vec![&b]),
        (FEB, MAR + 1, vec![], vec![]),
        (FEB - 1, MAR + 1, vec![&corrected], vec![&corrected]),
    ] {
        for (principal, expected) in [("guest", guest), ("staff", staff)] {
            let v = view(principal, valid, known);
            let index = recovered.build_index(&v, &rules, &budget)?;
            let inference = index.inference(&recovered, &v, &rules)?;
            assert_eq!(
                inference.find(&conclusion).map_or(0, |c| c.proofs.len()),
                expected.len(),
                "{v:?}"
            );
            for q in &requests {
                let hits = original.search_exact(&v, q, &budget)?;
                let ids: Vec<_> = hits.iter().map(|h| (&h.origin, h.revision)).collect();
                let wanted: Vec<_> = expected.iter().map(|e| (&e.0, e.1)).collect();
                assert_eq!(ids, wanted, "{v:?} {q:?}");
                for hit in &hits {
                    if q.query.is_some() {
                        assert!(hit.bm25.is_some_and(|score| score > 0.));
                    } else {
                        let cosine = if hit.origin == a.0 { 1. } else { 0.6 };
                        assert!((hit.cosine.unwrap() - cosine).abs() < 1e-12);
                    }
                }
                assert_eq!(recovered.search_exact(&v, q, &budget)?, hits, "{v:?} {q:?}");
                assert_eq!(
                    index.search_exact(&recovered, &v, &rules, q, &budget)?,
                    hits,
                    "{v:?} {q:?}"
                );
                assert_eq!(
                    index.search(&recovered, &v, &rules, q, &budget)?,
                    hits,
                    "{v:?} {q:?}"
                );
            }
        }
    }
    Ok(())
}
