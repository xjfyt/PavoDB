use super::*;
use pavodb_contracts::{Field, Schema};

fn graph(n: u64, edges: &[(u64, u64, f64)]) -> Graph {
    let mut g = Graph::default();
    g.create_table(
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
    )
    .unwrap();
    g.create_table(
        Schema {
            constraints: Default::default(),
            name: "E".into(),
            fields: vec![Field {
                name: "cost".into(),
                ty: "DOUBLE".into(),
            }],
            primary_key: None,
            endpoints: vec![("V".into(), "V".into())],
        },
        false,
    )
    .unwrap();
    for id in 1..=n {
        let node = g
            .insert_node("V", Props::from_iter([("key".into(), json!(100 + id))]))
            .unwrap();
        assert_eq!(node["_id"], id);
    }
    for &(a, b, cost) in edges {
        g.insert_edge("E", a, b, Props::from_iter([("cost".into(), json!(cost))]))
            .unwrap();
    }
    g
}

fn query(g: &Graph, name: &str, options: Value) -> Result<Value> {
    let opts = options.as_object().unwrap();
    let budget = Budget::default();
    let projection = Projection::new(g, opts, &budget)?;
    let rows = run(name, &projection, opts, &budget)?.rows;
    Ok(json!(rows))
}

#[test]
fn traverse_tree_resumes_dfs_parent_and_deduplicates_vertices() -> Result<()> {
    let g = graph(
        5,
        &[
            (1, 2, 1.),
            (1, 3, 1.),
            (2, 3, 1.),
            (3, 4, 1.),
            (3, 3, 1.),
            (3, 1, 1.),
            (1, 2, 1.),
        ],
    );
    assert_eq!(
        query(&g, "algo.bfs", json!({"source":1}))?,
        json!([[1, 0, null, null], [2, 1, 1, 6], [3, 1, 1, 7], [4, 2, 3, 9]])
    );
    assert_eq!(
        query(&g, "algo.dfs", json!({"source":1}))?,
        json!([[1, 0, null, null], [2, 1, 1, 6], [3, 2, 2, 8], [4, 3, 3, 9]])
    );
    assert_eq!(
        query(&g, "algo.bfs", json!({"source":1,"maxDepth":0}))?,
        json!([[1, 0, null, null]])
    );
    assert_eq!(
        query(&g, "algo.dfs", json!({"source":1,"limit":2}))?,
        json!([[1, 0, null, null], [2, 1, 1, 6]])
    );
    Ok(())
}

#[test]
fn reachability_checks_direction_bound_and_zero_hops() -> Result<()> {
    let g = graph(4, &[(1, 2, 4.), (2, 3, 4.)]);
    for (opts, want) in [
        (
            json!({"source":1,"target":3,"maxDepth":1}),
            json!([[false, null]]),
        ),
        (
            json!({"source":1,"target":3,"maxDepth":2}),
            json!([[true, 2]]),
        ),
        (json!({"source":3,"target":1}), json!([[false, null]])),
        (
            json!({"source":3,"target":1,"directed":false}),
            json!([[true, 2]]),
        ),
        (
            json!({"source":4,"target":4,"maxDepth":0}),
            json!([[true, 0]]),
        ),
    ] {
        assert_eq!(query(&g, "algo.reachable", opts)?, want);
    }
    Ok(())
}

#[test]
fn dijkstra_replaces_previous_labels_preserving_evidence() -> Result<()> {
    let g = graph(
        4,
        &[(1, 3, 10.), (1, 2, 2.), (2, 3, 0.5), (2, 1, 0.), (1, 2, 1.)],
    );
    let expected = json!([
        [1, 0.0, [1], []],
        [2, 1.0, [1, 2], [9]],
        [3, 1.5, [1, 2, 3], [9, 7]]
    ]);
    assert_eq!(
        query(&g, "algo.dijkstra", json!({"source":1,"weight":"cost"}))?,
        expected
    );
    assert_eq!(
        query(
            &g,
            "algo.dijkstra",
            json!({"source":1,"target":3,"weight":"cost"})
        )?,
        json!([[3, 1.5, [1, 2, 3], [9, 7]]])
    );
    assert_eq!(
        query(&g, "algo.dijkstra", json!({"source":1,"target":3}))?,
        json!([[3, 1.0, [1, 3], [5]]])
    );
    assert_eq!(
        query(&g, "algo.dijkstra", json!({"source":1,"target":4}))?,
        json!([])
    );
    Ok(())
}

