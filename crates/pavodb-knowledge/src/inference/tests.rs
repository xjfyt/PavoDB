//! Always selecting every previous proof reproduces the exhaustive agenda.
use super::*;

fn fact(s: &str, p: &str, o: &str) -> Fact {
    Fact {
        subject: s.into(),
        predicate: p.into(),
        object: o.into(),
        graph: None,
    }
}

fn compare(facts: &[Fact], rules: &RuleSet) -> Result<()> {
    // Non-contiguous evidence positions occur when a named graph is refreshed.
    let input = || facts.iter().cloned().enumerate().map(|(i, f)| (2 * i, f));
    let expected = derive_candidates(input(), rules, &Budget::default(), |_| true)?;
    let actual = derive_indexed(input(), rules, &Budget::default())?;
    assert_eq!(actual, expected, "{rules:?}");
    Ok(())
}

#[test]
fn filtered_agenda_matches_every_rule_subset_in_both_orders() -> Result<()> {
    use Rule::*;
    let all = [SubClass, SubProperty, Domain, Range, InverseOf, SkosBroader];
    let mut facts = vec![
        fact("<urn:a>", "<urn:p>", "<urn:b>"),
        fact("<urn:a>", "<urn:p>", "<urn:b>"),
        fact("<urn:b>", "<urn:p>", "\"literal\""),
        fact("<urn:p>", SUB_PROPERTY, "<urn:q>"),
        fact("<urn:q>", SUB_PROPERTY, "<urn:r>"),
        fact("<urn:r>", DOMAIN, "<urn:C>"),
        fact("<urn:q>", RANGE, "_:blank"),
        fact("<urn:p>", INVERSE, "<urn:back>"),
        fact("<urn:b>", "<urn:back>", "<urn:a>"),
        fact("<urn:C>", SUB_CLASS, "<urn:D>"),
        fact("<urn:D>", SUB_CLASS, "<urn:C>"),
        fact("<urn:b>", TYPE, "<urn:C>"),
        fact("<urn:x>", NARROWER, "<urn:y>"),
        fact("<urn:x>", BROADER, "<urn:z>"),
        fact("<urn:w>", DESCENDANT, "<urn:z>"),
        fact("<urn:w>", ANCESTOR, "<urn:w>"),
        fact("<urn:q>", DOMAIN, "\"bad\""),
    ];
    let mut other = fact("<urn:p>", DOMAIN, "<urn:other>");
    other.graph = Some("<urn:distinct>".into());
    facts.push(other);
    for mask in 0..(1 << all.len()) {
        let enabled = all
            .iter()
            .enumerate()
            .filter_map(|(i, &rule)| (mask & (1 << i) != 0).then_some(rule))
            .collect();
        let rules = RuleSet {
            version: 1,
            enabled,
        };
        compare(&facts, &rules)?;
        facts.reverse();
        compare(&facts, &rules)?;
        facts.reverse();
    }
    Ok(())
}

#[test]
fn derived_declarations_and_self_joins_are_not_lost() -> Result<()> {
    let rules = RuleSet::rdfs();
    let facts = [
        fact("<urn:s>", "<urn:p>", "<urn:o>"),
        fact("<urn:p>", "<urn:schema>", "<urn:C>"),
        fact("<urn:schema>", SUB_PROPERTY, DOMAIN),
        // SubProperty transitivity and property substitution can both fire.
        fact("<urn:z>", SUB_PROPERTY, SUB_PROPERTY),
        fact(SUB_PROPERTY, SUB_PROPERTY, "<urn:q>"),
        fact("<urn:p>", SUB_PROPERTY, "<urn:p>"),
        fact(DOMAIN, DOMAIN, "<urn:Class>"),
    ];
    compare(&facts, &rules)?;
    let (_, roots) = derive(facts, &rules, &Budget::default())?;
    for expected in [
        fact("<urn:s>", TYPE, "<urn:C>"),
        fact("<urn:z>", SUB_PROPERTY, "<urn:q>"),
        fact("<urn:z>", "<urn:q>", SUB_PROPERTY),
        fact(DOMAIN, TYPE, "<urn:Class>"),
    ] {
        assert!(roots.iter().any(|r| r.fact == expected), "{expected:?}");
    }
    Ok(())
}

#[test]
fn sparse_declarations_do_linear_work_and_keep_budget_checks() -> Result<()> {
    let facts = || (0..1120).map(|n| fact(&format!("<urn:s{n}>"), "<urn:p>", "<urn:o>"));
    let rules = RuleSet::rdfs();
    let declaration = fact("<urn:p>", DOMAIN, "<urn:C>");
    for before in [false, true] {
        let mut input = facts().collect::<Vec<_>>();
        input.insert(if before { 0 } else { input.len() }, declaration.clone());
        let (proofs, roots) = derive(input, &rules, &Budget::new(100_000, 8 * 1024 * 1024))?;
        assert_eq!(proofs.len(), 2241);
        assert_eq!(roots.len(), 2241);
        assert_eq!(
            roots.iter().filter(|c| c.fact.predicate == TYPE).count(),
            1120
        );
    }
    for b in [Budget::new(1120, usize::MAX), Budget::new(usize::MAX, 1024)] {
        assert_eq!(derive(facts(), &rules, &b).unwrap_err().stage, "budget");
    }
    let b = Budget::default();
    b.cancel();
    assert_eq!(derive(facts(), &rules, &b).unwrap_err().stage, "cancelled");
    Ok(())
}
