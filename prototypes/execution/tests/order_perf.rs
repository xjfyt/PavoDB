use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::read;
use pavodb_language::parse;

fn query(q: &str, params: &Params, budget: &Budget) -> Result<Vec<Vec<Value>>> {
    let graph = Graph::default();
    let statement = parse(q)?;
    let bound = plan(&statement, &graph, params)?;
    Ok(read(&bound, &graph, params, budget)?.rows)
}

fn run(q: &str) -> Result<Value> {
    Ok(json!(query(q, &Params::new(), &Budget::default())?))
}

#[test]
fn parameterized_pages_match_stable_reference_with_ties_and_nulls() -> Result<()> {
    let mut input: Vec<_> = (0_i64..600)
        .map(|i| (i, (i % 11 != 0).then_some(i % 5 - 2), i % 7))
        .collect();
    let mut params = Params::from_iter([(
        "items".into(),
        Value::Array(
            input
                .iter()
                .map(|(i, a, b)| json!({"i": i, "a": a, "b": b}))
                .collect(),
        ),
    )]);
    // DESC puts null first. The reference keeps the original order of tied ids.
    input.sort_by_key(|(_, a, b)| (a.map(|n| -n), *b));
    for skip in [0, 1, 9, 511, 999, i64::MAX] {
        for limit in [0, 1, 2, 13, 1000, i64::MAX] {
            params.insert("s".into(), json!(skip));
            params.insert("k".into(), json!(limit));
            let page = query(
                "UNWIND $items AS x RETURN x.i AS id, x.a AS a, x.b AS b ORDER BY a DESC, b SKIP $s LIMIT $k",
                &params,
                &Budget::default(),
            )?;
            let expected: Vec<_> = input
                .iter()
                .skip(skip as usize)
                .take(limit as usize)
                .map(|(i, a, b)| vec![json!(i), json!(a), json!(b)])
                .collect();
            assert_eq!(page, expected, "skip={skip}, limit={limit}");
        }
    }
    Ok(())
}

#[test]
fn order_uses_projected_aliases_and_input_scope() -> Result<()> {
    assert_eq!(
        run("UNWIND range(1,50) AS x RETURN x AS i, 0 AS tie ORDER BY tie DESC SKIP 4 LIMIT 3")?,
        json!([[5, 0], [6, 0], [7, 0]])
    );
    assert_eq!(
        run("UNWIND [8,1,3,2,4] AS n RETURN n AS a ORDER BY a % 2, a DESC LIMIT 2")?,
        json!([[8], [4]])
    );
    assert_eq!(
        run("UNWIND [8,1,3,2,4] AS n RETURN -n AS a ORDER BY n DESC LIMIT 2")?,
        json!([[-8], [-4]])
    );
    assert_eq!(
        run("UNWIND [8,1,3,2,4] AS n WITH -n AS n ORDER BY n DESC LIMIT 2 RETURN n")?,
        json!([[-1], [-2]])
    );
    Ok(())
}

#[test]
fn distinct_and_groups_are_applied_before_paging() -> Result<()> {
    assert_eq!(
        run("UNWIND [2,2,1,4,4,1,3] AS i RETURN DISTINCT i ORDER BY i DESC SKIP 1 LIMIT 2")?,
        json!([[3], [2]])
    );
    assert_eq!(
        run(
            "UNWIND [2,3,2,4,4,2,1] AS n RETURN n AS id,count(*) AS c ORDER BY c DESC,id ASC SKIP 1 LIMIT 2"
        )?,
        json!([[4, 2], [1, 1]])
    );
    assert_eq!(
        run("UNWIND [] AS n RETURN count(*) AS c ORDER BY c LIMIT 1")?,
        json!([[0]])
    );
    Ok(())
}

#[test]
fn computed_and_unordered_page_bounds_apply_once() -> Result<()> {
    assert_eq!(
        run("UNWIND [2,3,1,5,4] AS n RETURN n ORDER BY n SKIP 1+1 LIMIT 1+1")?,
        json!([[3], [4]])
    );
    assert_eq!(
        run("UNWIND [2,3,1,5,4] AS n RETURN n SKIP 1+1 LIMIT 2")?,
        json!([[1], [5]])
    );
    assert_eq!(
        run("UNWIND [2,3,1,5,4] AS n RETURN n SKIP 2 LIMIT 1+1")?,
        json!([[1], [5]])
    );
    assert_eq!(
        run("UNWIND [2,3,1,5,4] AS n RETURN n SKIP 2")?,
        json!([[1], [5], [4]])
    );
    Ok(())
}

#[test]
fn small_pages_do_not_hide_runtime_errors_or_bypass_budgets() {
    for q in [
        "UNWIND [1,0] AS n RETURN n ORDER BY 1/n LIMIT 0",
        "UNWIND [1,0] AS n RETURN 1/n AS result LIMIT 1",
        "UNWIND [1,0] AS n RETURN n ORDER BY 1/n LIMIT 1",
        "UNWIND [1,0] AS n RETURN n ORDER BY n LIMIT -1",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "execute", "{q}");
    }
    let q = "UNWIND range(1,100) AS n RETURN n ORDER BY n LIMIT 1";
    assert_eq!(
        query(q, &Params::new(), &Budget::new(10, 1_000_000))
            .unwrap_err()
            .stage,
        "budget"
    );
    let budget = Budget::default();
    budget.cancel();
    assert_eq!(
        query(q, &Params::new(), &budget).unwrap_err().stage,
        "cancelled"
    );
}
