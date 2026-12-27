use super::*;
use pavodb_contracts::{Field, Schema};

fn graph(n: u64, edges: &[(u64, u64, f64)]) -> Result<Graph> {
    let mut graph = Graph::default();
    graph.create_table(
        Schema {
            constraints: Default::default(),
            name: "V".into(),
            fields: vec![Field {
                name: "key".into(),
                ty: "INT64".into(),
            }],
            primary_key: Some("key".into()),
            endpoints: vec![],
        },
        false,
    )?;
    graph.create_table(
        Schema {
            constraints: Default::default(),
            name: "E".into(),
            fields: vec![Field {
                name: "w".into(),
                ty: "DOUBLE".into(),
            }],
            primary_key: None,
            endpoints: vec![("V".into(), "V".into())],
        },
        false,
    )?;
    for i in 1..=n {
        graph.insert_node("V", Props::from_iter([("key".into(), json!(i + 100))]))?;
    }
    for &(from, to, w) in edges {
        graph.insert_edge("E", from, to, Props::from_iter([("w".into(), json!(w))]))?;
    }
    Ok(graph)
}

fn rows(g: &Graph, name: &str, options: Value) -> Result<Vec<Vec<Value>>> {
    let opts = options.as_object().unwrap();
    let budget = Budget::default();
    let projection = Projection::new(g, opts, &budget)?;
    Ok(run(name, &projection, opts, &budget)?.rows)
}

#[test]
fn components_include_isolates_and_distinguish_one_way_bridges() -> Result<()> {
    let g = graph(
        5,
        &[
            (1, 2, 1.),
            (2, 1, 1.),
            (2, 3, 1.),
            (3, 4, 1.),
            (4, 3, 1.),
            (5, 5, 1.),
        ],
    )?;
    let weak = rows(&g, "algo.wcc", json!({}))?;
    assert_eq!(
        json!(weak),
        json!([[1, 1, 4], [2, 1, 4], [3, 1, 4], [4, 1, 4], [5, 5, 1]])
    );
    assert_eq!(weak, rows(&g, "algo.scc", json!({"directed":false}))?);
    let strong = rows(&g, "algo.scc", json!({}))?;
    assert_eq!(
        json!(strong),
        json!([[1, 1, 2], [2, 1, 2], [3, 3, 2], [4, 3, 2], [5, 5, 1]])
    );
    Ok(())
}

#[test]
fn structure_uses_simple_graph_and_counts_each_triangle_once() -> Result<()> {
    let g = graph(
        6,
        &[
            (1, 2, 1.),
            (2, 1, 1.),
            (2, 1, 1.),
            (1, 1, 1.),
            (2, 3, 1.),
            (3, 1, 1.),
            (1, 4, 1.),
            (2, 4, 1.),
            (4, 5, 1.),
        ],
    )?;
    let stats = rows(&g, "algo.triangles", json!({}))?;
    assert_eq!(
        stats,
        rows(&g, "algo.clustering", json!({"directed":false}))?
    );
    assert_eq!(
        json!(stats),
        json!([
            [1, 2, 2. / 3.],
            [2, 2, 2. / 3.],
            [3, 1, 1.0],
            [4, 1, 1. / 3.],
            [5, 0, 0.0],
            [6, 0, 0.0]
        ])
    );
    assert_eq!(
        json!(rows(&g, "algo.kcore", json!({}))?),
        json!([[1, 2], [2, 2], [3, 2], [4, 2], [5, 1], [6, 0]])
    );
    Ok(())
}

#[test]
fn two_hop_recommendations_exclude_existing_links_and_break_ties_by_id() -> Result<()> {
    let g = graph(
        7,
        &[(1, 2, 1.), (2, 3, 1.), (2, 4, 1.), (2, 1, 1.), (2, 5, 1.)],
    )?;
    let scores = rows(&g, "algo.link_prediction", json!({"source":1,"target":3}))?;
    assert_eq!(
        json!(scores),
        json!([[1, 3, 1.0, 1, 1. / 4f64.ln(), 0.25, 1]])
    );
    let ranked = rows(&g, "algo.recommend_links", json!({"source":1,"limit":2}))?;
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0], scores[0]);
    assert_eq!(ranked[1][1], 4);
    assert_eq!(
        rows(&g, "algo.jaccard", json!({"source":6,"target":7}))?[0][2],
        0.0
    );
    assert!(rows(&g, "algo.link_prediction", json!({"source":1,"target":1})).is_err());
    Ok(())
}

#[test]
fn weighted_clusters_deterministic_and_isolates_survive_contraction() -> Result<()> {
    let g = graph(
        7,
        &[
            (1, 2, 1.),
            (2, 1, 1.),
            (1, 3, 2.),
            (3, 2, 2.),
            (4, 5, 2.),
            (4, 6, 2.),
            (5, 6, 2.),
            (3, 4, 0.1),
            (6, 7, 0.),
        ],
    )?;
    for name in ["algo.louvain", "algo.label_propagation"] {
        let clusters = rows(&g, name, json!({"weight":"w"}))?;
        assert_eq!(
            clusters,
            rows(&g, name, json!({"weight":"w","directed":false}))?
        );
        for (i, &label) in [1, 1, 1, 4, 4, 4, 7].iter().enumerate() {
            assert_eq!(clusters[i][1], label);
            assert_eq!(clusters[i][2], if i == 6 { 1 } else { 3 });
            assert_eq!(clusters[i].last(), Some(&json!(true)));
        }
        if name == "algo.louvain" {
            // Two clusters have equal total degree. Internal edge weight is 12.
            assert!((clusters[0][3].as_f64().unwrap() - (12. / 12.1 - 0.5)).abs() < 1e-12);
            assert!(clusters[0][4].as_u64().unwrap() >= 2);
        }
        let capped = rows(&g, name, json!({"weight":"w","maxIterations":1}))?;
        assert_eq!(capped[0].last(), Some(&json!(false)));
    }
    Ok(())
}

