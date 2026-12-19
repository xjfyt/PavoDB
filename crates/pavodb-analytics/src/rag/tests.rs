use super::*;

fn props(v: Value) -> Props {
    v.as_object().unwrap().clone()
}

fn corpus() -> Result<Graph> {
    let mut g = Graph::default();
    let fields = |names: &[&str]| {
        names
            .iter()
            .map(|&s| Field {
                name: s.into(),
                ty: "STRING".into(),
            })
            .collect()
    };
    for name in ["Doc", "Topic"] {
        g.create_table(
            Schema {
                name: name.into(),
                fields: fields(&["id", "name", "content", "embedding", "source"]),
                primary_key: Some("id".into()),
                endpoints: vec![],
            },
            false,
        )?;
    }
    g.create_table(
        Schema {
            name: "Mentions".into(),
            fields: fields(&["evidence"]),
            primary_key: None,
            endpoints: vec![("Doc".into(), "Topic".into()), ("Doc".into(), "Doc".into())],
        },
        false,
    )?;
    for (label, p) in [
        (
            "Doc",
            json!({"id":"a","name":"Atlas","content":"data data GRAPH","source":"paper A","embedding":"[0,1]"}),
        ),
        (
            "Doc",
            json!({"id":"b","name":"Guide","content":"graph test data","source":"paper B","embedding":"[3,4]"}),
        ),
        (
            "Topic",
            json!({"id":"c","name":"树冠覆盖","embedding":"[1,0]"}),
        ),
    ] {
        g.insert_node(label, props(p))?;
    }
    for (a, b, s) in [
        (1, 3, "图一"),
        (2, 3, "图二"),
        (1, 2, "引用"),
        (2, 1, "反向"),
        (2, 3, "补充"),
    ] {
        g.insert_edge("Mentions", a, b, props(json!({"evidence":s})))?;
    }
    Ok(g)
}

fn query(name: &str, opts: Value) -> Result<Output> {
    let g = corpus()?;
    let opts = props(opts);
    let budget = Budget::default();
    let graph = Projection::new(&g, &opts, &budget)?;
    run(name, &graph, &opts, &budget)
}

#[test]
fn bm25_length_frequency_and_unicode_excerpt() -> Result<()> {
    let out = query("rag.search", json!({"query":"DATA","fields":["content"]}))?;
    let idf = (3.0_f64 / 2.5).ln();
    assert_eq!(out.rows.len(), 2);
    assert_eq!(out.rows[0][0], 1);
    assert!((out.rows[0][2].as_f64().unwrap() - idf * 4.4 / 3.2).abs() < 1e-12);
    assert!((out.rows[1][2].as_f64().unwrap() - idf).abs() < 1e-12);
    assert_eq!(out.rows[1][4], Value::Null);
    assert_eq!(out.rows[1][6], "paper B");
    let chinese = query("rag.search", json!({"query":"覆盖","snippetChars":2}))?;
    assert_eq!(chinese.rows[0][5], "覆盖");
    assert!(
        query("rag.search", json!({"query":"overlap"}))?
            .rows
            .is_empty()
    );
    Ok(())
}

#[test]
fn hybrid_merges_before_top_k_and_ignores_missing_channel() -> Result<()> {
    // Document 2 places second in both lists. 3 wins dense only and
    // 1 wins BM25 only after minCosine excludes its zero similarity.
    let out = query(
        "rag.search",
        json!({"query":"data","vector":[1,0],"minCosine":0.1,"topK":1}),
    )?;
    assert_eq!(out.rows.len(), 1);
    assert_eq!(out.rows[0][0], 2);
    assert_eq!(out.rows[0][2], json!(2.0 / 62.0));
    assert_eq!(out.rows[0][4], json!(0.6));
    Ok(())
}

#[test]
fn override_embedding_is_ephemeral_and_normalization_avoids_overflow() -> Result<()> {
    let out = query(
        "rag.search",
        json!({"vector":[1e300,0.0],"vectors":{"1":[1e-300,0.0]},"minCosine":0.99}),
    )?;
    assert_eq!(out.rows.len(), 2);
    assert_eq!(out.rows[0][0], 1);
    assert_eq!(out.rows[1][0], 3);
    assert_eq!(out.rows[0][3], Value::Null);
    assert_eq!(out.rows[0][4], 1.0);
    Ok(())
}

#[test]
fn context_keeps_witness_orientation_and_respects_caps() -> Result<()> {
    let out = query(
        "rag.context",
        json!({"query":"树冠","seedLabels":["Topic"]}),
    )?;
    assert_eq!(out.rows.len(), 1);
    let opts = json!({"query":"树冠","directed":false,"seedLabels":["Topic"],"hops":3});
    let out = query("rag.context", opts.clone())?;
    assert_eq!(out, query("rag.context", opts)?);
    assert_eq!(out.rows.len(), 3);
    let row = &out.rows[1];
    assert_eq!(row[0], 1);
    assert_eq!(row[2], 3);
    assert_eq!(row[3], 1);
    assert_eq!(row[6], json!([3, 1]));
    assert_eq!(row[7], json!([4]));
    assert_eq!(
        row[8],
        json!([{"label":"Mentions","source":1,"target":3,"edgeId":4,"text":"图一"}])
    );
    assert_eq!(row[9], "paper A");
    let out = query(
        "rag.context",
        json!({"query":"树冠","directed":false,"maxChars":5}),
    )?;
    assert_eq!(out.rows.len(), 2);
    assert_eq!(out.rows[1][5], "A");
    let out = query(
        "rag.context",
        json!({"query":"树冠","directed":false,"maxNodes":1}),
    )?;
    assert_eq!(out.rows.len(), 1);
    Ok(())
}

#[test]
fn mixed_language_multi_hop_and_cycle() -> Result<()> {
    let out = query("rag.context", json!({"query":"atlas","hops":3,"topK":1}))?;
    assert_eq!(out.rows.len(), 3);
    let g = corpus()?;
    let opts = props(json!({"query":"atlas","hops":2}));
    let mut reduced = g;
    reduced.delete(4, false)?;
    let budget = Budget::default();
    let p = Projection::new(&reduced, &opts, &budget)?;
    let out = run("rag.context", &p, &opts, &budget)?;
    assert_eq!(out.rows[2][6], json!([1, 2, 3]));
    assert_eq!(out.rows[2][8][0]["text"], "引用");
    Ok(())
}

#[test]
fn bad_queries_fail_without_partial_results() -> Result<()> {
    for bad in [
        json!({}),
        json!({"query":"!!!"}),
        json!({"query":"a","fields":["name","name"]}),
        json!({"vector":[0,0]}),
        json!({"vector":[1]}),
        json!({"vector":[1,2],"vectors":{"999":[1,2]}}),
        json!({"vector":[1,2],"embeddingField":"name"}),
        json!({"query":"a","minCosine":0.2}),
        json!({"query":"data","typo":1}),
        json!({"query":"a","topK":0}),
    ] {
        assert!(query("rag.search", bad).is_err());
    }
    let g = corpus()?;
    let opts = props(json!({"query":"data"}));
    let p = Projection::new(&g, &opts, &Budget::default())?;
    let budget = Budget::new(2, 1024 * 1024);
    assert_eq!(
        run("rag.context", &p, &opts, &budget).unwrap_err().stage,
        "budget"
    );
    let budget = Budget::default();
    budget.cancel();
    assert_eq!(
        run("rag.search", &p, &opts, &budget).unwrap_err().stage,
        "cancelled"
    );
    Ok(())
}
