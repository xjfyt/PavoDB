mod common;
use common::*;
use pavodb_knowledge::*;

fn data(raw: &str) -> Result<Document> {
    Document::parse_rdf(
        Format::Turtle,
        raw.as_bytes(),
        Some("https://example.org/data/"),
        &Budget::default(),
    )
}

#[test]
fn named_graphs_preserve_lexical_forms_and_blank_names_are_scoped() -> Result<()> {
    let raw = br#"_:same <urn:label> "006"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:g> .
_:same <urn:label> "006"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:g> .
_:same <urn:p> _:same _:same .
"#;
    let b = Budget::default();
    let doc = Document::parse_rdf(Format::NQuads, raw, None, &b)?;
    assert_eq!(doc.assertions.len(), 2);
    assert!(Document::parse_rdf(Format::NTriples, raw, None, &b).is_err());
    let mut k = Knowledge::memory("rdf")?;
    let mut batch = Batch::new("both", 1);
    for name in ["one", "two"] {
        batch.revisions.push(Revision {
            origin: origin(name),
            revision: 1,
            body: Some(doc.clone()),
        });
        batch.access.push(grant(name, 1, true));
    }
    k.append(batch, &b)?;
    let snapshot = k.rdf_export(&view("guest", 1, 1), &b)?;
    assert_eq!(snapshot.report().sources, 2);
    assert_eq!(snapshot.report().unique_quads, 4);
    assert_eq!(snapshot.report().named_graphs, 3);
    assert!(snapshot.render(Format::NTriples, true, &b).is_err());
    assert!(snapshot.render(Format::NQuads, false, &b).is_err());
    let bytes = snapshot.render(Format::NQuads, true, &b)?;
    assert!(bytes.contains("\"006\"^^<http://www.w3.org/2001/XMLSchema#integer>"));
    assert_eq!(
        Document::parse_rdf(Format::NQuads, bytes.as_bytes(), None, &b)?
            .assertions
            .len(),
        4
    );
    let loops: Vec<_> = snapshot
        .facts()
        .iter()
        .filter(|f| f.predicate == "<urn:p>")
        .collect();
    assert_ne!(loops[0].subject, loops[1].subject);
    assert_eq!(loops[0].object, loops[0].subject);
    assert_eq!(loops[1].graph.as_ref(), Some(&loops[1].subject));
    Ok(())
}
#[test]
fn turtle_base_anonymous_lists_and_invalid_inputs() {
    let text =
        r#"@prefix ex: <urn:e:> . <doc> ex:items ( "x" "y" ) ; ex:other [ ex:name "甲"@zh ] ."#;
    let a = data(text).unwrap();
    assert_eq!(a, data(text).unwrap());
    assert_eq!(a.assertions.len(), 7);
    assert!(
        a.assertions
            .iter()
            .any(|a| a.fact.subject == "<https://example.org/data/doc>")
    );
    for bad in [
        "<s> <urn:a> [",
        "@prefix x: <y> . << <s> <p> <o> >> <s> <o> .",
        "\"a\" <p> <q> .",
    ] {
        assert!(data(bad).is_err(), "{bad}");
    }
    assert!(
        Document::parse_rdf(Format::Turtle, b"<a> <b> <c> .", None, &Budget::default()).is_err()
    );
    assert!(
        Document::parse_rdf(Format::Turtle, text.as_bytes(), None, &Budget::new(1, 4)).is_err()
    );
}
#[test]
fn two_language_thesaurus_keeps_alias_ambiguity_cycles_and_old_paths() -> Result<()> {
    let old = r#"@prefix s: <http://www.w3.org/2004/02/skos/core#> .
<urn:a> s:inScheme <urn:scheme> ; s:prefLabel "中文"@zh, "Chinese"@en ;
 s:altLabel "简称"@zh ; s:broader <urn:left>, <urn:right> ; s:closeMatch <urn:b> .
<urn:b> s:altLabel "简称"@zh ; s:prefLabel "乙"@zh, "另乙"@zh .
<urn:left> s:broader <urn:root> . <urn:right> s:broader <urn:root> .
<urn:root> s:broader <urn:a> ."#;
    let current = old.replace("中文", "新中文").replace("<urn:left>, ", "");
    let b = Budget::default();
    let mut k = Knowledge::memory("vocab")?;
    for (i, text) in [(1, old), (2, current.as_str())] {
        let mut batch = Batch::new(format!("v{i}"), i as i64);
        batch.revisions.push(Revision {
            origin: origin("book"),
            revision: i,
            body: Some(data(text)?),
        });
        batch.access.push(grant("book", 1, true));
        k.append(batch, &b)?;
    }
    let prior = k.vocabulary(&view("guest", 2, 1), None, &b)?;
    let cur = k.vocabulary(&view("guest", 2, 2), None, &b)?;
    assert_eq!(prior.lookup("ZH", "中文"), ["<urn:a>"]);
    assert!(cur.lookup("zh", "中文").is_empty());
    assert_eq!(cur.lookup("zh", "新中文"), ["<urn:a>"]);
    assert_eq!(cur.lookup("en", "Chinese"), ["<urn:a>"]);
    assert_eq!(cur.lookup("zh", "简称"), ["<urn:a>", "<urn:b>"]);
    assert_eq!(cur.conflicts.len(), 1);
    assert_eq!(cur.conflicts[0].language, "zh");
    assert_eq!(cur.concepts["<urn:a>"].broader.len(), 1);
    assert_eq!(prior.concepts["<urn:a>"].broader.len(), 2);
    assert!(cur.concepts["<urn:b>"].close_matches.contains("<urn:a>"));
    assert!(cur.ancestors("<urn:a>", &b)?.contains("<urn:root>"));
    assert!(cur.ancestors("<urn:a>", &Budget::new(1, 1)).is_err());
    Ok(())
}
#[test]
fn parallel_and_qualified_evidence_requires_explicit_projection() -> Result<()> {
    let mut batch = sample();
    let mut k = Knowledge::memory("export")?;
    batch.revisions[0].body.as_mut().unwrap().assertions[0]
        .qualifiers
        .insert("role".into(), "agent".into());
    let b = Budget::default();
    k.append(batch, &b)?;
    let rdf = k.rdf_export(&view("staff", 10, 10), &b)?;
    assert_eq!(rdf.report().collapsed_parallel, 1);
    assert_eq!(rdf.report().qualified_or_temporal, 1);
    assert_eq!(
        rdf.render(Format::NTriples, true, &b)?,
        "<urn:supplier> <urn:has> <urn:cert> .\n"
    );
    Ok(())
}

#[test]
fn typed_concepts_and_explicit_transitive_edges_do_not_create_direct_parents() -> Result<()> {
    let doc = data(
        r#"@prefix s: <http://www.w3.org/2004/02/skos/core#> .
<urn:scheme> a s:ConceptScheme . <urn:orphan> a s:Concept .
<urn:child> s:inScheme <urn:scheme> ; s:broaderTransitive <urn:grand> .
<urn:grand> s:narrowerTransitive <urn:child> ; s:broader <urn:root> ."#,
    )?;
    let mut facts: std::collections::BTreeSet<_> =
        doc.assertions.into_iter().map(|a| a.fact).collect();
    let b = Budget::default();
    let v = Vocabulary::from_facts(&facts, None, &b)?;
    assert!(v.schemes.contains("<urn:scheme>"));
    assert!(v.concepts.contains_key("<urn:orphan>"));
    assert!(v.concepts["<urn:child>"].broader.is_empty());
    assert_eq!(v.ancestors("<urn:child>", &b)?.len(), 2);
    let mut invalid = fact("c", "label", "o");
    invalid.subject = "bad".into();
    facts.insert(invalid);
    assert!(Vocabulary::from_facts(&facts, None, &b).is_err());
    Ok(())
}
