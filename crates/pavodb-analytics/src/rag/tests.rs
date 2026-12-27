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
                constraints: Default::default(),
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
            constraints: Default::default(),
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
fn flat_search_matches_public_projection_and_still_validates_edges() -> Result<()> {
    let mut g = corpus()?;
    for has_edges in [true, false] {
        if !has_edges {
            for id in 4..=8 {
                g.delete(id, false)?;
            }
            assert!(g.edges.is_empty());
        }
        let opts = props(json!({"vector":[0,1],"directed":false,"topK":2}));
        let (full, all) = Budget::default().metered();
        let graph = Projection::new(&g, &opts, &full)?;
        assert_eq!(graph.adj.len(), graph.ids.len());
        assert_eq!(graph.rev.len(), graph.ids.len());
        let expected = run("rag.search", &graph, &opts, &full)?;
        let (limited, used) = Budget::default().metered();
        assert_eq!(call("RAG.SEARCH", &g, &opts, &limited)?, expected);
        assert_eq!(used.used(), all.used());
        let flat = Projection::build(&g, &opts, &Budget::default(), false)?;
        assert_eq!((flat.adj.capacity(), flat.rev.capacity()), (0, 0));
        let (work, bytes) = all.used();
        for (n, b) in [(work - 1, bytes), (work, bytes - 1)] {
            let err = call("rag.search", &g, &opts, &Budget::new(n, b)).unwrap_err();
            assert_eq!(err.stage, "budget");
        }
        let bad = props(json!({"vector":[1,0],"weight":"missing"}));
        assert_eq!(
            call("rag.search", &g, &bad, &Budget::default()).is_err(),
            has_edges
        );
    }
    Ok(())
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
fn selected_prefix_matches_full_order_for_ties_fusion_and_empty_results() -> Result<()> {
    let mut g = corpus()?;
    for i in 0..36 {
        let embedding = ["[1,0]", "[0,1]", "[-1,0]"][i % 3];
        let content = if i % 2 == 0 { "needle" } else { "other" };
        g.insert_node(
            "Doc",
            props(json!({"id":format!("extra-{i}"), "content":content,
                "source":"shared", "embedding":embedding})),
        )?;
    }
    for input in [
        json!({"vector":[1,0]}),
        json!({"query":"needle"}),
        json!({"query":"needle","vector":[1,0],"minCosine":0.1}),
        json!({"query":"absent"}),
    ] {
        let mut opts = props(input);
        // Isolate seeds in the context output, including tied rows across the cutoff.
        opts.insert("edgeLabels".into(), json!([]));
        let mut reference = opts.clone();
        // This nonbinding quota forces a full sort before source diversification.
        reference.insert("maxPerSource".into(), json!(1000));
        reference.insert("topK".into(), json!(1000));
        for name in ["rag.search", "rag.context"] {
            let all = call(name, &g, &reference, &Budget::default())?.rows;
            if !opts.contains_key("query") {
                // The graph's first three perfect cosine matches span an edge-ID gap.
                assert_eq!(
                    [&all[0][0], &all[1][0], &all[2][0]],
                    [&json!(3), &json!(9), &json!(12)]
                );
            }
            for k in [1, 3, 8, all.len().max(1), 1000] {
                opts.insert("topK".into(), json!(k));
                let selected = call(name, &g, &opts, &Budget::default())?;
                assert_eq!(selected.rows, all[..k.min(all.len())]);
            }
        }
    }
    Ok(())
}

#[test]
fn small_top_k_still_charges_all_candidates_before_emitting_rows() -> Result<()> {
    let g = corpus()?;
    let mut opts = props(json!({"vector":[1,0],"topK":3}));
    let (full, full_usage) = Budget::default().metered();
    let all = call("rag.search", &g, &opts, &full)?;
    opts.insert("topK".into(), json!(1));
    let (limited, usage) = Budget::default().metered();
    let top = call("rag.search", &g, &opts, &limited)?;
    assert_eq!(top.rows, all.rows[..1]);
    let (steps, bytes) = usage.used();
    assert_eq!(steps, full_usage.used().0);
    assert!(bytes < full_usage.used().1);
    for (work, size) in [(steps - 1, bytes), (steps, bytes - 1)] {
        let error = call("rag.search", &g, &opts, &Budget::new(work, size)).unwrap_err();
        assert_eq!(error.stage, "budget");
    }
    assert_eq!(
        call("rag.search", &g, &opts, &Budget::new(steps, bytes))?,
        top
    );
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

#[test]
fn global_uses_every_hit_before_ranking_groups_and_preserves_ties() -> Result<()> {
    let mut graph = corpus()?;
    graph.insert_node("Doc", props(json!({"id":"d","embedding":"[1,0]"})))?;
    let mut opts = props(json!({
        "vector":[1,0], "vectors":{"1":[1,0],"2":[1,0]},
        "directed":false, "topK":1, "perCommunity":2
    }));
    let invoke = |o: &Props| call("rag.global", &graph, o, &Budget::default());
    let out = invoke(&opts)?;
    assert_eq!(out.rows.len(), 1);
    let first = &out.rows[0];
    assert_eq!(first[0], 1);
    assert_eq!(first[1], 3);
    assert_eq!(first[2], 3);
    assert_eq!(first[3], json!(2.0));
    assert_eq!(first[4], true);
    let matches = first[5].as_array().unwrap();
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0]["rank"], 1);
    assert_eq!(matches[1]["rank"], 1);
    assert_eq!(matches[0]["source"], "paper A");
    assert_eq!(matches[1]["source"], "paper B");
    assert_eq!(matches[1]["cosine"], json!(1.0));
    let facts = first[6].as_array().unwrap();
    assert_eq!(facts.len(), 5);
    let ids: BTreeSet<_> = facts
        .iter()
        .map(|f| f["edgeId"].as_u64().unwrap())
        .collect();
    assert_eq!(ids, BTreeSet::from([4, 5, 6, 7, 8]));
    opts.insert("topK".into(), json!(2));
    let all = invoke(&opts)?;
    assert_eq!(all.rows[0], *first);
    assert_eq!(all.rows[1][0], 9);
    assert_eq!(all.rows[1][3], json!(1.0));
    assert_eq!(all.rows[1][6], json!([]));
    assert_eq!(all, invoke(&opts)?);
    Ok(())
}

