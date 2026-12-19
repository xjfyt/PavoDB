use super::*;

fn fixture() -> Result<Graph> {
    let mut g = Graph::default();
    g.create_table(
        Schema {
            constraints: Default::default(),
            name: "N".into(),
            fields: vec![
                Field {
                    name: "name".into(),
                    ty: "STRING".into(),
                },
                Field {
                    name: "email".into(),
                    ty: "STRING".into(),
                },
            ],
            primary_key: Some("name".into()),
            endpoints: vec![],
        },
        false,
    )?;
    for label in ["ISA", "PARENT", "LINK", "WORKS", "BACK"] {
        g.create_table(
            Schema {
                constraints: Default::default(),
                name: label.into(),
                fields: vec![],
                primary_key: None,
                endpoints: vec![("N".into(), "N".into())],
            },
            false,
        )?;
    }
    for name in ["Alice", "Engineer", "Human", "Entity", "Lab"] {
        g.insert_node("N", Props::from_iter([("name".into(), json!(name))]))?;
    }
    for (rel, start, end) in [
        ("ISA", 1, 2),
        ("PARENT", 2, 3),
        ("PARENT", 3, 4),
        ("WORKS", 1, 5),
        ("WORKS", 1, 5),
        ("LINK", 1, 2),
        ("LINK", 2, 3),
        ("LINK", 3, 4),
    ] {
        g.insert_edge(rel, start, end, Props::new())?;
    }
    Ok(g)
}

fn query(g: &Graph, name: &str, opts: Value) -> Result<Vec<Vec<Value>>> {
    Ok(crate::call(name, g, opts.as_object().unwrap(), &Budget::default())?.rows)
}

#[test]
fn hierarchy_proofs_cover_multiple_levels_and_cycle() -> Result<()> {
    let mut g = fixture()?;
    let types = query(
        &g,
        "ontology.types",
        json!({
            "source":{"label":"N","key":"Alice"},"instanceOf":"ISA","subClassOf":"PARENT"
        }),
    )?;
    assert_eq!(
        json!(types),
        json!([
            [1, 2, "Engineer", 1, [6]],
            [1, 3, "Human", 2, [6, 7]],
            [1, 4, "Entity", 3, [6, 7, 8]]
        ])
    );
    g.insert_edge("PARENT", 4, 2, Props::new())?;
    let hierarchy = query(
        &g,
        "ontology.hierarchy",
        json!({"source":2,"subClassOf":"PARENT"}),
    )?;
    assert_eq!(hierarchy.len(), 3);
    assert_eq!(
        json!(hierarchy[2]),
        json!([2, 2, "Engineer", 3, [7, 8, 14]])
    );
    let cycles = query(&g, "ontology.validate", json!({"subClassOf":"PARENT"}))?;
    assert_eq!(cycles.len(), 3);
    assert_eq!(
        json!(cycles[0]),
        json!([2, "cycle", "PARENT", 2, [7, 8, 14]])
    );
    Ok(())
}

#[test]
fn inference_reaches_fixed_point_and_does_not_mutate_snapshot() -> Result<()> {
    let mut g = fixture()?;
    // Reverse of this late fact completes another forward path.
    g.insert_edge("BACK", 5, 4, Props::new())?;
    let original = g.clone();
    let result = query(
        &g,
        "ontology.infer",
        json!({
            "transitive":["LINK"],"inverse":{"LINK":"BACK"}
        }),
    )?;
    assert_eq!(result.len(), 16);
    assert!(
        result
            .iter()
            .any(|r| r[0] == 1 && r[1] == "LINK" && r[2] == 5 && r[4] == json!([11, 12, 13, 14]))
    );
    assert!(
        result
            .iter()
            .any(|r| r[0] == 5 && r[1] == "BACK" && r[2] == 1 && r[4] == json!([14, 13, 12, 11]))
    );
    let projected = query(
        &g,
        "ontology.infer",
        json!({"edgeLabels":["WORKS"],"symmetric":["WORKS"],"includeAsserted":true}),
    )?;
    assert_eq!(
        json!(projected),
        json!([
            [1, "WORKS", 5, "asserted", [9]],
            [5, "WORKS", 1, "symmetric", [9]]
        ])
    );
    assert_eq!(g, original);
    Ok(())
}

