use super::*;
use serde_json::json;

fn run(input: &str) -> Vec<Value> {
    let mut output = Vec::new();
    serve(input.as_bytes(), &mut output).unwrap();
    let lines: Vec<_> = std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), input.lines().count());
    lines
}

#[test]
fn prepared_pages_preserve_order_and_transaction_boundary() {
    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"prepare","query":"UNWIND $ids AS x RETURN x"}
{"id":3,"op":"begin","readOnly":true}
{"id":4,"op":"execute","handle":1,"params":{"ids":[3,1,1]},"pageSize":1}
{"id":5,"op":"commit"}
{"id":6,"op":"fetch","pageSize":2}
{"id":7,"op":"fetch"}
{"id":8,"op":"commit"}
{"id":9,"op":"close"}
{"id":10,"op":"open","path":":memory:"}
{"id":11,"op":"prepare","query":"RETURN 1"}
{"id":12,"op":"execute","handle":1,"params":{"ids":[4]}}"#);
    assert_eq!(replies[1]["handle"], 1);
    assert_eq!(replies[3]["columns"], json!(["x"]));
    assert_eq!(replies[3]["rows"], json!([[3]]));
    assert_eq!(replies[3]["more"], true);
    assert_eq!(replies[3]["inTransaction"], true);
    assert_eq!(replies[4]["stage"], "protocol");
    assert_eq!(replies[5]["rows"], json!([[1], [1]]));
    assert_eq!(replies[5]["more"], false);
    assert_eq!(replies[6]["stage"], "protocol");
    assert_eq!(replies[7]["inTransaction"], false);
    assert_eq!(replies[10]["handle"], 2);
    assert_eq!(replies[11]["stage"], "protocol");
}

#[test]
fn prepared_walk_rebinds_page_bounds_and_snapshot_after_cancel() {
    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"execute","query":"CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64)"}
{"id":3,"op":"execute","query":"CREATE REL TABLE E(FROM V TO V)"}
{"id":4,"op":"execute","query":"UNWIND [1,2,3,4] AS x CREATE (:V {id:x,score:x*10})"}
{"id":5,"op":"execute","query":"MATCH (a:V {id:1}), (b:V {id:2}), (c:V {id:3}), (d:V {id:4}) CREATE (a)-[:E]->(b), (a)-[:E]->(b), (a)-[:E]->(c), (a)-[:E]->(d)"}
{"id":6,"op":"prepare","query":"MATCH (:V {id:$root})<-[:E]-(:V)-[:E]->(v:V) RETURN v.id,v.score SKIP $off LIMIT $take"}
{"id":7,"op":"execute","handle":1,"params":{"root":3,"off":0,"take":10}}
{"id":8,"op":"begin"}
{"id":9,"op":"execute","query":"MATCH (v:V {id:2}) SET v.score=91"}
{"id":10,"op":"execute","handle":1,"params":{"root":3,"off":1,"take":2},"pageSize":1}
{"id":11,"op":"cancel"}
{"id":12,"op":"execute","handle":1,"params":{"root":3,"off":1,"take":2},"pageSize":1}
{"id":13,"op":"fetch"}
{"id":14,"op":"execute","handle":1,"params":{"root":3,"off":2,"take":0},"pageSize":1}
{"id":15,"op":"execute","handle":1,"params":{"root":1,"off":0,"take":1},"pageSize":1}
{"id":16,"op":"close"}"#);
    assert!(replies.iter().all(|r| r["ok"] == true), "{replies:?}");
    assert_eq!(replies[5]["handle"], 1);
    assert_eq!(
        replies[6]["rows"],
        json!([[2, 20], [2, 20], [3, 30], [4, 40]])
    );
    // SKIP consumes one parallel match. The wire page covers just one of
    // the two remaining rows requested by LIMIT.
    assert_eq!(replies[9]["rows"], json!([[2, 91]]));
    assert_eq!(replies[9]["more"], true);
    assert_eq!(replies[9]["inTransaction"], true);
    assert_eq!(replies[10]["inTransaction"], false);
    assert_eq!(replies[11]["rows"], json!([[2, 20]]));
    assert_eq!(replies[11]["more"], true);
    assert_eq!(replies[12]["rows"], json!([[3, 30]]));
    assert_eq!(replies[12]["more"], false);
    for reply in &replies[13..15] {
        assert_eq!(reply["columns"], json!(["v.id", "v.score"]));
        assert_eq!(reply["rows"], json!([]));
        assert_eq!(reply["more"], false);
    }
}

