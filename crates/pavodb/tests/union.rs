use pavodb::{Budget, Database, Output, Params, Result, Session, json};

fn query(s: &mut Session, text: &str) -> Result<Output> {
    s.execute(text, Params::new())
}

const TABLE: &str = "CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING)";

#[test]
fn distinct_is_global_over_full_rows_and_preserves_integer_precision() -> Result<()> {
    let mut s = Database::memory().session();
    let out = query(
        &mut s,
        "
        UNWIND [1,1,2] AS n RETURN n AS key, NULL AS label
        UNION RETURN 2 AS n, NULL AS name
        UNION RETURN 2 AS n, 'x' AS name
        UNION RETURN 9007199254740992, NULL
        UNION RETURN 9007199254740993, NULL",
    )?;
    assert_eq!(out.columns, ["key", "label"]);
    assert_eq!(
        json!(out.rows),
        json!([
            [1, null],
            [2, null],
            [2, "x"],
            [9007199254740992_i64, null],
            [9007199254740993_i64, null]
        ])
    );
    let lists = query(
        &mut s,
        "RETURN [1,NULL] UNION RETURN [1,NULL] UNION RETURN [NULL,1]",
    )?;
    assert_eq!(json!(lists.rows), json!([[[1, null]], [[null, 1]]]));
    Ok(())
}

#[test]
fn union_all_retains_duplicates_and_each_branch_has_local_order_and_limit() -> Result<()> {
    let mut s = Database::memory().session();
    let stmt = s.prepare(
        "
        UNWIND $items AS x RETURN x AS item ORDER BY item DESC LIMIT $n
        UNION ALL UNWIND $items AS x RETURN x ORDER BY x SKIP 1 LIMIT 2
        UNION ALL RETURN $last",
    )?;
    assert!(!stmt.is_write());
    for n in [1, 2] {
        let out = s.run(
            &stmt,
            Params::from_iter([
                ("items".into(), json!([1, 3, 2, 3])),
                ("n".into(), json!(n)),
                ("last".into(), json!(3)),
            ]),
        )?;
        assert_eq!(out.columns, ["item"]);
        assert_eq!(
            json!(out.rows),
            if n == 1 {
                json!([[3], [2], [3], [3]])
            } else {
                json!([[3], [3], [2], [3], [3]])
            }
        );
    }
    Ok(())
}

#[test]
fn preflight_checks_all_columns_scopes_and_parameters_even_when_empty() -> Result<()> {
    let mut s = Database::memory().session();
    query(&mut s, TABLE)?;
    let out = query(
        &mut s,
        "
        MATCH (v:V) WITH v.id AS id RETURN *
        UNION ALL RETURN 42 AS answer",
    )?;
    assert_eq!(out.columns, ["id"]);
    assert_eq!(json!(out.rows), json!([[42]]));
    for bad in [
        "RETURN 1/0, 2 UNION RETURN 3",
        "RETURN 1/0 UNION RETURN $missing",
        "RETURN 1 UNION ALL RETURN 'x'",
        "MATCH (v:V) RETURN v.id UNION MATCH (v:V) RETURN v.name",
        "MATCH (v:V) RETURN v UNION MATCH (v:V) RETURN v.id",
        "WITH 1 AS x RETURN x UNION RETURN x",
        "RETURN 1 UNION RETURN 1 UNION ALL RETURN 1",
    ] {
        assert_eq!(query(&mut s, bad).unwrap_err().stage, "bind", "{bad}");
    }
    assert_eq!(
        query(&mut s, "UNWIND [1,'x'] AS x RETURN x UNION RETURN 1")
            .unwrap_err()
            .stage,
        "execute"
    );
    Ok(())
}

#[test]
fn branches_share_one_view_and_bad_branches_invalidate_the_transaction() -> Result<()> {
    let db = Database::memory();
    let (mut reader, mut writer) = (db.session(), db.session());
    query(&mut writer, TABLE)?;
    let stmt = reader.prepare("MATCH (a:V) RETURN * UNION MATCH (b:V) RETURN b")?;
    reader.begin(true)?;
    writer.begin(false)?;
    query(&mut writer, "CREATE (:V {id:7,name:'a'})")?;
    let private = writer.run(&stmt, Params::new())?;
    assert_eq!(private.rows.len(), 1);
    assert_eq!(private.rows[0][0]["id"], 7);
    writer.commit()?;
    assert!(reader.run(&stmt, Params::new())?.rows.is_empty());
    reader.commit()?;
    assert_eq!(reader.run(&stmt, Params::new())?, private);
    writer.begin(false)?;
    query(&mut writer, "CREATE (:V {id:8})")?;
    assert_eq!(
        query(&mut writer, "RETURN 1 UNION RETURN 1/0")
            .unwrap_err()
            .stage,
        "execute"
    );
    assert_eq!(writer.commit().unwrap_err().stage, "transaction");
    writer.rollback()?;
    assert_eq!(reader.run(&stmt, Params::new())?, private);
    Ok(())
}

#[test]
fn updating_branches_are_detected_before_execution() -> Result<()> {
    let mut s = Database::memory().session();
    query(&mut s, TABLE)?;
    for text in [
        "CREATE (v:V {id:1}) RETURN v.id UNION RETURN 2",
        "RETURN 1 UNION ALL CREATE (v:V {id:2}) RETURN v.id",
        "RETURN 1 UNION CREATE NODE TABLE W(id INT64 PRIMARY KEY)",
    ] {
        let stmt = s.prepare(text)?;
        assert!(stmt.is_write());
        s.begin(true)?;
        assert_eq!(
            s.run(&stmt, Params::new()).unwrap_err().stage,
            "transaction"
        );
        s.rollback()?;
        assert_eq!(
            s.run(&stmt, Params::new()).unwrap_err().stage,
            "unsupported"
        );
    }
    assert!(query(&mut s, "MATCH (v:V) RETURN v")?.rows.is_empty());
    assert_eq!(query(&mut s, "CALL show_tables() RETURN *")?.rows.len(), 1);
    assert_eq!(
        query(&mut s, "CALL show_tables() RETURN * UNION RETURN 1")
            .unwrap_err()
            .stage,
        "unsupported"
    );
    Ok(())
}

#[test]
fn all_branches_share_the_work_and_memory_budget() -> Result<()> {
    let mut s = Database::memory().session();
    let stmt = s.prepare("RETURN $p UNION ALL RETURN $p")?;
    let params = Params::from_iter([("p".into(), json!("x".repeat(2048)))]);
    for budget in [Budget::new(1, 8192), Budget::new(1024, 3072)] {
        assert_eq!(
            s.run_with_budget(&stmt, params.clone(), &budget)
                .unwrap_err()
                .stage,
            "budget"
        );
    }
    let budget = Budget::default();
    budget.clone().cancel();
    assert_eq!(
        s.run_with_budget(&stmt, params, &budget).unwrap_err().stage,
        "cancelled"
    );
    Ok(())
}