#[test]
fn validate_checks_inherited_membership_and_distinct_neighbors() -> Result<()> {
    let g = fixture()?;
    let options = json!({
        "subClassOf":"PARENT","instanceOf":"ISA",
        "shapes":[{"relation":"WORKS","domain":"Human","range":"N","min":1,"max":1}],
        "required":{"Human":["name"]}
    });
    assert!(query(&g, "ontology.validate", options)?.is_empty());
    let rows = query(
        &g,
        "ontology.validate",
        json!({
            "subClassOf":"PARENT","instanceOf":"ISA",
            "shapes":[
                {"relation":"WORKS","domain":"Human","range":"N","min":2},
                {"relation":"WORKS","domain":"Company","range":"Human"}
            ],
            "required":{"Human":["email"]},
            "disjoint":[["Engineer","Entity"]]
        }),
    )?;
    assert_eq!(rows.len(), 7);
    assert_eq!(rows[0][1], "disjoint");
    assert_eq!(rows[1][1], "required");
    assert_eq!(rows[2][1], "cardinality");
    assert_eq!(rows[2][4]["count"], 1);
    assert_eq!(rows[3][1], "domain");
    assert_eq!(rows[4][1], "range");
    assert_eq!(rows[4][4]["edgeId"], 9);
    Ok(())
}

#[test]
fn conflicting_rules_and_bad_shapes_fail_closed() -> Result<()> {
    let g = fixture()?;
    for opts in [
        json!({"inverse":{"A":"B","C":"B"}}),
        json!({"transitive":["LINK"],"directed":false}),
        json!({"symmetric":[""]}),
        json!({"transitive":"LINK"}),
        json!({}),
    ] {
        assert_eq!(query(&g, "ontology.infer", opts).unwrap_err().stage, "bind");
    }
    for opts in [
        json!({"shapes":[{"relation":"WORKS","domain":"N","range":"N","min":2,"max":1}]}),
        json!({"shapes":[{"relation":"WORKS","domain":"N","range":"N","mins":2}]}),
        json!({"disjoint":[["A","A"]]}),
        json!({"instanceOf":"ISA","className":"missing"}),
    ] {
        assert_eq!(
            query(&g, "ontology.validate", opts).unwrap_err().stage,
            "bind"
        );
    }
    Ok(())
}

