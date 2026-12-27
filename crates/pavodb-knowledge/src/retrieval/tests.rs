use super::*;

#[test]
fn projection_borrows_ordinary_terms_and_preserves_scoped_nquads() -> Result<()> {
    let b = Budget::default();
    let origin = Origin {
        dataset: "dataset".into(),
        system: "catalogue".into(),
        document: "article".into(),
    };
    let mut doc = Document::parse_rdf(
        Format::NQuads,
        r#"<urn:s> <urn:p> <urn:o> .
<urn:s> <urn:p> "转义 \"_:not_blank\"\n"@zh <urn:g> .
_:a <urn:p> <urn:o> .
<urn:s> <urn:p> _:a .
<urn:s> <urn:p> <urn:o> _:g .
_:a <urn:p> _:b _:g .
"#
        .as_bytes(),
        None,
        &b,
    )?;
    doc.text = "摘要".into();
    let mut expected = doc.text.clone();
    let mut borrowed = 0;
    for assertion in &doc.assertions {
        let fact = &assertion.fact;
        let scoped = fact.scoped(&origin, 1);
        let projection = projection_fact(fact, &origin, 1);
        assert_eq!(projection.as_ref(), &scoped);
        if let Cow::Borrowed(f) = projection {
            assert!(std::ptr::eq(f, fact));
            borrowed += 1;
        } else {
            assert_ne!(scoped, fact.scoped(&origin, 2));
        }
        // The previous projection spelled each line in a separate string.
        let graph = scoped
            .graph
            .as_ref()
            .map_or(String::new(), |g| format!(" {g}"));
        let line = format!(
            "{} {} {}{graph} .\n",
            scoped.subject, scoped.predicate, scoped.object
        );
        assert_eq!(scoped.nquad(), line);
        expected.push('\n');
        expected.push_str(&line);
    }
    assert_eq!(doc.assertions.len(), 6);
    assert_eq!(borrowed, 2);

    let mut batch = Batch::new("initial", 1);
    batch.revisions.push(Revision {
        origin: origin.clone(),
        revision: 1,
        body: Some(doc),
    });
    batch.access.push(Access {
        origin,
        revision: 1,
        audience: Audience::Public,
    });
    let mut owner = Knowledge::memory("projection")?;
    owner.append(batch, &b)?;
    let view = View {
        principal: "guest".into(),
        valid_at: 1,
        known_at: 1,
    };
    let projection = Projection::new(&owner, &view, &b)?;
    let out = projection
        .db
        .session()
        .execute("MATCH (d:Visible) RETURN d.text AS content", Params::new())?;
    assert_eq!(out.rows, vec![vec![Value::String(expected)]]);
    Ok(())
}

#[test]
fn community_partition_respects_graphs_edge_multiplicity_and_exact_budget() -> Result<()> {
    // The same self-loops stay separate in h. Three distinct links join the pair in g.
    let data = br#"<urn:a> <urn:p> <urn:a> <urn:g> .
<urn:b> <urn:p> <urn:b> <urn:g> .
<urn:a> <urn:p> <urn:b> <urn:g> .
<urn:a> <urn:q> <urn:b> <urn:g> .
<urn:a> <urn:r> <urn:b> <urn:g> .
<urn:a> <urn:p> <urn:a> <urn:h> .
<urn:b> <urn:p> <urn:b> <urn:h> .
<urn:a> <urn:p> <urn:b> <urn:h> .
<urn:a> <urn:p> "shared"@en .
<urn:b> <urn:p> "shared"@en ."#;
    let setup = Budget::default();
    let doc = Document::parse_rdf(Format::NQuads, data, None, &setup)?;
    let origin = Origin {
        dataset: "d".into(),
        system: "s".into(),
        document: "pairs".into(),
    };
    let mut batch = Batch::new("links", 1);
    batch.revisions.push(Revision {
        origin: origin.clone(),
        revision: 1,
        body: Some(doc),
    });
    batch.access.push(Access {
        origin,
        revision: 1,
        audience: Audience::Public,
    });
    let mut owner = Knowledge::memory("communities")?;
    owner.append(batch, &setup)?;
    let view = View {
        principal: "guest".into(),
        valid_at: 1,
        known_at: 1,
    };
    let inference = owner.infer(&view, &RuleSet::rdfs(), &setup)?;
    let partition = |b: &Budget| communities::partition(&inference, b);
    let (metered, usage) = Budget::default().metered();
    let group = |graph: Option<&str>, members: &[&str]| Community {
        graph: graph.map(str::to_owned),
        members: members.iter().map(|&s| s.to_owned()).collect(),
    };
    let expected = [
        group(None, &["<urn:a>"]),
        group(None, &["<urn:b>"]),
        group(Some("<urn:g>"), &["<urn:a>", "<urn:b>"]),
        group(Some("<urn:h>"), &["<urn:a>"]),
        group(Some("<urn:h>"), &["<urn:b>"]),
    ];
    assert_eq!(partition(&metered)?, expected);
    let (steps, bytes) = usage.used();
    assert_eq!(partition(&Budget::new(steps, bytes))?, expected);
    for b in [Budget::new(steps - 1, bytes), Budget::new(steps, bytes - 1)] {
        assert_eq!(partition(&b).unwrap_err().stage, "budget");
    }
    Ok(())
}
