//! End-to-end fixtures specified by the two K-roadmap scenarios.
mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;
use common::*;
use pavodb_knowledge::*;
use std::collections::{BTreeMap, BTreeSet};

fn ttl(s: &str) -> Result<Document> {
    let data = format!(
        "@prefix : <urn:> . @prefix s: <http://www.w3.org/2004/02/skos/core#> . @prefix r: <http://www.w3.org/2000/01/rdf-schema#> . @prefix sh: <http://www.w3.org/ns/shacl#> . {s}"
    );
    Document::parse_rdf(Format::Turtle, data.as_bytes(), None, &Budget::default())
}
fn source(id: &str, revision: u64, body: Document) -> Revision {
    Revision {
        origin: origin(id),
        revision,
        body: Some(body),
    }
}
fn count(out: &Inference, f: &Fact) -> usize {
    out.find(f).map_or(0, |record| record.proofs.len())
}

#[test]
fn supplier_correction_refresh_withdraw_and_restore_the_same_observed_history() -> Result<()> {
    // UTC 2026-01-01, 02-01 and 03-01. At each instant inspect the February boundary.
    const JAN: i64 = 1_767_225_600_000_000;
    const FEB: i64 = 1_769_904_000_000_000;
    const MAR: i64 = 1_772_323_200_000_000;
    let tmp = support::Temp::new();
    let path = tmp.0.join("供应商.pavo");
    let mut k = Knowledge::create_new(&path, "suppliers")?;
    let b = Budget::default();
    let rules = RuleSet::rdfs();
    let cert = |id: &str, version: u64, end: Option<i64>| -> Result<_> {
        let mut doc = ttl(":S :holds :certificate .")?;
        doc.assertions[0].valid = Interval {
            start: Some(JAN),
            end,
        };
        doc.assertions[0].locator = format!("{id}#paragraph-3");
        doc.text = "licensingrecords".into();
        doc.vector = vec![1., 0.];
        Ok(source(id, version, doc))
    };
    let mut a = Batch::new("A-1", JAN);
    a.revisions = vec![
        cert("A", 1, None)?,
        source(
            "schema",
            1,
            ttl(":holds r:subPropertyOf :eligible . :eligible r:subPropertyOf :holds .")?,
        ),
    ];
    a.access = vec![grant("A", 1, true), grant("schema", 1, true)];
    a.validation = Some(ValidationPolicy {
        revision: 1,
        profile: Some(ValidationProfile {
            shapes: ttl(
                ":Rule sh:targetNode :S ; sh:property [sh:path :eligible ; sh:minCount 1] .",
            )?
            .assertions
            .into_iter()
            .map(|a| a.fact)
            .collect(),
            rules: Some(rules.clone()),
            graph: None,
            mode: ValidationMode::Report,
        }),
    });
    assert!(k.append(a.clone(), &b)?.written);
    assert!(!k.append(a, &b)?.written);
    let mut second = Batch::new("B-1", FEB);
    second.revisions.push(cert("B", 1, None)?);
    second.access.push(grant("B", 1, false));
    k.append(second, &b)?;
    let backup = k.copy_to(tmp.0.join("snapshot"))?;
    let guest = view("guest", FEB, MAR + 1);
    let staff = view("staff", FEB, MAR + 1);
    let conclusion = fact("S", "eligible", "certificate");
    let mut public = k.build_index(&guest, &rules, &b)?;
    let mut restricted = k.build_index(&staff, &rules, &b)?;
    assert_eq!(count(public.inference(&k, &guest, &rules)?, &conclusion), 1);
    assert_eq!(
        count(restricted.inference(&k, &staff, &rules)?, &conclusion),
        2
    );
    let queries = [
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
    for q in &queries {
        assert_eq!(public.search(&k, &guest, &rules, q, &b)?.len(), 1);
        assert_eq!(restricted.search(&k, &staff, &rules, q, &b)?.len(), 2);
    }
    let mut fix = Batch::new("A-2", MAR);
    fix.revisions.push(cert("A", 2, Some(FEB))?);
    assert!(k.append(fix, &b)?.validation.unwrap().report.conforms);
    for (when, expected) in [(JAN, 1), (FEB, 1), (MAR, 0)] {
        assert_eq!(
            count(
                &k.infer(&view("guest", FEB, when), &rules, &b)?,
                &conclusion
            ),
            expected
        );
    }
    assert_eq!(
        public.inference(&k, &guest, &rules).unwrap_err().stage,
        "stale"
    );
    for q in &queries {
        assert_eq!(
            public.search(&k, &guest, &rules, q, &b).unwrap_err().stage,
            "stale"
        );
        assert!(k.search_exact(&guest, q, &b)?.is_empty());
    }
    public.refresh(&k, &guest, &rules, &b)?;
    restricted.refresh(&k, &staff, &rules, &b)?;
    assert_eq!(count(public.inference(&k, &guest, &rules)?, &conclusion), 0);
    assert_eq!(
        count(restricted.inference(&k, &staff, &rules)?, &conclusion),
        1
    );
    for q in &queries {
        assert!(public.search(&k, &guest, &rules, q, &b)?.is_empty());
        let hits = restricted.search(&k, &staff, &rules, q, &b)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].origin, origin("B"));
    }
    let mut withdraw = Batch::new("B-2", MAR + 1);
    withdraw.revisions.push(Revision {
        origin: origin("B"),
        revision: 2,
        body: None,
    });
    assert!(!k.append(withdraw, &b)?.validation.unwrap().report.conforms);
    assert!(restricted.communities(&k, &staff, &rules).is_err());
    restricted.refresh(&k, &staff, &rules, &b)?;
    assert_eq!(
        count(restricted.inference(&k, &staff, &rules)?, &conclusion),
        0
    );
    for q in &queries {
        assert!(restricted.search(&k, &staff, &rules, q, &b)?.is_empty());
    }
    let mut recovered = Knowledge::open_existing(backup, &b)?;
    let changes = k.changes(recovered.head(), 10)?;
    assert_eq!(changes.len(), 2);
    for c in changes {
        assert!(recovered.replay(c, &b)?.written);
        assert!(!recovered.replay(c, &b)?.written);
    }
    drop(k);
    let original = Knowledge::open_read_only(path, &b)?;
    recovered.require_head(original.head())?;
    assert_eq!(original.last_validation(), recovered.last_validation());
    for when in [JAN, FEB, MAR, MAR + 1] {
        for principal in ["guest", "staff"] {
            let v = view(principal, FEB, when);
            assert_eq!(
                original.infer(&v, &rules, &b)?,
                recovered.infer(&v, &rules, &b)?
            );
        }
    }
    Ok(())
}