#[test]
fn k_paths_include_parallel_evidence_and_exclude_zero_cost_cycles() -> Result<()> {
    let g = graph(
        4,
        &[
            (1, 2, 0.),
            (1, 2, 0.),
            (2, 3, 1.),
            (1, 3, 1.),
            (2, 1, 0.),
            (2, 2, 0.),
            (3, 4, 0.),
            (1, 4, 3.),
        ],
    );
    assert_eq!(
        query(
            &g,
            "algo.k_shortest",
            json!({"source":1,"target":4,"weight":"cost","k":10})
        )?,
        json!([
            [4, 1.0, [1, 3, 4], [8, 11]],
            [4, 1.0, [1, 2, 3, 4], [5, 7, 11]],
            [4, 1.0, [1, 2, 3, 4], [6, 7, 11]],
            [4, 3.0, [1, 4], [12]]
        ])
    );
    assert_eq!(
        query(
            &g,
            "algo.k_shortest",
            json!({"source":1,"target":4,"weight":"cost","maxDepth":2})
        )?,
        json!([[4, 1.0, [1, 3, 4], [8, 11]], [4, 3.0, [1, 4], [12]]])
    );
    assert_eq!(
        query(&g, "algo.k_shortest", json!({"source":1,"target":1}))?,
        json!([[1, 0.0, [1], []]])
    );
    assert_eq!(
        query(
            &g,
            "algo.k_shortest",
            json!({"source":1,"target":2,"maxDepth":0})
        )?,
        json!([])
    );
    Ok(())
}

#[test]
fn k_paths_complete_digraph_matches_combinatorial_count() -> Result<()> {
    let mut edges = vec![];
    for i in 1..=5 {
        for j in 1..=5 {
            edges.push((i, j, 1.0));
        }
    }
    let g = graph(5, &edges);
    // Choose a permutation of zero to three intermediate nodes.
    let result = query(
        &g,
        "algo.k_shortest",
        json!({"source":1,"target":5,"k":100}),
    )?;
    let rows = result.as_array().unwrap();
    assert_eq!(rows.len(), 1 + 3 + 6 + 6);
    let mut costs = [0; 5];
    for row in rows {
        let hops = row[3].as_array().unwrap().len();
        assert_eq!(row[1], json!(hops as f64));
        costs[hops] += 1;
    }
    assert_eq!(costs, [0, 1, 3, 6, 6]);
    Ok(())
}

#[test]
fn topological_rejects_cycles_without_misreporting_downstream_nodes() -> Result<()> {
    let dag = graph(4, &[(3, 1, 1.), (3, 1, 1.), (2, 1, 1.)]);
    assert_eq!(
        query(&dag, "algo.topological", json!({}))?,
        json!([[2, 0], [3, 1], [1, 2], [4, 3]])
    );
    let cyclic = graph(3, &[(3, 1, 1.), (3, 3, 1.), (2, 3, 1.)]);
    let err = query(&cyclic, "algo.topological", json!({})).unwrap_err();
    assert_eq!(err.stage, "execute");
    assert!(err.message.ends_with("node 3"));
    assert_eq!(
        query(&Graph::default(), "algo.topological", json!({}))?,
        json!([])
    );
    Ok(())
}

#[test]
fn prim_spans_components_even_with_isolates_and_reverse_edges() -> Result<()> {
    let g = graph(
        6,
        &[
            (1, 2, 5.),
            (2, 1, 0.5),
            (1, 3, 1.),
            (3, 2, 0.),
            (3, 3, 0.),
            (6, 5, 1.),
        ],
    );
    assert_eq!(
        query(&g, "algo.mst", json!({"directed":false,"weight":"cost"}))?,
        json!([
            [1, 1, null, null, 0.0],
            [1, 2, 1, 8, 0.5],
            [1, 3, 2, 10, 0.0],
            [4, 4, null, null, 0.0],
            [5, 5, null, null, 0.0],
            [5, 6, 5, 12, 1.0]
        ])
    );
    Ok(())
}

#[test]
fn malformed_constraints_budget_and_overflow_fail_atomically() -> Result<()> {
    let g = graph(3, &[(1, 2, f64::MAX), (2, 3, f64::MAX)]);
    for (name, opts) in [
        ("algo.bfs", json!({"source":1,"maxDepth":-1})),
        ("algo.dfs", json!({"source":1,"limit":0})),
        ("algo.k_shortest", json!({"source":1,"target":2,"k":101})),
        ("algo.dijkstra", json!({"source":1,"target":2,"limit":1})),
        ("algo.reachable", json!({"source":1,"target":20})),
        ("algo.mst", json!({})),
        ("algo.topological", json!({"directed":false})),
    ] {
        assert!(query(&g, name, opts).is_err());
    }
    assert_eq!(
        query(&g, "algo.dijkstra", json!({"source":1,"weight":"cost"}))
            .unwrap_err()
            .stage,
        "execute"
    );
    let opts = Props::from_iter([("source".into(), json!(1))]);
    let projection = Projection::new(&g, &opts, &Budget::default())?;
    for low in [Budget::new(0, 1_000_000), Budget::new(1_000_000, 1)] {
        assert_eq!(
            run("algo.bfs", &projection, &opts, &low).unwrap_err().stage,
            "budget"
        );
    }
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        run("algo.dijkstra", &projection, &opts, &cancelled)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    Ok(())
}
