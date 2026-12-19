use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

fn call(req: Value, ok: bool) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pavo-knowledge"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(req.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.success(), ok, "{value}");
    assert_eq!(value["ok"], ok);
    value
}
#[test]
fn strict_offline_parse() {
    let input = json!({"op":"parse","format":"ttl","text":"<a> <p> \"中文\" .","base":"https://example.org/"});
    let result = call(input.clone(), true);
    assert_eq!(
        result["result"]["nquads"],
        "<https://example.org/a> <https://example.org/p> \"中文\" .\n"
    );
    let mut bad = input;
    bad["unknown"] = true.into();
    assert_eq!(call(bad, false)["stage"], "request");
    assert_eq!(
        call(
            json!({"op":"parse","format":"nt","text":"<a> <p> <b> ."}),
            false
        )["stage"],
        "rdf"
    );
}
#[test]
fn import_and_replicate_in_separate_processes() {
    let dir = std::env::temp_dir().join(format!(
        "pavo-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    let a = dir.join("甲.pavo");
    let b = dir.join("乙.pavo");
    let start = call(json!({"op":"create","path":a,"stream":"book"}), true);
    call(json!({"op":"create","path":b,"stream":"book"}), true);
    let origin = json!({"dataset":"词表","system":"local","document":"doc"});
    let mut q = json!({"op":"import","id":"v1","recordedAt":17,"path":a,"origin":origin,"revision":1,"format":"nt","text":"<urn:a> <urn:b> \"值\" .","access":{"origin":origin,"revision":1,"audience":"public"}});
    q["access"]["origin"]["document"] = "other".into();
    call(q.clone(), false);
    q["access"]["origin"] = origin;
    assert_eq!(call(q.clone(), true)["result"]["written"], true);
    assert_eq!(call(q, true)["result"]["written"], false);
    let changes = call(
        json!({"op":"changes","after":start["result"],"limit":1,"path":a}),
        true,
    );
    call(
        json!({"op":"replay","change":changes["result"][0],"path":b}),
        true,
    );
    let mut req = json!({"op":"export","path":b,"format":"nq","view":{"knownAt":17,"validAt":17,"principal":"guest"}});
    assert_eq!(call(req.clone(), true)["result"]["text"], Value::Null);
    req["acceptProjection"] = true.into();
    assert_eq!(
        call(req, true)["result"]["text"],
        "<urn:a> <urn:b> \"值\" .\n"
    );
    for f in [a, b] {
        std::fs::remove_file(f).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}
