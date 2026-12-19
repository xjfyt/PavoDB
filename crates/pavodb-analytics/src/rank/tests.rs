use super::*;

fn fixture(n: u64, links: &[(u64, u64, f64)]) -> Result<Graph> {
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
    )?;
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
    )?;
    for i in 1..=n {
        let v = g.insert_node("V", Props::from_iter([("key".into(), json!(100 + i))]))?;
        assert_eq!(v["_id"], i);
    }
    for &(a, b, c) in links {
        g.insert_edge("E", a, b, Props::from_iter([("cost".into(), json!(c))]))?;
    }
    Ok(g)
}

fn compute(g: &Graph, name: &str, config: Value) -> Result<Output> {
    let opts = config.as_object().unwrap();
    let budget = Budget::default();
    let projection = Projection::new(g, opts, &budget)?;
    run(name, &projection, opts, &budget)
}

fn score(out: &Output, id: u64) -> f64 {
    out.rows.iter().find(|r| r[0] == id).unwrap()[1]
        .as_f64()
        .unwrap()
}

fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-7, "{actual} != {expected}");
}

#[test]
fn uniform_and_personalized_pagerank_handle_sinks_and_zero_weight_edges() -> Result<()> {
    let g = fixture(3, &[(1, 2, 1.), (1, 3, 3.), (2, 1, 0.)])?;
    let ordinary = compute(&g, "algo.pagerank", json!({"weight":"cost","damping":0.5}))?;
    near(score(&ordinary, 1), 2. / 7.);
    near(score(&ordinary, 2), 9. / 28.);
    near(score(&ordinary, 3), 11. / 28.);
    let seeded = compute(
        &g,
        "algo.pagerank",
        json!({"weight":"cost","damping":0.5,"seeds":[1]}),
    )?;
    near(score(&seeded, 1), 2. / 3.);
    near(score(&seeded, 2), 1. / 12.);
    near(score(&seeded, 3), 1. / 4.);
    assert!(seeded.rows.iter().all(|row| row[3] == true));
    let capped = compute(&g, "algo.pagerank", json!({"seeds":[1],"maxIterations":1}))?;
    assert!(capped.rows.iter().all(|row| row[2] == 1 && row[3] == false));
    Ok(())
}

#[test]
fn degree_counts_loop_ends_and_parallel_edges() -> Result<()> {
    let g = fixture(2, &[(1, 1, 4.), (1, 2, 2.), (1, 2, 1.)])?;
    let directed = compute(&g, "algo.degree", json!({"weight":"cost","topK":1}))?;
    assert_eq!(json!(directed.rows), json!([[1, 11.0, 1, 3, 4.0, 7.0]]));
    let undirected = compute(&g, "algo.degree", json!({"weight":"cost","directed":false}))?;
    assert_eq!(
        json!(undirected.rows),
        json!([[1, 11.0, 4, 4, 11.0, 11.0], [2, 3.0, 2, 2, 3.0, 3.0]])
    );
    Ok(())
}

#[test]
fn hits_and_eigenvector_l2_normalize_incoming_scores() -> Result<()> {
    let g = fixture(3, &[(1, 2, 1.), (1, 3, 1.)])?;
    let hits = compute(&g, "algo.hits", json!({}))?;
    assert_eq!(hits.rows[0][0], 2);
    near(score(&hits, 2), 1. / 2_f64.sqrt());
    near(score(&hits, 3), 1. / 2_f64.sqrt());
    near(score(&hits, 1), 0.);
    assert_eq!(hits.rows[2][4], 1.0);
    let ev = compute(&g, "algo.eigenvector", json!({"directed":false}))?;
    near(score(&ev, 1), 1. / 2_f64.sqrt());
    near(score(&ev, 2), 0.5);
    near(score(&ev, 3), 0.5);
    Ok(())
}

