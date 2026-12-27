//! Structural performance regressions use work and materialization limits
//! instead of hardware-specific timings. All fixtures are synthetic.
use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::read;
use pavodb_language::parse;

fn graph(size: u64) -> Graph {
    let mut graph = Graph::default();
    for ddl in [
        "CREATE NODE TABLE V(id INT64, payload STRING, PRIMARY KEY(id))",
        "CREATE REL TABLE E(FROM V TO V, w INT64)",
    ] {
        let Statement::CreateTable { schema, .. } = parse(ddl).unwrap() else {
            panic!("expected DDL")
        };
        graph.create_table(schema, false).unwrap();
    }
    for id in 1..=size {
        graph
            .insert_node("V", props(json!({"id":id + 100})))
            .unwrap();
    }
    graph
}

fn props(value: Value) -> Props {
    value.as_object().unwrap().clone()
}

fn identity(graph: &Graph, key: u64) -> u64 {
    graph.lookup("V", &json!(key)).unwrap()["_id"]
        .as_u64()
        .unwrap()
}

fn connect(graph: &mut Graph, from: u64, to: u64, w: u64) {
    graph
        .insert_edge(
            "E",
            identity(graph, from),
            identity(graph, to),
            props(json!({"w":w})),
        )
        .unwrap();
}

fn cycles() -> Graph {
    let mut g = graph(3);
    for (a, b, w) in [
        (101, 101, 0),
        (101, 102, 1),
        (101, 102, 2),
        (102, 101, 3),
        (102, 103, 4),
    ] {
        connect(&mut g, a, b, w);
    }
    g
}

fn query(graph: &Graph, q: &str, params: Params, budget: Budget) -> Result<Vec<Vec<Value>>> {
    let stmt = parse(q)?;
    let bound = plan(&stmt, graph, &params)?;
    Ok(read(&bound, graph, &params, &budget)?.rows)
}

fn rows(graph: &Graph, q: &str) -> Vec<Vec<Value>> {
    query(graph, q, Params::new(), Budget::default()).unwrap()
}

#[test]
fn stream_compilation_preserves_the_full_path_and_scopes_projection_to_its_end() -> Result<()> {
    use pavodb_execution::{StreamAccess, StreamMatch};
    let graph = cycles();
    let prefix = "MATCH (a:V {id:$k})-[e:E {w:$w}]->(b:V {id:102})<-[f:E]-(c:V)";
    let stmt = parse(&format!("{prefix} RETURN c.id"))?;
    let original = stmt.clone();
    let budget = Budget::default();
    for k in [101, 103] {
        let params = props(json!({"k":k,"w":k-100}));
        let bound = plan(&stmt, &graph, &params)?;
        let stream = StreamMatch::compile(&bound, &graph, &params, &budget)?;
        assert!(
            matches!(stream.access(std::iter::empty()),StreamAccess::Primary("V",key) if key == &json!(k))
        );
        assert_eq!(stream.direction(0), Some(Direction::Out));
        assert_eq!(stream.direction(1), Some(Direction::In));
        assert!(stream.accepts_hop(
            0,
            &json!({"_label":"E","w":k-100}),
            &json!({"_label":"V","id":102})
        ));
        assert!(!stream.accepts_hop(
            0,
            &json!({"_label":"E","w":1}),
            &json!({"_label":"V","id":101})
        ));
        assert_eq!(*bound, original);
        assert_eq!(stmt, original);
        for invalid in [
            "RETURN a.id",
            "RETURN b.id",
            "RETURN e.w",
            "RETURN count(f)",
        ] {
            let bad = parse(&format!("{prefix} {invalid}"))?;
            let bound = plan(&bad, &graph, &params)?;
            assert!(
                matches!(StreamMatch::compile(&bound,&graph,&params,&budget), Err(e) if e.stage=="unsupported"),
                "{invalid}"
            );
        }
    }
    Ok(())
}

#[test]
fn dead_ends_and_rejected_targets_never_copy_wide_prefixes() {
    let mut g = graph(128);
    g.insert_node(
        "V",
        props(json!({"id":900, "payload":"x".repeat(256 * 1024)})),
    )
    .unwrap();
    for key in 101..=228 {
        connect(&mut g, 900, key, 1);
    }
    for q in [
        "MATCH (a:V {id:900})-[r:E]->(b:V {id:900}) RETURN r.w",
        "MATCH (a:V {id:900})-[:E]->(b:V)-[:E]->(c:V) RETURN c.id",
        "MATCH (a:V {id:900})-[:E*2..2]->(c:V) RETURN c.id",
    ] {
        assert!(
            query(&g, q, Params::new(), Budget::new(1000, 16 * 1024))
                .unwrap()
                .is_empty(),
            "{q}"
        );
    }
    // Successful bindings are owned and remain subject to the allocation cap.
    let q = "MATCH (a:V {id:900})-[:E]->(b:V) RETURN a.payload";
    assert_eq!(
        query(&g, q, Params::new(), Budget::new(1000, 16 * 1024))
            .unwrap_err()
            .stage,
        "budget"
    );
}

