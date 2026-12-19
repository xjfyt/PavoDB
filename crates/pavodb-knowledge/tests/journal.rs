mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;
use common::*;
use pavodb_knowledge::*;

fn key(key: Key) -> SourceKey {
    SourceKey {
        dataset: "1".into(),
        system: "crm".into(),
        kind: "user".into(),
        key,
    }
}
fn entity(id: &str, revision: u64, keys: Vec<SourceKey>) -> Identity {
    Identity {
        id: id.into(),
        revision,
        aliases: keys.into_iter().collect(),
    }
}

#[test]
fn typed_aliases_and_retired_external_ids_are_not_physical_ids() -> Result<()> {
    let mut k = Knowledge::memory("identities")?;
    let b = Budget::default();
    let int = key(Key::Integer(1));
    let text = key(Key::Text("1".into()));
    let chinese = key(Key::Text("张三".into()));
    let mut alias = chinese.clone();
    alias.system = "payroll".into();
    let mut first = Batch::new("a", 10);
    first.identities = vec![
        entity("x", 1, vec![int.clone(), chinese.clone()]),
        entity("y", 1, vec![text.clone()]),
        entity("z", 1, vec![alias.clone()]),
    ];
    let receipt = k.append(first.clone(), &b)?;
    assert!(receipt.written);
    assert!(!k.append(first, &b)?.written);
    assert_eq!(k.resolve(&text, 10).unwrap().id, "y");
    assert_eq!(k.resolve(&int, 10), k.resolve(&chinese, 10));
    assert_eq!(k.resolve(&alias, 10).unwrap().id, "z");
    let mut transfer = Batch::new("b", 20);
    transfer.identities = vec![entity("new", 1, vec![int.clone()])];
    assert!(k.append(transfer.clone(), &b).is_err());
    assert_eq!(k.head(), &receipt.checkpoint);
    transfer.identities.push(entity("x", 2, vec![]));
    k.append(transfer, &b)?;
    assert_eq!(k.resolve(&int, 19).unwrap().id, "x");
    assert_eq!(k.resolve(&int, 20).unwrap().id, "new");
    let mut reuse = Batch::new("c", 21);
    reuse.identities.push(entity("x", 3, vec![chinese]));
    assert!(k.append(reuse, &b).is_err());
    let mut rename = Batch::new("d", 22);
    rename
        .identities
        .push(entity("new", 2, vec![key(Key::Integer(2))]));
    k.append(rename, &b)?;
    assert!(k.resolve(&int, 22).is_none());
    Ok(())
}

#[test]
fn bitemporal_correction_withdrawal_and_current_grants() -> Result<()> {
    let mut k = Knowledge::memory("evidence")?;
    let b = Budget::default();
    k.append(sample(), &b)?;
    let mut reimport = sample();
    reimport.id = "recheck".into();
    reimport.recorded_at = 15;
    assert!(!k.append(reimport.clone(), &b)?.written);
    let mut correction = Batch::new("correct", 30);
    let mut a = sample().revisions.remove(0);
    a.revision = 2;
    a.body.as_mut().unwrap().assertions[0].valid.end = Some(20);
    correction.revisions.push(a);
    k.append(correction, &b)?;
    for (user, valid, known, count) in [
        ("guest", 20, 9, 0),
        ("guest", 20, 19, 1),
        ("guest", 19, 30, 1),
        ("guest", 20, 30, 0),
        ("staff", 20, 30, 1),
        ("staff", 20, 20, 2),
    ] {
        assert_eq!(k.evidence(&view(user, valid, known), &b)?.len(), count);
    }
    let mut change = Batch::new("withdraw", 40);
    change.revisions.push(Revision {
        origin: origin("B"),
        revision: 2,
        body: None,
    });
    change.access.push(grant("A", 2, false));
    k.append(change, &b)?;
    assert!(k.evidence(&view("staff", 20, 40), &b)?.is_empty());
    assert!(k.evidence(&view("guest", 20, 19), &b)?.is_empty());
    assert_eq!(k.evidence(&view("staff", 20, 19), &b)?.len(), 2);
    assert!(!k.append(sample(), &b)?.written);
    reimport.recorded_at = 42;
    reimport.revisions.clear();
    assert!(k.append(reimport, &b).is_err());
    assert_eq!(k.head().seq, 3);
    Ok(())
}

