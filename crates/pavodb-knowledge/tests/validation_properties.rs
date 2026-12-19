//! Strict property comparisons and closed shapes in offline and write-time checks.
mod common;

use common::{grant, origin, view};
use pavodb_knowledge::*;
use std::collections::BTreeSet;

fn parse(s: &str) -> Result<Document> {
    let text = format!(
        "@prefix : <urn:> . @prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
         @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> . {s}"
    );
    Document::parse_rdf(Format::Turtle, text.as_bytes(), None, &Budget::default())
}
fn facts(s: &str) -> Result<BTreeSet<Fact>> {
    Ok(parse(s)?.assertions.into_iter().map(|a| a.fact).collect())
}
fn program(shape: &str) -> Result<Shapes> {
    Shapes::compile(&facts(shape)?, &Budget::default())
}
fn run(shape: &str, data: &str) -> Result<ValidationReport> {
    program(shape)?.validate(&facts(data)?, &Budget::default())
}
fn values(report: &ValidationReport) -> Vec<&str> {
    report
        .results
        .iter()
        .map(|v| v.value.as_deref().unwrap())
        .collect()
}

#[test]
fn equality_is_a_symmetric_difference_of_terms_including_missing_sides() -> Result<()> {
    let shape = ":s sh:path :left ; sh:equals :right ; sh:targetNode :a .";
    for valid in [
        "",
        ":a :left :b, :c ; :right :c, :b .",
        ":a :left _:x ; :right _:x .",
    ] {
        assert!(run(shape, valid)?.conforms);
    }
    for missing in [":a :left :v .", ":a :right :v ."] {
        let report = run(shape, missing)?;
        assert_eq!(values(&report), ["<urn:v>"]);
        assert_eq!(
            report.results[0].result_path.as_ref().unwrap().predicate,
            "<urn:left>"
        );
        assert!(
            report.results[0]
                .source_constraint_component
                .ends_with("#EqualsConstraintComponent>")
        );
    }
    let report = run(
        shape,
        r#":a :left "01"^^xsd:integer, "x"@en, :same ;
                                  :right 1, "x"@fr, :same ."#,
    )?;
    assert_eq!(report.results.len(), 4);
    let report = run(shape, ":a :left _:x ; :right _:y .")?;
    assert_eq!(report.results.len(), 2);
    assert_ne!(values(&report)[0], values(&report)[1]);
    Ok(())
}

#[test]
fn node_focus_inverse_path_intersection_and_multiple_predicates() -> Result<()> {
    let shape = ":s sh:targetNode :a ; sh:equals :self ; sh:disjoint :other .";
    assert!(run(shape, ":a :self :a ; :other :b .")?.conforms);
    let report = run(shape, ":a :self :b ; :other :a, :b .")?;
    assert_eq!(report.results.len(), 3);
    assert!(report.results.iter().all(|v| v.result_path.is_none()));
    assert_eq!(
        report
            .results
            .iter()
            .filter(|v| v
                .source_constraint_component
                .ends_with("#DisjointConstraintComponent>"))
            .count(),
        1
    );
    let shape = ":s sh:targetNode :a ; sh:path [ sh:inversePath :owns ] ;
                  sh:equals :known, :related ; sh:disjoint :other, :blocked .";
    let report = run(shape, ":b :owns :a . :a :other :b ; :blocked :b .")?;
    assert_eq!(values(&report), ["<urn:b>"; 4]);
    assert!(
        report
            .results
            .iter()
            .all(|v| v.result_path.as_ref().unwrap().inverse)
    );
    Ok(())
}

const CLOSED: &str =
    ":S sh:targetClass :Person ; sh:closed true ; sh:ignoredProperties (rdf:type :note) ;
    sh:property [ sh:path :name ], [ sh:path :id ; sh:deactivated true ],
                [ sh:path [ sh:inversePath :owns ] ] ; sh:severity sh:Warning .";

