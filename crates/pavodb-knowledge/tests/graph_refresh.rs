mod common;
use common::*;
use pavodb_knowledge::*;

fn quad(name: &str, s: &str, p: &str, o: &str) -> Fact {
    let mut f = fact(s, p, o);
    if !name.is_empty() {
        f.graph = Some(format!("<urn:{name}>"));
    }
    if p == "sub" {
        f.predicate = "<http://www.w3.org/2000/01/rdf-schema#subPropertyOf>".into();
    }
    f
}
fn group(name: &str) -> Vec<Fact> {
    vec![
        quad(name, "p", "sub", "q"),
        quad(name, "q", "sub", "r"),
        quad(name, "r", "sub", "q"),
        quad(name, "a", "p", "b"),
        quad(name, "a", "p", "b"),
    ]
}
fn baseline() -> Result<Knowledge> {
    let mut k = Knowledge::memory("graphs")?;
    let mut batch = Batch::new("initial", 1);
    for (id, graph) in [("A", "aa"), ("B", "zz"), ("C", "")] {
        batch.revisions.push(revision(id, 1, group(graph)));
        batch.access.push(grant(id, 1, true));
    }
    k.append(batch, &Budget::default())?;
    Ok(k)
}

fn check(k: &Knowledge, index: &KnowledgeIndex, v: &View, r: &RuleSet) -> Result<()> {
    let current = index.inference(k, v, r)?;
    let full = k.infer(v, r, &Budget::default())?;
    assert_eq!(current, &full);
    let rebuilt = k.build_index(v, r, &Budget::default())?;
    assert_eq!(index.communities(k, v, r)?, rebuilt.communities(k, v, r)?);
    for (i, p) in current.proofs.iter().enumerate() {
        match &p.cause {
            Cause::Asserted { evidence } => {
                assert_eq!(p.fact, current.evidence[*evidence].scoped_fact());
                assert_eq!(p.support, [*evidence].into_iter().collect());
            }
            Cause::Derived { parents, .. } => {
                assert!(
                    parents
                        .iter()
                        .all(|&j| j < i && current.proofs[j].fact.graph == p.fact.graph)
                );
                assert_eq!(
                    p.support,
                    parents
                        .iter()
                        .flat_map(|&j| current.proofs[j].support.iter().copied())
                        .collect()
                );
            }
        }
    }
    Ok(())
}

#[test]
fn unaffected_graphs_rebase_proof_and_evidence_offsets_after_removal() -> Result<()> {
    let mut k = baseline()?;
    let b = Budget::default();
    let r = RuleSet::rdfs();
    let v = view("guest", 10, 10);
    let mut index = k.build_index(&v, &r, &b)?;
    assert_eq!(index.refresh_with_report(&k, &v, &r, &b)?, None);
    let mut change = Batch::new("restrict", 2);
    change.access.push(grant("A", 2, false));
    change
        .revisions
        .push(revision("C", 2, vec![quad("", "a", "q", "x")]));
    k.append(change, &b)?;
    assert_eq!(index.inference(&k, &v, &r).unwrap_err().stage, "stale");
    assert!(
        index
            .refresh_with_report(&k, &v, &r, &Budget::new(1, 1))
            .is_err()
    );
    assert_eq!(index.inference(&k, &v, &r).unwrap_err().stage, "stale");
    assert_eq!(
        index.refresh_with_report(&k, &v, &r, &b)?,
        Some(ProofRefresh {
            reused: 1,
            recomputed: 1
        })
    );
    check(&k, &index, &v, &r)?;
    let inferred = index.inference(&k, &v, &r)?;
    assert!(inferred.evidence.iter().all(|e| e.origin != origin("A")));
    assert!(inferred.find(&quad("aa", "a", "r", "b")).is_none());
    assert_eq!(
        inferred
            .find(&quad("zz", "a", "r", "b"))
            .unwrap()
            .proofs
            .len(),
        2
    );
    let mut restore = Batch::new("restore", 3);
    restore.access.push(grant("A", 3, true));
    k.append(restore, &b)?;
    assert_eq!(
        index.refresh_with_report(&k, &v, &r, &b)?,
        Some(ProofRefresh {
            reused: 2,
            recomputed: 1
        })
    );
    check(&k, &index, &v, &r)
}

#[test]
fn equal_quads_reuse_only_recipes_and_never_old_locators_or_grants() -> Result<()> {
    let mut k = baseline()?;
    let b = Budget::default();
    let r = RuleSet::rdfs();
    let v = view("guest", 10, 10);
    let mut index = k.build_index(&v, &r, &b)?;
    let mut change = Batch::new("replace", 2);
    change.access.push(grant("A", 2, false));
    let mut replacement = revision("Z", 1, group("aa"));
    replacement.body.as_mut().unwrap().assertions[0].locator = "new-p5".into();
    change.revisions.push(replacement);
    change.access.push(grant("Z", 1, true));
    k.append(change, &b)?;
    assert_eq!(
        index.refresh_with_report(&k, &v, &r, &b)?,
        Some(ProofRefresh {
            reused: 3,
            recomputed: 0
        })
    );
    check(&k, &index, &v, &r)?;
    let current = index.inference(&k, &v, &r)?;
    assert!(
        current
            .evidence
            .iter()
            .any(|e| e.origin == origin("Z") && e.assertion.locator == "new-p5")
    );
    assert!(current.evidence.iter().all(|e| e.origin != origin("A")));
    for &p in &current.find(&quad("aa", "a", "r", "b")).unwrap().proofs {
        assert!(
            current.proofs[p]
                .support
                .iter()
                .all(|&i| current.evidence[i].origin == origin("Z"))
        );
    }
    Ok(())
}

#[test]
fn changed_rules_identity_time_or_divergent_prefix_force_complete_rebuild() -> Result<()> {
    let mut k = baseline()?;
    let b = Budget::default();
    let r = RuleSet::rdfs();
    let v = view("guest", 10, 10);
    let mut index = k.build_index(&v, &r, &b)?;
    let mut change = Batch::new("left", 2);
    change.revisions.push(revision("A", 2, group("aa")));
    k.append(change, &b)?;
    assert!(index.refresh(&k, &v, &r, &b)?);
    let mut right = baseline()?;
    let mut branch = Batch::new("right", 2);
    branch.revisions.push(revision("B", 2, group("zz")));
    right.append(branch, &b)?;
    let mut disabled = r.clone();
    disabled.enabled.clear();
    for (scope, rules) in [
        (v.clone(), &r),
        (view("staff", 10, 10), &r),
        (view("staff", 11, 10), &r),
        (view("staff", 11, 11), &r),
        (view("staff", 11, 11), &disabled),
    ] {
        assert_eq!(
            index.refresh_with_report(&right, &scope, rules, &b)?,
            Some(ProofRefresh {
                reused: 0,
                recomputed: 3
            })
        );
        check(&right, &index, &scope, rules)?;
    }
    Ok(())
}
