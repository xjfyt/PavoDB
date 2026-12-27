//! Parameters follow the Cypher INT64 domain even inside dynamic containers.
use pavodb::{Budget, Database, DiskQuery, Params, Result, Value, json};
mod support;
use support::Temp;

#[test]
fn duplicate_params_are_rejected_before_opening_or_creating_a_file() {
    let dir = Temp::new();
    let path = dir.0.join("never.pavo");
    let file = dir.0.join("params.json");
    for raw in [r#"{"x":1,"\u0078":2}"#, r#"{"x":[{"v":1,"v":2}]}"#] {
        std::fs::write(&file, raw).unwrap();
        for (flag, data) in [("--params", raw), ("--params-file", file.to_str().unwrap())] {
            let out = std::process::Command::new(env!("CARGO_BIN_EXE_pavo"))
                .arg("--create")
                .arg(&path)
                .args([flag, data, "-c", "RETURN $x"])
                .output()
                .unwrap();
            let message = String::from_utf8(out.stderr).unwrap();
            assert_eq!(out.status.code(), Some(1));
            assert!(message.contains("duplicate JSON field"), "{message}");
            assert!(!path.exists());
        }
    }
}

fn params(xs: Value) -> Params {
    Params::from_iter([("xs".into(), xs)])
}

fn wide() -> Value {
    let n = i64::MAX as u64 + 1;
    json!([n, n + 1])
}

#[test]
fn nested_out_of_range_integers_never_compare_equal_by_rounding() -> Result<()> {
    let mut s = Database::memory().session();
    for policy in [false, true] {
        s.set_missing_parameters_as_null(policy)?;
        for query in [
            "RETURN $xs[0] = $xs[1]",
            "UNWIND $xs AS x RETURN count(DISTINCT x)",
            "RETURN $xs AS x UNION ALL RETURN $xs AS x",
            "RETURN CASE WHEN false THEN $xs ELSE NULL END",
        ] {
            let prepared = s.prepare(query)?;
            let inputs = [wide(), json!([{"deep":[null, {"key":u64::MAX}]}])];
            for xs in inputs {
                let input = params(xs);
                for error in [
                    s.execute(query, input.clone()).unwrap_err(),
                    s.run(&prepared, input.clone()).unwrap_err(),
                    s.explain(&prepared, input).unwrap_err(),
                ] {
                    assert_eq!(error.stage, "bind");
                    assert!(error.message.contains("INT64"));
                }
            }
        }
        let prepared = s.prepare("RETURN $xs[0] = $xs[1]")?;
        let valid = json!([i64::MAX, i64::MAX - 1]);
        assert_eq!(
            s.run(&prepared, params(valid))?.rows,
            vec![vec![json!(false)]]
        );
        assert_eq!(s.run(&prepared, params(wide())).unwrap_err().stage, "bind");
        let valid = json!([i64::MIN, i64::MIN]);
        assert_eq!(
            s.run(&prepared, params(valid))?.rows,
            vec![vec![json!(true)]]
        );
        assert_eq!(
            s.execute("RETURN 1", params(wide()))?.rows,
            vec![vec![json!(1)]]
        );
        let mixed = json!([{"a":[null, -1, i64::MAX, 1e30]}, true]);
        assert_eq!(
            s.execute("RETURN $xs", params(mixed.clone()))?.rows,
            vec![vec![mixed]]
        );
    }
    Ok(())
}

#[test]
fn rejected_container_leaves_no_prefix_or_pending_write() -> Result<()> {
    let mut s = Database::memory().session();
    s.execute(
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score DOUBLE)",
        Params::new(),
    )?;
    let insert = "CREATE (:V {id:1, score:$xs[0]})";
    assert_eq!(s.execute(insert, params(wide())).unwrap_err().stage, "bind");
    s.begin(false)?;
    s.execute("CREATE (:V {id:2})", Params::new())?;
    assert_eq!(s.execute(insert, params(wide())).unwrap_err().stage, "bind");
    assert_eq!(s.commit().unwrap_err().stage, "transaction");
    s.rollback()?;
    assert_eq!(
        s.execute("MATCH (v:V) RETURN count(*)", Params::new())?
            .rows,
        vec![vec![json!(0)]]
    );
    Ok(())
}

#[test]
fn disk_projection_and_explain_check_containers_before_scanning() -> Result<()> {
    let tmp = Temp::new();
    let file = tmp.0.join("params.pavo");
    Database::create_new(&file)?
        .session()
        .execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
    let reader = DiskQuery::open(&file)?;
    let query = "MATCH (v:V) WHERE v.id IN $xs RETURN v.id";
    let b = Budget::default();
    assert_eq!(
        reader.execute(query, params(wide()), &b).unwrap_err().stage,
        "bind"
    );
    assert_eq!(
        reader.explain(query, params(wide()), &b).unwrap_err().stage,
        "bind"
    );
    Ok(())
}

#[test]
fn parameter_walk_is_depth_limited_and_billed_once_per_binding() -> Result<()> {
    let graph = pavodb_contracts::Graph::default();
    let stmt = pavodb_language::parse("RETURN $xs AS a, $xs AS b")?;
    let input = params(json!([{"a": [1, 2]}, true]));
    let plan =
        |steps| pavodb_binder::plan_with_budget(&stmt, &graph, &input, &Budget::new(steps, 4096));
    // Two list elements, one map entry and two nested list elements.
    assert_eq!(plan(4).unwrap_err().stage, "budget");
    let _ = plan(5)?;
    let mut nested = json!(1);
    for _ in 0..129 {
        nested = Value::Array(vec![nested]);
    }
    let error = pavodb_binder::bind(&stmt, &graph, &params(nested)).unwrap_err();
    assert_eq!(error.stage, "bind");
    assert!(error.message.contains("depth"));
    Ok(())
}
