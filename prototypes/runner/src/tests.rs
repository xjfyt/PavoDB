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
