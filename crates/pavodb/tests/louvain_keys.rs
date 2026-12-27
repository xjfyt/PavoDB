#![cfg(feature = "analytics")]
use pavodb::{Budget, BulkEdge, BulkNode, Database, Params, Result, json, louvain_by_key};

#[test]
fn ordered_keys_match_the_materialized_graph_and_its_budget() -> Result<()> {
    let keys = ["<urn:a>", "<urn:z>", "é", "上海", "空", "🦚"];
    let links = [
        ("上海", "é"),
        ("<urn:z>", "<urn:z>"),
        ("<urn:a>", "<urn:z>"),
        ("é", "上海"),
        ("上海", "é"),
        ("🦚", "上海"),
    ];
    let mut s = Database::memory().session();
    s.execute(
        "CREATE NODE TABLE Term(iri STRING PRIMARY KEY)",
        Params::new(),
    )?;
    s.execute("CREATE REL TABLE Link(FROM Term TO Term)", Params::new())?;
    let (old, old_usage) = Budget::default().metered();
    let nodes = keys.map(|key| BulkNode {
        label: "Term",
        properties: Params::from_iter([("iri".into(), json!(key))]),
    });
    let edges = links.map(|(a, b)| BulkEdge {
        label: "Link",
        source: ("Term", json!(a)),
        target: ("Term", json!(b)),
        properties: Params::new(),
    });
    let ids = s.bulk_insert(nodes, [], &old)?.nodes;
    s.bulk_insert([], edges, &old)?;
    let query = s.prepare("CALL algo.louvain($options) RETURN *")?;
    let reference = s.run_with_budget(
        &query,
        Params::from_iter([("options".into(), json!({}))]),
        &old,
    )?;
    let direct = |budget: &Budget| louvain_by_key(("Term", "iri"), "Link", &keys, &links, budget);
    let (budget, used) = Budget::default().metered();
    let (labels, converged) = direct(&budget)?;
    assert_eq!(labels.len(), ids.len());
    assert_eq!(labels.len(), reference.rows.len());
    for (i, row) in reference.rows.iter().enumerate() {
        assert_eq!(row[0], ids[i]);
        assert_eq!(row[1], ids[labels[i]]);
        assert_eq!(row[6], converged);
    }
    let (steps, bytes) = old_usage.used();
    assert_eq!(used.used(), (steps, bytes));
    assert_eq!(direct(&Budget::new(steps, bytes))?, (labels, converged));
    for b in [Budget::new(steps - 1, bytes), Budget::new(steps, bytes - 1)] {
        assert_eq!(direct(&b).unwrap_err().stage, "budget");
    }
    Ok(())
}

#[test]
fn ordered_keys_reject_duplicate_unsorted_or_unknown_terms() {
    let b = Budget::default();
    for keys in [["z", "a"], ["a", "a"]] {
        assert_eq!(
            louvain_by_key(("T", "id"), "L", &keys, &[], &b)
                .unwrap_err()
                .stage,
            "constraint"
        );
    }
    for pair in [("a", "b"), ("b", "a")] {
        assert_eq!(
            louvain_by_key(("T", "id"), "L", &["a"], &[pair], &b)
                .unwrap_err()
                .stage,
            "constraint"
        );
    }
    b.cancel();
    assert_eq!(
        louvain_by_key(("T", "id"), "L", &[], &[], &b)
            .unwrap_err()
            .stage,
        "cancelled"
    );
}
