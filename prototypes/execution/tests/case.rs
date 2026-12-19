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
fn simple_case_uses_equality_and_keeps_first_match_even_when_null() -> Result<()> {
    assert_eq!(
        run("RETURN CASE null WHEN null THEN 1 ELSE 2 END,
             CASE 3 WHEN 3.0 THEN null WHEN 3 THEN 1 ELSE 2 END,
             CASE 9007199254740993 WHEN 9007199254740992.0 THEN 1 END,
             CASE [1,2] WHEN [1.0,2] THEN 'yes' END,
             CASE [null] WHEN [null] THEN 'no' END")?,
        json!([[2, null, null, "yes", null]])
    );
    Ok(())
}

#[test]
fn searched_case_supports_row_predicates_nested_results_and_aggregation() -> Result<()> {
    assert_eq!(
        run("UNWIND [3, null, 0, -1] AS x
             WITH x, CASE WHEN x IS NULL THEN 'missing'
                          WHEN x < 0 THEN 'neg'
                          ELSE CASE x WHEN 0 THEN 'zero' ELSE 'pos' END END AS bin
             WHERE CASE bin WHEN 'neg' THEN false ELSE true END
             RETURN bin ORDER BY bin")?,
        json!([["missing"], ["pos"], ["zero"]])
    );
    assert_eq!(
        run("UNWIND [1,null,2,3] AS x
             RETURN sum(CASE WHEN x > 1 THEN x ELSE 0 END),
                    count(CASE WHEN x IN [1,2] THEN x END)")?,
        json!([[5, 2]])
    );
    Ok(())
}

#[test]
fn inactive_arms_and_definitive_boolean_operands_skip_runtime_errors() -> Result<()> {
    assert_eq!(
        run(
            "RETURN CASE WHEN null THEN 1/0 WHEN true THEN 2 WHEN 1/0=0 THEN 3 ELSE 4/0 END,
             CASE 1 WHEN 1 THEN 4 WHEN 1/0 THEN 5 END,
             false AND 1/0=0, true OR 1/0=0, null AND false, null OR true,
             null XOR true, null AND true, null OR false"
        )?,
        json!([[2, 4, false, true, false, true, null, null, null]])
    );
    for q in [
        "RETURN CASE WHEN true THEN 1/0 END",
        "RETURN CASE 1 WHEN 2 THEN 0 ELSE 1/0 END",
        "RETURN null AND 1/0=1",
        "UNWIND [1] AS x RETURN CASE WHEN x THEN 1 END",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "execute", "{q}");
    }
    Ok(())
}

#[test]
fn all_branches_are_checked_during_binding() {
    for q in [
        "RETURN CASE WHEN 1 THEN 'not boolean' END",
        "RETURN CASE WHEN true THEN 1 ELSE missing END",
        "RETURN CASE 1 WHEN 1 THEN 1 WHEN $missing THEN 2 END",
        "RETURN CASE WHEN false THEN count(*) END",
        "WITH 1 AS x WHERE CASE WHEN true THEN 1 ELSE null END RETURN x",
        "RETURN false AND 42",
        "RETURN true OR missing",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "bind", "{q}");
    }
}

#[test]
fn membership_and_list_equality_propagate_only_unresolved_nulls() -> Result<()> {
    assert_eq!(
        run("RETURN null IN [], null IN [1], 1 IN null, 1 IN [null,2],
             1 IN [null,1], [null,2] IN [[null,3]], [1,null] IN [[1,2]],
             [1,2] IN [[null,2],[1.0,2.0]], [[null]] = [[null]],
             [null,2] <> [1,3], [null] = [], [1,null] <> [1,2]")?,
        json!([[
            false, null, null, null, true, false, null, true, null, true, false, null
        ]])
    );
    Ok(())
}

#[test]
fn budgets_count_visited_branches_and_items_and_evaluate_subject_once() -> Result<()> {
    let params = Params::from_iter([("ids".into(), json!([1, 2, 3]))]);
    let eval = |query: &str, budget: &Budget| -> Result<Value> {
        let parsed = parse(query)?;
        let statement = plan(&parsed, &Graph::default(), &params)?;
        let Statement::Query(clauses) = statement.as_ref() else {
            panic!()
        };
        let Clause::Return(p) = &clauses[0] else {
            panic!()
        };
        eval_with_budget(&p.items[0].0, &Row::new(), &params, budget)
    };
    // Two WHEN comparisons and one call to abs(), no work for the third arm.
    let q = "RETURN CASE abs(-2) WHEN 1 THEN 0 WHEN 2 THEN 1 WHEN 3 THEN 2 END";
    assert_eq!(eval(q, &Budget::new(3, 1024))?, json!(1));
    assert_eq!(eval(q, &Budget::new(2, 1024)).unwrap_err().stage, "budget");
    assert_eq!(eval("RETURN 1 IN $ids", &Budget::new(1, 0))?, json!(true));
    assert_eq!(
        eval("RETURN 3 IN $ids", &Budget::new(2, 0))
            .unwrap_err()
            .stage,
        "budget"
    );
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(eval(q, &cancelled).unwrap_err().stage, "cancelled");
    Ok(())
}
