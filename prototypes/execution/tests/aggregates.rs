use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::{expr::project, read};
use pavodb_language::parse;

fn run(q: &str) -> Result<Value> {
    execute(q, &Params::new(), &Budget::default())
}

fn execute(q: &str, params: &Params, budget: &Budget) -> Result<Value> {
    let graph = Graph::default();
    let parsed = parse(q)?;
    let bound = plan(&parsed, &graph, params)?;
    Ok(json!(read(&bound, &graph, params, budget)?.rows))
}

#[test]
fn distinct_skips_null_keeps_first_occurrence_and_preserves_exact_integers() -> Result<()> {
    assert_eq!(
        run(
            "UNWIND [3,null,1,1.0,3,null] AS x RETURN count(DISTINCT x),collect(DISTINCT x),
             sum(DISTINCT x),avg(DISTINCT x),min(DISTINCT x),max(DISTINCT x),count(x),count(*)"
        )?,
        json!([[2, [3, 1], 4, 2.0, 1, 3, 4, 6]])
    );
    assert_eq!(
        run(
            "UNWIND [9007199254740992.0,9007199254740992,9007199254740993] AS x
               RETURN count(DISTINCT x)"
        )?,
        json!([[2]])
    );
    for input in ["[]", "[null,null]"] {
        assert_eq!(
            run(&format!("UNWIND {input} AS x RETURN count(DISTINCT x),
                collect(DISTINCT x),sum(DISTINCT x),avg(DISTINCT x),min(DISTINCT x),max(DISTINCT x)"))?,
            json!([[0,[],0,null,null,null]])
        );
    }
    Ok(())
}

#[test]
fn grouping_and_distinct_share_structural_keys() -> Result<()> {
    assert_eq!(
        run(
            "UNWIND [{a:[1,null],b:2},{b:2.0,a:[1.0,null]},{a:[2],b:2},null,null] AS x
            RETURN count(DISTINCT x)"
        )?,
        json!([[2]])
    );
    assert_eq!(
        run("UNWIND [1,1.0,2,2,null,null] AS x RETURN x AS k,count(*) AS n ORDER BY k")?,
        json!([[1, 2], [2, 2], [null, 2]])
    );
    assert_eq!(
        run("UNWIND [1,1.0,2,2,null,null] AS x RETURN DISTINCT x AS k ORDER BY k")?,
        json!([[1], [2], [null]])
    );
    assert_eq!(
        run("UNWIND [[1],[1.0],[2],null,[]] AS x RETURN x AS a,x AS b,
            count(*) AS n,collect(DISTINCT x) AS values ORDER BY a")?,
        json!([
            [[], [], 1, [[]]],
            [[1], [1], 2, [[1]]],
            [[2], [2], 1, [[2]]],
            [null, null, 1, []]
        ])
    );
    Ok(())
}

#[test]
fn distinct_rejects_invalid_aggregates_and_charges_retained_keys() -> Result<()> {
    for q in [
        "RETURN count(DISTINCT *)",
        "RETURN count(DISTINCT sum(1))",
        "UNWIND [] AS x RETURN sum(DISTINCT absent)",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "bind", "{q}");
    }
    for q in ["RETURN count(DISTINCT)", "RETURN count(DISTINCT 1,2)"] {
        assert_eq!(run(q).unwrap_err().stage, "parse", "{q}");
    }
    let Statement::Query(clauses) = parse("UNWIND [] AS x RETURN count(DISTINCT x)")? else {
        panic!()
    };
    let Clause::Return(p) = &clauses[1] else {
        panic!()
    };
    let execute = |unique: bool, budget: &Budget| {
        let rows = (0..32)
            .map(|i| Row::from_iter([("x".to_owned(), json!(if unique { i } else { 1 }))]))
            .collect();
        project(p, rows, &Params::new(), budget)
    };
    assert_eq!(
        json!(execute(false, &Budget::new(1000, 512))?.rows),
        json!([[1]])
    );
    assert_eq!(
        execute(true, &Budget::new(1000, 512)).unwrap_err().stage,
        "budget"
    );
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(execute(false, &cancelled).unwrap_err().stage, "cancelled");
    Ok(())
}

#[test]
fn grouping_then_scalar_evaluation_preserves_empty_and_null_inputs() -> Result<()> {
    for input in ["[]", "null", "[null,null]"] {
        assert_eq!(
            run(&format!(
                "UNWIND {input} AS x RETURN count(DISTINCT x)>0,
                sum(DISTINCT x)+1, avg(x)-1, coalesce(min(x),max(x),10),
                size([x IN collect(DISTINCT x) WHERE x<>null]),
                all(ok IN collect(x=1) WHERE ok)"
            ))?,
            json!([[false, 1, null, 10, 0, true]])
        );
    }
    assert_eq!(run("UNWIND [] AS x RETURN x, x+count(*)")?, json!([]));
    assert_eq!(
        run("UNWIND [null,null] AS x RETURN x,count(*)+1, x+sum(x)")?,
        json!([[null, 3, null]])
    );
    let params = Params::from_iter([("age".into(), json!(11))]);
    for query in [
        "MATCH (person) RETURN $age+avg(person.age)-1000",
        "MATCH (person) WITH $age+avg(person.age)-1000 AS a RETURN *",
        "MATCH (person) RETURN avg(person.age) AS a ORDER BY $age+AVG(person.age)-1000",
        "MATCH (person) WITH avg(person.age) AS a ORDER BY $age+avg(person.age)-1000 RETURN a",
    ] {
        assert_eq!(
            execute(query, &params, &Budget::default())?,
            json!([[null]])
        );
    }
    Ok(())
}

#[test]
fn scalar_projections_share_grouping_keys_but_keep_lexical_scopes() -> Result<()> {
    assert_eq!(
        run("UNWIND [3,1,1] AS x RETURN x+1 AS k, count(*) AS n ORDER BY x+1+2")?,
        json!([[2, 2], [4, 1]])
    );
    assert_eq!(
        run("UNWIND [3,1,1] AS x RETURN x AS k, count(*) AS n ORDER BY x")?,
        json!([[1, 2], [3, 1]])
    );
    assert_eq!(
        run("UNWIND [1,1,2] AS x
        RETURN x AS k, x AS other, x+count(*) AS total, x+sum(x) AS s,
               [x IN collect(x) | x*2] AS doubled,
               all(i IN collect(x) WHERE i=x) AS ok
        ORDER BY k+count(*) DESC,k")?,
        json!([[1, 1, 3, 3, [2, 2], true], [2, 2, 3, 4, [4], true]])
    );
    assert_eq!(
        run("UNWIND [{k:1,n:2},{k:1,n:3},{k:2,n:5}] AS x
        WITH x.k AS k, x.k+sum(x.n) AS total,
             {value:x.k, list:collect(x.n)[..1]} AS first
        ORDER BY x.k+sum(x.n) DESC WHERE total>4
        RETURN k, total, first")?,
        json!([[2,7,{"value":2,"list":[5]}],[1,6,{"value":1,"list":[2]}]])
    );
    assert_eq!(
        run("UNWIND [1,1,2] AS x RETURN DISTINCT x AS a,
        (collect(x)+[x])[0] AS b, count(*)+1 AS c ORDER BY c,a SKIP 1 LIMIT 1")?,
        json!([[1, 1, 3]])
    );
    assert_eq!(
        run("UNWIND [2,3] AS x RETURN x AS `\0agg0`,
        [`\0agg1` IN collect(x) | `\0agg1`+x] AS values
        ORDER BY `\0agg0`")?,
        json!([[2, [4]], [3, [6]]])
    );
    Ok(())
}

#[test]
fn grouping_does_not_expand_the_visible_scope_or_reset_budget() -> Result<()> {
    for query in [
        "UNWIND [] AS x RETURN x+count(*)",
        "UNWIND [] AS x RETURN x AS k, k+sum(x)",
        "UNWIND [] AS x RETURN x.k AS k, x.n+count(*)",
        "UNWIND [] AS x RETURN count(*)+1 ORDER BY sum(x)",
        "UNWIND [] AS x RETURN x ORDER BY count(*)",
        "UNWIND [3,1] AS x RETURN count(*) AS n ORDER BY x",
        "UNWIND [{k:1,n:2}] AS x RETURN x.k AS k, count(*) AS n ORDER BY x.n",
        "UNWIND [] AS x RETURN count(sum(x))+1",
        "UNWIND [] AS x RETURN * , count(*)+1",
        "UNWIND [] AS x RETURN CASE WHEN false THEN sum(x) END+count(*)",
        "UNWIND [] AS x RETURN any(x IN collect(x) WHERE count(*)>0)",
        "UNWIND [] AS x RETURN [i IN collect(x) | sum(i)]",
        "UNWIND [] AS x RETURN `\0agg0`+count(*)",
        "UNWIND [] AS x WITH sum(x)+1 AS total RETURN `\0agg0`",
    ] {
        assert_eq!(run(query).unwrap_err().stage, "bind", "{query}");
    }
    let query = "UNWIND range(1,100) AS x RETURN size(collect(DISTINCT x))+count(*)";
    assert_eq!(run(query)?, json!([[200]]));
    let memory = 100 * (4 * size_of::<Value>() + 96);
    for (steps, bytes) in [(1_000_000, memory), (350, 1_000_000)] {
        let budget = Budget::new(steps, bytes);
        assert_eq!(
            execute(
                "UNWIND range(1,100) AS x RETURN size(collect(x))+count(*)",
                &Params::new(),
                &Budget::new(steps, bytes)
            )?,
            json!([[200]])
        );
        assert_eq!(
            execute(query, &Params::new(), &budget).unwrap_err().stage,
            "budget"
        );
    }
    let budget = Budget::default();
    budget.cancel();
    assert_eq!(
        execute(query, &Params::new(), &budget).unwrap_err().stage,
        "cancelled"
    );
    Ok(())
}
