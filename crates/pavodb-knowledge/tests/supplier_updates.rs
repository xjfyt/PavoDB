//! Consumer drill on independent copies. No user-accessible stale fallback.
mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;

use common::*;
use pavodb::{ImportMode, ImportStatus};
use pavodb_knowledge::*;
use std::fs;

const FEED: &str = "supplier/erp";
const JAN: i64 = 1_767_225_600_000_000;
const FEB: i64 = 1_769_904_000_000_000;
const MAR: i64 = 1_772_323_200_000_000;

fn certificate(version: u64, end: Option<i64>) -> Batch {
    let mut cert = revision("A", version, vec![fact("S", "holds", "certificate")]);
    let doc = cert.body.as_mut().unwrap();
    doc.assertions[0].valid = Interval {
        start: Some(JAN),
        end,
    };
    doc.text = "licensingrecords".into();
    doc.vector = vec![1., 0.];
    let mut batch = Batch::new(
        format!("certificate-{version}"),
        if version == 1 { JAN } else { MAR },
    );
    batch.revisions.push(cert);
    if version == 1 {
        batch.access.push(grant("A", 1, true));
    }
    batch
}

fn scope(principal: &str, valid: i64, known: i64) -> SearchScope {
    SearchScope {
        view: view(principal, valid, known),
        model: "certificate/v1".into(),
        rules: RuleSet::rdfs(),
    }
}

fn check_view(
    source: &Knowledge,
    scope: &SearchScope,
    cache: &mut RefreshIndex,
    expected: Option<u64>,
) -> Result<()> {
    let b = Budget::default();
    for q in [
        Search {
            query: Some("licensingrecords".into()),
            top_k: 1,
            ..Default::default()
        },
        Search {
            vector: Some(vec![1., 0.]),
            top_k: 1,
            ..Default::default()
        },
    ] {
        let hits = cache.search(source, scope, &q, &b)?;
        assert_eq!(hits, source.search_exact(&scope.view, &q, &b)?);
        assert_eq!(hits.len(), usize::from(expected.is_some()));
        if let Some(revision) = expected {
            assert_eq!(hits[0].origin, origin("A"));
            assert_eq!(hits[0].revision, revision);
        }
    }
    let inference = cache.inference(source, scope)?;
    let conclusion = inference.find(&fact("S", "eligible", "certificate"));
    assert_eq!(conclusion.is_some(), expected.is_some());
    if let Some(c) = conclusion {
        let support = &inference.proofs[c.proofs[0]].support;
        assert_eq!(support.len(), 2);
        assert!(support.iter().any(|&i| {
            let e = &inference.evidence[i];
            e.origin == origin("A") && Some(e.revision) == expected && e.assertion.locator == "p2#4"
        }));
    }
    Ok(())
}

fn build(source: &Knowledge, scope: &SearchScope) -> Result<RefreshIndex> {
    let mut cache = RefreshIndex::new(source, scope.clone())?;
    for _ in 0..4 {
        cache.advance(source, None, 1, &Budget::default())?;
    }
    Ok(cache)
}

