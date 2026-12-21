//! SHACL logical and nested constraints with stable reports and bounded calls.
use pavodb_knowledge::*;
use std::collections::BTreeSet;

fn facts(s: &str) -> Result<BTreeSet<Fact>> {
    let text = format!(
        "@prefix : <urn:> . @prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
         @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> . {s}"
    );
    Ok(
        Document::parse_rdf(Format::Turtle, text.as_bytes(), None, &Budget::default())?
            .assertions
            .into_iter()
            .map(|a| a.fact)
            .collect(),
    )
}

fn compile(s: &str) -> Result<Shapes> {
    Shapes::compile(&facts(s)?, &Budget::default())
}

fn run(s: &str, graph: &str) -> Result<ValidationReport> {
    compile(s)?.validate(&facts(graph)?, &Budget::default())
}

#[test]
fn logical_lists_use_occurrences_and_empty_list_identities() -> Result<()> {
    for (constraint, valid) in [
        ("and ()", true),
        ("or ()", false),
        ("xone ()", false),
        ("and (:iri :iri)", true),
        ("or (:literal :iri)", true),
        ("and (:iri :literal)", false),
        ("not :iri", false),
        ("not :literal", true),
        ("xone (:iri :iri)", false),
        ("xone (:iri :literal)", true),
        ("xone (:literal :literal)", false),
        ("or (:literal :disabled)", true),
        ("not :disabled", false),
        ("node :disabled", true),
        ("or ( [ sh:not :iri ] :literal )", false),
        ("or (:literal), (:iri)", false),
        ("node :literal, :iri", false),
        ("not :literal, :iri", false),
    ] {
        let text = format!(
            ":shape sh:targetNode :focus ; sh:{constraint} .
             :iri sh:nodeKind sh:IRI . :literal sh:nodeKind sh:Literal .
             :disabled sh:deactivated true ; sh:nodeKind sh:Literal ."
        );
        let report = run(&text, "")?;
        assert_eq!(report.conforms, valid, "{constraint}");
        assert_eq!(report.results.len(), usize::from(!valid), "{constraint}");
        if let Some(result) = report.results.first() {
            assert_eq!(result.value.as_deref(), Some("<urn:focus>"));
            assert_eq!(result.source_shape, "<urn:shape>");
        }
    }
    Ok(())
}

#[test]
fn node_tests_each_value_without_forwarding_inner_results_or_reapplying_targets() -> Result<()> {
    let s = ":outer sh:targetNode :root ; sh:path :value ; sh:severity sh:Warning ; sh:node :inner .
             :inner sh:targetNode :other ; sh:class :C ; sh:property [ sh:path :p ; sh:minCount 1 ] .";
    let report = run(
        s,
        ":root :value :good, :bad . :good a :C ; :p :v . :other a :C ; :p :w .",
    )?;
    assert_eq!(report.results.len(), 1);
    let result = &report.results[0];
    assert_eq!(result.focus_node, "<urn:root>");
    assert_eq!(result.value.as_deref(), Some("<urn:bad>"));
    assert_eq!(result.source_shape, "<urn:outer>");
    assert!(result.result_severity.ends_with("#Warning>"));
    assert!(
        result
            .source_constraint_component
            .ends_with("#NodeConstraintComponent>")
    );
    assert_eq!(
        result.result_path.as_ref().unwrap().predicate,
        "<urn:value>"
    );
    // The nested shape still checks its own direct target independently.
    let other = run(s, "")?;
    assert_eq!(other.results.len(), 2);
    assert!(other.results.iter().all(|v| v.focus_node == "<urn:other>"));
    Ok(())
}