#[test]
fn cancel_rolls_back_uncommitted_data_and_discards_pages() {
    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"execute","query":"CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))"}
{"id":3,"op":"begin"}
{"id":4,"op":"execute","query":"CREATE (:V {id:1}),(:V {id:2})"}
{"id":5,"op":"execute","query":"MATCH (n:V) RETURN n.id","pageSize":1}
{"id":6,"op":"cancel"}
{"id":7,"op":"fetch"}
{"id":8,"op":"execute","query":"MATCH (n:V) RETURN n.id"}
{"id":9,"op":"close"}
{"id":10,"op":"close"}"#);
    assert_eq!(replies[4]["more"], true);
    assert_eq!(replies[5]["inTransaction"], false);
    assert_eq!(replies[6]["ok"], false);
    assert_eq!(replies[7]["rows"], json!([]));
    assert_eq!(replies[9]["ok"], true);
}

#[test]
fn malformed_requests_do_not_change_database_state() {
    let replies = run(r#"{"id":1,"op":"execute","query":"RETURN 1"}
invalid
{"id":2,"op":"open","path":":memory:"}
{"id":3,"op":"begin","readOnly":"no"}
{"id":4,"op":"begin","readonly":true}
{"id":5,"op":"execute","query":"RETURN 2","handle":1}
{"id":6,"op":"execute","query":"RETURN 1","pageSize":0}
{"id":7,"op":"execute","query":"RETURN 1","pageSize":null}
{"id":"last","op":"execute","query":"RETURN $a","params":{"a":null}}"#);
    assert_eq!(replies[1]["id"], Value::Null);
    for i in [0, 1, 3, 4, 5, 6, 7] {
        assert_eq!(replies[i]["stage"], "protocol");
    }
    assert_eq!(replies[8]["id"], "last");
    assert_eq!(replies[8]["inTransaction"], false);
    assert_eq!(replies[8]["rows"], json!([[null]]));
}

#[test]
fn overflow_discards_exactly_one_frame_and_recovers() {
    let input = format!(
        "{}\n{{\"id\":1,\"op\":\"close\"}}\n",
        "a".repeat(MAX_LINE + 1024)
    );
    let replies = run(&input);
    assert!(replies[0]["id"].is_null());
    assert_eq!(replies[0]["stage"], "protocol");
    assert_eq!(replies[1]["ok"], true);
}

#[test]
fn encoded_budget_counts_escapes_in_the_whole_result() {
    let output = Output {
        columns: vec!["x".into()],
        rows: vec![
            vec![json!(1)],
            vec![Value::String("\0".repeat(MAX_RESULT / 6))],
        ],
    };
    assert_eq!(bounded(output).unwrap_err().stage, "budget");
}

#[test]
fn read_only_open_preserves_file_and_refuses_creation() {
    let path = std::env::temp_dir().join(format!(
        "pavo-ro-{}-{}.pavo",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let input = |requests: Vec<Value>| {
        requests
            .iter()
            .map(|v| format!("{v}\n"))
            .collect::<String>()
    };
    let open = json!({"id":1,"op":"open","path":path,"existing":true,"readOnly":true});
    let replies = run(&input(vec![open.clone()]));
    assert_eq!(replies[0]["stage"], "storage");
    assert!(!path.exists());
    drop(Database::open(&path).unwrap());
    let bytes = std::fs::read(&path).unwrap();
    let replies = run(&input(vec![
        open,
        json!({"id":2,"op":"execute","query":"CALL pavo.stats() RETURN *"}),
        json!({"id":3,"op":"execute","query":"CREATE NODE TABLE N(id INT64 PRIMARY KEY)"}),
    ]));
    assert_eq!(replies[1]["rows"], json!([[0, 0, 0, 0]]));
    assert_eq!(replies[2]["stage"], "transaction");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn ordinary_only_rejects_ledger_without_retaining_connection() {
    let path = std::env::temp_dir().join(format!(
        "pavo-guard-{}-{}.pavo",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let input = |requests: Vec<Value>| {
        requests
            .iter()
            .map(|v| format!("{v}\n"))
            .collect::<String>()
    };
    let missing = run(&input(vec![
        json!({"id":1,"op":"open","path":path,"ordinaryOnly":true}),
    ]));
    assert_eq!(missing[0]["stage"], "protocol");
    assert!(!path.exists());
    let open = json!({"id":1,"op":"open","path":path,"ordinaryOnly":true,"readOnly":true});
    drop(Database::open(&path).unwrap());
    assert_eq!(run(&input(vec![open.clone()]))[0]["ok"], true);
    Database::open_existing(&path)
        .unwrap()
        .session()
        .execute(
            "CREATE NODE TABLE PavoKnowledgeCommit(seq INT64 PRIMARY KEY)",
            Params::new(),
        )
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let out = run(&input(vec![
        open,
        json!({"id":2,"op":"execute","query":"CALL pavo.stats() RETURN *"}),
        json!({"id":3,"op":"execute","query":"MATCH (n) RETURN n"}),
        json!({"id":4,"op":"open","path":path,"readOnly":true}),
        json!({"id":5,"op":"execute","query":"CALL show_tables() RETURN *"}),
    ]));
    assert_eq!(out[0]["stage"], "forbidden");
    assert_eq!(out[1]["stage"], "protocol");
    assert_eq!(out[2]["stage"], "protocol");
    assert_eq!(out[4]["rows"][0][1], "PavoKnowledgeCommit");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn missing_parameter_policy_is_scoped_to_an_open_session() {
    let replies = run(
        r#"{"id":1,"op":"open","path":":memory:","missingParametersAsNull":true}
{"id":2,"op":"prepare","query":"RETURN $x AS x"}
{"id":3,"op":"execute","handle":1}
{"id":4,"op":"execute","handle":1,"params":{"x":17}}
{"id":5,"op":"close"}
{"id":6,"op":"open","path":":memory:"}
{"id":7,"op":"execute","query":"RETURN $x AS x"}"#,
    );
    assert_eq!(replies[2]["rows"], json!([[null]]));
    assert_eq!(replies[3]["rows"], json!([[17]]));
    assert_eq!(replies[6]["stage"], "bind");
}

#[test]
fn cached_syntax_rebinds_against_each_snapshot_and_parameter_set() {
    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"execute","query":"MATCH (v:V) RETURN v.id"}
{"id":3,"op":"execute","query":"CREATE NODE TABLE V(id INT64 PRIMARY KEY)"}
{"id":4,"op":"execute","query":"MATCH (v:V) RETURN v.id"}
{"id":5,"op":"execute","query":"CREATE (:V {id:$id})","params":{"id":1}}
{"id":6,"op":"execute","query":"CREATE (:V {id:$id})"}
{"id":7,"op":"execute","query":"CREATE (:V {id:$id})","params":{"id":1}}
{"id":8,"op":"execute","query":"CREATE (:V {id:$id})","params":{"id":2}}
{"id":9,"op":"begin","readOnly":true}
{"id":10,"op":"execute","query":"CREATE (:V {id:$id})","params":{"id":3}}
{"id":11,"op":"rollback"}
{"id":12,"op":"execute","query":"MATCH (v:V) RETURN v.id"}
{"id":13,"op":"cacheStats"}"#);
    assert_eq!(replies[1]["stage"], "bind");
    assert_eq!(replies[3]["rows"], json!([]));
    assert_eq!(replies[4]["ok"], true);
    assert_eq!(replies[5]["stage"], "bind");
    assert_eq!(replies[6]["ok"], false);
    assert_eq!(replies[7]["inTransaction"], false);
    assert_eq!(replies[9]["stage"], "transaction");
    assert_eq!(replies[10]["inTransaction"], false);
    let rows = replies[11]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&json!([1])) && rows.contains(&json!([2])));
    assert_eq!(
        replies[12]["columns"],
        json!([
            "enabled",
            "entries",
            "sourceBytes",
            "hits",
            "misses",
            "bypasses",
            "evictions",
            "preparedHandles",
            "preparedBytes"
        ])
    );
    let stats = &replies[12]["rows"][0];
    assert_eq!(stats[1], 3);
    assert_eq!(stats[3], 6);
    assert_eq!(stats[4], 3);
}

#[test]
fn lru_refreshes_hits_and_does_not_evict_on_parse_error() {
    let session = Database::memory().session();
    let mut cache = Cache::new(true);
    for i in 0..cache::MAX_ENTRIES {
        cache.plan(&session, format!("RETURN {i}")).unwrap();
    }
    let first = cache.plan(&session, "RETURN 0".into()).unwrap();
    assert!(cache.plan(&session, "RETURN (".into()).is_err());
    assert_eq!(cache.stats(0, 0).rows[0][6], 0);
    cache
        .plan(&session, format!("RETURN {}", cache::MAX_ENTRIES))
        .unwrap();
    assert!(Arc::ptr_eq(
        &first,
        &cache.plan(&session, "RETURN 0".into()).unwrap()
    ));
    cache.plan(&session, "RETURN 1".into()).unwrap();
    let stats = cache.stats(0, 0);
    assert_eq!(stats.rows[0][1], cache::MAX_ENTRIES);
    assert_eq!(stats.rows[0][3], 2);
    assert_eq!(stats.rows[0][4], cache::MAX_ENTRIES + 3);
    assert_eq!(stats.rows[0][6], 2);
}

#[test]
fn text_limits_and_opt_out_bypass_without_rejecting_valid_queries() {
    let mut session = Database::memory().session();
    let mut cache = Cache::new(true);
    let capacity = cache::MAX_BYTES / cache::MAX_TEXT;
    for i in 0..=capacity {
        let mut text = format!("RETURN '树{i}'");
        text.push_str(&" ".repeat(cache::MAX_TEXT - text.len()));
        cache.plan(&session, text).unwrap();
    }
    let mut text = "RETURN '树'".to_owned();
    text.push_str(&" ".repeat(cache::MAX_TEXT + 1 - text.len()));
    let plan = cache.plan(&session, text).unwrap();
    assert_eq!(
        session.run(&plan, Params::new()).unwrap().rows,
        vec![vec![json!("树")]]
    );
    let stats = cache.stats(0, 0);
    assert_eq!(stats.rows[0][1], capacity);
    assert_eq!(stats.rows[0][2], cache::MAX_BYTES);
    assert_eq!(stats.rows[0][5], 1);
    assert_eq!(stats.rows[0][6], 1);

    let replies = run(
        r#"{"id":1,"op":"open","path":":memory:","cacheQueries":false}
{"id":2,"op":"execute","query":"RETURN 1"}
{"id":3,"op":"execute","query":"RETURN 1"}
{"id":4,"op":"cacheStats"}
{"id":5,"op":"close"}
{"id":6,"op":"open","path":":memory:"}
{"id":7,"op":"cacheStats"}"#,
    );
    assert_eq!(replies[2]["rows"], json!([[1]]));
    assert_eq!(replies[3]["rows"], json!([[false, 0, 0, 0, 0, 2, 0, 0, 0]]));
    assert_eq!(replies[6]["rows"], json!([[true, 0, 0, 0, 0, 0, 0, 0, 0]]));
}

#[test]
fn closing_handles_respects_pending_pages_and_is_independent_of_cache_clear() {
    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"prepare","query":"UNWIND [1,2] AS n RETURN n"}
{"id":3,"op":"execute","handle":1,"pageSize":1}
{"id":4,"op":"closePrepared","handle":1}
{"id":5,"op":"cacheStats"}
{"id":6,"op":"fetch"}
{"id":7,"op":"closePrepared","handle":1}
{"id":8,"op":"closePrepared","handle":1}
{"id":9,"op":"execute","handle":1}
{"id":10,"op":"prepare","query":"RETURN 1"}
{"id":11,"op":"execute","query":"RETURN 1"}
{"id":12,"op":"execute","query":"RETURN 1"}
{"id":13,"op":"clearCache"}
{"id":14,"op":"execute","handle":2}
{"id":15,"op":"cacheStats"}"#);
    assert_eq!(replies[2]["more"], true);
    for i in [3, 4, 7, 8] {
        assert_eq!(replies[i]["stage"], "protocol");
    }
    assert_eq!(replies[5]["rows"], json!([[2]]));
    assert_eq!(replies[6]["ok"], true);
    assert_eq!(replies[9]["handle"], 2);
    assert_eq!(replies[13]["rows"], json!([[1]]));
    assert_eq!(replies[14]["rows"], json!([[true, 0, 0, 1, 1, 0, 0, 1, 8]]));
}

#[test]
fn closing_returns_capacity_and_prepare_errors_require_rollback() {
    let mut conn = Connection::open(":memory:".into(), false, false, true, None).unwrap();
    let mut last = 0;
    let prepare = || Command::Prepare {
        query: "RETURN '树'".into(),
    };
    for _ in 0..MAX_PLANS {
        conn.dispatch(prepare(), &mut last).unwrap();
    }
    conn.dispatch(Command::Begin { read_only: false }, &mut last)
        .unwrap();
    assert_eq!(
        conn.dispatch(prepare(), &mut last).err().unwrap().stage,
        "budget"
    );
    assert!(conn.dispatch(Command::Commit {}, &mut last).is_err());
    conn.dispatch(Command::Rollback {}, &mut last).unwrap();
    conn.dispatch(Command::ClosePrepared { handle: 1 }, &mut last)
        .unwrap();
    assert_eq!(conn.prepared_bytes, (MAX_PLANS - 1) * "RETURN '树'".len());
    let page = conn.dispatch(prepare(), &mut last).unwrap();
    assert_eq!(page.handle, Some(MAX_PLANS as u64 + 1));

    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"execute","query":"CREATE NODE TABLE V(id INT64 PRIMARY KEY)"}
{"id":3,"op":"begin"}
{"id":4,"op":"execute","query":"CREATE (:V {id:1})"}
{"id":5,"op":"prepare","query":"RETURN ("}
{"id":6,"op":"commit"}
{"id":7,"op":"rollback"}
{"id":8,"op":"execute","query":"MATCH (v:V) RETURN v.id"}
{"id":9,"op":"prepare","query":"RETURN 1"}"#);
    assert_eq!(replies[3]["ok"], true);
    assert_eq!(replies[4]["ok"], false);
    assert_eq!(replies[5]["stage"], "transaction");
    assert_eq!(replies[6]["inTransaction"], false);
    assert_eq!(replies[7]["rows"], json!([]));
    assert_eq!(replies[8]["handle"], 1);
}

#[test]
fn cache_hit_over_result_budget_rolls_back_every_page_before_commit() {
    let write = "UNWIND $ids AS x CREATE (:V {id:x}) RETURN $data AS payload";
    let lines = [
        json!({"id":1,"op":"open","path":":memory:"}),
        json!({"id":2,"op":"execute","query":"CREATE NODE TABLE V(id INT64 PRIMARY KEY)"}),
        json!({"id":3,"op":"execute","query":write,"params":{"ids":[1],"data":"ok"}}),
        json!({"id":4,"op":"execute","query":write,"params":{"ids":[2,3,4,5,6,7],"data":"\0".repeat(500_000)},"pageSize":1}),
        json!({"id":5,"op":"execute","query":"MATCH (v:V) RETURN v.id"}),
        json!({"id":6,"op":"cacheStats"}),
    ];
    let replies = run(&lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n"));
    assert_eq!(replies[2]["rows"], json!([["ok"]]));
    assert_eq!(replies[3]["stage"], "budget");
    assert_eq!(replies[4]["rows"], json!([[1]]));
    assert_eq!(replies[4]["inTransaction"], false);
    assert_eq!(replies[5]["rows"][0][3], 1);
}

#[test]
fn duplicate_parameters_do_not_execute_or_close_the_transaction() {
    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"begin"}
{"id":3,"op":"execute","query":"RETURN $x","params":{"x":1,"\u0078":2}}
{"id":4,"op":"execute","query":"RETURN $x","params":{"x":[{"a":1,"a":2}]}}
{"id":5,"op":"execute","query":"RETURN $x","params":{"x":2}}
{"id":6,"op":"commit"}"#);
    for i in [2, 3] {
        assert_eq!(replies[i]["stage"], "protocol");
        assert!(replies[i]["id"].is_null());
    }
    assert_eq!(replies[4]["rows"], json!([[2]]));
    assert_eq!(replies[4]["inTransaction"], true);
    assert_eq!(replies[5]["ok"], true);
}

#[test]
fn duplicate_fields_and_trailing_objects_cannot_change_transaction_state() {
    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"begin","readOnly":true,"readOnly":false}
{"id":3,"op":"begin"}
{"id":4,"op":"rollback","\u006fp":"commit"}
{"id":5,"op":"commit"} {"id":6,"op":"commit"}
{"id":7,"op":"execute","query":"RETURN 1"}
{"id":8,"op":"rollback"}"#);
    for i in [1, 3, 4] {
        assert_eq!(replies[i]["stage"], "protocol");
        assert!(replies[i]["id"].is_null());
    }
    assert_eq!(replies[2]["ok"], true);
    assert_eq!(replies[5]["inTransaction"], true);
    assert_eq!(replies[6]["inTransaction"], false);
}

#[test]
fn failed_explicit_statement_releases_writer_before_rollback_acknowledgement() {
    let db = Database::memory();
    let mut observer = db.session();
    observer
        .execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())
        .unwrap();
    let mut conn = Connection::open(":memory:".into(), false, false, true, None).unwrap();
    conn.session = db.session();
    let mut last = 0;
    let prepare = Command::Prepare {
        query: "CREATE (:V {id:$id})".into(),
    };
    let handle = conn.dispatch(prepare, &mut last).unwrap().handle.unwrap();
    let create = |id| Command::Execute {
        query: None,
        handle: Some(handle),
        params: Params::from_iter([("id".to_owned(), json!(id))]),
        page_size: None,
    };
    for failure in [
        Command::Prepare {
            query: "RETURN (".into(),
        },
        create(1),
    ] {
        conn.dispatch(Command::Begin { read_only: false }, &mut last)
            .unwrap();
        conn.dispatch(create(1), &mut last).unwrap();
        assert!(observer.begin(false).is_err());
        assert!(conn.dispatch(failure, &mut last).is_err());
        assert!(conn.session.in_transaction());
        assert!(conn.pending.is_none());
        assert!(conn.dispatch(Command::Commit {}, &mut last).is_err());
        // Recovery must not depend on the failed client sending another frame.
        observer.begin(false).unwrap();
        let rows = observer
            .execute("MATCH (n:V) RETURN n.id", Params::new())
            .unwrap()
            .rows;
        assert!(rows.is_empty());
        observer.rollback().unwrap();
        conn.dispatch(Command::Rollback {}, &mut last).unwrap();
    }
    conn.dispatch(create(1), &mut last).unwrap();
    assert!(!conn.session.in_transaction());
}

