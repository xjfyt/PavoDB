mod support;

use pavodb::{Budget, BulkNode, Database, Params, Result, json};
use support::Temp;

#[test]
fn oversized_record_does_not_publish_an_empty_backup() -> Result<()> {
    let tmp = Temp::new();
    let db = Database::memory();
    let mut s = db.session();
    s.execute(
        "CREATE NODE TABLE N(id INT64 PRIMARY KEY, payload STRING)",
        Params::new(),
    )?;
    // Each NUL occupies six bytes after JSON escaping, exceeding the v2
    // per-record limit only when the memory snapshot is persisted.
    let node = BulkNode {
        label: "N",
        properties: Params::from_iter([
            ("id".into(), json!(42)),
            ("payload".into(), json!("\0".repeat(1_400_000))),
        ]),
    };
    s.bulk_insert([node], [], &Budget::default())?;
    let output = tmp.0.join("backup");
    assert_eq!(db.copy_to(&output).unwrap_err().stage, "storage");
    assert!(!output.join("graph.pavo").try_exists().unwrap());
    assert_eq!(
        s.execute("MATCH (n:N) RETURN n.id", Params::new())?.rows,
        [[json!(42)]]
    );
    Ok(())
}

#[test]
fn verified_copy_preserves_ids_and_never_overwrites() -> Result<()> {
    let db = Database::memory();
    let mut s = db.session();
    s.execute("CREATE NODE TABLE N(id INT64 PRIMARY KEY)", Params::new())?;
    s.execute("CREATE (:N {id:7}), (:N {id:8})", Params::new())?;
    s.execute("MATCH (n:N {id:7}) DELETE n", Params::new())?;
    s.begin(false)?;
    s.execute("CREATE (:N {id:9})", Params::new())?;
    let tmp = Temp::new();
    let output = tmp.0.join("backup");
    let path = db.copy_to(&output)?;
    assert_eq!(path, output.join("graph.pavo"));
    assert_eq!(std::fs::read_dir(&output).unwrap().count(), 1);
    assert!(db.copy_to(&output).is_err());
    {
        let mut ro = Database::open_read_only(&path)?.session();
        assert_eq!(
            json!(
                ro.execute("MATCH (n:N) RETURN id(n),n.id", Params::new())?
                    .rows
            ),
            json!([[2, 8]])
        );
        assert!(ro.begin(false).is_err());
    }
    Ok(())
}
