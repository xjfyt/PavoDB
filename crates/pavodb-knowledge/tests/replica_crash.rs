//! The worker is another instance of this integration test. Kill it after
//! sync but before acknowledging the event to the consumer's caller.
mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;
use common::*;
use pavodb_knowledge::*;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CHILD: &str = "PAVODB_SYNTHETIC_REPLICA_TEST";

#[test]
fn crash_after_durable_replay_recovers_without_external_cursor() -> Result<()> {
    let budget = Budget::default();
    if let Some(dir) = std::env::var_os(CHILD) {
        let root = PathBuf::from(dir);
        let source = Knowledge::open_read_only(root.join("source.pavo"), &budget)?;
        let mut replica = Knowledge::open_existing(root.join("replica.pavo"), &budget)?;
        assert_eq!(replica.catch_up(&source, 1, &budget)?, 1);
        std::fs::File::create_new(root.join("synced"))
            .unwrap()
            .write_all(b"2")
            .unwrap();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        panic!("worker must be killed before reply");
    }
    let dir = support::Temp::new();
    let original = dir.0.join("source.pavo");
    let restored = dir.0.join("replica.pavo");
    let saved = dir.0.join("index");
    let mut source = Knowledge::create_new(&original, "consumer")?;
    let mut replica = Knowledge::create_new(&restored, "consumer")?;
    let mut first = sample();
    first.revisions[0].body.as_mut().unwrap().text = "obsolete".into();
    source.append(first, &budget)?;
    replica.catch_up(&source, 1, &budget)?;
    let view = view("guest", 50, 50);
    let rules = RuleSet::rdfs();
    replica
        .build_index(&view, &rules, &budget)?
        .save_new(&replica, &view, &rules, &saved, &budget)?;
    let mut second = Batch::new("withdraw", 20);
    second.revisions.push(Revision {
        origin: origin("A"),
        revision: 2,
        body: None,
    });
    source.append(second, &budget)?;
    let mut third = Batch::new("replace", 30);
    third
        .revisions
        .push(revision("C", 1, vec![fact("supplier", "holds", "new")]));
    third.access.push(grant("C", 1, true));
    source.append(third, &budget)?;
    drop((source, replica));

    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("crash_after_durable_replay_recovers_without_external_cursor")
        .env(CHILD, &dir.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !dir.0.join("synced").is_file() && start.elapsed() < Duration::from_secs(40) {
        assert!(
            child.try_wait().unwrap().is_none(),
            "replica worker exited too early"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(dir.0.join("synced").is_file());
    let source = Knowledge::open_read_only(original, &budget)?;
    let mut replica = Knowledge::open_existing(restored, &budget)?;
    assert_eq!(replica.head().seq, 2);
    assert!(replica.require_head(source.head()).is_err());
    assert!(replica.open_index(&view, &rules, &saved, &budget).is_err());
    let query = Search {
        query: Some("obsolete".into()),
        top_k: 1,
        ..Default::default()
    };
    assert!(replica.search_exact(&view, &query, &budget)?.is_empty());
    let page = source.changes(source.origin_cursor(), 3)?;
    assert!(!replica.replay(&page[1], &budget)?.written);
    assert_eq!(replica.catch_up(&source, 8, &budget)?, 1);
    replica.require_head(source.head())?;
    assert_eq!(
        replica.evidence(&view, &budget)?,
        source.evidence(&view, &budget)?
    );
    assert_eq!(replica.catch_up(&source, 8, &budget)?, 0);
    Ok(())
}