#[test]
fn louvain_modularity_handles_loops_resolution_and_no_edges() -> Result<()> {
    let g = graph(2, &[(1, 1, 9.), (1, 2, 1.), (2, 2, 9.)])?;
    let loops = rows(&g, "algo.louvain", json!({"weight":"w"}))?;
    assert_eq!(loops[1][1], 2);
    assert!((loops[0][3].as_f64().unwrap() - (18. / 19. - 0.5)).abs() < 1e-12);
    let merged = rows(&g, "algo.louvain", json!({"weight":"w","resolution":0.01}))?;
    assert_eq!(merged[1][1], 1);
    assert!((merged[0][3].as_f64().unwrap() - 0.99).abs() < 1e-12);
    let empty = graph(0, &[])?;
    assert!(rows(&empty, "algo.louvain", json!({}))?.is_empty());
    let isolated = rows(&graph(2, &[])?, "algo.louvain", json!({}))?;
    assert_eq!(isolated[1][1], 2);
    assert_eq!(isolated[0][3], 0.0);
    Ok(())
}

#[test]
fn numbered_louvain_matches_graph_results_and_quota() -> Result<()> {
    fn compare(n: usize, edges: &[(usize, usize)]) -> Result<()> {
        // The fixture gives nodes 1-based physical IDs and non-unit edge properties.
        // Default Louvain ignores those properties.
        let links: Vec<_> = edges
            .iter()
            .map(|&(i, j)| (i as u64 + 1, j as u64 + 1, 9.0))
            .collect();
        let g = graph(n as u64, &links)?;
        let (old, usage) = Budget::default().metered();
        let rows = crate::call("algo.louvain", &g, &Props::new(), &old)?.rows;
        let (steps, bytes) = usage.used();
        let (exact, measured) = Budget::new(steps, bytes).metered();
        let (labels, converged) = louvain_unweighted(n, edges, &exact)?;
        assert_eq!(measured.used(), (steps, bytes));
        assert_eq!(rows.len(), n);
        assert_eq!(labels.len(), n);
        assert_eq!(converged, rows.iter().all(|row| row[6] == true));
        for (i, (row, label)) in rows.iter().zip(labels).enumerate() {
            assert_eq!(row[0], i + 1);
            assert_eq!(row[1], label + 1);
        }
        if n == 0 {
            return Ok(());
        }
        for (work, size) in [
            (1, bytes),
            (steps, 0),
            (1, 0),
            (steps - 1, bytes),
            (steps, bytes - 1),
        ] {
            let quota = || Budget::new(work, size);
            let expected = crate::call("algo.louvain", &g, &Props::new(), &quota()).unwrap_err();
            assert_eq!(expected.stage, "budget");
            assert_eq!(
                louvain_unweighted(n, edges, &quota()).unwrap_err(),
                expected
            );
        }
        Ok(())
    }
    compare(0, &[])?;
    compare(3, &[])?;
    compare(3, &[(1, 1), (0, 1), (0, 0), (0, 1), (0, 1)])?;
    compare(8, &[(5, 3), (3, 4), (4, 5), (0, 2), (2, 1), (1, 0), (6, 6)])?;
    let mut seed = 42_u32;
    for n in [1, 2, 5, 11, 17, 31, 47, 64] {
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n
        };
        let edges: Vec<_> = (0..4 * n).map(|_| (next(), next())).collect();
        compare(n, &edges)?;
    }
    Ok(())
}

#[test]
fn numbered_louvain_checks_inputs_before_materialization() {
    for edge in [(0, 2), (2, 0), (usize::MAX, 1)] {
        assert_eq!(
            louvain_unweighted(2, &[edge], &Budget::default())
                .unwrap_err()
                .stage,
            "bind"
        );
    }
    assert_eq!(
        louvain_unweighted(usize::MAX, &[], &Budget::new(usize::MAX, usize::MAX))
            .unwrap_err()
            .stage,
        "budget"
    );
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        louvain_unweighted(0, &[], &cancelled).unwrap_err().stage,
        "cancelled"
    );
}

#[test]
fn invalid_parameters_and_exhausted_budget_produce_no_partial_results() -> Result<()> {
    let g = graph(3, &[(1, 2, 1.), (2, 3, 1.)])?;
    for opts in [
        json!({"resolution":0}),
        json!({"maxLevels":0}),
        json!({"maxIterations":-1}),
        json!({"unknown":true}),
    ] {
        assert!(rows(&g, "algo.louvain", opts).is_err());
    }
    let opts = Props::new();
    let p = Projection::new(&g, &opts, &Budget::default())?;
    for name in ["algo.louvain", "algo.scc", "algo.kcore", "algo.triangles"] {
        assert_eq!(
            run(name, &p, &opts, &Budget::new(4, 1 << 20))
                .unwrap_err()
                .stage,
            "budget"
        );
        let cancelled = Budget::default();
        cancelled.cancel();
        assert_eq!(
            run(name, &p, &opts, &cancelled).unwrap_err().stage,
            "cancelled"
        );
    }
    Ok(())
}
