use pavodb::{Budget, Database, Params, Result, Session, Value, json};

fn fixture() -> Result<Session> {
    let mut s = Database::memory().session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY)",
        "CREATE REL TABLE R(FROM V TO V, cost INT64)",
        "CREATE (:V {id:1}),(:V {id:2}),(:V {id:3}),(:V {id:4})",
        "MATCH (a:V {id:1}),(b:V {id:2}),(c:V {id:3})
          CREATE (a)-[:R {cost:2}]->(b),(a)-[:R {cost:5}]->(b),(b)-[:R {cost:9}]->(c)",
    ] {
        s.execute(q, Params::new())?;
    }
    Ok(s)
}

fn run(s: &mut Session, query: &str) -> Result<Value> {
    Ok(json!(s.execute(query, Params::new())?.rows))
}

#[test]
fn projections_and_filters_share_the_same_read_snapshot() -> Result<()> {
    let mut s = fixture()?;
    s.begin(true)?;
    assert_eq!(
        run(
            &mut s,
            "MATCH (a:V)
             RETURN a.id AS id, EXISTS { MATCH (a)-[:R]->(b) WHERE b.id=2 } AS found,
                    COUNT { (a)-[:R]->() } AS degree ORDER BY id"
        )?,
        json!([[1, true, 2], [2, false, 1], [3, false, 0], [4, false, 0]])
    );
    assert_eq!(
        run(
            &mut s,
            "MATCH (a:V)
            WHERE NOT EXISTS { MATCH (a)-[:R]->() } AND a.id <> 4
            RETURN a.id"
        )?,
        json!([[3]])
    );
    assert_eq!(
        run(
            &mut s,
            "RETURN COUNT { MATCH p=(:V {id:1})-[:R*1..2]->() WHERE length(p)=2 },
                        EXISTS { MATCH (:V {id:99}) }"
        )?,
        json!([[2, false]])
    );
    assert_eq!(
        run(
            &mut s,
            "WITH null AS a RETURN EXISTS { MATCH (a)-[:R]->() }, COUNT { (a) }"
        )?,
        json!([[false, 0]])
    );
    assert_eq!(
        run(
            &mut s,
            "MATCH (a:V) OPTIONAL MATCH (a)-[:R]->(b)
            WHERE EXISTS { MATCH (b)-[:R]->() }
            RETURN a.id,b.id ORDER BY a.id"
        )?,
        json!([[1, 2], [1, 2], [2, null], [3, null], [4, null]])
    );
    s.rollback()?;
    Ok(())
}

#[test]
fn correlated_names_are_lexical_and_never_escape() -> Result<()> {
    let mut s = fixture()?;
    assert_eq!(
        run(
            &mut s,
            "MATCH (x:V {id:1}) WITH x.id AS key
            WHERE EXISTS { MATCH (x:V {id:2}) WHERE x.id=key+1 }
            RETURN key"
        )?,
        json!([[1]])
    );
    assert_eq!(
        run(
            &mut s,
            "MATCH (a:V {id:1})
              RETURN [a IN [a] | COUNT { MATCH (a)-[r:R]->(b) WHERE r.cost<5 }],
                 any(v IN [a] WHERE EXISTS { (v)-[:R]->(b) WHERE b.id=a.id+1 })"
        )?,
        json!([[[1], true]])
    );
    assert_eq!(
        run(
            &mut s,
            "MATCH (a:V) RETURN sum(COUNT { MATCH (a)-[:R]->() })"
        )?,
        json!([[3]])
    );
    assert_eq!(
        run(
            &mut s,
            "RETURN EXISTS { MATCH (:V {id:1}) } AS k
             UNION ALL RETURN EXISTS { MATCH (:V {id:0}) } AS k"
        )?,
        json!([[true], [false]])
    );
    assert_eq!(
        run(
            &mut s,
            "MATCH (a:V) WHERE EXISTS { MATCH (a)-[:R]->(b) } RETURN b.id"
        )
        .unwrap_err()
        .stage,
        "bind"
    );
    Ok(())
}

#[test]
fn no_nested_writes_procedures_unbounded_reads_or_dynamic_nodes() -> Result<()> {
    let mut s = fixture()?;
    for query in [
        "RETURN EXISTS { CREATE (:V {id:5}) }",
        "RETURN EXISTS { CALL show_tables() }",
        "RETURN COUNT { MATCH (a:V {id:1}) SET a.id=9 }",
        "RETURN COUNT { MATCH (a:V {id:1}) DELETE a }",
        "RETURN EXISTS { MATCH (a:V {id:1}) WHERE EXISTS { MATCH (a) } }",
        "RETURN EXISTS { MATCH (:V {id:COUNT { MATCH (:V {id:1}) }}) }",
        "RETURN EXISTS { MATCH (a:V {id:1}), (b) }",
    ] {
        assert_eq!(run(&mut s, query).unwrap_err().stage, "parse", "{query}");
    }
    for query in [
        "RETURN COUNT { MATCH (a:V) }",
        "WITH {_id:1} AS a RETURN EXISTS { MATCH (a) }",
        "MATCH (a:V {id:0}) RETURN EXISTS { MATCH (a)-[:Missing]->(b) }",
        "MATCH (a:V) RETURN COUNT { (a)-[:R*]->() }",
        "MATCH (a:V) WHERE EXISTS { MATCH (a) } DELETE a",
        "MATCH (a:V) SET a.id = COUNT { MATCH (a) }",
        "MATCH (a:V) RETURN a.id ORDER BY COUNT { MATCH (a) }",
        "RETURN 1 LIMIT COUNT { MATCH (:V {id:1}) }",
        "RETURN EXISTS { MATCH (:V {id:1}) WHERE 1 }",
    ] {
        assert_eq!(run(&mut s, query).unwrap_err().stage, "bind", "{query}");
    }
    assert_eq!(run(&mut s, "MATCH (n:V) RETURN count(*)")?, json!([[4]]));
    Ok(())
}

#[test]
fn shared_budget_cancellation_and_parameter_profiles() -> Result<()> {
    let mut s = fixture()?;
    let plan = s.prepare(
        "RETURN COUNT { MATCH (:V {id:$a})-[r:R {cost:$cost}]->(b:V {id:$b})
        WHERE r.cost>$minimum }",
    )?;
    let params = Params::from_iter([
        ("a".into(), json!(1)),
        ("b".into(), json!(2)),
        ("cost".into(), json!(5)),
        ("minimum".into(), json!(3)),
    ]);
    assert_eq!(json!(s.run(&plan, params.clone())?.rows), json!([[1]]));
    for limits in [Budget::new(2, usize::MAX), Budget::new(usize::MAX, 1)] {
        assert_eq!(
            s.run_with_budget(&plan, params.clone(), &limits)
                .unwrap_err()
                .stage,
            "budget"
        );
    }
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        s.run_with_budget(&plan, params.clone(), &cancelled)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    for key in params.keys() {
        let mut incomplete = params.clone();
        incomplete.remove(key);
        s.set_missing_parameters_as_null(false)?;
        assert_eq!(s.run(&plan, incomplete.clone()).unwrap_err().stage, "bind");
        s.set_missing_parameters_as_null(true)?;
        assert_eq!(
            json!(s.run(&plan, incomplete.clone())?.rows),
            json!([[null]])
        );
        incomplete.insert(key.clone(), Value::Null);
        assert_eq!(json!(s.run(&plan, incomplete)?.rows), json!([[0]]));
    }
    Ok(())
}
