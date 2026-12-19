use pavodb::{Database, Params, Result, json};
#[test]
fn missing_parameters_are_only_null_by_explicit_request() -> Result<()> {
    let mut s = Database::memory().session();
    let p = s.prepare(
        "RETURN $x IS NULL AS a, '$x' AS b UNION ALL RETURN $y IS NULL AS a, 'text' AS b",
    )?;
    assert_eq!(s.run(&p, Params::new()).unwrap_err().stage, "bind");
    s.set_missing_parameters_as_null(true)?;
    let r = s.run(&p, Params::from_iter([("y".into(), json!(1))]))?;
    assert_eq!(json!(r.rows), json!([[null, "$x"], [false, "text"]]));
    let q = s.prepare("RETURN coalesce($x, 'yes') AS a, $x IS NULL AS b")?;
    assert_eq!(json!(s.run(&q, Params::new())?.rows), json!([[null, null]]));
    assert_eq!(
        json!(
            s.run(&q, Params::from_iter([("x".into(), json!(null))]))?
                .rows
        ),
        json!([["yes", true]])
    );
    s.begin(true)?;
    assert!(s.set_missing_parameters_as_null(false).is_err());
    s.rollback()?;
    s.set_missing_parameters_as_null(false)?;
    assert!(s.run(&p, Params::new()).is_err());
    Ok(())
}
