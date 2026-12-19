mod common;
use common::*;
use pavodb_knowledge::*;

fn turtle(id: &str, rev: u64, s: &str) -> Result<Revision> {
    let body = format!(
        "@prefix : <urn:> . @prefix r: <http://www.w3.org/2000/01/rdf-schema#> . @prefix k: <http://www.w3.org/2004/02/skos/core#> . @prefix owl: <http://www.w3.org/2002/07/owl#> . {s}"
    );
    Ok(Revision {
        origin: origin(id),
        revision: rev,
        body: Some(Document::parse_rdf(
            Format::Turtle,
            body.as_bytes(),
            None,
            &Budget::default(),
        )?),
    })
}
fn support(out: &Inference, fact: &Fact) -> usize {
    out.find(fact).map_or(0, |c| c.proofs.len())
}
fn typed(a: &str, class: &str) -> Fact {
    Fact {
        predicate: "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>".into(),
        ..fact(a, "type", class)
    }
}
#[test]
fn supplier_retroactive_correction_parallel_proofs_then_withdrawal_and_revoke() -> Result<()> {
    let b = Budget::default();
    let mut k = Knowledge::memory("supplier")?;
    let mut first = sample();
    first.revisions.push(turtle(
        "schema",
        1,
        ":has r:subPropertyOf :eligible . :eligible r:subPropertyOf :has .",
    )?);
    first.access.push(grant("schema", 1, true));
    k.append(first.clone(), &b)?;
    assert!(!k.append(first, &b)?.written);
    let conclusion = fact("supplier", "eligible", "cert");
    let guest = view("guest", 20, 20);
    let staff = view("staff", 20, 20);
    let rules = RuleSet::rdfs();
    let run = |k: &Knowledge, v: &View| k.infer(v, &rules, &b);
    let all = run(&k, &staff)?;
    assert_eq!(support(&all, &conclusion), 2);
    assert_eq!(support(&run(&k, &guest)?, &conclusion), 1);
    for &i in &all.find(&conclusion).unwrap().proofs {
        let p = &all.proofs[i];
        assert_eq!(p.support.len(), 2);
        let Cause::Derived {
            rule: Rule::SubProperty,
            parents,
        } = &p.cause
        else {
            panic!("expected subPropertyOf")
        };
        assert!(parents.iter().all(|&j| j < i));
        assert!(
            p.support
                .iter()
                .any(|&row| all.evidence[row].origin == origin("schema"))
        );
    }
    let mut correction = Batch::new("correct", 30);
    let mut a = revision("A", 2, vec![fact("supplier", "has", "cert")]);
    a.body.as_mut().unwrap().assertions[0].valid.end = Some(20);
    correction.revisions.push(a);
    k.append(correction, &b)?;
    assert_eq!(support(&run(&k, &guest)?, &conclusion), 1);
    assert_eq!(support(&run(&k, &view("guest", 20, 30))?, &conclusion), 0);
    assert_eq!(support(&run(&k, &view("staff", 20, 30))?, &conclusion), 1);
    let mut withdrawal = Batch::new("withdraw", 31);
    withdrawal.revisions.push(Revision {
        origin: origin("B"),
        revision: 2,
        body: None,
    });
    k.append(withdrawal, &b)?;
    assert_eq!(support(&run(&k, &view("staff", 20, 31))?, &conclusion), 0);
    assert_eq!(support(&run(&k, &staff)?, &conclusion), 2);
    let mut restrict = Batch::new("revoke", 32);
    restrict.access = vec![Access {
        audience: Audience::Only(Default::default()),
        ..grant("B", 2, false)
    }];
    k.append(restrict, &b)?;
    let past = run(&k, &staff)?;
    assert_eq!(support(&past, &conclusion), 1);
    assert!(past.evidence.iter().all(|a| a.origin != origin("B")));
    let mut copy = Knowledge::memory("supplier")?;
    for event in k.changes(k.origin_cursor(), 10)? {
        assert!(copy.replay(event, &b)?.written);
        assert!(!copy.replay(event, &b)?.written);
    }
    assert_eq!(past, run(&copy, &staff)?);
    assert_eq!(
        run(&k, &view("staff", 20, 32))?,
        run(&copy, &view("staff", 20, 32))?
    );
    Ok(())
}
#[test]
fn graph_local_rdfs_domain_range_and_opt_in_inverse() -> Result<()> {
    let b = Budget::default();
    let mut k = Knowledge::memory("relations")?;
    let mut batch = Batch::new("load", 1);
    let mut r = turtle(
        "relationships",
        1,
        r#"
        :a :p :b . :p r:subPropertyOf :q . :q r:subPropertyOf :u .
        :q r:domain :Source ; r:range :Target ; owl:inverseOf :back .
        :Target r:subClassOf :Resource . :isolated :p :z . :owner :p "literal" ."#,
    )?;
    for a in &mut r.body.as_mut().unwrap().assertions {
        if a.fact.subject == "<urn:isolated>" {
            a.fact.graph = Some("<urn:other>".into());
        }
    }
    batch.revisions.push(r);
    batch.access.push(grant("relationships", 1, true));
    k.append(batch, &b)?;
    let v = view("guest", 2, 2);
    let mut rules = RuleSet::rdfs();
    let out = k.infer(&v, &rules, &b)?;
    let back = fact("b", "back", "a");
    assert_eq!(support(&out, &back), 0);
    for f in [
        typed("a", "Source"),
        typed("b", "Target"),
        typed("b", "Resource"),
        fact("a", "u", "b"),
        typed("owner", "Source"),
    ] {
        assert_eq!(support(&out, &f), 1, "{f:?}");
    }
    for f in [
        typed("b", "Source"),
        typed("a", "Target"),
        typed("isolated", "Source"),
        typed("z", "Target"),
    ] {
        assert_eq!(support(&out, &f), 0);
    }
    rules.enabled.insert(Rule::InverseOf);
    let with = k.infer(&v, &rules, &b)?;
    assert_eq!(support(&with, &back), 1);
    assert!(with.conclusions.iter().all(|c| c.fact.check().is_ok()));
    assert!(
        with.conclusions
            .iter()
            .all(|c| c.fact.graph.is_none() || c.fact.predicate == "<urn:p>")
    );
    rules.enabled.clear();
    let raw = k.infer(&v, &rules, &b)?;
    assert!(
        raw.proofs
            .iter()
            .all(|p| matches!(p.cause, Cause::Asserted { .. }))
    );
    rules.version = 5;
    assert!(k.infer(&v, &rules, &b).is_err());
    Ok(())
}
#[test]
fn diamond_class_and_bilingual_hierarchy_revision_retain_independent_path() -> Result<()> {
    let b = Budget::default();
    let mut k = Knowledge::memory("vocabulary")?;
    let mut rules = RuleSet::rdfs();
    rules.enabled.insert(Rule::SkosBroader);
    let mut hierarchy = fact("a", "anc", "root");
    hierarchy.predicate = "<http://www.w3.org/2004/02/skos/core#broaderTransitive>".into();
    let base = r#":a k:prefLabel "首选"@zh, "preferred"@en ; k:broader :left, :right .
    :root k:narrower :left, :right . :instance a :a .
    :a r:subClassOf :left, :right . :right r:subClassOf :root . :left r:subClassOf :root ."#;
    for i in 1..=2 {
        let text = if i == 1 {
            base.to_owned()
        } else {
            base.replace(":left, ", "").replace("首选", "更名")
        };
        let mut batch = Batch::new(format!("import{i}"), i);
        batch.revisions.push(turtle("A", i as u64, &text)?);
        batch.access.push(grant("A", 1, true));
        k.append(batch, &b)?;
        let out = k.infer(&view("guest", 3, i), &rules, &b)?;
        for f in [&typed("instance", "root"), &hierarchy] {
            assert_eq!(support(&out, f), 3 - i as usize);
        }
    }
    assert_eq!(
        support(&k.infer(&view("guest", 2, 1), &rules, &b)?, &hierarchy),
        2
    );
    assert!(
        k.infer(&view("guest", 2, 2), &rules, &Budget::new(30, 1_000_000))
            .is_err()
    );
    let cancelled = Budget::default();
    cancelled.cancel();
    assert!(k.infer(&view("guest", 2, 2), &rules, &cancelled).is_err());
    Ok(())
}