#[test]
fn seek_on_internal_identity_and_correlated_primary_keys_avoids_a_scan() {
    let g = graph(1024);
    let params = props(json!({"entity":identity(&g, 1099)}));
    let small = || Budget::new(64, 64 * 1024);
    assert_eq!(
        query(
            &g,
            "MATCH (n) WHERE $entity = id(n) RETURN n.id",
            params,
            small()
        )
        .unwrap(),
        vec![vec![json!(1099)]]
    );
    for q in [
        "MATCH (a:V {id:1099}), (b:V) WHERE a.id = b.id RETURN b.id",
        "MATCH (a:V {id:1099}) MATCH (b:V) WHERE a.id = b.id RETURN b.id",
        "UNWIND [1099, 0] AS key MATCH (b:V) WHERE b.id = key RETURN b.id",
    ] {
        assert_eq!(
            query(&g, q, Params::new(), small()).unwrap(),
            vec![vec![json!(1099)]],
            "{q}"
        );
    }
}

#[test]
fn seek_does_not_suppress_required_predicate_errors() {
    let g = cycles();
    for q in [
        "MATCH (n:V) WHERE 1/0=1 AND n.id=999 RETURN n",
        "MATCH (n:V) WHERE n.id=NULL AND 1/0=1 RETURN n",
    ] {
        assert_eq!(
            query(&g, q, Params::new(), Budget::default())
                .unwrap_err()
                .stage,
            "execute"
        );
    }
    assert!(rows(&g, "MATCH (n:V) WHERE n.id=999 AND 1/0=1 RETURN n").is_empty());
}

#[test]
fn equality_seeks_recheck_predicates_and_respect_numeric_comparison() {
    let g = cycles();
    assert!(rows(&g, "MATCH (n:V) WHERE id(n)=1 AND n.id > 101 RETURN n.id").is_empty());
    for q in [
        "MATCH (n:V) WHERE id(n)=1.0 RETURN n.id",
        "UNWIND [101.0] AS key MATCH (n:V) WHERE n.id=key RETURN n.id",
    ] {
        assert_eq!(rows(&g, q), vec![vec![json!(101)]], "{q}");
    }
    assert_eq!(
        rows(
            &g,
            "MATCH (n:V) WHERE id(n)=1 OR n.id=103 RETURN n.id ORDER BY n.id"
        ),
        vec![vec![json!(101)], vec![json!(103)]]
    );
}

#[test]
fn parallel_edges_repeated_nodes_and_loop_orientations_preserve_multiplicity() {
    let g = cycles();
    let q = "MATCH (a:V {id:101})-[r:E]->(b:V)-[s:E]->(a) RETURN b.id, r.w, s.w";
    assert_eq!(
        rows(&g, q),
        vec![
            vec![json!(101), json!(0), json!(0)],
            vec![json!(102), json!(1), json!(3)],
            vec![json!(102), json!(2), json!(3)],
        ]
    );
    let q = "MATCH (a:V {id:101})-[:E {w:0}]-(a)-[:E {w:0}]-(a) RETURN a.id";
    assert_eq!(rows(&g, q), vec![vec![json!(101)]; 4]);
    let q = "MATCH (a:V {id:101})<-[:E]-(b:V)-[:E]->(c:V {id:103}) RETURN b.id";
    assert_eq!(rows(&g, q), vec![vec![json!(102)]]);
}

#[test]
fn fixed_walk_order_matches_named_paths_for_exact_and_mixed_steps() {
    let g = cycles();
    for pattern in [
        "(a:V {id:101})-[:E*2]-(b:V {id:103})",
        "(a:V {id:101})-[:E*2..2]-(b:V)-[:E]->(c:V)",
        "(a:V)-[:E]->(:V)-[:E]->(b:V)",
        "(a:V)-[:E*2..2 {w:0}]-(b:V)",
    ] {
        let unnamed = rows(&g, &format!("MATCH {pattern} RETURN a.id, b.id"));
        let named = rows(&g, &format!("MATCH p = {pattern} RETURN a.id, b.id"));
        assert!(!named.is_empty(), "{pattern}");
        assert_eq!(unnamed, named, "{pattern}");
    }
}