#[test]
fn nested_properties_preserve_shared_result_multiplicity() -> Result<()> {
    let s = ":root sh:targetNode :i ; sh:property [ sh:path :p ; sh:property :child ],
             [ sh:path [ sh:inversePath :q ] ; sh:property :child ] .
             :child sh:path :name ; sh:minCount 1 .";
    let report = run(s, ":i :p :j . :j :q :i .")?;
    assert_eq!(report.results.len(), 2);
    let v = &report.results[0];
    assert_eq!(&report.results[1], v);
    assert_eq!(v.focus_node, "<urn:j>");
    assert_eq!(v.source_shape, "<urn:child>");
    assert_eq!(v.result_path.as_ref().unwrap().predicate, "<urn:name>");
    assert!(v.value.is_none());
    Ok(())
}

#[test]
fn upstream_focus_and_missing_targets_are_recomputed_after_edge_removal() -> Result<()> {
    let b = Budget::default();
    let valid = ":a :link :b . :b :name :n .";
    for shape in [
        ":s sh:targetSubjectsOf :link ; sh:path :link ; sh:node [ sh:property [ sh:path :name ; sh:minCount 1 ] ] .",
        ":s sh:targetSubjectsOf :link ; sh:path :link ; sh:property [ sh:path :name ; sh:minCount 1 ] .",
    ] {
        let compiled = compile(shape)?;
        let mut snapshot = compiled.clone().baseline(facts(valid)?, &b)?;
        assert!(snapshot.report().conforms);
        for data in [":a :link :b .", "", ":a :link :b .", valid] {
            let next = facts(data)?;
            let expected = compiled.validate(&next, &b)?;
            snapshot = snapshot.refresh(next, &b)?;
            assert_eq!(snapshot.report(), &expected);
            assert_eq!(snapshot.scope(), CheckScope::Full);
        }
    }
    Ok(())
}

#[test]
fn invalid_references_lists_cycles_and_overlong_chains_fail_at_compile_time() -> Result<()> {
    for s in [
        ":s sh:node :unknown .",
        ":s sh:node [ sh:path :p ] .",
        ":s sh:property [ sh:class :C ] .",
        ":s sh:and ( 1 ) .",
        ":s sh:or :broken .",
        ":s sh:node :s .",
        ":s sh:or ( :s ) .",
        ":s sh:not [ sh:property [ sh:path :p ; sh:node :s ] ] .",
        ":s sh:path :p ; sh:property :s .",
        ":s sh:in ( [ sh:class :C ] ) .",
        ":s sh:xone _:l . _:l rdf:first :s ; rdf:rest _:l .",
        ":s sh:or ( [ sh:class :C ] [ sh:unknown :x ] ) .",
    ] {
        assert!(compile(s).is_err(), "{s}");
    }
    // Lexical order makes the short suffix compile first, exercising the
    // depth cap even when the suffix already has a cached height.
    let mut chain = String::from(":s00 sh:nodeKind sh:IRI .");
    for i in 1..=15 {
        chain += &format!(" :s{i:02} sh:node :s{:02} .", i - 1);
    }
    chain += " :s15 sh:targetNode :focus .";
    assert!(run(&chain, "")?.conforms);
    chain += " :s16 sh:node :s15 .";
    assert!(compile(&chain).is_err());
    Ok(())
}

#[test]
fn alternative_cannot_hide_execution_errors_or_exhaustion() -> Result<()> {
    let s =
        ":s sh:targetNode :a ; sh:or ( [ sh:nodeKind sh:IRI ] [ sh:path :p ; sh:lessThan :q ] ) .";
    assert!(run(s, ":a :p 1.2e0 ; :q 2 .").is_err());
    let mut shape = String::from(":s sh:targetNode :a ; sh:or (");
    for _ in 0..128 {
        shape += " [ sh:nodeKind sh:IRI ]";
    }
    shape += ") .";
    let program = compile(&shape)?;
    let facts = facts("")?;
    assert!(program.validate(&facts, &Budget::default())?.conforms);
    for budget in [Budget::new(32, usize::MAX), Budget::new(usize::MAX, 1024)] {
        assert_eq!(
            program.validate(&facts, &budget).unwrap_err().stage,
            "budget"
        );
    }
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        program.validate(&facts, &cancelled).unwrap_err().stage,
        "cancelled"
    );
    Ok(())
}
