//! Exercise the binder's identity metadata as well as runtime property validation.
use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::{execute, read};
use pavodb_language::parse;

fn run(g: &mut Graph, query: &str, params: Params) -> Result<Value> {
    let stmt = parse(query)?;
    let bound = plan(&stmt, g, &params)?;
    let result = execute(&bound, g, &params, &Budget::default())?;
    g.validate()?;
    Ok(json!(result.rows))
}

fn sample() -> Result<Graph> {
    let mut graph = Graph::default();
    for q in [
        "CREATE NODE TABLE V(id INT64, name STRING, visits INT64, PRIMARY KEY(id))",
        "CREATE REL TABLE E(FROM V TO V, weight DOUBLE)",
    ] {
        let Statement::CreateTable { schema, .. } = parse(q)? else {
            panic!()
        };
        graph.create_table(schema, false)?;
    }
    run(
        &mut graph,
        "CREATE (a:V {id:1,name:'first',visits:0}), (b:V {id:2}), (a)-[:E]->(b)",
        Params::new(),
    )?;
    Ok(graph)
}

#[test]
fn updates_rebind_paths_and_aliases_but_not_user_values() -> Result<()> {
    let mut g = sample()?;
    let p = Params::from_iter([
        (
            "map".into(),
            json!({"_id":1,"_label":"V","name":"user data"}),
        ),
        ("name".into(), json!("新")),
    ]);
    let result = run(
        &mut g,
        "MATCH p=(a:V)-[r:E]->(b:V) WITH a AS x,a AS y,b,r,p,$map AS data SET x.name=$name, b.name=y.name, r.weight=3 RETURN x.name, y.name, b.name, r.weight, p, data.name",
        p,
    )?;
    assert_eq!(result[0][0], "新");
    assert_eq!(result[0][1], "新");
    assert_eq!(result[0][2], "新");
    assert_eq!(result[0][3], json!(3.0));
    assert_eq!(result[0][4]["_nodes"][1]["name"], "新");
    assert_eq!(result[0][4]["_rels"][0]["weight"], json!(3.0));
    assert_eq!(result[0][5], "user data");
    assert_eq!(
        run(
            &mut g,
            "MATCH (a)-[r]->(b) REMOVE a.name, r.weight SET b.name=NULL RETURN a.name,r.weight,b.name",
            Params::new()
        )?,
        json!([[null, null, null]])
    );
    Ok(())
}

#[test]
fn merge_selects_one_branch_for_each_match_and_preserves_identity() -> Result<()> {
    let mut g = sample()?;
    let q = "MERGE (n:V {id:3}) ON CREATE SET n.visits=1 ON MATCH SET n.visits=n.visits+1 RETURN n.visits";
    assert_eq!(run(&mut g, q, Params::new())?, json!([[1]]));
    assert_eq!(run(&mut g, q, Params::new())?, json!([[2]]));
    assert_eq!(g.nodes.len(), 3);
    let q = "MATCH (a:V {id:2}), (b:V {id:3}) MERGE (a)-[r:E]->(b) ON MATCH SET r.weight=r.weight+1 ON CREATE SET r.weight=2 RETURN r.weight";
    assert_eq!(run(&mut g, q, Params::new())?, json!([[2.0]]));
    assert_eq!(run(&mut g, q, Params::new())?, json!([[3.0]]));
    assert_eq!(g.edges.len(), 2);
    Ok(())
}

#[test]
fn repeated_updates_see_prior_writes_and_skip_null_targets() -> Result<()> {
    let mut g = sample()?;
    let result = run(
        &mut g,
        "MATCH (n:V {id:1}) UNWIND [1,2,3] AS inc SET n.visits=n.visits+inc RETURN n.visits",
        Params::new(),
    )?;
    assert_eq!(result, json!([[6], [6], [6]]));
    let result = run(
        &mut g,
        "OPTIONAL MATCH (v:V {id:9}) SET v.name='none' RETURN v",
        Params::new(),
    )?;
    assert_eq!(result, json!([[null]]));
    Ok(())
}

#[test]
fn invalid_dynamic_update_preserves_indexes_and_readers_refuse_writes() -> Result<()> {
    let mut g = sample()?;
    let initial = g.clone();
    for (q, stage) in [
        ("MATCH (n) SET n.id=4", "constraint"),
        ("MATCH (n) SET n.name=3", "constraint"),
        ("MATCH (a)-[r]->(b) REMOVE r.missing", "bind"),
    ] {
        let stmt = parse(q)?;
        assert_eq!(
            read(&stmt, &g, &Params::new(), &Budget::default())
                .unwrap_err()
                .stage,
            "transaction"
        );
        assert_eq!(run(&mut g, q, Params::new()).unwrap_err().stage, stage);
        assert_eq!(g, initial);
    }
    Ok(())
}
