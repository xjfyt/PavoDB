use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::read;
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
fn based_integer_literals_keep_the_signed_range() -> Result<()> {
    assert_eq!(
        run("RETURN -0x8000000000000000,0x7FFFFFFFFFFFFFFF,
           -0o1000000000000000000000, 0o777777777777777777777, 0x1E2, -0o17, +0xFa")?,
        json!([[i64::MIN, i64::MAX, i64::MIN, i64::MAX, 482, -15, 250]])
    );
    for q in [
        "0x",
        "0o",
        "0o78",
        "0xabcg",
        "0x8000000000000000",
        "-0x8000000000000001",
        "0o1000000000000000000000",
    ] {
        assert_eq!(
            run(&format!("RETURN {q}")).unwrap_err().stage,
            "parse",
            "{q}"
        );
    }
    Ok(())
}

#[test]
fn power_is_left_associative_and_binds_after_unary_signs() -> Result<()> {
    assert_eq!(
        run(
            "WITH 3 AS x RETURN 2^3^2, 2^(3^2), -x^2, -3^2, -(3^2), 2*3^2,
                4^0.5,2^-2,null^2"
        )?,
        json!([[64.0, 512.0, 9.0, 9.0, -9.0, 18.0, 2.0, 0.25, null]])
    );
    assert_eq!(run("RETURN 2^'3'").unwrap_err().stage, "bind");
    for q in ["RETURN 0^-1", "RETURN (-2)^0.5", "RETURN 2^1024"] {
        assert_eq!(run(q).unwrap_err().stage, "execute", "{q}");
    }
    Ok(())
}
