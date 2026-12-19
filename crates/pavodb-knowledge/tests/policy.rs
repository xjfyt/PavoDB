mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;
use common::*;
use pavodb_knowledge::*;

fn ttl(s: &str) -> Document {
    let text = format!(
        "@prefix : <urn:> . @prefix sh: <http://www.w3.org/ns/shacl#> . @prefix r: <http://www.w3.org/2000/01/rdf-schema#> . {s}"
    );
    Document::parse_rdf(Format::Turtle, text.as_bytes(), None, &Budget::default()).unwrap()
}
fn policy(rev: u64, shape: &str, mode: ValidationMode, rules: Option<RuleSet>) -> ValidationPolicy {
    ValidationPolicy {
        revision: rev,
        profile: Some(ValidationProfile {
            mode,
            rules,
            graph: None,
            shapes: ttl(shape).assertions.into_iter().map(|a| a.fact).collect(),
        }),
    }
}
fn data(name: &str, revision: u64, content: &str) -> Revision {
    Revision {
        origin: origin(name),
        revision,
        body: Some(ttl(content)),
    }
}
const SHAPE: &str = ":Rule sh:targetClass :Person ; sh:property [ sh:path [ sh:inversePath :owner ] ; sh:minCount 1 ] .";

#[test]
fn report_then_enforce_rejects_invalid_final_state_and_can_fix_atomically() -> Result<()> {
    let b = Budget::default();
    let temp = support::Temp::new();
    let file = temp.0.join("policy.pavo");
    let mut k = Knowledge::create_new(&file, "quality")?;
    let mut batch = Batch::new("load", 1);
    batch.revisions.push(data("A", 1, ":ann a :Person ."));
    batch.validation = Some(policy(1, SHAPE, ValidationMode::Report, None));
    let p = k.preview(&batch, &b)?;
    assert!(p.changed && p.accepted);
    assert_eq!(k.head().seq, 0);
    let got = k.append(batch.clone(), &b)?;
    assert_eq!(got.validation, p.validation);
    assert!(!k.last_validation().unwrap().conforms);
    assert!(k.evidence(&view("guest", 1, 1), &b)?.is_empty());
    assert!(!k.append(batch, &b)?.written);

    let mut strict = Batch::new("strict", 2);
    strict.validation = Some(policy(2, SHAPE, ValidationMode::Enforce, None));
    strict.identities.push(Identity {
        id: "person".into(),
        revision: 1,
        aliases: [SourceKey {
            dataset: "D".into(),
            system: "S".into(),
            kind: "Person".into(),
            key: Key::Integer(1),
        }]
        .into(),
    });
    let alias = strict.identities[0].aliases.first().unwrap().clone();
    let preview = k.preview(&strict, &b)?;
    assert!(!preview.accepted);
    let before = k.head().clone();
    assert_eq!(
        k.append(strict.clone(), &b).unwrap_err().stage,
        "validation"
    );
    assert_eq!(k.head(), &before);
    assert_eq!(k.validation_policy().unwrap().revision, 1);
    assert!(k.resolve(&alias, 10).is_none());

    strict.revisions.push(data("B", 1, ":asset :owner :ann ."));
    assert!(k.append(strict, &b)?.validation.unwrap().report.conforms);
    assert!(k.resolve(&alias, 10).is_some());
    let mut remove = Batch::new("drop", 3);
    remove.revisions.push(Revision {
        origin: origin("B"),
        revision: 2,
        body: None,
    });
    remove.access.push(grant("A", 1, true));
    let check = k.preview(&remove, &b)?.validation.unwrap();
    assert_eq!(check.scope, CheckScope::Endpoints { candidates: 2 });
    assert_eq!(check.report.results[0].focus_node, "<urn:ann>");
    assert!(k.append(remove.clone(), &b).is_err());
    assert!(k.evidence(&view("guest", 3, 3), &b)?.is_empty());
    assert_eq!(k.head().seq, 2);
    remove
        .revisions
        .push(data("A", 2, ":ann a :FormerPerson ."));
    let r = k.append(remove, &b)?.validation.unwrap();
    assert_eq!(r.scope, CheckScope::Full);
    assert!(r.report.conforms);
    let checkpoint = k.head().clone();
    drop(k);
    let k = Knowledge::open_read_only(&file, &b)?;
    assert_eq!(k.head(), &checkpoint);
    assert!(k.last_validation().unwrap().conforms);
    assert_eq!(k.validation_policy().unwrap().revision, 2);
    let mut other = Knowledge::memory("quality")?;
    for event in k.changes(k.origin_cursor(), 100)? {
        other.replay(event, &b)?;
    }
    assert_eq!(k.last_validation(), other.last_validation());
    assert_eq!(k.head(), other.head());
    Ok(())
}

#[test]
fn rule_removal_and_shape_replacement_must_be_revalidated() -> Result<()> {
    let b = Budget::default();
    let mut k = Knowledge::memory("rules")?;
    let requirement =
        ":Rule sh:targetNode :a ; sh:property [ sh:path :eligible ; sh:minCount 1 ] .";
    let mut load = Batch::new("load", 1);
    load.revisions.push(data(
        "A",
        1,
        ":a :has :license . :has r:subPropertyOf :eligible .",
    ));
    load.validation = Some(policy(
        1,
        requirement,
        ValidationMode::Enforce,
        Some(RuleSet::rdfs()),
    ));
    assert!(k.append(load, &b)?.written);
    let mut change = Batch::new("raw", 2);
    change.validation = Some(policy(2, requirement, ValidationMode::Enforce, None));
    assert!(!k.preview(&change, &b)?.accepted);
    assert!(k.append(change.clone(), &b).is_err());
    change.validation = Some(policy(
        2,
        &requirement.replace("eligible", "has"),
        ValidationMode::Enforce,
        None,
    ));
    assert!(k.append(change, &b)?.written);
    let mut disable = Batch::new("off", 3);
    disable.validation = Some(ValidationPolicy {
        revision: 4,
        profile: None,
    });
    assert!(k.append(disable.clone(), &b).is_err());
    disable.validation.as_mut().unwrap().revision = 3;
    assert!(k.append(disable, &b)?.written);
    assert!(k.last_validation().is_none());
    Ok(())
}

#[test]
fn valid_time_boundary_and_named_graph_scope_are_checked_on_every_commit() -> Result<()> {
    let b = Budget::default();
    let mut k = Knowledge::memory("clock")?;
    let mut batch = Batch::new("t1", 10);
    let mut private = data("A", 1, ":s :certificate :c .");
    private.body.as_mut().unwrap().assertions[0].valid.end = Some(20);
    private.body.as_mut().unwrap().assertions[0].fact.graph = Some("<urn:source>".into());
    batch.revisions = vec![private, data("B", 1, ":s :certificate :c .")];
    let mut q = policy(
        1,
        ":S sh:targetNode :s ; sh:property [ sh:path :certificate ; sh:minCount 1 ] .",
        ValidationMode::Enforce,
        None,
    );
    q.profile.as_mut().unwrap().graph = Some("<urn:source>".into());
    batch.validation = Some(q);
    k.append(batch, &b)?;
    let mut next = Batch::new("t2", 20);
    next.access.push(grant("B", 1, true));
    assert!(!k.preview(&next, &b)?.accepted);
    assert!(k.append(next, &b).is_err());
    assert_eq!(k.head().seq, 1);
    assert!(k.last_validation().unwrap().conforms);
    Ok(())
}
