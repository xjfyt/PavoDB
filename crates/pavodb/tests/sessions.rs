use pavodb::{Budget, Database, Output, Params, Result, Session, json};
fn run(s: &mut Session, q: &str) -> Result<Output> {
    s.execute(q, Params::new())
}
const V: &str = "CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))";
const READ: &str = "MATCH (v:V) RETURN v.id";

#[test]
fn plan_rebinds_and_failed_writes_do_not_escape() -> Result<()> {
    let mut s = Database::memory().session();
    let plan = s.prepare(READ)?;
    assert_eq!(s.run(&plan, Params::new()).unwrap_err().stage, "bind");
    run(&mut s, V)?;
    s.begin(false)?;
    run(&mut s, "CREATE (:V {id:1})")?;
    assert!(run(&mut s, "CREATE (:V {id:2}), (:V {id:1})").is_err());
    assert!(s.commit().is_err());
    s.rollback()?;
    assert!(s.run(&plan, Params::new())?.rows.is_empty());
    assert!(run(&mut s, "CREATE (:V {id:1}), (:V {id:1})").is_err());
    assert!(run(&mut s, READ)?.rows.is_empty());
    Ok(())
}
#[test]
fn snapshot_and_writer_exclusion() -> Result<()> {
    let db = Database::memory();
    let (mut reader, mut writer) = (db.session(), db.session());
    run(&mut writer, V)?;
    writer.begin(false)?;
    assert_eq!(reader.begin(false).unwrap_err().stage, "transaction");
    reader.begin(true)?;
    run(&mut writer, "CREATE (:V {id:1})")?;
    writer.commit()?;
    assert!(run(&mut reader, READ)?.rows.is_empty());
    assert!(run(&mut reader, "CREATE (:V {id:3})").is_err());
    reader.rollback()?;
    assert_eq!(run(&mut reader, READ)?.rows, vec![vec![json!(1)]]);
    Ok(())
}
#[test]
fn budget_and_cancel_roll_back() -> Result<()> {
    let mut s = Database::memory().session();
    run(&mut s, V)?;
    let plan = s.prepare("UNWIND [1,2,3] AS x CREATE (:V {id:x}) RETURN x")?;
    let budget = Budget::new(1, 1024);
    assert_eq!(
        s.run_with_budget(&plan, Params::new(), &budget)
            .unwrap_err()
            .stage,
        "budget"
    );
    budget.clone().cancel();
    assert_eq!(
        s.run_with_budget(&plan, Params::new(), &budget)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    assert!(run(&mut s, READ)?.rows.is_empty());
    Ok(())
}
#[test]
fn groups_nulls_ordering_and_overflow() -> Result<()> {
    let mut s = Database::memory().session();
    let out = run(
        &mut s,
        "UNWIND [1,2,2,1,2] AS x RETURN x, count(*) AS n, sum(x) AS total ORDER BY n DESC",
    )?;
    assert_eq!(json!(out.rows), json!([[2, 3, 6], [1, 2, 2]]));
    assert_eq!(
        json!(
            run(
                &mut s,
                "RETURN NULL AND false AS a, NULL OR true AS b, 1 IN [2,NULL] AS c"
            )?
            .rows
        ),
        json!([[false, true, null]])
    );
    assert!(run(&mut s, "RETURN 9223372036854775807 + 1").is_err());
    assert_eq!(
        json!(run(&mut s, "RETURN 9007199254740993 > 9007199254740992.0")?.rows),
        json!([[true]])
    );
    Ok(())
}
#[test]
fn wildcard_preserves_empty_columns_and_statement_can_be_reused() -> Result<()> {
    let mut s = Database::memory().session();
    run(&mut s, V)?;
    let plan = s.prepare("MATCH (v:V) WITH v.id AS key RETURN *")?;
    let empty = s.run(&plan, Params::new())?;
    assert_eq!(empty.columns, ["key"]);
    assert!(empty.rows.is_empty());
    run(&mut s, "CREATE (:V {id:7})")?;
    assert_eq!(json!(s.run(&plan, Params::new())?.rows), json!([[7]]));
    Ok(())
}

#[test]
fn rollback_only_discards_writes_and_releases_the_writer_immediately() -> Result<()> {
    let db = Database::memory();
    let mut s = db.session();
    let mut other = db.session();
    run(&mut s, V)?;
    s.mark_rollback_only();
    assert!(!s.in_transaction());
    for failure in [
        "CREATE (:V {id:1})",
        "RETURN (",
        "MATCH (n:Missing) RETURN n",
        "RETURN 1/0",
    ] {
        s.begin(false)?;
        run(&mut s, "CREATE (:V {id:1})")?;
        assert!(run(&mut s, failure).is_err());
        s.mark_rollback_only();
        assert!(s.in_transaction());
        assert!(s.begin(false).is_err());
        assert!(s.commit().is_err());
        assert_eq!(run(&mut s, "RETURN (").unwrap_err().stage, "transaction");
        other.begin(false)?;
        assert!(run(&mut other, READ)?.rows.is_empty());
        s.rollback()?;
        assert!(s.begin(false).is_err());
        other.commit()?;
    }
    s.begin(false)?;
    run(&mut s, "CREATE (:V {id:2})")?;
    s.mark_rollback_only();
    run(&mut other, "CREATE (:V {id:3})")?;
    s.rollback()?;
    assert_eq!(json!(run(&mut s, READ)?.rows), json!([[3]]));
    Ok(())
}