#[test]
fn optional_predicate_filters_the_entire_join_and_keeps_prebound_nodes() {
    let g = cycles();
    let q = "MATCH (a:V {id:101}), (b:V {id:102})
             OPTIONAL MATCH (a)-[r:E {w:$weight}]->(b), (b)-[s:E]->(c)
             WHERE s.w = 4 RETURN a.id, b.id, r.w, c.id";
    for (weight, r, c) in [(1, json!(1), json!(103)), (3, Value::Null, Value::Null)] {
        assert_eq!(
            query(&g, q, props(json!({"weight":weight})), Budget::default()).unwrap(),
            vec![vec![json!(101), json!(102), r, c]]
        );
    }
    assert_eq!(
        rows(
            &g,
            "MATCH (a:V {id:101}) OPTIONAL MATCH (a)-[r:E]->(b) WHERE r.w > 10 RETURN a.id, b.id"
        ),
        vec![vec![json!(101), Value::Null]]
    );
}

#[test]
fn dynamic_endpoint_properties_and_relationship_lists_keep_their_bindings() {
    let g = cycles();
    let q = "MATCH (a:V {id:101})-[r:E]->(b:V {id:a.id + r.w}) RETURN b.id, r.w";
    assert_eq!(
        rows(&g, q),
        vec![vec![json!(101), json!(0)], vec![json!(102), json!(1)]]
    );
    let q = "MATCH (a:V {id:101})-[r:E*2]->(b:V {id:103}) RETURN r";
    let found = rows(&g, q);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0][0][0]["w"], json!(1));
    assert_eq!(found[1][0][0]["w"], json!(2));
    assert!(found.iter().all(|row| row[0][1]["w"] == json!(4)));
}

#[test]
fn rejected_edges_use_work_and_cancellation_is_propagated() {
    let g = cycles();
    let q = "MATCH (a:V {id:101})-[:E*8..8]-(b:V {id:999}) RETURN b.id";
    let error = query(&g, q, Params::new(), Budget::new(120, 1024 * 1024)).unwrap_err();
    assert_eq!(error.stage, "budget");
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        query(&g, q, Params::new(), cancelled).unwrap_err().stage,
        "cancelled"
    );
}

#[test]
fn small_key_lists_visit_unique_nodes_in_snapshot_order() {
    let mut g = graph(1024);
    for (a, b) in [(101, 102), (101, 102), (999, 102)] {
        connect(&mut g, a, b, 1);
    }
    for list in ["[999, NULL, 101, 101, 0]", "$keys"] {
        let q = format!("MATCH (a:V)-[:E]->(b) WHERE a.id IN {list} RETURN a.id");
        let params = props(json!({"keys":[999, null, 101, 101, 0]}));
        assert_eq!(
            query(&g, &q, params, Budget::new(100, 64 * 1024)).unwrap(),
            vec![vec![json!(101)], vec![json!(101)], vec![json!(999)]]
        );
    }
    let q = "MATCH (a:V) WHERE a.id IN $keys RETURN a.id";
    let params = props(json!({"keys":[999.0, null, 101]}));
    assert_eq!(
        query(&g, q, params, Budget::default()).unwrap(),
        vec![vec![json!(101)], vec![json!(999)]]
    );
}

