//! Synthetic queries for the executor, bypassing SDK, binder and persistent storage.
use pavodb_contracts::*;
use pavodb_execution::{execute, read};
use pavodb_language::parse;

fn graph() -> Graph {
    let mut graph = Graph::default();
    for ddl in [
        "CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))",
        "CREATE REL TABLE E(FROM V TO V)",
    ] {
        let Statement::CreateTable { schema, .. } = parse(ddl).unwrap() else {
            panic!("expected DDL")
        };
        graph.create_table(schema, false).unwrap();
    }
    run(&mut graph, "CREATE (:V {id:1}),(:V {id:2})");
    graph
}

fn run(graph: &mut Graph, query: &str) -> Output {
    execute(
        &parse(query).unwrap(),
        graph,
        &Params::new(),
        &Budget::default(),
    )
    .unwrap()
}

fn rows(graph: &Graph, query: &str) -> Vec<Vec<Value>> {
    read(
        &parse(query).unwrap(),
        graph,
        &Params::new(),
        &Budget::default(),
    )
    .unwrap()
    .rows
}

#[test]
fn directed_loop_once_and_undirected_loop_in_both_orientations() {
    let mut g = graph();
    run(
        &mut g,
        "MATCH (a:V),(b:V) WHERE a.id=1 AND b.id=2 CREATE (a)-[:E]->(b),(a)-[:E]->(b),(b)-[:E]->(b)",
    );
    assert_eq!(
        rows(&g, "MATCH (a)-[r]->(b) RETURN count(r)"),
        vec![vec![json!(3)]]
    );
    let expected = vec![vec![json!(1)], vec![json!(1)], vec![json!(2)]];
    assert_eq!(
        rows(&g, "MATCH (b:V {id:2})<-[:E]-(a) RETURN a.id ORDER BY a.id"),
        expected
    );
    assert_eq!(
        rows(&g, "MATCH (b:V {id:2})-[:E]-(a) RETURN a.id ORDER BY a.id"),
        vec![
            vec![json!(1)],
            vec![json!(1)],
            vec![json!(2)],
            vec![json!(2)]
        ]
    );
}

#[test]
fn traversal_preserves_paths_and_checks_edge_or_node_reuse_per_segment() {
    let mut g = graph();
    run(
        &mut g,
        "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)-[:E]->(b), (b)-[:E]->(a)",
    );
    for (range, expected) in [
        ("0..0", vec![1]),
        ("1..3", vec![1, 2, 2]),
        ("TRAIL 1..3", vec![1, 2]),
        ("ACYCLIC 1..3", vec![2]),
        ("SHORTEST 1..3", vec![2]),
    ] {
        let query = format!("MATCH (a:V {{id:1}})-[:E*{range}]->(b:V) RETURN b.id ORDER BY b.id");
        assert_eq!(
            rows(&g, &query),
            expected.iter().map(|x| vec![json!(x)]).collect::<Vec<_>>(),
            "{query}"
        );
    }
    let path = rows(&g, "MATCH p = (a:V {id:1})-[:E]->(b)-[:E]->(a) RETURN p");
    assert_eq!(path.len(), 1);
    assert_eq!(path[0][0]["_nodes"].as_array().unwrap().len(), 3);
    assert_eq!(path[0][0]["_rels"].as_array().unwrap().len(), 2);
}

#[test]
fn all_shortest_retains_parallel_ties() {
    let mut g = graph();
    run(
        &mut g,
        "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)-[:E]->(b),(a)-[:E]->(b)",
    );
    assert_eq!(
        rows(&g, "MATCH (a:V {id:1})-[:E*SHORTEST 1..2]->(b) RETURN b.id").len(),
        1
    );
    assert_eq!(
        rows(
            &g,
            "MATCH (a:V {id:1})-[:E*ALL SHORTEST 1..2]->(b) RETURN b.id"
        )
        .len(),
        2
    );
}

#[test]
fn optional_filter_preserves_outer_row_and_null_binds_missing_names() {
    let g = graph();
    let result = rows(
        &g,
        "MATCH (a:V {id:1}) OPTIONAL MATCH (b:V) WHERE b.id=0 RETURN a.id,b",
    );
    assert_eq!(result, vec![vec![json!(1), Value::Null]]);
    assert_eq!(
        rows(&g, "MATCH (a:V {id:3}) RETURN count(*)"),
        vec![vec![json!(0)]]
    );
}

#[test]
fn unwind_with_resets_bindings_and_orders_distinct_values() {
    let g = graph();
    assert_eq!(
        rows(
            &g,
            "UNWIND [2,1,2] AS i WITH i AS j RETURN DISTINCT j ORDER BY j"
        ),
        vec![vec![json!(1)], vec![json!(2)]]
    );
}

#[test]
fn merge_matches_full_pattern_and_delete_deduplicates_bound_entities() {
    let mut g = graph();
    let query = "MATCH (a:V {id:1}),(b:V {id:2}) MERGE (a)-[:E]->(b)";
    run(&mut g, query);
    run(&mut g, query);
    assert_eq!(g.edges.len(), 1);
    run(&mut g, "MATCH (a:V {id:1}) CREATE (a)-[:E]->(a)");
    run(&mut g, "MATCH (a:V {id:1})-[:E]->(b) DETACH DELETE a");
    assert_eq!((g.nodes.len(), g.edges.len()), (1, 0));
    g.validate().unwrap();
}

#[test]
fn read_entry_refuses_writes_even_when_match_is_empty() {
    let g = graph();
    let query = parse("MATCH (a:V {id:0}) DELETE a").unwrap();
    let err = read(&query, &g, &Params::new(), &Budget::default()).unwrap_err();
    assert_eq!(err.stage, "transaction");
}

#[test]
fn unbounded_walk_is_rejected_even_for_an_empty_start() {
    let g = graph();
    let mut stmt = parse("MATCH (a:V {id:0})-[:E*1..3]->(b) RETURN b").unwrap();
    let Statement::Query(clauses) = &mut stmt else {
        unreachable!()
    };
    let Clause::Match { patterns, .. } = &mut clauses[0] else {
        unreachable!()
    };
    patterns[0].hops[0].0.range.as_mut().unwrap().max = None;
    let err = read(&stmt, &g, &Params::new(), &Budget::default()).unwrap_err();
    assert_eq!(err.stage, "unsupported");
}

#[test]
fn requested_edge_is_deleted_before_endpoint() {
    let mut g = graph();
    run(
        &mut g,
        "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)<-[:E]-(b)",
    );
    run(&mut g, "MATCH (a:V {id:1})<-[r:E]-(b) DELETE a, r");
    assert_eq!((g.nodes.len(), g.edges.len()), (1, 0));
    g.validate().unwrap();
}