#[test]
fn closed_uses_declared_forward_paths_and_reports_each_unexpected_triple() -> Result<()> {
    let good = ":a a :Person ; :name :n ; :note :x ; :id :k . :b :owns :a .";
    assert!(run(CLOSED, good)?.conforms);
    let bad = format!("{good} :a :owns :c ; :bad :v, :w .");
    let report = run(CLOSED, &bad)?;
    assert_eq!(values(&report), ["<urn:v>", "<urn:w>", "<urn:c>"]);
    for (item, pred) in report
        .results
        .iter()
        .zip(["<urn:bad>", "<urn:bad>", "<urn:owns>"])
    {
        assert_eq!(item.focus_node, "<urn:a>");
        assert_eq!(item.source_shape, "<urn:S>");
        assert_eq!(
            item.result_path,
            Some(PropertyPath {
                predicate: pred.into(),
                inverse: false
            })
        );
        assert!(
            item.source_constraint_component
                .ends_with("#ClosedConstraintComponent>")
        );
        assert!(item.result_severity.ends_with("#Warning>"));
    }
    assert!(run(&CLOSED.replace("true", "false"), &bad)?.conforms);
    assert_eq!(
        run(&CLOSED.replace("true", "\"1\"^^xsd:boolean"), &bad)?,
        report
    );
    assert_eq!(
        run(":S sh:targetNode :a ; sh:closed true .", ":a a :Person .")?
            .results
            .len(),
        1
    );
    Ok(())
}

#[test]
fn byte_requires_declared_datatype_valid_lexical_form_and_bounds() -> Result<()> {
    let shape = ":s sh:targetNode :a ; sh:path :p ; sh:datatype xsd:byte .";
    assert!(
        run(
            shape,
            r#":a :p "-128"^^xsd:byte, "+127"^^xsd:byte, "00000003"^^xsd:byte,
        "-0"^^xsd:byte ."#
        )?
        .conforms
    );
    let report = run(
        shape,
        r#":a :p "-129"^^xsd:byte, "128"^^xsd:byte, "1.0"^^xsd:byte,
        "word"^^xsd:byte, 1, "1", "1"@en, "99999999999999999999999999999"^^xsd:byte ."#,
    )?;
    assert_eq!(report.results.len(), 8);
    assert!(report.results.iter().all(|v| {
        v.source_constraint_component
            .ends_with("#DatatypeConstraintComponent>")
    }));
    Ok(())
}

#[test]
fn ambiguous_or_invalid_parameters_do_not_compile() {
    for invalid in [
        ":s sh:equals _:x .",
        ":s sh:disjoint 1 .",
        ":s sh:closed 1 .",
        ":s sh:closed true, false .",
        ":s sh:ignoredProperties (:p) .",
        ":s sh:closed true ; sh:ignoredProperties (:p), (:q) .",
        ":s sh:closed true ; sh:ignoredProperties (:p 3) .",
        ":s sh:closed false ; sh:ignoredProperties (_:x) .",
        ":s sh:closed true ; sh:ignoredProperties :p .",
        ":s sh:closed true ; sh:ignoredProperties () . rdf:nil rdf:first :bad .",
        ":s sh:closed true ; sh:ignoredProperties (:p) . rdf:nil rdf:rest rdf:nil .",
        ":s sh:closed true ; sh:ignoredProperties _:l . _:l rdf:first :p ; rdf:rest _:l .",
        ":s sh:closed true ; sh:path :p .",
        ":s sh:closed true ; sh:property :missing .",
    ] {
        assert!(program(invalid).is_err(), "{invalid}");
    }
}

const POLICY: &str = ":s sh:targetNode :a, :b ; sh:closed true ;
    sh:ignoredProperties (:copy :blocked rdf:type) ;
    sh:property [ sh:path :n ; sh:datatype xsd:byte ; sh:equals :copy ; sh:disjoint :blocked ] .";