// These two blank nodes each have one distinct owner. Canonicalize only this
// fixture by owner, and require a bijection before comparing every quad.
fn normalize(mut quads: Vec<Fact>) -> BTreeSet<Fact> {
    let mut names = BTreeMap::new();
    for f in &quads {
        if f.predicate == "<urn:entry>" {
            assert!(f.subject.starts_with("_:"));
            assert!(names.insert(f.subject.clone(), f.object.clone()).is_none());
        }
    }
    assert_eq!(names.len(), 2);
    assert_eq!(names.values().collect::<BTreeSet<_>>().len(), 2);
    for f in &mut quads {
        if f.subject.starts_with("_:") {
            f.subject = match names[&f.subject].as_str() {
                "<urn:a>" => "_:left".into(),
                "<urn:b>" => "_:right".into(),
                other => panic!("unexpected book owner {other}"),
            };
        }
    }
    quads.into_iter().collect()
}
fn key(key: &str) -> SourceKey {
    SourceKey {
        dataset: "terms".into(),
        kind: "concept".into(),
        system: "editor".into(),
        key: Key::Text(key.to_owned()),
    }
}
#[test]
fn bilingual_upgrade_disambiguates_blank_nodes_preserves_keys_and_one_proof() -> Result<()> {
    let b = Budget::default();
    let mut k = Knowledge::memory("bilingual")?;
    let left = r#"_:n :entry :a . :a s:inScheme :set ; s:prefLabel "原词"@zh, "Term"@en ; s:altLabel "同名"@zh ; s:broader :left, :right .
        :left s:broader :root . :right s:broader :root . :set a s:ConceptScheme ."#;
    let right = r#"_:n :entry :b . :b s:inScheme :set ; s:prefLabel "乙"@zh ; s:altLabel "同名"@zh . :set a s:ConceptScheme ."#;
    let mut old = Batch::new("edition-1", 1);
    old.identities.push(Identity {
        id: "urn:a".into(),
        revision: 1,
        aliases: BTreeSet::from([key("旧码")]),
    });
    old.revisions = vec![source("one", 1, ttl(left)?), source("two", 1, ttl(right)?)];
    old.access = vec![grant("one", 1, true), grant("two", 1, true)];
    k.append(old, &b)?;
    let mut rules = RuleSet::rdfs();
    rules.enabled.insert(Rule::SkosBroader);
    let mut root = fact("a", "ancestor", "root");
    root.predicate = "<http://www.w3.org/2004/02/skos/core#broaderTransitive>".into();
    let v = view("guest", 2, 2);
    let mut index = k.build_index(&v, &rules, &b)?;
    assert_eq!(count(index.inference(&k, &v, &rules)?, &root), 2);
    let mut next = Batch::new("edition-2", 2);
    next.revisions.push(source(
        "one",
        2,
        ttl(&left.replace("原词", "新词").replace(":left, ", ""))?,
    ));
    next.identities.push(Identity {
        id: "urn:a".into(),
        revision: 2,
        aliases: BTreeSet::from([key("新码")]),
    });
    k.append(next.clone(), &b)?;
    assert!(!k.append(next, &b)?.written);
    assert_eq!(
        k.resolve(&key("旧码"), 1).unwrap().id,
        k.resolve(&key("新码"), 2).unwrap().id
    );
    assert!(k.resolve(&key("旧码"), 2).is_none());
    let vocab = k.vocabulary(&v, None, &b)?;
    assert_eq!(vocab.lookup("zh", "新词"), ["<urn:a>"]);
    assert_eq!(vocab.lookup("en", "Term"), ["<urn:a>"]);
    assert_eq!(vocab.lookup("zh", "同名"), ["<urn:a>", "<urn:b>"]);
    assert!(vocab.lookup("zh", "原词").is_empty());
    assert_eq!(
        k.vocabulary(&view("guest", 2, 1), None, &b)?
            .lookup("zh", "原词"),
        ["<urn:a>"]
    );
    index.refresh(&k, &v, &rules, &b)?;
    assert_eq!(count(index.inference(&k, &v, &rules)?, &root), 1);
    assert_eq!(index.inference(&k, &v, &rules)?, &k.infer(&v, &rules, &b)?);
    let export = k.rdf_export(&v, &b)?;
    assert_eq!(export.report().collapsed_parallel, 1);
    assert_eq!(export.report().sources, 2);
    assert!(export.render(Format::NQuads, false, &b).is_err());
    let nq = export.render(Format::NQuads, true, &b)?;
    let back = Document::parse_rdf(Format::NQuads, nq.as_bytes(), None, &b)?;
    assert_eq!(
        normalize(export.facts().iter().cloned().collect()),
        normalize(back.assertions.into_iter().map(|a| a.fact).collect())
    );
    let mut mirror = Knowledge::memory("bilingual")?;
    assert_eq!(mirror.catch_up(&k, 20, &b)?, 2);
    assert_eq!(mirror.rdf_export(&v, &b)?.report(), export.report());
    assert_eq!(mirror.evidence(&v, &b)?, k.evidence(&v, &b)?);
    Ok(())
}
