//! Opt-in paths must preserve the expression, not just the reachable values.
mod common;
#[path = "../../pavodb/tests/support/mod.rs"]
mod support;

use pavodb_knowledge::*;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

fn text(body: &str) -> String {
    format!(
        "@prefix : <urn:> . @prefix sh: <http://www.w3.org/ns/shacl#> .
         @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> . {body}"
    )
}

fn facts(body: &str) -> Result<Vec<Fact>> {
    Ok(Document::parse_rdf(
        Format::Turtle,
        text(body).as_bytes(),
        None,
        &Budget::default(),
    )?
    .assertions
    .into_iter()
    .map(|a| a.fact)
    .collect())
}

fn run(shapes: &str, data: &str) -> Result<PathValidationReport> {
    Shapes::validate_with_paths(&facts(shapes)?, &facts(data)?, &Budget::default())
}

fn reached(path: &str, data: &str) -> Result<Vec<String>> {
    let shape = format!(":s sh:targetNode :a ; sh:path {path} ; sh:in () .");
    Ok(run(&shape, data)?
        .results
        .into_iter()
        .map(|v| v.value.unwrap())
        .collect())
}

const INHERITED: &str = ":Meta rdfs:subClassOf :Branch, :Other .
    :Branch rdfs:subClassOf :Meta, sh:NodeShape .
    :Other rdfs:subClassOf rdfs:Class .
    :S a :Meta ; sh:in (:good) .";
const INSTANCES: &str = ":bad a :Child . :good a :Child . :Child rdfs:subClassOf :S .";

#[test]
fn implicit_targets_use_the_shapes_graph_then_the_data_graph() -> Result<()> {
    // Same target and violation as W3C targets/targetClassImplicit-001,
    // then derive both shape types via a cyclic subclass graph.
    let direct = ":S a sh:NodeShape, rdfs:Class ; sh:in (:good) .";
    let expected = run(direct, INSTANCES)?;
    assert_eq!(expected.results.len(), 1);
    assert_eq!(expected.results[0].focus_node, "<urn:bad>");
    assert_eq!(run(INHERITED, INSTANCES)?, expected);
    let explicit = INHERITED.replace("sh:in", "sh:targetClass :S ; sh:in");
    assert_eq!(run(&explicit, INSTANCES)?, expected);

    let shapes = ":S a sh:NodeShape, :Meta ; sh:in () .";
    let data = ":Meta rdfs:subClassOf rdfs:Class . :bad a :S .";
    assert!(run(shapes, data)?.conforms);
    let only_in_shapes = format!("{INHERITED} :Child rdfs:subClassOf :S .");
    assert!(run(&only_in_shapes, ":bad a :Child .")?.conforms);
    let untyped = ":S a rdfs:Class ; sh:in () .";
    assert!(run(untyped, INSTANCES)?.conforms);
    let property = ":Meta rdfs:subClassOf sh:PropertyShape, rdfs:Class .
        :S a :Meta ; sh:path (:p :name) ; sh:minCount 1 .";
    let report = run(property, ":x a :S . :y a :S ; :p :z . :z :name :valid .")?;
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.results[0].focus_node, "<urn:x>");
    Ok(())
}

#[test]
fn inherited_type_conflicts_are_checked_before_evaluation() -> Result<()> {
    for body in [
        ":Meta rdfs:subClassOf sh:NodeShape . :x a :Meta ; sh:path :p .",
        ":Meta rdfs:subClassOf sh:PropertyShape . :x a :Meta .",
        ":Meta rdfs:subClassOf sh:NodeShape, rdfs:Class . [] a :Meta .",
    ] {
        let shapes = format!(":ok sh:targetNode :other . {body}");
        assert_eq!(run(&shapes, "").unwrap_err().stage, "knowledge");
        Shapes::compile(&facts(&shapes)?, &Budget::default())?;
    }
    Ok(())
}

#[test]
fn legacy_policy_and_replay_keep_direct_shape_declarations() -> Result<()> {
    let budget = Budget::default();
    let data = facts(INSTANCES)?;
    let shapes = facts(INHERITED)?;
    let program = Shapes::compile(&shapes, &budget)?;
    assert!(program.validate(&data, &budget)?.conforms);
    let untyped = facts(":S a rdfs:Class ; sh:in () .")?;
    assert_eq!(
        Shapes::compile(&untyped, &budget)?
            .validate(&data, &budget)?
            .results
            .len(),
        2
    );
    let mut request = json!({"op":"validate","shapes":text(INHERITED),"data":text(INSTANCES)});
    assert_eq!(call(&request, true)["result"]["conforms"], true);
    request["complexPaths"] = json!(true);
    assert_eq!(call(&request, true)["result"]["conforms"], false);

    let temp = support::Temp::new();
    let path = temp.0.join("legacy.pavo");
    let mut ledger = Knowledge::create_new(&path, "legacy")?;
    let mut batch = Batch::new("load", 1);
    batch.revisions.push(common::revision("source", 1, data));
    batch.validation = Some(ValidationPolicy {
        revision: 1,
        profile: Some(ValidationProfile {
            graph: None,
            rules: None,
            mode: ValidationMode::Enforce,
            shapes,
        }),
    });
    assert!(
        ledger
            .append(batch, &budget)?
            .validation
            .unwrap()
            .report
            .conforms
    );
    let head = ledger.head().clone();
    drop(ledger);
    let reopened = Knowledge::open_read_only(&path, &budget)?;
    assert_eq!(&head, reopened.head());
    assert!(reopened.last_validation().unwrap().conforms);
    Ok(())
}