#[test]
fn partial_cursor_releases_delivered_capacity_and_moves_the_final_page() {
    let mut cursor = Cursor {
        columns: vec!["x".to_owned()],
        rows: (0..8192).map(|i| vec![json!(i)]).collect(),
        size: 7168,
    };
    let original = cursor.rows.capacity();
    let first = cursor.page();
    assert!(first.more);
    assert_eq!(first.rows.len(), 7168);
    assert_eq!(first.rows.last().unwrap()[0], 7167);
    assert!(cursor.rows.capacity() < original);
    let last = cursor.page();
    assert!(!last.more);
    assert_eq!(last.columns, first.columns);
    assert_eq!(last.rows[0][0], 7168);
    assert_eq!(last.rows.len(), 1024);
    assert_eq!(cursor.rows.capacity(), 0);
    assert!(cursor.columns.is_empty());
}

#[test]
fn close_releases_all_plans_while_a_prepared_page_is_still_pending() {
    let mut runner = Runner::default();
    let mut id = Value::Null;
    let requests = [
        r#"{"id":1,"op":"open","path":":memory:"}"#,
        r#"{"id":2,"op":"prepare","query":"UNWIND $xs AS x RETURN x"}"#,
        r#"{"id":3,"op":"execute","query":"RETURN 1"}"#,
        r#"{"id":4,"op":"begin"}"#,
        r#"{"id":5,"op":"execute","handle":1,"params":{"xs":[1,2]},"pageSize":1}"#,
    ];
    for req in requests {
        runner.request(req.as_bytes(), &mut id).unwrap();
    }
    let conn = runner.connection.as_mut().unwrap();
    assert!(conn.pending.is_some());
    let prepared = Arc::downgrade(&conn.plans[&1].plan);
    let cached = Arc::downgrade(&conn.cache.plan(&conn.session, "RETURN 1".into()).unwrap());
    assert!(cached.upgrade().is_some());
    runner.dispatch(Command::Close {}).unwrap();
    assert!(runner.connection.is_none());
    assert!(prepared.upgrade().is_none());
    assert!(cached.upgrade().is_none());
}

