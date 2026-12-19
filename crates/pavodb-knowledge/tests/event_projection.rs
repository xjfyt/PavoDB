//! Use stable event IRIs to project overlapping meetings onto the same directed pair.
mod common;
use common::*;
use pavodb::{Database, Params, json};
use pavodb_knowledge::*;
use std::collections::BTreeSet;

#[test]
fn parallel_meetings_keep_roles_intervals_and_provenance_after_projection() -> Result<()> {
    let budget = Budget::default();
    let mut journal = Knowledge::memory("meetings")?;
    let mut batch = Batch::new("publish", 1);
    for (event, minutes, start, end) in [("E1", "first", 10, 30), ("E2", "second", 20, 40)] {
        let mut doc = revision(minutes, 1, vec![]);
        for (role, person) in [("speaker", "A"), ("audience", "B")] {
            let mut a = assertion(role, fact(event, role, person));
            a.valid = Interval {
                start: Some(start),
                end: Some(end),
            };
            a.qualifiers.insert("role".into(), role.into());
            doc.body.as_mut().unwrap().assertions.push(a);
        }
        batch.revisions.push(doc);
        batch.access.push(grant(minutes, 1, true));
    }
    assert!(journal.append(batch.clone(), &budget)?.written);
    assert!(!journal.append(batch, &budget)?.written);
    let overlap = view("guest", 20, 1);
    let export = journal.rdf_export(&overlap, &budget)?;
    assert_eq!(export.report().qualified_or_temporal, 4);
    assert_eq!(export.report().sources, 2);
    assert_eq!(export.report().collapsed_parallel, 0);
    assert_eq!(
        export.facts(),
        &BTreeSet::from([
            fact("E1", "speaker", "A"),
            fact("E1", "audience", "B"),
            fact("E2", "speaker", "A"),
            fact("E2", "audience", "B"),
        ])
    );

    // RDF omits the qualifiers. For this application projection take the edge
    // properties from visible evidence, joining the roles by event identity.
    let evidence = journal.evidence(&overlap, &budget)?;
    assert_eq!(evidence.len(), 4);
    let db = Database::memory();
    let mut s = db.session();
    for statement in [
        "CREATE NODE TABLE Person(id STRING PRIMARY KEY)",
        "CREATE REL TABLE Meeting(FROM Person TO Person, event STRING NOT NULL,
            srcRole STRING NOT NULL, dstRole STRING NOT NULL, since INT64 NOT NULL,
            untilAt INT64 NOT NULL, source STRING NOT NULL, revision INT64 NOT NULL,
            UNIQUE(event,srcRole,dstRole))",
        "CREATE (:Person {id:'<urn:A>'}), (:Person {id:'<urn:B>'})",
    ] {
        s.execute(statement, Params::new())?;
    }
    for speaker in evidence
        .iter()
        .filter(|r| r.assertion.fact.predicate == "<urn:speaker>")
    {
        let a = &speaker.assertion;
        let listener = evidence
            .iter()
            .find(|r| {
                r.assertion.fact.subject == a.fact.subject
                    && r.assertion.fact.predicate == "<urn:audience>"
            })
            .unwrap();
        let b = &listener.assertion;
        assert_eq!(a.valid, b.valid);
        assert_eq!(speaker.origin, listener.origin);
        assert_eq!(speaker.revision, listener.revision);
        assert_eq!(speaker.origin, origin(&speaker.origin.document));
        s.execute(
            "MATCH (a:Person {id:$speaker}), (b:Person {id:$listener})
             CREATE (a)-[:Meeting {event:$event,srcRole:$src,dstRole:$dst,
                    since:$start,untilAt:$end,source:$doc,revision:$rev}]->(b)",
            Params::from_iter([
                ("speaker".into(), json!(a.fact.object)),
                ("listener".into(), json!(b.fact.object)),
                ("event".into(), json!(a.fact.subject)),
                ("src".into(), json!(a.qualifiers["role"])),
                ("dst".into(), json!(b.qualifiers["role"])),
                ("start".into(), json!(a.valid.start)),
                ("end".into(), json!(a.valid.end)),
                ("doc".into(), json!(speaker.origin.document)),
                ("rev".into(), json!(speaker.revision)),
            ]),
        )?;
    }
    let first = json!([
        "<urn:A>", "<urn:B>", "<urn:E1>", "speaker", "audience", 10, 30, "first", 1
    ]);
    let second = json!([
        "<urn:A>", "<urn:B>", "<urn:E2>", "speaker", "audience", 20, 40, "second", 1
    ]);
    for (at, expected) in [
        (9, vec![]),
        (10, vec![&first]),
        (20, vec![&first, &second]),
        (30, vec![&second]),
        (40, vec![]),
    ] {
        let rows = s
            .execute(
                "MATCH (a:Person)-[m:Meeting]->(b:Person)
             WHERE m.since <= $at AND $at < m.untilAt
             RETURN a.id,b.id,m.event,m.srcRole,m.dstRole,m.since,m.untilAt,m.source,m.revision
             ORDER BY m.event",
                Params::from_iter([("at".into(), json!(at))]),
            )?
            .rows;
        assert_eq!(json!(rows), json!(expected), "at {at}");
        let visible = journal.rdf_export(&view("guest", at, 1), &budget)?;
        let facts = export
            .facts()
            .iter()
            .filter(|f| expected.iter().any(|row| row[2] == f.subject))
            .cloned()
            .collect::<BTreeSet<_>>();
        assert_eq!(visible.facts(), &facts, "at {at}");
    }
    Ok(())
}