#[test]
fn sequence_and_alternative_use_sets_but_report_original_order_and_repetitions() -> Result<()> {
    let data = ":a :p :b, :c ; :other :z . :b :q :z . :c :q :z .";
    let shape = ":s sh:targetNode :a ; sh:path [ sh:alternativePath ( (:p :q) :other :other ) ] ;
         sh:maxCount 1 ; sh:nodeKind sh:Literal .";
    let report = run(shape, data)?;
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.results[0].value.as_deref(), Some("<urn:z>"));
    let predicate = |p: &str| json!({"predicate":format!("<urn:{p}>"),"inverse":false});
    assert_eq!(
        json!(report)["results"][0]["resultPath"],
        json!({"alternativePath":[
            {"sequence":[predicate("p"),predicate("q")]},predicate("other"),predicate("other")
        ]})
    );
    assert_eq!(reached("(:p :q)", data)?, ["<urn:z>"]);
    assert!(reached("(:q :p)", data)?.is_empty());
    let path = "[ rdf:first :p ; rdf:rest ( :q ) ; sh:inversePath :q ]";
    assert_eq!(reached(path, data)?, ["<urn:z>"]);
    // Turtle () is the IRI rdf:nil. It is not an empty sequence.
    assert_eq!(reached("()", ":a rdf:nil :z .")?, ["<urn:z>"]);
    Ok(())
}

#[test]
fn a_repeated_operand_is_not_a_cycle_and_inverse_reverses_the_entire_sequence() -> Result<()> {
    let data = ":b :p :a . :c :p :b . :d :q :c .";
    let shape = ":s sh:targetNode :a ; sh:path ( _:inv _:inv ) ; sh:hasValue :c .
                 _:inv sh:inversePath :p .";
    assert!(run(shape, data)?.conforms);
    assert_eq!(reached("[sh:inversePath (:q :p :p)]", data)?, ["<urn:d>"]);
    assert!(reached("[sh:inversePath (:p :p :q)]", data)?.is_empty());
    assert_eq!(
        reached("[sh:inversePath [sh:inversePath :p]]", ":a :p :e .")?,
        ["<urn:e>"]
    );
    assert_eq!(
        reached("[sh:inversePath [sh:alternativePath (:p :q)]]", data)?,
        ["<urn:b>"]
    );
    Ok(())
}

#[test]
fn unbounded_walks_terminate_on_cycles_and_include_the_seed_only_when_reachable() -> Result<()> {
    let chain = ":a :p :b . :b :p :c .";
    let cycle = ":a :p :b . :b :p :a, :c . :c :p :c .";
    let all = ["<urn:a>", "<urn:b>", "<urn:c>"];
    let even = ["<urn:a>", "<urn:c>"];
    for (path, data, want) in [
        ("[sh:zeroOrMorePath :p]", "", &all[..1]),
        ("[sh:oneOrMorePath :p]", "", &all[..0]),
        ("[sh:zeroOrOnePath :p]", "", &all[..1]),
        ("[sh:zeroOrMorePath :p]", chain, &all[..]),
        ("[sh:oneOrMorePath :p]", chain, &all[1..]),
        ("[sh:zeroOrOnePath :p]", chain, &all[..2]),
        ("[sh:oneOrMorePath :p]", cycle, &all[..]),
        ("[sh:oneOrMorePath [sh:zeroOrOnePath :p]]", chain, &all[..]),
        ("[sh:zeroOrMorePath (:p :p)]", cycle, &even[..]),
    ] {
        assert_eq!(reached(path, data)?, want, "{path}");
    }
    Ok(())
}

#[test]
fn closed_shapes_never_whitelist_the_first_step_of_a_compound_path() -> Result<()> {
    let shape = ":s sh:targetNode :a ; sh:closed true ; sh:property
        [ sh:path (:p :q) ; sh:qualifiedValueShape [sh:nodeKind sh:IRI] ; sh:qualifiedMinCount 1 ] .";
    let report = run(shape, ":a :p :b . :b :q :c .")?;
    assert_eq!(report.results.len(), 1);
    assert!(
        report.results[0]
            .source_constraint_component
            .ends_with("#ClosedConstraintComponent>")
    );
    assert_eq!(
        json!(report)["results"][0]["resultPath"],
        json!({"predicate":"<urn:p>","inverse":false})
    );
    Ok(())
}

