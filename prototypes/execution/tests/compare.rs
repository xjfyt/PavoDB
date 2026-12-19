//! Comparisons have three-valued semantics even on a pushed-down scan.
use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::{execute, expr::eval_with_budget, read};
use pavodb_language::parse;

fn query(g: &Graph, q: &str) -> Result<Value> {
    let params = Params::new();
    let stmt = parse(q)?;
    let bound = plan(&stmt, g, &params)?;
    Ok(json!(read(&bound, g, &params, &Budget::default())?.rows))
}

#[test]
fn list_ranges_use_only_the_decisive_prefix() -> Result<()> {
    assert_eq!(
        query(
            &Graph::default(),
            "RETURN [7,10]>[7,2], [9,4]>[9], [4]<[4,null], []<=[0],
                    [7,null]<[7,1], [7,null]>=[7,null], [null,7]>[null,2],
                    [5,null]<[6,'a'], [9,[10,2]]>=[9,[10.0,2]],
                    [[false,12]]<[[true,null]], [2,'abc']<[2,0]"
        )?,
        json!([[
            true, true, true, true, null, null, null, true, true, true, null
        ]])
    );
    Ok(())
}

#[test]
fn incomparable_types_are_unknown_for_ranges_only() -> Result<()> {
    assert_eq!(
        query(
            &Graph::default(),
            "RETURN '8'<5, 5>'3', false>=0, 'abc'<=true, [7,2] > [7,1] IN [[7,1],true],
                    ([7,2] > [7,1]) IN [[7,1],true], true>false,
                    9007199254740993>9007199254740992.0, [5]<>false, '8'=8"
        )?,
        json!([[null, null, null, null, null, true, true, true, true, false]])
    );
    // Equating unknown with false would incorrectly make NOT a match.
    assert_eq!(
        query(
            &Graph::default(),
            "UNWIND [6,2,'abc',true,null] AS x WITH x WHERE NOT (x>4) RETURN x"
        )?,
        json!([[2]])
    );
    Ok(())
}

#[test]
fn direct_scan_and_materialized_rows_agree_on_mixed_operands() -> Result<()> {
    let mut g = Graph::default();
    let Statement::CreateTable { schema, .. } =
        parse("CREATE NODE TABLE V(id INT64 PRIMARY KEY, s STRING)")?
    else {
        panic!()
    };
    g.create_table(schema, false)?;
    let params = Params::new();
    let setup = parse("CREATE (:V {id:1,s:'42'}),(:V {id:2,s:'alpha'}),(:V {id:3})")?;
    let bound = plan(&setup, &g, &params)?;
    execute(&bound, &mut g, &params, &Budget::default())?;
    for filter in [
        "v.id > v.s",
        "NOT (v.id > v.s)",
        "v.s < 99",
        "v.id <= false",
        "NOT (v.s >= 99)",
    ] {
        for start in ["MATCH (v:V)", "MATCH (v:V) WITH v"] {
            let q = format!("{start} WHERE {filter} RETURN count(*)");
            assert_eq!(query(&g, &q)?, json!([[0]]), "{q}");
        }
    }
    Ok(())
}

#[test]
fn comparing_borrowed_lists_charges_only_visited_elements() -> Result<()> {
    let cmp = Expr::Binary(
        Box::new(Expr::Param("a".into())),
        "<".into(),
        Box::new(Expr::Param("b".into())),
    );
    let run = |b: Value, budget: &Budget| {
        let params = Params::from_iter([("a".into(), json!([5, 6, 7])), ("b".into(), b)]);
        eval_with_budget(&cmp, &Row::new(), &params, budget)
    };
    assert_eq!(run(json!([8, 0, 0]), &Budget::new(1, 0))?, json!(true));
    assert_eq!(
        run(json!([5, 6, 7]), &Budget::new(2, 0)).unwrap_err().stage,
        "budget"
    );
    Ok(())
}