#[test]
fn katz_matches_finite_path_sum() -> Result<()> {
    let g = fixture(3, &[(1, 2, 2.), (2, 3, 1.)])?;
    let out = compute(&g, "algo.katz", json!({"alpha":0.25,"weight":"cost"}))?;
    near(score(&out, 1), 1.);
    near(score(&out, 2), 1.5);
    near(score(&out, 3), 1.375);
    Ok(())
}

#[test]
fn brandes_counts_distinct_edges_and_excludes_endpoints() -> Result<()> {
    let g = fixture(
        4,
        &[(1, 2, 1.), (1, 2, 1.), (1, 3, 1.), (2, 4, 1.), (3, 4, 1.)],
    )?;
    let bt = compute(&g, "algo.betweenness", json!({"normalized":false}))?;
    near(score(&bt, 2), 2. / 3.);
    near(score(&bt, 3), 1. / 3.);
    near(score(&bt, 1), 0.);
    near(score(&bt, 4), 0.);
    let path = fixture(3, &[(1, 2, 1.), (2, 3, 1.)])?;
    let dir = compute(&path, "algo.betweenness", json!({}))?;
    near(score(&dir, 2), 0.5);
    for normalized in [true, false] {
        let out = compute(
            &path,
            "algo.betweenness",
            json!({"directed":false,"normalized":normalized}),
        )?;
        near(score(&out, 2), 1.);
    }
    Ok(())
}

#[test]
fn disconnected_distance_centralities_are_direction_sensitive() -> Result<()> {
    let g = fixture(4, &[(1, 2, 1.), (2, 3, 1.)])?;
    let out = compute(&g, "algo.closeness", json!({}))?;
    near(score(&out, 1), 4. / 9.);
    near(score(&out, 2), 1. / 3.);
    near(score(&out, 3), 0.);
    near(score(&out, 4), 0.);
    let incoming = compute(&g, "algo.harmonic", json!({"incoming":true}))?;
    near(score(&incoming, 3), 0.5);
    near(score(&incoming, 1), 0.);
    let local = compute(&g, "algo.closeness", json!({"normalized":false}))?;
    near(score(&local, 2), 1.);
    Ok(())
}

#[test]
fn empty_graph_ties_and_zero_matrices() -> Result<()> {
    let empty = fixture(0, &[])?;
    for &name in NAMES {
        assert!(compute(&empty, name, json!({}))?.rows.is_empty());
    }
    let isolated = fixture(4, &[])?;
    for name in ["algo.pagerank", "algo.eigenvector", "algo.hits"] {
        let out = compute(&isolated, name, json!({"topK":2}))?;
        assert_eq!(out.rows.len(), 2);
        assert_eq!(out.rows[0][0], 1);
        assert_eq!(out.rows[1][0], 2);
        near(
            score(&out, 1),
            if name == "algo.pagerank" { 0.25 } else { 0. },
        );
    }
    Ok(())
}

#[test]
fn invalid_input_limits_and_cancellation_never_return_partial_success() -> Result<()> {
    let g = fixture(3, &[(1, 2, 1.), (2, 3, 1.)])?;
    for (name, opts) in [
        ("algo.pagerank", json!({"seeds":[1,1]})),
        ("algo.pagerank", json!({"seeds":[999]})),
        ("algo.pagerank", json!({"damping":1.0})),
        ("algo.katz", json!({"alpha":1.0})),
        ("algo.degree", json!({"topK":0})),
        ("algo.hits", json!({"maxIterations":0})),
        ("algo.betweenness", json!({"weight":"cost"})),
        ("algo.eigenvector", json!({"tolerance":0.0})),
    ] {
        assert!(compute(&g, name, opts).is_err());
    }
    let opts = Props::new();
    let projected = Projection::new(&g, &opts, &Budget::default())?;
    let budget = Budget::new(6, usize::MAX);
    assert_eq!(
        run("algo.betweenness", &projected, &opts, &budget)
            .unwrap_err()
            .stage,
        "budget"
    );
    budget.cancel();
    assert_eq!(
        run("algo.pagerank", &projected, &opts, &budget)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    Ok(())
}
