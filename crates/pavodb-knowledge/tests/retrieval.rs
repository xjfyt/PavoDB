mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;
use common::*;
use pavodb_knowledge::*;

fn corpus() -> Batch {
    let mut batch = sample();
    for (i, (text, v)) in [
        ("public apple", vec![1., 0.]),
        ("private lemon", vec![0., 1.]),
    ]
    .into_iter()
    .enumerate()
    {
        let doc = batch.revisions[i].body.as_mut().unwrap();
        doc.text = text.into();
        doc.vector = v;
    }
    batch.revisions[1]
        .body
        .as_mut()
        .unwrap()
        .assertions
        .push(assertion("special", fact("employee", "sees", "partner")));
    batch
}
fn query(term: &str) -> Search {
    Search {
        query: Some(term.into()),
        top_k: 5,
        ..Default::default()
    }
}
fn vector(q: [f64; 2]) -> Search {
    Search {
        vector: Some(q.into()),
        top_k: 2,
        ..Default::default()
    }
}
#[test]
fn all_derived_views_are_current_and_cannot_be_reused_across_scope() -> Result<()> {
    let b = Budget::default();
    let mut k = Knowledge::memory("scope")?;
    k.append(corpus(), &b)?;
    let staff = view("staff", 20, 100);
    let guest = view("guest", 20, 100);
    let rules = RuleSet::rdfs();
    let mut cache = k.build_index(&staff, &rules, &b)?;
    assert_eq!(cache.coverage().documents, 2);
    assert_eq!(
        cache.search(&k, &staff, &rules, &query("lemon"), &b)?[0].origin,
        origin("B")
    );
    let q = vector([0., 1.]);
    let nearest = cache.search(&k, &staff, &rules, &q, &b)?;
    assert_eq!(nearest, k.search_exact(&staff, &q, &b)?);
    assert_eq!(nearest, cache.search_exact(&k, &staff, &rules, &q, &b)?);
    assert_eq!(nearest[0].origin, origin("B"));
    assert_eq!(nearest[0].cosine, Some(1.0));
    assert!(
        cache
            .communities(&k, &staff, &rules)?
            .iter()
            .any(|c| c.members.contains("<urn:partner>"))
    );
    assert_eq!(
        cache.inference(&k, &staff, &rules)?,
        &k.infer(&staff, &rules, &b)?
    );
    for scope in [&guest, &view("staff", 21, 100), &view("staff", 20, 99)] {
        assert!(cache.communities(&k, scope, &rules).is_err());
        assert_eq!(
            cache.search(&k, scope, &rules, &q, &b).unwrap_err().stage,
            "stale"
        );
    }
    let mut other = rules.clone();
    other.enabled.insert(Rule::InverseOf);
    assert!(cache.inference(&k, &staff, &other).is_err());
    let mut revoked = Batch::new("revoke", 30);
    revoked.access.push(Access {
        audience: Audience::Only(Default::default()),
        ..grant("B", 2, false)
    });
    k.append(revoked, &b)?;
    assert!(
        cache
            .search(&k, &staff, &rules, &query("lemon"), &b)
            .is_err()
    );
    assert!(cache.inference(&k, &staff, &rules).is_err());
    assert!(cache.communities(&k, &staff, &rules).is_err());
    assert!(
        cache
            .refresh(&k, &staff, &rules, &Budget::new(1, 1))
            .is_err()
    );
    assert!(cache.search(&k, &staff, &rules, &q, &b).is_err());
    assert!(k.search_exact(&staff, &query("lemon"), &b)?.is_empty());
    assert!(cache.refresh(&k, &staff, &rules, &b)?);
    assert!(!cache.refresh(&k, &staff, &rules, &b)?);
    assert_eq!(cache.coverage().checkpoint, k.head().clone());
    assert_eq!(cache.coverage().documents, 1);
    assert!(
        cache
            .search(&k, &staff, &rules, &query("lemon"), &b)?
            .is_empty()
    );
    assert_eq!(cache.search(&k, &staff, &rules, &q, &b)?.len(), 1);
    assert!(
        !cache
            .communities(&k, &staff, &rules)?
            .iter()
            .any(|c| c.members.contains("<urn:partner>"))
    );
    assert!(
        cache
            .inference(&k, &staff, &rules)?
            .evidence
            .iter()
            .all(|v| v.origin == origin("A"))
    );
    Ok(())
}