#[test]
fn memory_sentinel_never_opens_a_file() {
    for (existing, read_only) in [(true, false), (false, true), (true, true)] {
        let error = Connection::open(":memory:".into(), existing, read_only, true, None)
            .err()
            .unwrap();
        assert_eq!(error.stage, "storage");
        assert_eq!(error.message, "existing regular file required");
    }
}

#[test]
fn file_size_policy_rejects_non_integer_and_memory_overrides() {
    let replies = run(
        r#"{"id":1,"op":"open","path":":memory:","maxGraphBytes":128}
{"id":2,"op":"open","path":":memory:","maxGraphBytes":-1}
{"id":3,"op":"open","path":":memory:","maxGraphBytes":"512"}
{"id":4,"op":"open","path":":memory:"}"#,
    );
    for reply in &replies[..3] {
        assert_eq!(reply["ok"], false);
    }
    assert_eq!(replies[3]["ok"], true);
}

#[test]
fn oversized_json_integers_do_not_round_into_equal_floats() {
    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"execute","query":"RETURN $xs[0]=$xs[1]","params":{"xs":[18446744073709551616,18446744073709551617]}}
{"id":3,"op":"execute","query":"RETURN $xs[0]=$xs[1]","params":{"xs":[-9223372036854775810,-9223372036854775809]}}
{"id":4,"op":"execute","query":"RETURN $x","params":{"x":9223372036854775808}}
{"id":18446744073709551615,"op":"execute","query":"RETURN $x","params":{"x":"18446744073709551616"}}
{"id":6,"op":"execute","query":"RETURN $x","params":{"x":18446744073709551616.0}}"#);
    for i in [1, 2] {
        assert_eq!(replies[i]["id"], i + 1);
        assert_eq!(replies[i]["stage"], "protocol");
    }
    assert_eq!(replies[3]["stage"], "bind");
    assert_eq!(replies[4]["id"], u64::MAX);
    assert_eq!(replies[4]["rows"], json!([["18446744073709551616"]]));
    assert_eq!(replies[5]["ok"], true);
}

