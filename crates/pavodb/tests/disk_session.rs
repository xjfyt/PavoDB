mod support;

use pavodb::{Database, Params, Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use support::Temp;

const CLI: &str = env!("CARGO_BIN_EXE_pavo");
const QUERY: &str = "MATCH (n:V {id:$id}) RETURN n.score AS score";

fn fixture(dir: &Temp) -> std::path::PathBuf {
    let db = dir.0.join("图🦚.pavo");
    let mut s = Database::create_new(&db).unwrap().session();
    for q in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY,score INT64)",
        "CREATE (:V {id:1,score:10}),(:V {id:2,score:20}),(:V {id:3,score:9223372036854775807})",
    ] {
        s.execute(q, Params::new()).unwrap();
    }
    db
}

fn run(db: &Path, write: bool, lines: &str) -> Vec<Value> {
    run_flags(db, if write { &["--write"] } else { &[] }, lines)
}

fn run_flags(db: &Path, flags: &[&str], lines: &str) -> Vec<Value> {
    let mut cmd = Command::new(CLI);
    cmd.arg("--disk-session").arg(db).args(flags);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|s| s.parse().unwrap())
        .collect()
}

fn frames(values: &[Value]) -> String {
    values.iter().map(|v| format!("{v}\n")).collect()
}

fn point(id: i64, pinned: bool) -> Value {
    json!({"op":"query","query":QUERY,"params":{"id":id},"pinned":pinned})
}

fn write() -> Value {
    json!({"op":"set","label":"V","field":"score","updates":[{"key":1,"value":11},{"key":2,"value":22}]})
}

#[test]
fn audited_pin_survives_batch_and_reopen() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let info = json!({"op":"info"});
    let next = json!({"op":"next"});
    let result = run(
        &db,
        true,
        &frames(&[
            info.clone(),
            json!({"op":"pin"}),
            write(),
            write(),
            info,
            point(1, true),
            next.clone(),
            point(2, false),
            next.clone(),
            json!({"op":"unpin"}),
            point(2, true),
        ]),
    );
    assert_eq!(result.len(), 11);
    assert_eq!(result[0]["audits"], 1);
    assert_eq!(result[0]["writable"], true);
    assert_eq!(result[0]["nodes"], 3);
    assert_eq!(result[0]["revision"], 0);
    assert_eq!(result[0]["pinnedRevision"], Value::Null);
    assert_eq!(result[2]["changed"], 2);
    assert_eq!(result[3]["changed"], 0);
    assert_eq!(result[4]["revision"], 1);
    assert_eq!(result[4]["audits"], 1);
    assert_eq!(result[4]["pinnedRevision"], 0);
    assert_eq!(
        result[5],
        json!({"type":"batch","columns":["score"],"rows":[[10]]})
    );
    assert_eq!(result[6], json!({"type":"done","revision":0}));
    assert_eq!(result[7]["rows"], json!([[22]]));
    assert_eq!(result[8]["revision"], 1);
    assert_eq!(result[10]["code"], "protocol");

    let result = run(
        &db,
        false,
        &frames(&[
            write(),
            point(1, false),
            next.clone(),
            point(3, false),
            next,
        ]),
    );
    assert_eq!(result[0]["code"], "transaction");
    assert_eq!(result[1]["rows"], json!([[11]]));
    assert_eq!(result[2]["revision"], 0);
    assert_eq!(result[3]["rows"], json!([[i64::MAX]]));
}

#[test]
fn writer_eof_releases_a_pinned_snapshot_without_an_extra_frame() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let replies = run(&db, true, &frames(&[json!({"op":"pin"}), write()]));
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0], json!({"type":"done","revision":0}));
    assert_eq!(replies[1]["type"], "done");
    assert_eq!(replies[1]["changed"], 2);
    assert_eq!(replies[1]["revision"], 1);

    let read = run(
        &db,
        false,
        &frames(&[
            json!({"op":"query","query":"MATCH (n:V) RETURN n.id, n.score"}),
            json!({"op":"next"}),
        ]),
    );
    assert_eq!(read.len(), 2);
    assert_eq!(read[0]["rows"], json!([[1, 11], [2, 22], [3, i64::MAX]]));
    assert_eq!(read[1], json!({"type":"done","revision":0}));
}

