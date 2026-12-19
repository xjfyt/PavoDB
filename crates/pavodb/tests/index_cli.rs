mod support;

use pavodb::{Database, Params, Result, Value, json};
use std::{fs, path::Path, process::Command};

fn invoke(db: &Path, mode: &str, args: &[&str], good: bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_pavo"))
        .args(["--indexes", mode])
        .arg(db)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.success(), good, "{mode} {args:?}: {out:?}");
    if good {
        assert_eq!(
            String::from_utf8(out.stdout)
                .unwrap()
                .parse::<Value>()
                .unwrap(),
            json!({"ok":true, "operation":mode})
        );
    } else {
        assert!(out.stdout.is_empty() && !out.stderr.is_empty());
    }
}

#[test]
fn closed_file_maintenance_is_explicit_and_recoverable() -> Result<()> {
    let dir = support::Temp::new();
    let db = dir.0.join("核对 indexes.pavo");
    invoke(&db, "rebuild", &[], false);
    assert!(!db.exists());
    let mut s = Database::create_new(&db)?.session();
    s.execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())?;
    s.execute("UNWIND range(1,10) AS i CREATE (:V {id:i})", Params::new())?;
    invoke(&db, "rebuild", &[], false);
    drop(s);
    let bytes = fs::read(&db).unwrap();
    invoke(&db, "bad", &[], false);
    invoke(&db, "verify", &[], true);
    invoke(&db, "verify", &["--query-bytes", "1"], false);
    for flags in [
        &["--create"][..],
        &["--read-only"],
        &["-c", "MATCH (v) RETURN v"],
        &["--query-bytes", "0"],
        &["--query-bytes", "1", "--query-bytes", "2"],
    ] {
        invoke(&db, "rebuild", flags, false);
    }
    assert_eq!(fs::read(&db).unwrap(), bytes);
    invoke(&db, "rebuild", &["--query-bytes", "70"], false);
    invoke(&db, "verify", &[], true);
    invoke(&db, "rebuild", &[], true);
    invoke(&db, "verify", &[], true);
    Ok(())
}

#[test]
fn property_set_is_explicit_and_statistics_are_bound_to_the_snapshot() -> Result<()> {
    let dir = support::Temp::new();
    let db = dir.0.join("增量.pavo");
    let mut s = Database::create_new(&db)?.session();
    s.execute(
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING, score INT64)",
        Params::new(),
    )?;
    s.execute(
        "CREATE (:V {id:1,name:'甲',score:5}),(:V {id:2,score:5}),(:V {id:3,name:'乙'})",
        Params::new(),
    )?;
    drop(s);
    let stats = || {
        let out = Command::new(env!("CARGO_BIN_EXE_pavo"))
            .args(["--records", "info"])
            .arg(&db)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout)
            .unwrap()
            .parse::<Value>()
            .unwrap()["propertyIndexes"]
            .take()
    };
    assert_eq!(stats(), json!([]));
    let both = ["--property", "V", "name", "--property", "V", "score"];
    invoke(&db, "verify", &both, false);
    invoke(&db, "rebuild", &both, true);
    let expected = json!([
        {"table":"V","field":"name","nonNull":2,"distinct":2},
        {"table":"V","field":"score","nonNull":2,"distinct":1},
    ]);
    assert_eq!(stats(), expected);
    invoke(&db, "rebuild", &[], true);
    for flags in [
        &["--property"][..],
        &["--property", "V"],
        &["--property", "V", "id"],
        &["--property", "V", "name", "--clear-properties"],
        &["--clear-properties", "--property", "V", "name"],
        &["--clear-properties", "--clear-properties"],
    ] {
        invoke(&db, "rebuild", flags, false);
    }
    assert_eq!(stats(), expected);
    invoke(&db, "rebuild", &both[..3], true);
    assert_eq!(stats(), json!([expected[0]]));
    invoke(&db, "rebuild", &["--clear-properties"], true);
    assert_eq!(stats(), json!([]));
    invoke(&db, "verify", &[], true);
    Ok(())
}
