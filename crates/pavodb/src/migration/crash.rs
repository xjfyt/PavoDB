//! Exercise the exact no-replace publication point. Only the child test
//! thread arms the exit. Production builds do not include these hooks.
use super::*;
use std::{cell::Cell, fs, process::Command};
#[path = "../../tests/support/mod.rs"]
mod support;

thread_local! {
    static PHASE: Cell<Option<bool>>=const {Cell::new(None)};
}
pub(super) fn boundary(published: bool) {
    if PHASE.get() == Some(published) {
        std::process::exit(if published { 73 } else { 72 });
    }
}

#[test]
fn process_exit_at_publication_never_exposes_an_unverified_migration() -> Result<()> {
    const DIR: &str = "PAVO_MIGRATION_CRASH_FIXTURE";
    const AFTER: &str = "PAVO_MIGRATION_CRASH_AFTER";
    let b = Budget::default();
    if let Some(dir) = std::env::var_os(DIR) {
        let root = PathBuf::from(dir);
        let old = Database::open_read_only(root.join("original.pavo"))?;
        let change = TableChange {
            source: "Old".into(),
            ddl: "CREATE NODE TABLE New(key INT64 PRIMARY KEY, title STRING)".into(),
            columns: BTreeMap::from([("key".into(), ColumnSource::Field("id".into()))]),
        };
        let plan = old.plan_migration(&[change], &[], &b)?;
        let after = std::env::var_os(AFTER).as_deref() == Some(std::ffi::OsStr::new("yes"));
        PHASE.set(Some(after));
        plan.publish_copy(
            &old,
            root.join(if after { "after" } else { "before" }),
            false,
            &b,
        )?;
        panic!("expected process termination");
    }

    let tmp = support::Temp::new();
    let old = tmp.0.join("original.pavo");
    {
        let mut s = Database::create_new(&old)?.session();
        s.execute(
            "CREATE NODE TABLE Old(id STRING PRIMARY KEY, title STRING)",
            Params::new(),
        )?;
        s.execute("CREATE (:Old {id:'42',title:'旧名'})", Params::new())?;
    }
    RecordReader::replace_property_indexes(&old, StoreOptions::default(), &[("Old", "title")], &b)?;
    let before = fs::read(&old).unwrap();
    for (phase, id, exit) in [("before", "no", 72), ("after", "yes", 73)] {
        let status=Command::new(std::env::current_exe().unwrap()).arg("--exact")
            .arg("migration::crash::process_exit_at_publication_never_exposes_an_unverified_migration")
            .env(DIR,&tmp.0).env(AFTER,id).status().unwrap();
        assert_eq!(status.code(), Some(exit));
        assert_eq!(fs::read(&old).unwrap(), before);
        let final_path = tmp.0.join(phase).join("graph.pavo");
        assert_eq!(final_path.exists(), phase == "after");
        assert!(tmp.0.join(phase).join("candidate.tmp").is_file());
        if phase == "after" {
            let reader = RecordReader::open(&final_path)?;
            reader.verify_indexes(&b)?;
            assert_eq!(
                reader.property_indexes().collect::<Vec<_>>(),
                [("New", "title", 1, 1)]
            );
            let result = Database::open_read_only(&final_path)?
                .session()
                .execute("MATCH (n:New {key:42}) RETURN n.title", Params::new())?;
            assert_eq!(result.rows, [[json!("旧名")]]);
        }
        let result = Database::open_read_only(&old)?
            .session()
            .execute("MATCH (n:Old {id:'42'}) RETURN n.title", Params::new())?;
        assert_eq!(result.rows, [[json!("旧名")]]);
    }
    Ok(())
}