#[test]
fn long_walk_uses_linear_predecessors_and_no_unbounded_reservation() {
    let mut g = graph(1);
    connect(&mut g, 101, 101, 7);
    let q = "MATCH (a:V {id:101})-[:E*8192]->(b) RETURN b.id";
    assert_eq!(
        query(&g, q, Params::new(), Budget::new(20_000, 1024 * 1024)).unwrap(),
        vec![vec![json!(101)]]
    );
    // Rejected terminal bindings must not reconstruct every relationship list.
    let q = "MATCH (a:V {id:101})-[r:E*1..8192]->(b:V {id:102}) RETURN r";
    assert!(
        query(&g, q, Params::new(), Budget::new(20_000, 1024 * 1024))
            .unwrap()
            .is_empty()
    );
    let q = "MATCH p = (a:V {id:101})-[:E*8192]->(b) RETURN p";
    assert_eq!(
        query(&g, q, Params::new(), Budget::new(100_000, 1024 * 1024))
            .unwrap_err()
            .stage,
        "budget"
    );
    // A much larger bound than the number of reachable nodes costs no
    // depth-dependent allocation when the starting node is isolated.
    let q = "MATCH (a:V {id:101})-[:E*1000000000]->(b) RETURN b";
    assert!(
        query(&graph(1), q, Params::new(), Budget::new(50, 4096))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn sibling_segments_do_not_leak_across_paths_or_relationship_arrays() {
    let g = cycles();
    let q = "MATCH p=(a:V {id:101})-[r:E*0..1]->(b)-[s:E*1..2]->(c:V {id:103}) RETURN p,r,s";
    let out = rows(&g, q);
    assert_eq!(out.len(), 6);
    for row in &out {
        let mut joined = row[1].as_array().unwrap().clone();
        joined.extend_from_slice(row[2].as_array().unwrap());
        assert_eq!(row[0]["_rels"], Value::Array(joined.clone()));
        let vertices = row[0]["_nodes"].as_array().unwrap();
        assert_eq!(vertices.len(), joined.len() + 1);
        for (step, edge) in joined.iter().enumerate() {
            assert_eq!(vertices[step]["_id"], edge["_src"]);
            assert_eq!(vertices[step + 1]["_id"], edge["_dst"]);
        }
    }
    // Zero-hop first, then the loop followed by both parallel choices, then
    // both parallel first hops. Arrival order must follow segment BFS order.
    assert_eq!(
        out.iter()
            .map(|r| r[1].as_array().unwrap().len())
            .collect::<Vec<_>>(),
        [0, 0, 1, 1, 1, 1]
    );
}

#[test]
fn trail_and_acyclic_checks_are_scoped_to_the_current_range() {
    let g = cycles();
    for mode in ["TRAIL", "ACYCLIC"] {
        let query = format!(
            "MATCH p=(a:V {{id:101}})-[:E*{mode} 1]->(b:V {{id:102}})-[:E*{mode} 1]->(a) RETURN p"
        );
        let out = rows(&g, &query);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|row| row[0]["_rels"][1]["w"] == 3));
    }
    assert!(rows(&g, "MATCH (a:V {id:101})-[:E*ACYCLIC 2]->(a) RETURN a").is_empty());
    assert_eq!(
        rows(&g, "MATCH (a:V {id:101})-[r:E*TRAIL 2]->(a) RETURN r").len(),
        2
    );
}

#[test]
fn optional_join_retains_each_outer_pair_once_on_miss_and_all_parallel_matches() {
    let g = cycles();
    let q = "MATCH (a:V {id:101}), (b:V) WITH a,b
        OPTIONAL MATCH (a)-[r:E]->(:V {id:102}), (b)-[s:E]->(:V {id:103})
        RETURN a.id, b.id, r.w, s.w ORDER BY b.id, r.w";
    assert_eq!(
        json!(rows(&g, q)),
        json!([
            [101, 101, null, null],
            [101, 102, 1, 4],
            [101, 102, 2, 4],
            [101, 103, null, null]
        ])
    );
    let bare = "MATCH (a:V) WITH a MATCH (a), (b:V) RETURN count(*)";
    assert_eq!(rows(&g, bare), vec![vec![json!(9)]]);
    let no_outer = "MATCH (a:V) OPTIONAL MATCH (a)-[:E]->(b) WHERE b.id=999
        OPTIONAL MATCH (a), (b)-[:E]->(c) RETURN a.id,b,c ORDER BY a.id";
    assert_eq!(
        json!(rows(&g, no_outer)),
        json!([[101, null, null], [102, null, null], [103, null, null]])
    );
}

#[test]
fn fixed_walk_stops_after_the_requested_successful_matches() {
    let mut g = graph(5);
    connect(&mut g, 101, 102, 0);
    connect(&mut g, 101, 103, 1);
    connect(&mut g, 101, 104, 1);
    connect(&mut g, 101, 104, 1);
    let q = "MATCH (:V {id:$root})<-[:E]-(:V)-[:E {w:$w}]->(v:V)
             RETURN v.id, v.payload SKIP $skip LIMIT $take";
    let page = |g: &Graph| {
        let params = props(json!({"root":102, "w":1, "skip":1, "take":2}));
        let (budget, meter) = Budget::new(64, 8192).metered();
        assert_eq!(
            json!(query(g, q, params, budget).unwrap()),
            json!([[104, null], [104, null]])
        );
        meter.used()
    };
    let before = page(&g);
    for _ in 0..512 {
        connect(&mut g, 101, 105, 1);
    }
    assert_eq!(before, page(&g));
    for (q, expected) in [
        (
            "MATCH (:V {id:101})-[:E]->(v) RETURN v.id LIMIT 0",
            json!([]),
        ),
        (
            "MATCH (:V {id:101})-[:E]->(v) RETURN v.id SKIP 512 LIMIT 0",
            json!([]),
        ),
        (
            "MATCH (:V {id:101})-[:E]->(v) RETURN v.id LIMIT 1",
            json!([[102]]),
        ),
    ] {
        assert_eq!(
            json!(query(&g, q, Params::new(), Budget::new(32, 4096)).unwrap()),
            expected
        );
    }

    // Failed predicates count against work, without satisfying the page.
    connect(&mut g, 101, 103, 2);
    let q = "MATCH (:V {id:101})-[:E {w:2}]->(v) RETURN v.id LIMIT 1";
    assert_eq!(rows(&g, q), vec![vec![json!(103)]]);
    assert_eq!(
        query(&g, q, Params::new(), Budget::new(128, 8192))
            .unwrap_err()
            .stage,
        "budget"
    );
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        query(&g, q, Params::new(), cancelled).unwrap_err().stage,
        "cancelled"
    );
}

