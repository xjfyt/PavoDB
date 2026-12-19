use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::read;
use pavodb_language::parse;

fn run(query: &str) -> Result<Value> {
    let graph = Graph::default();
    let params = Params::from_iter([
        ("key".to_owned(), json!("price")),
        ("rows".to_owned(), json!([{"price": 39}, {"price": 17}])),
    ]);
    let parsed = parse(query)?;
    let stmt = plan(&parsed, &graph, &params)?;
    Ok(json!(
        read(&stmt, &graph, &params, &Budget::default())?.rows
    ))
}

#[test]
fn zero_based_lookup_and_slicing_preserve_null_and_negative_indices() -> Result<()> {
    assert_eq!(
        run("WITH [2,3,5] AS xs RETURN xs[0], xs[-1], xs[-4],
               xs[9223372036854775807], xs[-9223372036854775808],
               xs[null], null[1], xs[..null], xs[null..], xs[null..null],
               xs[..-1], xs[-2..], xs[1..2], xs[1..0], xs[-20..99]")?,
        json!([[
            2,
            5,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            [2, 3],
            [3, 5],
            [3],
            [],
            [2, 3, 5]
        ]])
    );
    assert_eq!(
        run(
            "RETURN 2 IN [[1,2],[3]][0], [1,2][0]+3, list_extract([1,2], 1),
                    $rows[-1][$key], ($rows[0]).price, [{a:[42]}][0].a[0]"
        )?,
        json!([[true, 4, 1, 17, 39, 42]])
    );
    Ok(())
}

#[test]
fn maps_support_nested_expressions_and_quantifier_scope() -> Result<()> {
    assert_eq!(
        run(
            "WITH {a:1, b:null, c: {d:[0,1]}} AS m RETURN m['missing'], m.b,
               'b' IN keys(m), m.c.d[1], m[null], ({name:'甲'}).name,
               single(row IN $rows WHERE row[$key]=17),
               any(x IN [{k:null},{}] WHERE x.k IS NULL),
               all(x IN [{n:2},{n:3}] WHERE x.n>1)"
        )?,
        json!([[null, null, true, 1, null, "甲", true, true, true]])
    );
    Ok(())
}

#[test]
fn map_equality_is_structural_and_three_valued() -> Result<()> {
    assert_eq!(
        run(
            "RETURN {a:null} = {a:null}, {a:null} = {}, {a:null} = {b:null},
               {x:[{y:1}]} = {x:[{y:1.0}]}, {x:[null]} = {x:[2]},
               {a:null,b:1} <> {a:2,b:0}, {b:1, a:2} IN [{a:2,b:1}]"
        )?,
        json!([[null, false, false, true, null, true, true]])
    );
    Ok(())
}

#[test]
fn malformed_or_untyped_access_is_not_silently_null() {
    for q in [
        "RETURN {a:1,a:2}",
        "RETURN [1][]",
        "RETURN [1][..]",
        "RETURN {a:}",
        "RETURN [1][1..2..3]",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "parse", "{q}");
    }
    for q in [
        "RETURN {a:$missing}",
        "RETURN [1]['X']",
        "RETURN {a:1}[0]",
        "RETURN 1[0]",
        "RETURN [1][2.5..]",
        "RETURN {x:1}[1..2]",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "bind", "{q}");
    }
    assert_eq!(
        run("UNWIND [1] AS x RETURN x[0]").unwrap_err().stage,
        "execute"
    );
    assert_eq!(
        run("UNWIND [1] AS x RETURN x.key").unwrap_err().stage,
        "execute"
    );
    assert!(parse(&format!("RETURN []{}", "[0]".repeat(65))).is_err());
    assert!(parse(&format!("RETURN {}1{}", "{x:".repeat(32), "}".repeat(32))).is_err());
}

#[test]
fn materialization_is_charged_before_copying() -> Result<()> {
    let rows = Params::from_iter([("data".to_owned(), json!(["a".repeat(1024)]))]);
    for q in ["RETURN {v:$data}", "RETURN $data[..1]"] {
        let parsed = parse(q)?;
        let err = read(&parsed, &Graph::default(), &rows, &Budget::new(50, 100)).unwrap_err();
        assert_eq!(err.stage, "budget", "{q}");
    }
    Ok(())
}