#[test]
fn expired_assertions_remove_document_text_and_whole_document_embedding() -> Result<()> {
    let mut k = Knowledge::memory("time")?;
    let b = Budget::default();
    let mut src = corpus();
    let doc = src.revisions[0].body.as_mut().unwrap();
    doc.assertions[0].valid.end = Some(20);
    doc.assertions
        .push(assertion("current", fact("fresh", "reports", "newer")));
    k.append(src, &b)?;
    let rules = RuleSet::rdfs();
    let v = view("guest", 20, 100);
    let cache = k.build_index(&v, &rules, &b)?;
    for term in ["apple", "supplier"] {
        assert!(cache.search(&k, &v, &rules, &query(term), &b)?.is_empty());
        assert!(k.search_exact(&v, &query(term), &b)?.is_empty());
    }
    assert_eq!(cache.search(&k, &v, &rules, &query("newer"), &b)?.len(), 1);
    assert!(
        cache
            .search(&k, &v, &rules, &vector([1., 0.]), &b)?
            .is_empty()
    );
    assert_eq!(cache.coverage().dimension, None);
    let prior = view("guest", 19, 100);
    assert_eq!(k.search_exact(&prior, &query("apple"), &b)?.len(), 1);
    Ok(())
}

#[test]
fn saved_index_staleness_partial_publication_and_rebuild_after_restart() -> Result<()> {
    let tmp = support::Temp::new();
    let file = tmp.0.join("source.pavo");
    let mut k = Knowledge::create_new(&file, "recover")?;
    let b = Budget::default();
    let dir = tmp.0.join("cache");
    let rules = RuleSet::rdfs();
    let v = view("staff", 20, 100);
    let q = query("apple");
    k.append(corpus(), &b)?;
    let cache = k.build_index(&v, &rules, &b)?;
    cache.save_new(&k, &v, &rules, &dir, &b)?;
    assert!(cache.save_new(&k, &v, &rules, &dir, &b).is_err());
    let mut replica = Knowledge::create_new(tmp.0.join("target.pavo"), "recover")?;
    assert_eq!(replica.catch_up(&k, 1, &b)?, 1);
    assert_eq!(replica.catch_up(&k, 1, &b)?, 0);
    let initial = cache.search(&k, &v, &rules, &q, &b)?;
    drop((cache, k, replica));
    let mut k = Knowledge::open_existing(&file, &b)?;
    let mut replica = Knowledge::open_existing(tmp.0.join("target.pavo"), &b)?;
    let cache = k.open_index(&v, &rules, &dir, &b)?;
    assert_eq!(cache.search(&k, &v, &rules, &q, &b)?, initial);
    assert!(
        k.open_index(&view("guest", 20, 100), &rules, &dir, &b)
            .is_err()
    );
    let bad = tmp.0.join("partial");
    std::fs::create_dir(&bad).unwrap();
    std::fs::copy(dir.join("search.index"), bad.join("search.index")).unwrap();
    assert!(k.open_index(&v, &rules, &bad, &b).is_err());
    let mut update = Batch::new("withdraw", 40);
    update.revisions.push(Revision {
        origin: origin("A"),
        revision: 2,
        body: None,
    });
    k.append(update, &b)?;
    assert_eq!(replica.require_head(k.head()).unwrap_err().stage, "stale");
    assert!(k.open_index(&v, &rules, &dir, &b).is_err());
    assert!(cache.search(&k, &v, &rules, &q, &b).is_err());
    assert!(k.search_exact(&v, &q, &b)?.is_empty());
    assert_eq!(replica.catch_up(&k, 1, &b)?, 1);
    assert_eq!(replica.head(), k.head());
    replica.require_head(k.head())?;
    let rebuilt = replica.build_index(&v, &rules, &b)?;
    assert!(rebuilt.search(&replica, &v, &rules, &q, &b)?.is_empty());
    let c = rebuilt.coverage();
    assert_eq!(
        (c.lexical, c.vector, c.reasoning, c.communities),
        (2, 2, 2, 2)
    );
    Ok(())
}
#[test]
fn invalid_visible_vector_dimensions_and_empty_index_do_not_leak_hidden_rows() -> Result<()> {
    let b = Budget::default();
    let mut k = Knowledge::memory("limits")?;
    let v = view("guest", 20, 100);
    let rules = RuleSet::rdfs();
    let empty = k.build_index(&v, &rules, &b)?;
    assert!(empty.search(&k, &v, &rules, &query("none"), &b)?.is_empty());
    let mut source = corpus();
    source.revisions[1].body.as_mut().unwrap().vector.push(2.);
    k.append(source, &b)?;
    assert!(k.build_index(&view("staff", 20, 100), &rules, &b).is_err());
    let current = k.build_index(&v, &rules, &b)?;
    assert!(
        current
            .search(&k, &v, &rules, &vector([0., 0.]), &b)
            .is_err()
    );
    assert!(
        current
            .search(&k, &v, &rules, &vector([0., 1.]), &Budget::new(1, 1))
            .is_err()
    );
    assert!(k.search_exact(&v, &vector([f64::NAN, 1.]), &b).is_err());
    Ok(())
}
