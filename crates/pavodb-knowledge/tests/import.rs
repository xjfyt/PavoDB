mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;
use common::*;
use pavodb::{ImportMode::*, ImportStatus::*, StoreOptions};
use pavodb_knowledge::*;

const SOURCE: &str = "供货商/🦚";
fn key(k: Key) -> SourceKey {
    SourceKey {
        dataset: "test".into(),
        system: "crm".into(),
        kind: "supplier".into(),
        key: k,
    }
}
fn event(n: u64) -> Batch {
    let mut e = Batch::new("sync", n as i64);
    if n == 1 {
        for (id, k) in [
            ("org", Key::Integer(1)),
            ("contract", Key::Text("1".into())),
        ] {
            e.identities.push(Identity {
                id: id.into(),
                revision: 1,
                aliases: [key(k)].into(),
            });
        }
    }
    let mut r = revision("A", n, vec![fact("org", "holds", &format!("v{n}"))]);
    r.body.as_mut().unwrap().text = "X".repeat(20000);
    e.revisions.push(r);
    e.access.push(grant("A", n, n != 2));
    e
}

#[test]
fn try_correct_revoke_replay_and_verify_aliases() -> Result<()> {
    let mut k = Knowledge::memory("test")?;
    let b = &Budget::default();
    let preview = k.import_batch(SOURCE, 1, event(1), Preview, b)?;
    assert_eq!(
        (preview.status, preview.inserted, preview.position),
        (Ready, 4, 0)
    );
    assert!(k.evidence(&view("anon", 1, 1), b)?.is_empty());
    let first = k.import_batch(SOURCE, 1, event(1), Commit, b)?;
    assert_eq!(
        (first.status, first.inserted, first.position),
        (Committed, 4, 1)
    );
    assert_eq!(k.resolve(&key(Key::Integer(1)), 1).unwrap().id, "org");
    assert_eq!(
        k.resolve(&key(Key::Text("1".into())), 1).unwrap().id,
        "contract"
    );
    let original = k.evidence(&view("anon", 1, 1), b)?;
    assert_eq!(original.len(), 1);
    assert!(original[0].batch.ends_with("/sync"));
    let change = k.import_batch(SOURCE, 2, event(2), Commit, b)?;
    assert_eq!(
        (change.status, change.updated, change.position),
        (Committed, 2, 2)
    );
    assert_eq!(k.import_position("供货商")?, 0);
    assert!(k.evidence(&view("anon", 1, 1), b)?.is_empty());
    assert_eq!(k.evidence(&view("staff", 1, 1), b)?, original);
    assert_eq!(
        k.evidence(&view("staff", 2, 2), b)?[0].assertion.fact,
        fact("org", "holds", "v2")
    );
    let mut mirror = Knowledge::memory("test")?;
    for c in k.changes(k.origin_cursor(), 100)? {
        assert!(mirror.replay(c, b)?.written);
    }
    assert_eq!(mirror.head(), k.head());
    let retry = mirror.import_batch(SOURCE, 1, event(1), Commit, b)?;
    assert_eq!((retry.status, retry.position), (Duplicate, 2));
    assert_eq!(
        mirror.evidence(&view("staff", 2, 2), b)?,
        k.evidence(&view("staff", 2, 2), b)?
    );
    Ok(())
}

#[test]
fn rejected_batches_do_not_advance_or_publish_partial_grants() -> Result<()> {
    let mut k = Knowledge::memory("test")?;
    let b = &Budget::default();
    let mut dup = event(1);
    dup.identities.push(dup.identities[0].clone());
    dup.access.push(dup.access[0].clone());
    let r = k.import_batch(SOURCE, 1, dup, Commit, b)?;
    assert_eq!(r.status, Rejected);
    assert_eq!(
        r.rejections
            .iter()
            .map(|e| (e.group, e.row))
            .collect::<Vec<_>>(),
        [("identity", Some(3)), ("access", Some(2))]
    );
    assert_eq!(k.import_position(SOURCE)?, 0);
    assert!(
        k.append(Batch::new("pavodb/import/v1/testing", 1), b)
            .is_err()
    );
    assert_eq!(
        k.import_batch(SOURCE, 1, event(1), Commit, b)?.status,
        Committed
    );
    let head = k.head().clone();
    let mut renamed = event(1);
    renamed.id = "other".into();
    let mut invalid = event(2);
    invalid.access[0] = grant("missing", 1, true);
    for (seq, e) in [
        (0, event(1)),
        (1, renamed),
        (1, event(2)),
        (2, event(1)),
        (2, invalid),
        (3, event(3)),
    ] {
        for mode in [Preview, Commit] {
            let r = k.import_batch(SOURCE, seq, e.clone(), mode, b)?;
            assert_eq!(r.status, Rejected);
            assert_eq!(r.position, 1);
            assert_eq!(k.head(), &head);
        }
    }
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        k.import_batch(SOURCE, 2, event(2), Commit, &cancelled)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    assert_eq!(k.evidence(&view("anon", 2, 2), b)?[0].revision, 1);
    assert_eq!(k.head(), &head);
    Ok(())
}

#[test]
fn recovery_after_capacity_failure_and_exit_per_batch() -> Result<()> {
    let b = &Budget::default();
    const CHILD: &str = "PAVODB_TEST_KNOWLEDGE_EXIT";
    if let Some(path) = std::env::var_os(CHILD) {
        let mut k = Knowledge::open_existing(path, b)?;
        let n = k.import_position(SOURCE)? + 1;
        assert_eq!(
            k.import_batch(SOURCE, n, event(n), Commit, b)?.status,
            Committed
        );
        std::process::exit(19);
    }
    let tmp = support::Temp::new();
    let path = tmp.0.join("来源.pavo");
    let mut head = Knowledge::create_new(&path, "events")?.head().clone();
    assert!(
        pavodb::Database::open_existing(&path)?
            .import_position(SOURCE)
            .is_err()
    );
    for n in 1..=3 {
        {
            let mut k =
                Knowledge::open_existing_with_options(&path, StoreOptions::new(n * 20000)?, b)?;
            assert_eq!(
                k.import_batch(SOURCE, n, event(n), Commit, b)
                    .unwrap_err()
                    .stage,
                "storage"
            );
            assert_eq!(k.head(), &head);
        }
        {
            let k = Knowledge::open_read_only(&path, b)?;
            assert_eq!(k.head(), &head);
            assert_eq!(k.import_position(SOURCE)?, n - 1);
        }
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "recovery_after_capacity_failure_and_exit_per_batch",
            ])
            .env(CHILD, &path)
            .output()
            .unwrap();
        assert_eq!(run.status.code(), Some(19), "{run:?}");
        let mut k = Knowledge::open_existing(&path, b)?;
        assert_eq!(
            k.import_batch(SOURCE, n, event(n), Commit, b)?.status,
            Duplicate
        );
        assert_eq!(k.import_position(SOURCE)?, n);
        let page = k.changes(&head, 2)?;
        assert_eq!(page.len(), 1);
        let mut expected = event(n);
        expected.id = page[0].batch.id.clone();
        assert_eq!(page[0].batch, expected);
        assert_eq!(k.evidence(&view("staff", 3, 3), b)?[0].revision, n);
        assert_eq!(k.evidence(&view("anon", 3, 3), b)?.is_empty(), n == 2);
        head = k.head().clone();
    }
    Ok(())
}
