use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::{expr::eval_with_budget, read};
use pavodb_language::parse;

fn run(query: &str) -> Result<Value> {
    let graph = Graph::default();
    let params = Params::new();
    let parsed = parse(query)?;
    let stmt = plan(&parsed, &graph, &params)?;
    Ok(json!(
        read(&stmt, &graph, &params, &Budget::default())?.rows
    ))
}

#[test]
fn quantifiers_have_distinct_empty_and_null_results() -> Result<()> {
    assert_eq!(
        run(
            "UNWIND [[],null,[null],[true,null],[false,null],[true,null,true],
             [false,true],[false,false],[true,true]] AS xs
             RETURN all(x IN xs WHERE x), any(x IN xs WHERE x),
                    none(x IN xs WHERE x), single(x IN xs WHERE x)"
        )?,
        json!([
            [true, false, true, false],
            [null, null, null, null],
            [null, null, null, null],
            [null, true, false, null],
            [false, null, null, null],
            [null, true, false, false],
            [false, true, false, true],
            [false, false, true, false],
            [true, true, false, false]
        ])
    );
    assert_eq!(
        run("RETURN single(x IN [null,3] WHERE x IS NULL),
             ALL(x IN [null,null] WHERE x IS NULL),
             none(x IN [null] WHERE x IS NOT NULL)")?,
        json!([[true, true, true]])
    );
    Ok(())
}

#[test]
fn nested_predicates_borrow_the_enclosing_row_without_leaking_bindings() -> Result<()> {
    assert_eq!(
        run("WITH [[1,0], [0,1]] AS x, 1 AS y
             RETURN all(x IN x WHERE any(x IN x WHERE x = y)), x, y,
                    any(a IN x WHERE single(b IN a WHERE b=y)),
                    none(a IN x WHERE any(b IN a WHERE b >= y))")?,
        json!([[true, [[1, 0], [0, 1]], 1, true, false]])
    );
    assert_eq!(
        run("UNWIND [[1],[],[null],[2,3]] AS xs
             WITH xs WHERE all(a iN xs whERe a > 1)
             RETURN count(*)")?,
        json!([[2]])
    );
    Ok(())
}

#[test]
fn only_decisive_results_may_skip_a_later_error() -> Result<()> {
    assert_eq!(
        run("RETURN all(x IN [1,0] WHERE 1/x < 1),
                    any(x IN [1,0] WHERE 1/x > 0),
                    none(x IN [1,0] WHERE 1/x > 0),
                    single(x IN [null,1,1,0] WHERE 1/x > 0),
                    any(x IN [] WHERE 1/0 = 0)")?,
        json!([[false, true, false, false, false]])
    );
    for q in [
        "RETURN single(x IN [1,0] WHERE 1/x > 0)",
        "RETURN all(x IN [null,0] WHERE 1/x > 0)",
        "RETURN none(x IN [null,0] WHERE 1/x > 0)",
        "RETURN any(x IN [null,0] WHERE 1/x > 0)",
        "UNWIND [[1]] AS xs RETURN any(x IN xs WHERE x)",
        "UNWIND [1] AS xs RETURN any(x IN xs WHERE x)",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "execute", "{q}");
    }
    Ok(())
}

#[test]
fn invalid_syntax_and_unbound_names_never_wait_for_input() {
    for q in [
        "RETURN all(a IN [1])",
        "RETURN none(1)",
        "RETURN any(x IN WHERE true)",
        "RETURN single(x IN [] WHERE )",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "parse", "{q}");
    }
    for q in [
        "RETURN all(a IN a WHERE true)",
        "RETURN none(a IN [] WHERE missing)",
        "RETURN any(a IN [] WHERE $missing)",
        "RETURN single(a IN [] WHERE count(*) = 1)",
        "RETURN all(a IN null WHERE 1)",
        "RETURN any(a IN 1 WHERE true)",
        "RETURN any(x IN [1] WHERE x)",
        "RETURN none(x IN ['a','b'] WHERE x % 2 = 0)",
        "RETURN any(a IN [] WHERE true), a",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "bind", "{q}");
    }
}

#[test]
fn each_visited_predicate_consumes_work_without_copying_a_parameter_list() -> Result<()> {
    let params = Params::from_iter([("xs".to_owned(), json!([1, 2, 3]))]);
    let eval = |query: &str, budget: &Budget| -> Result<Value> {
        let parsed = parse(query)?;
        let stmt = plan(&parsed, &Graph::default(), &params)?;
        let Statement::Query(clauses) = stmt.as_ref() else {
            panic!()
        };
        let Clause::Return(proj) = &clauses[0] else {
            panic!()
        };
        eval_with_budget(&proj.items[0].0, &Row::new(), &params, budget)
    };
    let fast = "RETURN ANY(x IN $xs WHERE x=1)";
    let slow = "RETURN any(x IN $xs WHERE x=3)";
    assert_eq!(eval(fast, &Budget::new(1, 0))?, json!(true));
    assert_eq!(eval(slow, &Budget::new(2, 0)).unwrap_err().stage, "budget");
    assert_eq!(eval(slow, &Budget::new(3, 0))?, json!(true));
    let cancelled = Budget::default();
    cancelled.cancel();
    for query in [fast, "RETURN none(x IN null WHERE x)"] {
        assert_eq!(eval(query, &cancelled).unwrap_err().stage, "cancelled");
    }
    Ok(())
}