#[test]
fn integer_protocol_errors_preserve_transactions_but_bind_errors_abort_writes() {
    let replies = run(r#"{"id":1,"op":"open","path":":memory:"}
{"id":2,"op":"execute","query":"CREATE NODE TABLE V(id INT64 PRIMARY KEY)"}
{"id":3,"op":"begin"}
{"id":4,"op":"execute","query":"CREATE (:V {id:1})"}
{"id":5,"op":"execute","query":"RETURN 1","params":{"unused":-9223372036854775809}}
{"id":6,"op":"execute","query":"RETURN 1","params":{"unused":9223372036854775808}}
{"id":7,"op":"commit"}
{"id":8,"op":"begin"}
{"id":9,"op":"execute","query":"CREATE (:V {id:2})"}
{"id":10,"op":"execute","query":"RETURN $v","params":{"v":[9223372036854775808]}}
{"id":11,"op":"commit"}
{"id":12,"op":"rollback"}
{"id":13,"op":"execute","query":"MATCH (v:V) RETURN v.id"}"#);
    assert_eq!(replies[4]["stage"], "protocol");
    assert_eq!(replies[5]["inTransaction"], true);
    for i in [0, 1, 2, 3, 5, 6, 7, 8, 11] {
        assert_eq!(replies[i]["ok"], true, "reply {}", i + 1);
    }
    assert_eq!(replies[9]["stage"], "bind");
    assert_eq!(replies[10]["stage"], "transaction");
    assert_eq!(replies[12]["rows"], json!([[1]]));
}