fn check_refresh(shape: &str, initial: &str, changes: &[(&str, bool)]) -> Result<()> {
    let b = Budget::default();
    let compiled = program(shape)?;
    let mut base = compiled.clone().baseline(facts(initial)?, &b)?;
    for &(text, full) in changes {
        let next = facts(text)?;
        let expected = compiled.validate(&next, &b)?;
        let prior = base.report().clone();
        let cancelled = Budget::default();
        cancelled.cancel();
        for limit in [
            cancelled,
            Budget::new(0, usize::MAX),
            Budget::new(usize::MAX, 1),
        ] {
            assert!(base.refresh(next.clone(), &limit).is_err());
            assert_eq!(base.report(), &prior);
        }
        base = base.refresh(next, &b)?;
        assert_eq!(base.report(), &expected);
        assert_eq!(base.scope() == CheckScope::Full, full);
    }
    Ok(())
}

#[test]
fn right_hand_edits_and_closed_edges_match_full_revalidation() -> Result<()> {
    check_refresh(
        POLICY,
        ":b :extra :x .",
        &[
            (r#":b :extra :x . :a :n "1"^^xsd:byte ."#, false),
            (
                r#":b :extra :x . :a :n "1"^^xsd:byte ; :copy "1"^^xsd:byte ."#,
                false,
            ),
            (
                r#":a :n "1"^^xsd:byte ; :copy "1"^^xsd:byte ; :blocked "1"^^xsd:byte ."#,
                false,
            ),
            (r#":a :n "128"^^xsd:byte ; :copy "128"^^xsd:byte ."#, false),
            (":a a :Person ; :other :x .", true),
            ("", true),
        ],
    )?;
    check_refresh(
        ":s sh:targetNode :a ; sh:path [sh:inversePath :owns] ; sh:equals :known .",
        ":b :owns :a .",
        &[
            (":b :owns :a . :a :known :b .", false),
            (":a :known :b .", false),
        ],
    )
}

fn enforce(shape: &str, initial: &str, invalid: &str, fixed: &str) -> Result<()> {
    let b = Budget::default();
    let mut db = Knowledge::memory("constraints")?;
    let mut batch = Batch::new("initial", 1);
    batch.validation = Some(ValidationPolicy {
        revision: 1,
        profile: Some(ValidationProfile {
            graph: None,
            rules: None,
            mode: ValidationMode::Enforce,
            shapes: facts(shape)?.into_iter().collect(),
        }),
    });
    let data = |text, revision| -> Result<Revision> {
        Ok(Revision {
            origin: origin("A"),
            revision,
            body: Some(parse(text)?),
        })
    };
    batch.revisions.push(data(initial, 1)?);
    db.append(batch, &b)?;
    let mut change = Batch::new("change", 2);
    change.revisions.push(data(invalid, 2)?);
    change.access.push(grant("A", 1, true));
    let before = db.head().clone();
    let preview = db.preview(&change, &b)?;
    assert!(!preview.accepted);
    let expected = run(shape, invalid)?;
    assert!(!expected.conforms);
    assert_eq!(preview.validation.unwrap().report, expected);
    assert_eq!(
        db.append(change.clone(), &b).unwrap_err().stage,
        "validation"
    );
    assert_eq!(db.head(), &before);
    assert!(db.last_validation().unwrap().conforms);
    assert!(db.evidence(&view("guest", 2, 2), &b)?.is_empty());
    change.revisions[0] = data(fixed, 2)?;
    assert!(db.append(change, &b)?.validation.unwrap().report.conforms);
    assert_eq!(db.head().seq, 2);
    assert!(!db.evidence(&view("guest", 2, 2), &b)?.is_empty());
    Ok(())
}

#[test]
fn invalid_commit_never_publishes_data_grants_or_reports() -> Result<()> {
    enforce(
        POLICY,
        r#":a :n "0"^^xsd:byte ; :copy "0"^^xsd:byte ."#,
        r#":a :n "128"^^xsd:byte ; :copy "0"^^xsd:byte ; :blocked "128"^^xsd:byte ; :bad :x ."#,
        r#":a :n "1"^^xsd:byte ; :copy "1"^^xsd:byte ."#,
    )
}