#[test]
fn stable_event_keys_keep_separate_roles_for_identical_participants() -> Result<()> {
    let mut k = Knowledge::memory("attendance")?;
    let mut batch = Batch::new("meeting", 1);
    let mut doc = revision("minutes", 1, vec![]);
    let body = doc.body.as_mut().unwrap();
    for event in ["E1", "E2"] {
        for (role, user) in [("speaker", "A"), ("audience", "B")] {
            let mut a = assertion(&format!("{event}-{role}"), fact(event, role, user));
            a.valid = Interval {
                start: Some(10),
                end: Some(20),
            };
            a.qualifiers.insert("role".into(), role.into());
            body.assertions.push(a);
        }
    }
    batch.revisions.push(doc);
    batch.access.push(grant("minutes", 1, true));
    k.append(batch, &Budget::default())?;
    let rows = k.evidence(&view("guest", 10, 10), &Budget::default())?;
    assert_eq!(rows.len(), 4);
    assert_ne!(
        rows[0].assertion.fact.subject,
        rows[2].assertion.fact.subject
    );
    Ok(())
}

#[test]
fn validated_backup_replay_duplicates_and_gaps() -> Result<()> {
    let tmp = support::Temp::new();
    let path = tmp.0.join("原件.pavo");
    let b = Budget::default();
    let mut k = Knowledge::create_new(&path, "ledger")?;
    k.append(sample(), &b)?;
    let backup = k.copy_to(tmp.0.join("snapshot"))?;
    for rev in 2..=4 {
        let mut next = Batch::new(format!("access-{rev}"), 10 * rev as i64);
        next.access.push(grant("A", rev, rev % 2 == 1));
        k.append(next, &b)?;
    }
    let mut replica = Knowledge::open_existing(backup, &b)?;
    let delta = k.changes(replica.head(), 3)?;
    assert_eq!(delta.len(), 3);
    assert_eq!(replica.replay(&delta[1], &b).unwrap_err().stage, "gap");
    for commit in delta {
        assert!(replica.replay(commit, &b)?.written);
        assert!(!replica.replay(commit, &b)?.written);
    }
    let mut altered = delta[0].clone();
    altered.batch.recorded_at += 1;
    assert!(replica.replay(&altered, &b).is_err());
    let fork = Knowledge::memory("other")?;
    assert!(k.changes(fork.head(), 1).is_err());
    assert!(k.changes(k.head(), 0).is_err());
    assert_eq!(k.head(), replica.head());
    drop(k);
    let check = Knowledge::open_read_only(&path, &b)?;
    let query = view("staff", 20, 10);
    assert_eq!(replica.evidence(&query, &b)?, check.evidence(&query, &b)?);
    drop(check);
    // Even a syntactically valid file with the tail removed must fail verification.
    pavodb::Database::open_existing(&path)?.session().execute(
        "MATCH (n:PavoKnowledgeCommit {seq:4}) DELETE n",
        Default::default(),
    )?;
    assert!(Knowledge::open_read_only(path, &b).is_err());
    Ok(())
}

#[test]
fn no_partial_effects_for_bad_batch_or_budget() -> Result<()> {
    let mut k = Knowledge::memory("bad")?;
    let mut broken = sample();
    broken
        .identities
        .push(entity("first", 1, vec![key(Key::Integer(4))]));
    broken.revisions[1].body.as_mut().unwrap().vector = vec![f64::NAN];
    assert!(k.append(broken, &Budget::default()).is_err());
    assert!(k.resolve(&key(Key::Integer(4)), 10).is_none());
    let mut invalid = sample();
    invalid.revisions[0].body.as_mut().unwrap().assertions[0].valid = Interval {
        start: Some(8),
        end: Some(8),
    };
    assert!(k.append(invalid, &Budget::default()).is_err());
    assert!(k.append(sample(), &Budget::new(1, 1)).is_err());
    let cancel = Budget::default();
    cancel.cancel();
    assert_eq!(k.append(sample(), &cancel).unwrap_err().stage, "cancelled");
    assert_eq!(k.head().seq, 0);
    let mut private = sample();
    private.access.clear();
    k.append(private, &Budget::default())?;
    assert!(
        k.evidence(&view("staff", 10, 10), &Budget::default())?
            .is_empty()
    );
    assert!(
        serde_json::from_str::<Revision>(
            r#"{"origin":{"dataset":"x","system":"s","document":"d"},"revision":2}"#
        )
        .is_err()
    );
    Ok(())
}
