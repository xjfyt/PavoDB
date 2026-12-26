//! Qualified cardinality in isolated validation and the journal policy.
mod common;

use common::{fact, revision};
use pavodb_knowledge::*;
use std::collections::BTreeSet;

fn facts(text: &str) -> Result<BTreeSet<Fact>> {
    let text = format!(
        "@prefix : <urn:> . @prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> . {text}"
    );
    Ok(
        Document::parse_rdf(Format::Turtle, text.as_bytes(), None, &Budget::default())?
            .assertions
            .into_iter()
            .map(|a| a.fact)
            .collect(),
    )
}

fn compile(text: &str) -> Result<Shapes> {
    Shapes::compile(&facts(text)?, &Budget::default())
}

const EXACT: &str = ":s sh:targetNode :root ; sh:path :member ; sh:severity sh:Warning ;
    sh:qualifiedValueShape [ sh:path :license ; sh:hasValue :current ] ;
    sh:qualifiedMinCount 1 ; sh:qualifiedMaxCount 1 .";

#[test]
fn count_only_distinct_conforming_values_and_keep_the_outer_location() -> Result<()> {
    let program = compile(EXACT)?;
    let b = Budget::default();
    let ok = ":root :member :a, :a, :b . :a :license :current . :b :license :expired .";
    assert!(program.validate(&facts(ok)?, &b)?.conforms);
    let combined = format!("{EXACT} :root sh:nodeShape :label . {ok}");
    assert!(
        compile(&combined)?
            .validate(&facts(&combined)?, &b)?
            .conforms
    );
    for (data, component) in [
        ("", "QualifiedMinCount"),
        (":root :member :a .", "QualifiedMinCount"),
        (
            ":root :member :a, :b . :a :license :current . :b :license :current .",
            "QualifiedMaxCount",
        ),
    ] {
        let report = program.validate(&facts(data)?, &b)?;
        assert!(!report.conforms);
        assert_eq!(report.results.len(), 1);
        let result = &report.results[0];
        assert_eq!(result.focus_node, "<urn:root>");
        assert_eq!(result.source_shape, "<urn:s>");
        assert_eq!(result.value, None);
        assert_eq!(
            result.result_path.as_ref().unwrap().predicate,
            "<urn:member>"
        );
        assert!(result.result_severity.ends_with("#Warning>"));
        assert!(
            result
                .source_constraint_component
                .ends_with(&format!("#{component}ConstraintComponent>"))
        );
    }
    let inverted = EXACT.replace("sh:path :member", "sh:path [ sh:inversePath :member ]");
    let ok = ":a :member :root ; :license :current . :b :member :root .";
    assert!(compile(&inverted)?.validate(&facts(ok)?, &b)?.conforms);
    Ok(())
}

#[test]
fn disjoint_uses_all_parents_and_excludes_by_shape_identity_not_path() -> Result<()> {
    let text = ":A sh:targetNode :root ; sh:property :q, :same .
        :B sh:property :q, :other .
        :q sh:path :member ; sh:qualifiedValueShape :first ; sh:qualifiedMinCount 1 ;
           sh:qualifiedValueShapesDisjoint true .
        :same sh:path :different ; sh:qualifiedValueShape :first ; sh:qualifiedMinCount 0 .
        :other sh:path :other ; sh:qualifiedValueShape :second ; sh:qualifiedMinCount 0 .
        :first sh:class :First . :second sh:class :Second .";
    let program = compile(text)?;
    let b = Budget::default();
    let one = facts(":root :member :x . :x a :First .")?;
    let both = facts(":root :member :x . :x a :First, :Second .")?;
    assert!(program.validate(&one, &b)?.conforms);
    let report = program.validate(&both, &b)?;
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.results[0].source_shape, "<urn:q>");
    assert!(
        compile(&text.replace("true", "false"))?
            .validate(&both, &b)?
            .conforms
    );
    Ok(())
}