#[test]
fn supplier_corrections_revocation_and_rollback() -> Result<()> {
    let tmp = support::Temp::new();
    let original = tmp.0.join("原始账本.pavo");
    let b = Budget::default();
    let mut seed = Knowledge::create_new(&original, "supplier")?;
    let mut rule = fact("holds", "predicate", "eligible");
    rule.predicate = "<http://www.w3.org/2000/01/rdf-schema#subPropertyOf>".into();
    let mut schema = Batch::new("schema", JAN);
    schema.revisions.push(revision("schema", 1, vec![rule]));
    schema.access.push(grant("schema", 1, true));
    seed.append(schema, &b)?;
    let working = seed.copy_to(tmp.0.join("演练副本"))?;
    drop(seed);
    let untouched = fs::read(&original).unwrap();
    let mut source = Knowledge::open_existing(&working, &b)?;

    let first = certificate(1, None);
    for (mode, status) in [
        (ImportMode::Preview, ImportStatus::Ready),
        (ImportMode::Commit, ImportStatus::Committed),
        (ImportMode::Commit, ImportStatus::Duplicate),
    ] {
        let report = source.import_batch(FEED, 1, first.clone(), mode, &b)?;
        assert_eq!(report.status, status);
        assert_eq!(
            source.import_position(FEED)?,
            u64::from(mode == ImportMode::Commit)
        );
    }
    let backup = source.copy_to(tmp.0.join("首批备份"))?;
    let baseline = fs::read(&backup).unwrap();
    let guest = scope("guest", FEB - 1, MAR);
    let mut cache = build(&source, &guest)?;
    check_view(&source, &guest, &mut cache, Some(1))?;

    let correction = certificate(2, Some(FEB));
    let mut revoke = Batch::new("revoke", MAR + 1);
    revoke.access.push(grant("A", 2, false));
    assert_eq!(
        source
            .import_batch(FEED, 3, revoke.clone(), ImportMode::Commit, &b)?
            .status,
        ImportStatus::Rejected
    );
    check_view(&source, &guest, &mut cache, Some(1))?;
    assert_eq!(
        source
            .import_batch(FEED, 2, correction, ImportMode::Commit, &b)?
            .status,
        ImportStatus::Committed
    );
    assert_eq!(cache.inference(&source, &guest).unwrap_err().stage, "stale");
    for _ in 0..4 {
        cache.advance(&source, None, 1, &b)?;
    }
    check_view(&source, &guest, &mut cache, Some(2))?;
    let expired = scope("guest", FEB, MAR);
    check_view(&source, &expired, &mut build(&source, &expired)?, None)?;
    assert_eq!(
        source
            .import_batch(FEED, 3, revoke.clone(), ImportMode::Commit, &b)?
            .status,
        ImportStatus::Committed
    );
    assert_eq!(cache.inference(&source, &guest).unwrap_err().stage, "stale");
    let latest = source.head().clone();
    drop(source);

    let source = Knowledge::open_read_only(&working, &b)?;
    source.require_head(&latest)?;
    // A pre-revocation backup must not serve as the authority. Keep the
    // backup intact and apply both changes to a disposable restore.
    let restore = tmp.0.join("回退.pavo");
    fs::copy(&backup, &restore).unwrap();
    let mut replica = Knowledge::open_existing(&restore, &b)?;
    assert_eq!(replica.import_position(FEED)?, 1);
    assert_eq!(cache.inference(&replica, &guest).unwrap_err().stage, "gap");
    let page = cache.advance(&source, Some(&mut replica), 1, &b)?;
    assert_eq!(page.replica_lag, Some(1));
    assert!(!page.ready);
    assert_eq!(replica.import_position(FEED)?, 2);
    drop(replica);

    let mut replica = Knowledge::open_existing(&restore, &b)?;
    let mut recovered = RefreshIndex::new(&source, guest.clone())?;
    for _ in 0..5 {
        recovered.advance(&source, Some(&mut replica), 1, &b)?;
    }
    replica.require_head(&latest)?;
    assert_eq!(replica.import_position(FEED)?, 3);
    assert_eq!(
        replica
            .import_batch(FEED, 3, revoke, ImportMode::Commit, &b)?
            .status,
        ImportStatus::Duplicate
    );
    check_view(&source, &guest, &mut recovered, None)?;
    drop(replica);
    let rollback = Knowledge::open_read_only(&restore, &b)?;
    rollback.require_head(&latest)?;
    assert_eq!(
        rollback.evidence(&guest.view, &b)?,
        source.evidence(&guest.view, &b)?
    );
    for (v, expected) in [
        (guest, None),
        (scope("guest", FEB, JAN), None),
        (scope("staff", FEB - 1, MAR), Some(2)),
        (scope("staff", FEB, JAN), Some(1)),
    ] {
        check_view(&rollback, &v, &mut build(&rollback, &v)?, expected)?;
    }
    assert_eq!(fs::read(&original).unwrap(), untouched);
    assert_eq!(fs::read(&backup).unwrap(), baseline);
    Ok(())
}