#[test]
fn malformed_and_recursive_expressions_fail_before_the_first_focus() -> Result<()> {
    for path in [
        "(:p) .",
        "([sh:inversePath 1] :q) .",
        "[sh:alternativePath ()] .",
        "[sh:alternativePath (:p)] .",
        "[sh:zeroOrOnePath :p, :q] .",
        "[sh:oneOrMorePath :p ; :note :bad] .",
        "[sh:inversePath :q ; sh:zeroOrMorePath :p] .",
        "_:x . _:x sh:inversePath _:x .",
        "_:x . _:x sh:oneOrMorePath ( :q _:x ) .",
        "_:x . _:x rdf:first :p ; rdf:rest _:x .",
        "_:x . _:x rdf:first :p, :r ; rdf:rest ( :q ) .",
        "(:p :q) . rdf:nil rdf:first :r ; rdf:rest rdf:nil .",
    ] {
        let shapes = facts(&format!(":s sh:path {path}"))?;
        let err = Shapes::validate_with_paths(&shapes, [], &Budget::default()).unwrap_err();
        assert_eq!(err.stage, "knowledge", "{path}");
    }
    let mut path = String::from(":p");
    for _ in 0..15 {
        path = format!("[ sh:zeroOrOnePath {path} ]");
    }
    assert_eq!(reached(&path, "")?, ["<urn:a>"]);
    let too_deep = format!("[ sh:zeroOrOnePath {path} ]");
    assert_eq!(reached(&too_deep, "").unwrap_err().stage, "knowledge");
    Ok(())
}

#[test]
fn budgets_cover_transitive_walks_and_repeated_report_trees() -> Result<()> {
    let shape = facts(":s sh:targetSubjectsOf :p ; sh:path [ sh:oneOrMorePath :p ] ; sh:in () .")?;
    let mut data = String::new();
    for i in 0..32 {
        data += &format!(":n{i} :p :n{} .", i + 1);
    }
    let graph = facts(&data)?;
    let validate = |b: &Budget| Shapes::validate_with_paths(&shape, &graph, b);
    assert_eq!(validate(&Budget::default())?.results.len(), 32 * 33 / 2);
    for b in [
        Budget::new(512, usize::MAX),
        Budget::new(usize::MAX, 64 * 1024),
    ] {
        assert_eq!(validate(&b).unwrap_err().stage, "budget");
    }
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(validate(&cancelled).unwrap_err().stage, "cancelled");
    Ok(())
}

fn call(req: &Value, success: bool) -> Value {
    let mut proc = Command::new(env!("CARGO_BIN_EXE_pavo-knowledge"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    proc.stdin
        .take()
        .unwrap()
        .write_all(req.to_string().as_bytes())
        .unwrap();
    let output = proc.wait_with_output().unwrap();
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(output.status.success(), success, "{response}");
    assert_eq!(response["ok"], success);
    response
}

#[test]
fn explicit_offline_mode_and_unmodified_simple_report_contract() -> Result<()> {
    let composite = ":s sh:targetNode :a ; sh:path ([sh:zeroOrMorePath :p] :q) ; sh:minCount 1 .";
    assert!(Shapes::compile(&facts(composite)?, &Budget::default()).is_err());
    let mut request = json!({"op":"validate","shapes":text(composite),"data":""});
    assert_eq!(call(&request, false)["stage"], "knowledge");
    request["complexPaths"] = json!(true);
    let reply = call(&request, true);
    assert_eq!(
        reply["result"]["results"][0]["resultPath"],
        json!({"sequence":[
            {"zeroOrMorePath":{"predicate":"<urn:p>","inverse":false}},
            {"predicate":"<urn:q>","inverse":false}
        ]})
    );
    request["complexPaths"] = json!(1);
    assert_eq!(call(&request, false)["stage"], "request");
    let simple = text(":s sh:targetNode :a ; sh:path [sh:inversePath :p] ; sh:minCount 1 .");
    request["shapes"] = json!(simple);
    request["complexPaths"] = json!(false);
    let plain = call(&request, true);
    request["complexPaths"] = json!(true);
    assert_eq!(plain, call(&request, true));
    Ok(())
}

#[test]
fn simple_report_literals_need_no_type_hint() {
    let empty = ValidationReport {
        conforms: true,
        results: vec![],
    };
    assert!(empty.results.is_empty());
    let node = Violation {
        focus_node: "<urn:a>".into(),
        result_path: None,
        source_constraint_component: "<urn:test>".into(),
        value: None,
        result_severity: "<urn:severity>".into(),
        source_shape: "<urn:shape>".into(),
    };
    assert!(node.result_path.is_none());
}
