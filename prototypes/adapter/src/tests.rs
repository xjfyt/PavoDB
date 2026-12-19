use super::*;

fn memory() -> Runner {
    let mut runner = Runner::default();
    runner
        .request(&json!({"id":1,"op":"open","path":":memory:"}))
        .unwrap();
    runner
}

fn run(r: &mut Runner, query: &str) -> Json {
    r.request(&json!({"id":1,"op":"execute","query":query}))
        .unwrap()
}

#[test]
fn native_constraints_and_parallel_relationships() {
    let mut r = memory();
    run(&mut r, "CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))");
    run(&mut r, "CREATE REL TABLE E(FROM V TO V)");
    run(&mut r, "CREATE (:V {id:1}), (:V {id:2})");
    let duplicate = r.reply(json!({"id":2,"op":"execute","query":"CREATE (:V {id:1})"}));
    assert_eq!(duplicate["stage"], "constraint", "{duplicate}");
    run(
        &mut r,
        "MATCH (a:V {id:1}),(b:V {id:2}) CREATE (a)-[:E]->(b),(a)-[:E]->(b)",
    );
    let result = run(&mut r, "MATCH (a:V)-[e:E]->(b:V) RETURN a.id, b.id");
    assert_eq!(result["rows"], json!([[1, 2], [1, 2]]));
}

#[test]
fn parameters_page_cancel_and_rollback() {
    let mut r = memory();
    let handle =
        r.reply(json!({"id":1,"op":"prepare","query":"UNWIND $xs AS x RETURN x ORDER BY x"}));
    let page=r.reply(json!({"id":2,"op":"execute","handle":handle["handle"],"params":{"xs":[3,1,2]},"pageSize":1}));
    assert_eq!(page["rows"], json!([[1]]), "{page}");
    assert_eq!(r.reply(json!({"id":3,"op":"fetch"}))["rows"], json!([[2]]));
    r.request(&json!({"id":4,"op":"cancel"})).unwrap();
    assert!(r.request(&json!({"id":5,"op":"fetch"})).is_err());
    r.request(&json!({"id":6,"op":"begin"})).unwrap();
    run(&mut r, "CREATE (:V {id:3})");
    r.request(&json!({"id":7,"op":"rollback"})).unwrap();
    assert_eq!(
        run(&mut r, "MATCH (v:V) RETURN count(v)")["rows"],
        json!([[0]])
    );
}

#[test]
fn refuses_read_only_write_and_unknown_files() {
    let mut r = memory();
    r.request(&json!({"id":1,"op":"begin","readOnly":true}))
        .unwrap();
    let err = r.reply(json!({"id":2,"op":"execute","query":"CREATE (:V)"}));
    assert_eq!(err["stage"], "transaction", "{err}");
    assert!(
        r.request(&json!({"id":3,"op":"execute","query":"CREATE (:V)"}))
            .is_err()
    );
    r.request(&json!({"id":4,"op":"rollback"})).unwrap();
    assert_eq!(
        run(&mut r, "MATCH (v:V) RETURN count(v)")["rows"],
        json!([[0]])
    );
    let original = std::env::current_exe().unwrap();
    assert!(store::open(original.to_str().unwrap()).is_err());
}

#[test]
fn reopen_committed_graph() {
    let path = std::env::temp_dir().join(format!(
        "pavo-relate-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let open = json!({"id":1,"op":"open","path":path});
    let mut r = Runner::default();
    r.request(&open).unwrap();
    run(&mut r, "CREATE (:V {id:11})");
    r.request(&json!({"id":2,"op":"close"})).unwrap();
    r.request(&open).unwrap();
    assert_eq!(
        run(&mut r, "MATCH (v:V) RETURN v.id")["rows"],
        json!([[11]])
    );
    drop(r);
    std::fs::remove_dir_all(path).unwrap();
}