#[test]
fn global_returns_incoming_evidence_with_source_and_budget() -> Result<()> {
    let opts = json!({"query":"树冠","seedLabels":["Topic"]});
    let outgoing = query("rag.global", opts.clone())?;
    assert_eq!(outgoing.rows[0][6], json!([]));
    let mut opts = opts;
    opts["directed"] = json!(false);
    opts["maxEvidence"] = json!(1);
    opts["maxChars"] = json!(5);
    let incoming = query("rag.global", opts.clone())?;
    let row = &incoming.rows[0];
    assert_eq!(row[5][0]["snippet"], "树冠覆盖");
    assert_eq!(
        row[6],
        json!([{
            "memberId":3, "peerId":1, "peerLabel":"Doc", "peerSource":"paper A",
            "edgeId":4, "label":"Mentions", "source":1, "target":3, "text":"图"
        }])
    );
    opts["edgeLabels"] = json!([]);
    let isolated = query("rag.global", opts)?;
    assert_eq!(isolated.rows[0][0], 3);
    assert_eq!(isolated.rows[0][1], 1);
    assert_eq!(isolated.rows[0][6], json!([]));
    Ok(())
}

#[test]
fn global_obeys_projection_time_and_zero_weight_edges() -> Result<()> {
    let mut graph = corpus()?;
    graph.create_table(
        Schema {
            constraints: Default::default(),
            name: "Links".into(),
            fields: ["cost", "validTo"]
                .map(|name| Field {
                    name: name.into(),
                    ty: "INT64".into(),
                })
                .to_vec(),
            primary_key: None,
            endpoints: vec![("Doc".into(), "Topic".into())],
        },
        false,
    )?;
    for (src, cost, end) in [(1, 2, 10), (1, 0, 15), (2, 1, 5)] {
        graph.insert_edge("Links", src, 3, props(json!({"cost":cost,"validTo":end})))?;
    }
    let options = props(json!({
        "query":"树冠", "directed":false, "edgeLabels":["Links"], "weight":"cost", "asOf":5
    }));
    let out = call("rag.global", &graph, &options, &Budget::default())?;
    assert_eq!(out.rows[0][1], 2);
    assert_eq!(out.rows[0][6].as_array().unwrap().len(), 1);
    assert_eq!(out.rows[0][6][0]["edgeId"], 9);
    Ok(())
}

#[test]
fn source_quota_refills_after_dedup_and_keeps_unknown_origins() -> Result<()> {
    let mut graph = corpus()?;
    for (id, source) in [
        ("d", json!("paper A")),
        ("e", Value::Null),
        ("f", json!("  ")),
    ] {
        graph.insert_node(
            "Doc",
            props(json!({"id":id, "source":source, "embedding":"[0,1]"})),
        )?;
    }
    let mut opts = props(json!({"vector":[0,1],"topK":2}));
    let invoke = |name: &str, o: &Props| call(name, &graph, o, &Budget::default());
    assert_eq!(invoke("rag.search", &opts)?.rows[1][0], 9);
    opts.insert("maxPerSource".into(), json!(1));
    let rows = invoke("rag.search", &opts)?.rows;
    assert_eq!(rows[0][0], 1);
    assert_eq!(rows[1][0], 10);
    let ctx = invoke("rag.context", &opts)?;
    assert_eq!(ctx.rows[1][2], 10);
    opts.insert("topK".into(), json!(10));
    assert_eq!(invoke("rag.search", &opts)?.rows.len(), 5);
    let clustered = invoke("rag.global", &opts)?;
    assert_eq!(clustered.rows.len(), 3);
    assert!(clustered.rows.iter().all(|r| r[0] != 9));
    Ok(())
}

#[test]
fn global_validates_limits_and_shares_work_budget() -> Result<()> {
    for key in [
        "maxPerSource",
        "perCommunity",
        "maxChars",
        "maxEvidence",
        "resolution",
        "maxIterations",
        "maxLevels",
        "hops",
    ] {
        let mut opts = json!({"query":"nothing"});
        opts[key] = json!(0);
        assert_eq!(query("rag.global", opts).unwrap_err().stage, "bind");
    }
    let graph = corpus()?;
    let opts = props(json!({"vector":[0,1]}));
    let p = Projection::new(&graph, &opts, &Budget::default())?;
    // 3 examined candidates, 2 query and 6 embedding dimensions, then
    // insufficient remaining work to partition the projection.
    let budget = Budget::new(11, 1024 * 1024);
    assert_eq!(
        run("rag.global", &p, &opts, &budget).unwrap_err().stage,
        "budget"
    );
    Ok(())
}