#[test]
fn rejected_first_batch_does_not_populate_the_cache_for_any_operation() {
    let dir = Temp::new();
    let db = fixture(&dir);
    for op in ["explain", "query", "profile"] {
        let mut request = point(1, false);
        request["op"] = json!(op);
        let result = run_flags(
            &db,
            &["--statement-cache"],
            &frames(&[
                request.clone(),
                json!({"op":"cancel"}),
                request.clone(),
                json!({"op":"info"}),
                json!({"op":"info"}),
                request,
                json!({"op":"next"}),
                json!({"op":"info"}),
            ]),
        );
        assert_eq!(result[1]["code"], "cancelled");
        assert_eq!(result[3]["code"], "protocol");
        assert_eq!(result[4]["statementCache"]["entries"], 0);
        assert_eq!(result[4]["statementCache"]["skipped"], 0);
        assert_eq!(result[7]["statementCache"]["entries"], 1);
        assert_eq!(result[7]["statementCache"]["misses"], 3);
        assert_eq!(result[7]["statementCache"]["hits"], 0);
    }
}

#[test]
fn opt_in_statement_cache_shares_syntax_across_ops_and_revisions_only() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let info = json!({"op":"info"});
    let next = json!({"op":"next"});
    let plain = run(&db, false, &frames(std::slice::from_ref(&info)));
    assert!(plain[0].get("statementCache").is_none());
    let mut profile = point(1, false);
    profile["op"] = json!("profile");
    let mut explain = point(2, false);
    explain["op"] = json!("explain");
    let result = run_flags(
        &db,
        &["--statement-cache", "--write", "--profile-open"],
        &frames(&[
            info.clone(),
            json!({"op":"pin"}),
            point(1, false),
            next.clone(),
            write(),
            point(2, true),
            next.clone(),
            profile,
            next.clone(),
            explain,
            next.clone(),
            json!({"op":"query","query":QUERY}),
            point(2, false),
            json!({"op":"cancel"}),
            point(2, false),
            next,
            info,
        ]),
    );
    assert_eq!(result.len(), 17);
    assert!(result[0]["openAudit"].is_object());
    assert_eq!(
        result[0]["statementCache"],
        json!({
            "maxEntries":16,"maxBytes":1048576,"entries":0,"bytes":0,
            "hits":0,"misses":0,"evictions":0,"skipped":0
        })
    );
    assert_eq!(result[2]["rows"], json!([[10]]));
    assert_eq!(result[5]["rows"], json!([[20]]));
    assert_eq!(result[6]["revision"], 0);
    assert_eq!(result[7]["rows"], json!([[11]]));
    assert_eq!(result[8]["revision"], 1);
    assert_eq!(result[8]["profile"]["complete"], true);
    assert_eq!(result[9]["rows"][0][0], "PrimaryKeySeek");
    assert_eq!(result[11]["code"], "bind");
    assert_eq!(result[13]["code"], "cancelled");
    assert_eq!(result[14]["rows"], json!([[22]]));
    let end = &result[16]["statementCache"];
    assert_eq!(end["entries"], 1);
    assert_eq!(end["misses"], 1);
    assert_eq!(end["hits"], 6);
    assert!(end["bytes"].as_u64().unwrap() > QUERY.len() as u64);
    assert_eq!(end.as_object().unwrap().len(), 8);
    let reopened = run_flags(&db, &["--statement-cache"], "{\"op\":\"info\"}\n");
    assert_eq!(reopened[0]["statementCache"], result[0]["statementCache"]);
    let invalid = Command::new(CLI)
        .arg("--disk-session")
        .arg(&db)
        .args(["--statement-cache", "--statement-cache"])
        .output()
        .unwrap();
    assert!(!invalid.status.success());
}

