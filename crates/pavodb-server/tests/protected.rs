//! Both entry points must reject even partially initialized knowledge ledgers.
use pavodb::{Database, Params, json};
use std::{
    fs,
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[test]
fn no_plain_service_on_a_protected_file() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("pavo-catalog-{}-{nonce}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let file = dir.join("data.pavo");
    let read = dir.join("read");
    let write = dir.join("write");
    let policy = dir.join("policy.json");
    let reader = format!("r{nonce:032x}");
    let writer = format!("w{nonce:032x}");
    fs::write(&read, &reader).unwrap();
    fs::write(&write, &writer).unwrap();
    for table in ["PavoKnowledgeMeta", "PavoKnowledgeCommit"] {
        Database::create_new(&file)
            .unwrap()
            .session()
            .execute(
                &format!("CREATE NODE TABLE {table}(id INT64 PRIMARY KEY)"),
                Params::new(),
            )
            .unwrap();
        for mode in ["read", "write"] {
            fs::write(
                &policy,
                json!({"version":1,"revision":1,"database":"pavotest","users":[
                    {"principal":"test","token":reader,"access":mode,"procedures":[]}
                ]})
                .to_string(),
            )
            .unwrap();
            for bolt in [false, true] {
                let mut cmd = Command::new(env!("CARGO_BIN_EXE_pavodb-server"));
                if bolt {
                    cmd.args(["bolt", "--policy"]).arg(&policy);
                } else {
                    cmd.arg("--read-token-file").arg(&read);
                    if mode == "write" {
                        cmd.arg("--write-token-file").arg(&write);
                    }
                }
                let mut child = cmd
                    .arg("--database")
                    .arg(&file)
                    .args(["--listen", "127.0.0.1:0"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let start = Instant::now();
                while child.try_wait().unwrap().is_none() {
                    if start.elapsed() > Duration::from_secs(10) {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("did not refuse protected catalog at startup");
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                let output = child.wait_with_output().unwrap();
                assert!(!output.status.success() && output.stdout.is_empty());
                let message = String::from_utf8_lossy(&output.stderr);
                assert!(
                    message.contains("dedicated or unrecognized catalog"),
                    "{message}"
                );
            }
        }
        fs::remove_file(&file).unwrap();
    }
    for path in [read, write, policy] {
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}