#[test]
fn malformed_counts_and_cycles_including_implicit_siblings_fail_at_compile_time() {
    for shape in [
        ":q sh:path :p ; sh:qualifiedValueShape :v .",
        ":q sh:path :p ; sh:qualifiedMinCount 1 .",
        ":q sh:path :p ; sh:qualifiedValueShapesDisjoint false .",
        ":q sh:qualifiedValueShape :v ; sh:qualifiedMaxCount 1 .",
        ":q sh:path :p ; sh:qualifiedValueShape :v ; sh:qualifiedMaxCount -1 .",
        ":q sh:path :p ; sh:qualifiedValueShape :v ; sh:qualifiedMinCount 1.0 .",
        ":q sh:path :p ; sh:qualifiedValueShape :v ; sh:qualifiedMinCount 1, 2 .",
        ":q sh:path :p ; sh:qualifiedValueShape :v, :v2 ; sh:qualifiedMinCount 1 .",
        ":q sh:path :p ; sh:qualifiedValueShape :v ; sh:qualifiedMinCount 1 ;
            sh:qualifiedValueShapesDisjoint 1 .",
        ":q sh:path :p ; sh:qualifiedValueShape :missing ; sh:qualifiedMinCount 1 .",
        ":q sh:path :p ; sh:qualifiedValueShape :q ; sh:qualifiedMinCount 1 .",
        ":root sh:property :q, :sibling .
         :q sh:path :p ; sh:qualifiedValueShape :v ; sh:qualifiedMaxCount 2 ;
            sh:qualifiedValueShapesDisjoint true .
         :sibling sh:path :p ; sh:qualifiedValueShape :q ; sh:qualifiedMinCount 1 .",
        ":q a sh:NodeShape ; sh:nodeShape :v .",
    ] {
        let s = format!("{shape} :v sh:class :C . :v2 sh:class :D .");
        assert!(compile(&s).is_err(), "{s}");
    }
}

#[test]
fn sibling_errors_and_global_limits_are_never_conformance_results() -> Result<()> {
    let text = ":s sh:targetNode :root ; sh:property :q, :r .
        :q sh:path :member ; sh:qualifiedValueShape [ sh:class :Empty ] ;
           sh:qualifiedMinCount 0 ; sh:qualifiedValueShapesDisjoint true .
        :r sh:path :other ; sh:qualifiedValueShape [ sh:path :l ; sh:lessThan :r ] ;
           sh:qualifiedMinCount 0 .";
    let program = compile(text)?;
    let data = facts(":root :member :x . :x :l 1e4 ; :r 1 .")?;
    assert_eq!(
        program
            .validate(&data, &Budget::default())
            .unwrap_err()
            .stage,
        "knowledge"
    );
    let data = facts(":root :member :x . :x :l 0 ; :r 1 .")?;
    assert!(program.validate(&data, &Budget::default())?.conforms);
    for b in [Budget::new(8, usize::MAX), Budget::new(usize::MAX, 3000)] {
        assert_eq!(program.validate(&data, &b).unwrap_err().stage, "budget");
    }
    let b = Budget::default();
    b.cancel();
    assert_eq!(program.validate(&data, &b).unwrap_err().stage, "cancelled");
    Ok(())
}

#[test]
fn distant_changes_force_complete_recheck_and_failed_commit_preserves_policy() -> Result<()> {
    let b = Budget::default();
    let edge = fact("root", "member", "child");
    let license = fact("child", "license", "current");
    let initial = vec![edge.clone(), license];
    let checked = compile(EXACT)?.baseline(initial.iter().cloned().collect(), &b)?;
    let stale = checked.refresh(BTreeSet::from([edge.clone()]), &b)?;
    assert!(checked.report().conforms);
    assert!(!stale.report().conforms);
    assert_eq!(stale.scope(), CheckScope::Full);
    let mut db = Knowledge::memory("qualified")?;
    let mut seed = Batch::new("seed", 1);
    seed.validation = Some(ValidationPolicy {
        revision: 1,
        profile: Some(ValidationProfile {
            graph: None,
            rules: None,
            mode: ValidationMode::Enforce,
            shapes: facts(EXACT)?.into_iter().collect(),
        }),
    });
    seed.revisions.push(revision("a", 1, initial));
    db.append(seed, &b)?;
    let before = db.head().clone();
    let mut change = Batch::new("change", 2);
    change.revisions.push(revision("a", 2, vec![edge]));
    let preview = db.preview(&change, &b)?;
    assert!(!preview.accepted);
    assert_eq!(&preview.validation.unwrap().report, stale.report());
    assert_eq!(db.append(change, &b).unwrap_err().stage, "validation");
    assert_eq!(db.head(), &before);
    assert!(db.last_validation().unwrap().conforms);
    Ok(())
}

#[test]
fn node_shape_bounds_without_a_value_shape_do_not_instantiate_a_constraint() -> Result<()> {
    let shape = ":s a sh:NodeShape ; sh:targetNode :a, :b ; sh:class :C ;
        sh:qualifiedMinCount 2 ; sh:qualifiedMaxCount 1 ;
        sh:qualifiedValueShapesDisjoint true .";
    let report = compile(shape)?.validate(&facts(":a a :C .")?, &Budget::default())?;
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.results[0].focus_node, "<urn:b>");
    assert!(
        report.results[0]
            .source_constraint_component
            .ends_with("#ClassConstraintComponent>")
    );
    assert!(compile(":s sh:qualifiedMaxCount 1.0 .").is_err());
    assert!(compile(":s sh:qualifiedValueShapesDisjoint 1 .").is_err());
    assert!(compile(":s sh:qualifiedValueShape :v ; sh:qualifiedMinCount 1 .").is_err());
    Ok(())
}
