//! SHACL pattern boundaries, RDF strings, and budgeted incremental checks.
use pavodb_knowledge::*;
use std::collections::BTreeSet;

fn facts(body: &str) -> Result<BTreeSet<Fact>> {
    let ttl = format!(
        "@prefix : <urn:> . @prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> . {body}"
    );
    Ok(
        Document::parse_rdf(Format::Turtle, ttl.as_bytes(), None, &Budget::default())?
            .assertions
            .into_iter()
            .map(|a| a.fact)
            .collect(),
    )
}

fn shape(source: &str, flags: &str) -> Result<BTreeSet<Fact>> {
    let pattern = serde_json::to_string(source).unwrap();
    let flags = serde_json::to_string(flags).unwrap();
    facts(&format!(
        ":rule sh:targetNode :item ; sh:path :code ; sh:pattern {pattern} ; sh:flags {flags} ."
    ))
}

fn compile(source: &str, flags: &str) -> Result<Shapes> {
    Shapes::compile(&shape(source, flags)?, &Budget::default())
}

#[test]
fn string_value_is_the_iri_or_literal_lexical_form_and_never_a_blank_node() -> Result<()> {
    let b = Budget::default();
    let shapes =
        facts(r#":rule sh:targetNode :item ; sh:path :code ; sh:pattern "^(urn:yes|42|bleu)$" ."#)?;
    let data = facts(r#":item :code :yes, 42, "bleu"@fr, "no", :no, [] ."#)?;
    let report = Shapes::compile(&shapes, &b)?.validate(&data, &b)?;
    assert!(!report.conforms);
    assert_eq!(report.results.len(), 3);
    for result in &report.results {
        assert_eq!(result.focus_node, "<urn:item>");
        assert_eq!(result.result_path.as_ref().unwrap().predicate, "<urn:code>");
        assert!(
            result
                .source_constraint_component
                .ends_with("#PatternConstraintComponent>")
        );
    }
    let rejected: Vec<_> = report
        .results
        .iter()
        .map(|v| v.value.as_deref().unwrap())
        .collect();
    assert!(rejected.contains(&r#""no""#) && rejected.contains(&"<urn:no>"));
    assert!(rejected.iter().any(|v| v.starts_with("_:")));
    assert_eq!(compile("", "")?.validate(&data, &b)?.results.len(), 1);
    Ok(())
}

#[test]
fn unicode_digits_ranges_groups_and_substring_search() -> Result<()> {
    let b = Budget::default();
    let shapes = compile(r"^([α-ω]{2}|P[02])\.\d{2}$", "i")?;
    let data = facts(r#":item :code "αΒ.٣٤", "p0.42", "P2.73", "P0x42", "p1.54" ."#)?;
    let result = shapes.validate(&data, &b)?;
    let values = result
        .results
        .iter()
        .map(|v| v.value.as_deref().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(values, [r#""P0x42""#, r#""p1.54""#]);
    let nodes = facts(
        r#":rule sh:targetNode "AcaféB", "XCAFÉ", "ca fe" ;
                                 sh:pattern "café" ; sh:flags "i" ."#,
    )?;
    let report = Shapes::compile(&nodes, &b)?.validate([], &b)?;
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.results[0].focus_node, r#""ca fe""#);
    assert!(report.results[0].result_path.is_none());
    Ok(())
}

#[test]
fn dots_exclude_both_xml_line_breaks_unless_dot_all_is_set() -> Result<()> {
    let b = Budget::default();
    let data = facts(r#":item :code "X\rY", "X\nY", "X.Y", "X🦚Y" ."#)?;
    for (source, flags, bad) in [
        ("^X.Y$", "", 2),
        ("^x.y$", "isi", 0),
        (r"^X\.Y$", "s", 3),
        (r"^X[.\r\n]Y$", "", 1),
        (r"^X\DY$", "", 0),
    ] {
        assert_eq!(
            compile(source, flags)?.validate(&data, &b)?.results.len(),
            bad,
            "{source}"
        );
    }
    Ok(())
}

#[test]
fn unsupported_syntax_parameters_and_large_expansions_fail_before_validation() -> Result<()> {
    for source in [
        "(",
        ")",
        "[",
        "[]",
        "[^]",
        "[z-a]",
        "[[a]]",
        "[a--b]",
        "[a~~b]",
        "[a&&b]",
        "(?i)foo",
        "(?:abc)",
        r"(a)\1",
        r"\w",
        r"\s",
        r"\p{L}",
        r"\x41",
        r"\A",
        "x++",
        "*x",
        "x*?",
        "x{,4}",
        "x{4,3}",
        "x{257}",
        "(x{200}){200}",
        r"\",
    ] {
        assert_eq!(
            compile(source, "").unwrap_err().stage,
            "knowledge",
            "{source}"
        );
    }
    for flags in ["m", "x", "u", "isM", " i"] {
        assert!(compile(".", flags).is_err());
    }
    assert!(compile(&"x".repeat(1025), "").is_err());
    assert!(compile("x", &"s".repeat(33)).is_err());
    let nested = format!("{}x{}", "(".repeat(17), ")".repeat(17));
    assert!(compile(&nested, "").is_err());
    for fields in [
        "sh:pattern 5",
        "sh:pattern :wrong",
        r#"sh:pattern "x"@en"#,
        r#"sh:pattern "x", "y""#,
        r#"sh:pattern "x" ; sh:flags "i"@fr"#,
        r#"sh:pattern "x" ; sh:flags "i", "s""#,
        r#"sh:flags "i""#,
    ] {
        let input = facts(&format!(":s sh:targetNode :a ; {fields} ."))?;
        assert!(
            Shapes::compile(&input, &Budget::default()).is_err(),
            "{fields}"
        );
    }
    Ok(())
}

#[test]
fn budget_errors_do_not_publish_a_partial_incremental_update() -> Result<()> {
    let source = shape(r"^[a-z]{1,64}$", "")?;
    let error = Shapes::compile(&source, &Budget::new(10000, 32 * 1024)).unwrap_err();
    assert_eq!(error.stage, "budget");
    let b = Budget::default();
    let shapes = Shapes::compile(&source, &b)?;
    let old = shapes
        .clone()
        .baseline(facts(r#":item :code "good" ."#)?, &b)?;
    let next = facts(&format!(":item :code \"{}\" .", "m".repeat(4096)))?;
    assert_eq!(
        old.refresh(next.clone(), &Budget::new(500, 1024 * 1024))
            .unwrap_err()
            .stage,
        "budget"
    );
    assert!(old.report().conforms);
    let changed = old.refresh(next.clone(), &b)?;
    assert!(!changed.report().conforms);
    assert_eq!(*changed.report(), shapes.validate(&next, &b)?);
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        shapes.validate(&next, &cancelled).unwrap_err().stage,
        "cancelled"
    );
    Ok(())
}
