mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;
use common::*;
use pavodb::{Database, Params};
use pavodb_knowledge::*;

#[test]
fn reopen_many_sources_in_one_bounded_pass_then_change_access() -> Result<()> {
    let tmp = support::Temp::new();
    let mut original = Knowledge::memory("sequence")?;
    for batch in 0..128_i64 {
        let mut next = Batch::new(format!("page-{batch}"), batch);
        for item in 0..8 {
            let doc = format!("document-{batch:03}-{item}");
            next.revisions
                .push(revision(&doc, 1, vec![fact(&doc, "issued", "license")]));
            next.access.push(grant(&doc, 1, item % 2 == 0));
        }
        original.append(next, &Budget::default())?;
    }
    let dir = tmp.0.join("copy");
    let path = original.copy_to(dir)?;
    let guest = view("guest", 1000, 1000);
    let staff = view("staff", 1000, 1000);
    let budget = Budget::new(2_000_000, 8 << 20);
    let mut reopened = Knowledge::open_existing(&path, &budget)?;
    reopened.require_head(original.head())?;
    assert_eq!(reopened.evidence(&guest, &Budget::default())?.len(), 512);
    assert_eq!(reopened.evidence(&staff, &Budget::default())?.len(), 1024);

    let mut update = Batch::new("grants", 128);
    // Same-revision grants in a mixed batch must keep the previous position.
    update.access.push(grant("document-000-0", 1, true));
    update.access.push(grant("document-127-0", 2, false));
    assert_eq!(
        reopened
            .append(update.clone(), &Budget::new(2_000_000, 1024))
            .unwrap_err()
            .stage,
        "budget"
    );
    reopened.require_head(original.head())?;
    assert!(reopened.append(update.clone(), &Budget::default())?.written);
    assert!(original.append(update, &Budget::default())?.written);
    drop(reopened);
    let restored = Knowledge::open_read_only(&path, &Budget::new(2_000_000, 8 << 20))?;
    assert_eq!(restored.evidence(&guest, &Budget::default())?.len(), 511);
    for scope in [&guest, &staff] {
        assert_eq!(
            restored.evidence(scope, &Budget::default())?,
            original.evidence(scope, &Budget::default())?
        );
    }
    Ok(())
}

#[test]
fn corrupt_head_body_schema_and_reordered_event_are_rejected_without_edits() -> Result<()> {
    let tmp = support::Temp::new();
    let mut k = Knowledge::memory("integrity")?;
    k.append(sample(), &Budget::default())?;
    let mut withdraw = Batch::new("other", 11);
    withdraw.revisions.push(Revision {
        origin: origin("B"),
        revision: 2,
        body: None,
    });
    k.append(withdraw, &Budget::default())?;
    for (i, bad) in [
        "MATCH (m:PavoKnowledgeMeta) SET m.format=2",
        "MATCH (m:PavoKnowledgeMeta) SET m.lastSeq=0",
        "MATCH (m:PavoKnowledgeMeta) SET m.digest='stale'",
        "MATCH (m:PavoKnowledgeMeta) DELETE m",
        "MATCH (c:PavoKnowledgeCommit {seq:1}) SET c.body='{}'",
        "MATCH (c:PavoKnowledgeCommit {seq:1}) SET c.digest='stale'",
        "MATCH (c:PavoKnowledgeCommit {seq:2}) SET c.event='different'",
        "MATCH (c:PavoKnowledgeCommit {seq:1}) DELETE c",
        "CREATE NODE TABLE Foreign(id INT64 PRIMARY KEY)",
    ]
    .iter()
    .enumerate()
    {
        let path = k.copy_to(tmp.0.join(i.to_string()))?;
        Database::open_existing(&path)?
            .session()
            .execute(bad, Params::new())?;
        let before = std::fs::read(&path).unwrap();
        assert!(
            Knowledge::open_read_only(&path, &Budget::default()).is_err(),
            "{bad}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(
            Knowledge::open_existing(&path, &Budget::default()).is_err(),
            "{bad}"
        );
    }
    let cancelled = Budget::default();
    cancelled.cancel();
    for read in [true, false] {
        let path = tmp.0.join("absent");
        let result = if read {
            Knowledge::open_read_only(&path, &cancelled)
        } else {
            Knowledge::open_existing(&path, &cancelled)
        };
        assert!(matches!(result,Err(e) if e.stage=="cancelled"));
        assert!(!path.exists());
    }
    Ok(())
}
