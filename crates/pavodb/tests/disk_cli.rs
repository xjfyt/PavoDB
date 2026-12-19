use pavodb::{Database, Params, Result, Value, json};
use std::{fs, path::Path, process::Command};

mod support;
use support::Temp;

const COUNT: &str = "MATCH (n:V) RETURN count(*) AS total";
const FILTER: &str = "MATCH (n:V) WHERE n.id = $k RETURN n.name AS name LIMIT 1";

fn invoke(path: &Path, args: &[&str], success: bool) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_pavo"))
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        output.status.success(),
        success,
        "{args:?}: {stdout} {stderr}"
    );
    if success {
        stdout
    } else {
        assert!(
            stdout.is_empty() && !stderr.is_empty(),
            "{args:?}: {stdout} {stderr}"
        );
        stderr
    }
}

#[test]
fn disk_query_formats_parameters_and_rejections() -> Result<()> {
    let dir = Temp::new();
    let db = dir.0.join("示例 query.pavo");
    {
        let mut session = Database::create_new(&db)?.session();
        session.execute(
            "CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING)",
            Params::new(),
        )?;
        session.execute("CREATE (:V {id:1}),(:V {id:2,name:'图,谱'})", Params::new())?;
    }
    let before = fs::read(&db).unwrap();
    let args = ["--params", r#"{"k":2}"#, "--execute", FILTER];
    let disk = invoke(&db, &[&["--disk-query"][..], &args].concat(), true);
    assert_eq!(
        disk,
        invoke(&db, &[&["--read-only"][..], &args].concat(), true)
    );
    assert_eq!(
        disk.parse::<Value>().unwrap(),
        json!({"columns":["name"],"rows":[["图,谱"]]})
    );
    let params = dir.0.join("params.json");
    fs::write(&params, args[1]).unwrap();
    let csv = invoke(
        &db,
        &[
            "--disk-query",
            "--params-file",
            params.to_str().unwrap(),
            "--format",
            "csv",
            "--query-bytes",
            "1048576",
            "-c",
            FILTER,
        ],
        true,
    );
    assert_eq!(csv, "name\r\n\"图,谱\"\r\n");
    let count = invoke(
        &db,
        &["--disk-query", "--existing", "--read-only", "-c", COUNT],
        true,
    );
    assert_eq!(
        count.parse::<Value>().unwrap(),
        json!({"columns":["total"],"rows":[[2]]})
    );
    for query in [
        ":stats",
        ":begin",
        "CREATE (:V {id:3})",
        FILTER,
        "MATCH (n:V) RETURN n.name; CREATE (:V {id:3})",
    ] {
        invoke(&db, &["--disk-query", "-c", query], false);
    }
    assert!(
        invoke(
            &db,
            &["--disk-query", "--query-bytes", "1", "-c", COUNT],
            false
        )
        .contains("budget")
    );
    invoke(
        &db,
        &["--disk-query", "--max-graph-bytes", "1", "-c", COUNT],
        false,
    );
    // An option in place of the destination must not create that directory.
    for option in ["--disk-query", "--query-bytes"] {
        let output = Command::new(env!("CARGO_BIN_EXE_pavo"))
            .current_dir(&dir.0)
            .arg("--copy")
            .arg(&db)
            .arg(option)
            .output()
            .unwrap();
        assert!(!output.status.success() && !dir.0.join(option).exists());
    }
    assert_eq!(before, fs::read(&db).unwrap());
    Ok(())
}

#[test]
fn disk_query_never_creates_a_file_or_runs_scripts() {
    let dir = Temp::new();
    let db = dir.0.join("missing.pavo");
    let backup = dir.0.join("backup");
    let check = |args: &[&str]| {
        let args = [&["--disk-query"][..], args].concat();
        invoke(&db, &args, false)
    };
    check(&["-c", COUNT]);
    assert!(check(&[]).contains("-c"));
    assert!(check(&["--script"]).contains("-c"));
    for mode in ["--atomic", "--create"] {
        assert!(check(&[mode, "-c", COUNT]).contains(mode));
    }
    for bytes in ["0", "-1", "x"] {
        assert!(check(&["--query-bytes", bytes, "-c", COUNT]).contains("--query-bytes"));
    }
    assert!(
        check(&["--query-bytes", "2", "--query-bytes", "2", "-c", COUNT]).contains("--query-bytes")
    );
    invoke(&db, &["--query-bytes", "100", "-c", COUNT], false);
    invoke(Path::new(":memory:"), &["--disk-query", "-c", COUNT], false);
    let copy = Command::new(env!("CARGO_BIN_EXE_pavo"))
        .args(["--disk-query", "--copy"])
        .arg(&db)
        .arg(&backup)
        .output()
        .unwrap();
    assert!(!copy.status.success());
    assert!(String::from_utf8_lossy(&copy.stderr).contains("--copy"));
    assert!(!db.exists() && !backup.exists());
}
