mod common;
use common::*;
use pavodb_knowledge::*;

fn text(id: &str, rev: u64, value: &str) -> Revision {
    let mut source = revision(id, rev, vec![]);
    let body = source.body.as_mut().unwrap();
    body.text = value.into();
    body.vector = vec![1., 0.];
    source
}

#[test]
fn identical_term_counts_use_the_same_tie_break_in_both_search_paths() -> Result<()> {
    let mut k = Knowledge::memory("lexical-order")?;
    let mut batch = Batch::new("docs", 1);
    // The same term frequencies in a different encounter order once gave B
    // a one-ULP advantage over A on the scan path and changed topK=1.
    for (id, content) in [
        ("A", "apple book car car car"),
        ("B", "apple car car car book"),
        ("C", "apple car"),
    ] {
        batch.revisions.push(text(id, 1, content));
        batch.access.push(grant(id, 1, true));
    }
    let b = Budget::default();
    k.append(batch, &b)?;
    let scope = view("reader", 2, 2);
    let rules = RuleSet::rdfs();
    let mut index = k.build_index(&scope, &rules, &b)?;
    for rev in [1, 2] {
        if rev == 2 {
            let mut change = Batch::new("swap", 2);
            change.revisions = vec![
                text("A", 2, "car car apple car book"),
                text("B", 2, "book apple car car car"),
            ];
            k.append(change, &b)?;
            assert!(index.refresh(&k, &scope, &rules, &b)?);
        }
        for vector in [None, Some(vec![1., 0.])] {
            let mut expected = None;
            for query in ["apple book car", "CAR book apple car"] {
                for top_k in [1, 3] {
                    let q = Search {
                        query: Some(query.into()),
                        vector: vector.clone(),
                        top_k,
                        ef: None,
                    };
                    let exact = k.search_exact(&scope, &q, &b)?;
                    assert_eq!(exact.len(), top_k);
                    assert_eq!(exact[0].origin, origin("A"));
                    assert_eq!(exact[0].revision, rev);
                    assert_eq!(index.search_exact(&k, &scope, &rules, &q, &b)?, exact);
                    assert_eq!(index.search(&k, &scope, &rules, &q, &b)?, exact);
                    if top_k == 3 {
                        assert_eq!(exact[1].origin, origin("B"));
                        assert_eq!(exact[0].bm25, exact[1].bm25);
                        assert!(exact[0].bm25 > exact[2].bm25);
                        assert_eq!(expected.get_or_insert_with(|| exact.clone()), &exact);
                    }
                }
            }
        }
    }
    Ok(())
}
