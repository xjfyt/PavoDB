use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::{expr::project, read};
use pavodb_language::parse;

fn run(q: &str) -> Result<Value> {
    let graph = Graph::default();
    let params = Params::new();
    let parsed = parse(q)?;
    let bound = plan(&parsed, &graph, &params)?;
    Ok(json!(
        read(&bound, &graph, &params, &Budget::default())?.rows
    ))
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