#[test]
fn cyclic_relations_have_finite_closure_or_exhaust_budget() -> Result<()> {
    let mut g = fixture()?;
    g.insert_edge("LINK", 4, 1, Props::new())?;
    let options = json!({"transitive":["LINK"],"includeAsserted":true});
    assert_eq!(query(&g, "ontology.infer", options.clone())?.len(), 16);
    let projection = Projection::new(&g, &Props::new(), &Budget::default())?;
    let small = Budget::new(30, 1 << 20);
    assert_eq!(
        run(
            "ontology.infer",
            &projection,
            options.as_object().unwrap(),
            &small
        )
        .unwrap_err()
        .stage,
        "budget"
    );
    small.cancel();
    assert_eq!(
        run("ontology.hierarchy", &projection, &Props::new(), &small)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    Ok(())
}

#[test]
fn chains_join_late_premises_and_explain_an_inverse() -> Result<()> {
    let g = fixture()?;
    let opts = json!({
        "chains":[
            {"left":"EMPLOYS","right":"ISA","relation":"HIRES"},
            {"left":"HIRES","right":"PARENT","relation":"HIRES"}
        ],
        "inverse":{"WORKS":"EMPLOYS"},
        "explain":true
    });
    let rows = query(&g, "ontology.infer", opts)?;
    // 5 <-WORKS- 1 -ISA-> 2 -PARENT-> 3 -PARENT-> 4.
    let row = rows.iter().find(|r| r[1] == "HIRES" && r[2] == 4).unwrap();
    assert_eq!(row[0], 5);
    assert_eq!(row[3], "chain");
    assert_eq!(row[4], json!([9, 6, 7, 8]));
    let steps = row[5].as_array().unwrap();
    assert_eq!(steps.len(), 8);
    let final_step = &steps[7];
    assert_eq!(final_step["target"], 4);
    assert_eq!(final_step["relation"], "HIRES");
    let rule = steps.iter().find(|v| v["rule"] == "inverse").unwrap();
    let premise = rule["premises"][0].as_u64().unwrap() as usize;
    assert_eq!(steps[premise]["edgeId"], 9);
    for (i, step) in steps.iter().enumerate() {
        for parent in step["premises"].as_array().unwrap() {
            assert!(parent.as_u64().unwrap() < i as u64);
        }
    }
    Ok(())
}

#[test]
fn asserted_chain_result_wins_and_rules_are_strict() -> Result<()> {
    let mut g = fixture()?;
    g.insert_edge("BACK", 1, 3, Props::new())?;
    let rows = query(
        &g,
        "ontology.infer",
        json!({
            "chains":[{"left":"ISA","right":"PARENT","relation":"BACK"}]
        }),
    )?;
    assert!(rows.is_empty());
    for chain in [
        json!({"left":"LINK","right":"LINK","relation":""}),
        json!({"left":"LINK","right":"LINK","relation":"OTHER","typo":"x"}),
        json!({"left":"LINK","right":null,"relation":"OTHER"}),
    ] {
        assert_eq!(
            query(&g, "ontology.infer", json!({"chains":[chain]}))
                .unwrap_err()
                .stage,
            "bind"
        );
    }
    Ok(())
}

#[test]
fn properties_validate_inherited_classes_and_distinct_edges() -> Result<()> {
    let mut g = fixture()?;
    g.create_table(
        Schema {
            constraints: Default::default(),
            name: "SCORES".into(),
            fields: vec![
                Field {
                    name: "raw".into(),
                    ty: "INT64".into(),
                },
                Field {
                    name: "ratio".into(),
                    ty: "DOUBLE".into(),
                },
            ],
            primary_key: None,
            endpoints: vec![("N".into(), "N".into())],
        },
        false,
    )?;
    for score in [9007199254740992_i64, 9007199254740993_i64] {
        g.insert_edge(
            "SCORES",
            1,
            5,
            Props::from_iter([("raw".into(), json!(score)), ("ratio".into(), json!(1))]),
        )?;
    }
    let rows = query(
        &g,
        "ontology.validate",
        json!({
            "instanceOf":"ISA","subClassOf":"PARENT",
            "properties":[
                {"class":"Human","property":"name","datatype":"STRING","minLength":6,"in":["Lab"]},
                {"class":"Human","property":"email","datatype":"STRING","required":true},
                {"class":"Human","property":"name","datatype":"BOOLEAN"},
                {"relation":"SCORES","property":"raw","datatype":"INT64","maxInclusive":9007199254740992_i64},
                {"relation":"SCORES","property":"ratio","datatype":"DOUBLE","minInclusive":1,"in":[1]}
            ]
        }),
    )?;
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0][1], "in");
    assert_eq!(rows[1][1], "minLength");
    assert_eq!(rows[1][4]["actual"], 5);
    assert_eq!(rows[2][1], "required");
    assert_eq!(rows[3][1], "datatype");
    assert_eq!(rows[4][1], "maxInclusive");
    assert_eq!(rows[4][2], "SCORES");
    assert_eq!(rows[4][3], 5);
    assert_eq!(rows[4][4]["index"], 3);
    assert_eq!(rows[4][4]["edgeId"], 15);
    Ok(())
}

#[test]
fn invalid_property_contracts_fail_even_without_matching_instances() -> Result<()> {
    let g = fixture()?;
    for conflict in [
        json!({"relation":"WORKS"}),
        json!({"in":[]}),
        json!({"in":[1]}),
        json!({"minLength":2,"maxLength":1}),
        json!({"minInclusive":5}),
        json!({"minLength":null}),
        json!({"datatype":"ANY"}),
        json!({"maxLenght":4}),
    ] {
        let mut rule = json!({"class":"Absent","property":"name","datatype":"STRING"});
        rule.as_object_mut()
            .unwrap()
            .extend(conflict.as_object().unwrap().clone());
        let result = query(&g, "ontology.validate", json!({"properties":[rule]}));
        assert_eq!(result.unwrap_err().stage, "bind");
    }
    Ok(())
}
