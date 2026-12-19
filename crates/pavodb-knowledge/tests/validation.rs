use pavodb_knowledge::*;
use std::collections::BTreeSet;

fn graph(s: &str) -> Result<BTreeSet<Fact>> {
    let text = format!(
        "@prefix : <urn:> . @prefix sh: <http://www.w3.org/ns/shacl#> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> . @prefix r: <http://www.w3.org/2000/01/rdf-schema#> . {s}"
    );
    Ok(
        Document::parse_rdf(Format::Turtle, text.as_bytes(), None, &Budget::default())?
            .assertions
            .into_iter()
            .map(|a| a.fact)
            .collect(),
    )
}
fn run(shape: &str, data: &str) -> Result<ValidationReport> {
    let b = Budget::default();
    Shapes::compile(&graph(shape)?, &b)?.validate(&graph(data)?, &b)
}
#[test]
fn target_class_inverse_path_counts_and_report_location() -> Result<()> {
    let shape = ":S a sh:NodeShape ; sh:targetClass :Person ; sh:property :P . :P sh:path [ sh:inversePath :owner ] ; sh:minCount 1 ; sh:maxCount 1 ; sh:severity sh:Warning .";
    let data = ":Child r:subClassOf :Person . :Person r:subClassOf :Child . :a a :Child . :b a :Person . :c :owner :b . :d :owner :b .";
    let report = run(shape, data)?;
    assert!(!report.conforms);
    assert_eq!(report.results.len(), 2);
    let a = &report.results[0];
    assert_eq!(a.focus_node, "<urn:a>");
    assert_eq!(a.source_shape, "<urn:P>");
    assert_eq!(
        a.result_path,
        Some(PropertyPath {
            predicate: "<urn:owner>".into(),
            inverse: true
        })
    );
    assert_eq!(a.value, None);
    assert!(
        a.source_constraint_component
            .ends_with("#MinCountConstraintComponent>")
    );
    assert!(a.result_severity.ends_with("#Warning>"));
    assert!(
        report.results[1]
            .source_constraint_component
            .ends_with("#MaxCountConstraintComponent>")
    );
    Ok(())
}
#[test]
fn datatype_intervals_membership_and_exact_lexical_comparison() -> Result<()> {
    let shape = r#":S sh:targetNode :a ; sh:property
        [ sh:path :cost ; sh:minExclusive 9007199254740992 ; sh:maxInclusive 9007199254740993.50 ],
        [ sh:path :created ; sh:datatype xsd:date ],
        [ sh:path :country ; sh:in ("CN" "FR") ; sh:minLength 2 ; sh:maxLength 2 ],
        [ sh:path :n ; sh:datatype xsd:integer ] ."#;
    let data = r#":a :cost 9007199254740993, 9007199254740993.5 ; :created "2000-02-29"^^xsd:date ; :country "CN" ; :n 5 ."#;
    assert!(run(shape, data)?.conforms);
    let report = run(
        shape,
        r#":a :cost 9007199254740992,9007199254740993.51, "bad" ; :created "1900-02-29"^^xsd:date ; :n "3.2"^^xsd:integer ; :country "中国" ."#,
    )?;
    // An incomparable value violates both the lower and the upper bound.
    assert_eq!(report.results.len(), 7);
    assert_eq!(
        report
            .results
            .iter()
            .filter(|v| v.value.as_deref() == Some("\"bad\""))
            .count(),
        2
    );
    assert!(report.results.iter().all(|v| v.value.is_some()));
    Ok(())
}
#[test]
fn language_subject_and_object_targets_class_and_node_kind() -> Result<()> {
    let shape = r#":D sh:targetSubjectsOf :name ; sh:property [ sh:path :name ; sh:uniqueLang true ; sh:languageIn ("en" "zh") ] .
        :N sh:targetObjectsOf :knows ; sh:nodeKind sh:IRI ; sh:class :Friend ."#;
    let valid = r#":a :name "文本"@zh-cn, "Hello"@en ; :knows :b . :b a :Friend ."#;
    assert!(run(shape, valid)?.conforms);
    let bad = r#":a :name "甲"@ZH, "乙"@zh, "oui"@fr ; :knows "literal" ."#;
    assert_eq!(run(shape, bad)?.results.len(), 4);
    Ok(())
}
#[test]
fn unsupported_or_ambiguous_shapes_fail_closed() -> Result<()> {
    for invalid in [
        ":S sh:targetNode :a ; sh:sparql :query .",
        ":S sh:targetNode :a ; sh:property :missing .",
        ":S sh:minCount 1 .",
        ":S sh:path :p, :q .",
        ":S sh:path [ sh:zeroOrMorePath :p ] .",
        ":S sh:datatype xsd:unknown .",
        ":S sh:in _:l . _:l <http://www.w3.org/1999/02/22-rdf-syntax-ns#first> :a ; <http://www.w3.org/1999/02/22-rdf-syntax-ns#rest> _:l .",
    ] {
        assert!(run(invalid, "").is_err(), "{invalid}");
    }
    let facts = graph(":S sh:targetNode :a ; sh:nodeKind sh:IRI .")?;
    let shape = Shapes::compile(&facts, &Budget::default())?;
    assert!(shape.validate(&facts, &Budget::new(1, 1)).is_err());
    let mut f = facts.first().unwrap().clone();
    f.graph = Some("<urn:g>".into());
    assert!(shape.validate([&f], &Budget::default()).is_err());
    Ok(())
}

#[test]
fn unique_language_requires_the_true_lexical_term() -> Result<()> {
    let invalid = r#":i :message "HI"@en, "Hi"@en ."#;
    let shape = r#":s sh:targetNode :i ; sh:path :message ; sh:uniqueLang "1"^^xsd:boolean ."#;
    assert!(run(shape, invalid)?.conforms);
    assert!(!run(&shape.replace("\"1\"", "\"true\""), invalid)?.conforms);
    Ok(())
}

#[test]
fn every_insert_and_inverse_deletion_matches_the_complete_report() -> Result<()> {
    let shapes = graph(
        ":S sh:targetClass :P ; sh:property [ sh:path [ sh:inversePath :owner ] ; sh:minCount 1 ] . :T sh:targetSubjectsOf :owner ; sh:property [ sh:path :owner ; sh:class :P ; sh:maxCount 1 ] .",
    )?;
    let b = Budget::default();
    let program = Shapes::compile(&shapes, &b)?;
    let mut checked = program
        .clone()
        .baseline(graph(":a a :P . :b a :P .")?, &b)?;
    assert_eq!(checked.report().results.len(), 2);
    for (text, full) in [
        (":a a :P . :b a :P . :t :owner :a .", false),
        (":a a :P . :b a :P . :t :owner :a, :b .", false),
        (":a a :P . :b a :P . :t :owner :b .", false),
        (":a a :P . :b a :Child . :t :owner :b .", true),
        (
            ":a a :P . :b a :Child . :Child r:subClassOf :P . :t :owner :b .",
            true,
        ),
        (":a a :P . :b a :Child . :Child r:subClassOf :P .", false),
    ] {
        let next = graph(text)?;
        let complete = program.validate(&next, &b)?;
        let old = checked.report().clone();
        assert!(checked.refresh(next.clone(), &Budget::new(1, 1)).is_err());
        assert_eq!(checked.report(), &old);
        checked = checked.refresh(next, &b)?;
        assert_eq!(checked.report(), &complete);
        assert_eq!(checked.scope() == CheckScope::Full, full);
    }
    Ok(())
}
