//! The narrow storage writer is available without a direct storage dependency.
use pavodb::{Budget, Database, Params, PointSnapshot, PointWriter, Result, StoreOptions, json};
mod support;

fn score(snapshot: &PointSnapshot<'_>) -> Result<i64> {
    let row = snapshot
        .get_by_primary_key("V", &json!(7), &Budget::default())?
        .unwrap();
    Ok(row["score"].as_i64().unwrap())
}

#[test]
fn writer_preserves_live_snapshot_and_full_open_independence() -> Result<()> {
    let temp = support::Temp::new();
    let file = temp.0.join("point.pavo");
    {
        let mut s = Database::create_new(&file)?.session();
        s.execute(
            "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64)",
            Params::new(),
        )?;
        s.execute("CREATE (:V {id:7, score:101})", Params::new())?;
    }
    let b = Budget::default();
    let opt = StoreOptions::default().with_max_open_records(0);
    assert!(Database::open_existing_with_options(&file, opt).is_err());
    {
        let writer = PointWriter::open_with_options(&file, opt, &b)?;
        let old = writer.snapshot()?;
        assert_eq!(score(&old)?, 101);
        assert!(Database::open_read_only(&file).is_err());
        assert_eq!(
            writer
                .set_i64("V", &json!(7), "score", 102, &b)?
                .changed_records,
            1
        );
        assert_eq!(
            writer
                .set_i64("V", &json!(7), "score", 1000, &b)
                .unwrap_err()
                .stage,
            "unsupported"
        );
        assert_eq!(score(&old)?, 101);
        assert_eq!(score(&writer.snapshot()?)?, 102);
    }
    let mut reopened = Database::open_read_only(&file)?.session();
    assert_eq!(
        reopened
            .execute("MATCH (v:V {id:7}) RETURN v.score", Params::new())?
            .rows,
        [[json!(102)]]
    );
    Ok(())
}