#[test]
fn discard_cancelled_batches_and_reset_each_budget() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let mut small = point(1, false);
    small["steps"] = json!(0);
    let mut invalid = write();
    invalid["updates"][1]["key"] = json!(99);
    let mut plan = point(1, false);
    plan["op"] = json!("explain");
    let result = run(
        &db,
        true,
        &frames(&[
            invalid,
            json!({"op":"query","query":QUERY}),
            small,
            json!({"op":"query","query":"MATCH (n:V) RETURN n.id","batchRows":1}),
            json!({"op":"next"}),
            json!({"op":"cancel"}),
            plan,
            json!({"op":"next"}),
            point(1, false),
            json!({"op":"next"}),
        ]),
    );
    assert_eq!(result.len(), 10);
    assert_eq!(result[0]["type"], "error");
    assert_eq!(result[1]["code"], "bind");
    assert_eq!(result[2]["code"], "budget");
    assert_eq!(result[3]["rows"], json!([[1]]));
    assert_eq!(result[4]["rows"], json!([[2]]));
    assert_eq!(result[5]["code"], "cancelled");
    assert_eq!(
        result[6]["columns"],
        json!(["operator", "detail", "estimatedReads"])
    );
    assert_eq!(result[8]["rows"], json!([[10]]));
    assert_eq!(result[9]["revision"], 0);
}

#[test]
fn duplicated_command_update_parameter_and_ack_are_rejected_before_use() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let result = run(
        &db,
        true,
        r#"{"op":"info","\u006fp":"set","label":"V","field":"score","updates":[{"key":1,"value":22}]}
{"op":"set","label":"V","field":"score","updates":[{"key":1,"value":22},{"key":2,"\u0076alue":1,"value":42}]}
{"op":"query","query":"MATCH (n:V) RETURN n.id","params":{"x":[{"a":1,"a":2}]}}
{"op":"profile","query":"MATCH (n:V) RETURN n.id"}
{"op":"cancel","op":"next"}
{"op":"info"}
{"op":"query","query":"MATCH (n:V) RETURN n.score"}
{"op":"next"}
"#,
    );
    assert_eq!(result.len(), 8);
    for i in [0, 1, 2, 4] {
        assert_eq!(result[i]["code"], "protocol");
    }
    assert_eq!(result[3]["type"], "batch");
    assert_eq!(result[4]["profile"]["complete"], false);
    assert_eq!(result[5]["revision"], 0);
    assert_eq!(result[6]["rows"], json!([[10], [20], [i64::MAX]]));
    assert_eq!(result[7]["type"], "done");
}

#[test]
fn malformed_input_never_reinterpreted_as_a_write() {
    let dir = Temp::new();
    let db = fixture(&dir);
    let mut script = " ".repeat(1 << 20);
    script.push_str(&frames(&[
        write(),
        point(1, false),
        write(),
        json!({"op":"info"}),
    ]));
    script.push_str(&write().to_string());
    let result = run(&db, true, &script);
    assert_eq!(result.len(), 5);
    assert_eq!(result[0]["code"], "protocol");
    assert_eq!(result[1]["type"], "batch");
    assert_eq!(result[2]["code"], "protocol");
    assert_eq!(result[3]["revision"], 0);
    assert_eq!(result[4]["code"], "protocol");
    let result = run(
        &db,
        false,
        &frames(&[point(1, false), json!({"op":"next"})]),
    );
    assert_eq!(result[0]["rows"], json!([[10]]));
}

#[test]
fn version_and_open_validation() {
    let dir = Temp::new();
    let db = dir.0.join("missing");
    let version = Command::new(CLI).arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        concat!("pavo ", env!("CARGO_PKG_VERSION"))
    );
    for flags in [
        vec!["--write"],
        vec!["--write", "--write"],
        vec!["--create"],
    ] {
        let out = Command::new(CLI)
            .arg("--disk-session")
            .arg(&db)
            .args(flags)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!db.exists());
    }
}