#[test]
fn fixed_walk_pages_keep_loop_orientations_and_cross_branch_order() {
    let g = cycles();
    for pattern in [
        "(:V {id:101})-[:E]-(v:V)",
        "(:V {id:101})-[:E]->(:V)-[:E]->(v:V)",
        "(:V {id:102})<-[:E]-(:V)-[:E]-(:V)-[:E]->(v:V)",
    ] {
        let all = rows(&g, &format!("MATCH {pattern} RETURN v.id"));
        assert!(all.len() > 3);
        for skip in 0..=all.len() + 1 {
            let q = format!("MATCH {pattern} RETURN v.id SKIP {skip} LIMIT 2");
            let expected: Vec<_> = all.iter().skip(skip).take(2).cloned().collect();
            assert_eq!(rows(&g, &q), expected, "{q}");
        }
    }
}

#[test]
fn fixed_walk_pages_preserve_errors_after_the_first_match() {
    let g = cycles();
    // Only the last path reaches 103, via the edge with w = 4.
    for q in [
        "MATCH (:V {id:101})<-[:E]-(:V)-[:E]->(v:V) RETURN 1/(v.id-103) LIMIT 1",
        "MATCH (:V {id:101})<-[:E]-(:V)-[:E]->(v:V)
         WHERE 2/(103-v.id) > 0 RETURN v.id LIMIT 1",
        "MATCH (:V {id:101})<-[:E]-(:V)-[:E]->(v:V)
         RETURN v.id ORDER BY 1/(v.id-103) LIMIT 1",
        "MATCH (:V {id:101})<-[:E]-(:V)-[r:E]->(v:V {id:101 + 0 % (4-r.w)})
         RETURN v.id LIMIT 1",
        "MATCH (:V {id:101})<-[:E]-(:V)-[:E]->(v:V) RETURN 1/(v.id-103) LIMIT 0",
    ] {
        assert_eq!(
            query(&g, q, Params::new(), Budget::default())
                .unwrap_err()
                .stage,
            "execute",
            "{q}"
        );
    }
}

#[test]
fn fixed_walk_pages_apply_bounds_after_binding_and_projection() {
    let g = cycles();
    // The unfiltered endpoints are 101, 102, 102, 101, 103 in traversal order.
    let pattern = "MATCH (:V {id:101})<-[:E]-(:V)-[:E]->(v:V)";
    for (suffix, expected) in [
        ("WHERE v.id = 103 RETURN v.id LIMIT 1", json!([[103]])),
        ("RETURN v.id ORDER BY v.id DESC LIMIT 1", json!([[103]])),
        ("RETURN DISTINCT v.id SKIP 2 LIMIT 1", json!([[103]])),
        ("RETURN count(*) LIMIT 1", json!([[5]])),
        ("RETURN v.id SKIP 1+2 LIMIT 2", json!([[101], [103]])),
    ] {
        let q = format!("{pattern} {suffix}");
        assert_eq!(json!(rows(&g, &q)), expected, "{q}");
    }

    // The middle node is 102. Neither of its outgoing edges is a loop.
    let q = "MATCH (:V {id:103})<-[:E]-(v:V)-[:E]->(v:V) RETURN v.id LIMIT 1";
    assert!(rows(&g, q).is_empty());
    let q = "OPTIONAL MATCH (:V {id:103})<-[:E]-(v:V)-[:E]->(v:V) RETURN v.id LIMIT 1";
    assert_eq!(rows(&g, q), vec![vec![Value::Null]]);
}
