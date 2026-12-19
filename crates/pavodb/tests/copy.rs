use pavodb::{Database, Params, Result, json};
#[test]
fn verified_copy_preserves_ids_and_never_overwrites() -> Result<()> {
    let db = Database::memory();
    let mut s = db.session();
    s.execute("CREATE NODE TABLE N(id INT64 PRIMARY KEY)", Params::new())?;
    s.execute("CREATE (:N {id:7}), (:N {id:8})", Params::new())?;
    s.execute("MATCH (n:N {id:7}) DELETE n", Params::new())?;
    s.begin(false)?;
    s.execute("CREATE (:N {id:9})", Params::new())?;
    let output = std::env::temp_dir().join(format!(
        "pavo-copy-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let path = db.copy_to(&output)?;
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
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(output).unwrap();
    Ok(())
}
