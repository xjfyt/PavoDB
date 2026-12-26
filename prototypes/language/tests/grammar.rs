use pavodb_contracts::*;
use pavodb_language::parse;

fn clauses(text: &str) -> Vec<Clause> {
    let Statement::Query(clauses) = parse(text).unwrap() else {
        panic!("expected query")
    };
    clauses
}

#[test]
fn arithmetic_binds_before_list_string_and_null_predicates() {
    let tree = |expr: &str| clauses(&format!("RETURN {expr} AS value"));
    for (raw, explicit) in [
        ("[1]+2 IN [3]+4", "([1]+2) IN ([3]+4)"),
        ("1+2*3 IN [7]=true", "((1+(2*3)) IN [7])=true"),
        (
            "'a'+'bc' STARTS WITH 'a'+'b'",
            "('a'+'bc') STARTS WITH ('a'+'b')",
        ),
        ("'a'+'b' ENDS WITH 'b'", "('a'+'b') ENDS WITH 'b'"),
        ("'a'+'b' CONTAINS 'a'", "('a'+'b') CONTAINS 'a'"),
        ("1+null IS NULL", "(1+null) IS NULL"),
        ("NOT -x^2 IN ys AND z", "(NOT (((-x)^2) IN ys)) AND z"),
        ("a=b IN c", "a=(b IN c)"),
        ("x+y[0] IN z", "(x+(y[0])) IN z"),
        ("2^3^2*4+5", "(((2^3)^2)*4)+5"),
        ("NOT a=b OR c AND d", "(NOT (a=b)) OR (c AND d)"),
    ] {
        assert_eq!(tree(raw), tree(explicit), "{raw}");
    }
    assert_ne!(tree("[1]+2 IN [3]+4"), tree("[1]+(2 IN [3])+4"));
    for (open, close) in [("[", "]"), ("{a:", "}")] {
        let nested = format!("RETURN {}1{}", open.repeat(40), close.repeat(40));
        assert!(
            parse(&nested)
                .unwrap_err()
                .message
                .contains("nested too deeply")
        );
    }
}

#[test]
fn ddl_keeps_declaration_and_endpoint_order() {
    let Statement::CreateTable{schema,if_not_exists}=parse(
        "CrEaTe NODE TABLE IF NOT EXISTS V(id INTEGER, label STRING, active Bool, PRIMARY KEY(id));"
    ).unwrap() else{panic!()};
    assert!(if_not_exists);
    assert_eq!(schema.primary_key.as_deref(), Some("id"));
    assert_eq!(
        schema
            .fields
            .iter()
            .map(|f| f.ty.as_str())
            .collect::<Vec<_>>(),
        ["INT64", "STRING", "BOOLEAN"]
    );
    let Statement::CreateTable { schema, .. } =
        parse("CREATE REL TABLE E(FROM V TO W, FROM V TO V, weight FLOAT)").unwrap()
    else {
        panic!()
    };
    assert_eq!(
        schema.endpoints,
        vec![("V".into(), "W".into()), ("V".into(), "V".into())]
    );
    assert_eq!(schema.fields[0].ty, "DOUBLE");
}

#[test]
fn parameters_unicode_and_literal_boundaries() {
    let statement = clauses(
        r#"CREATE (:`图``谱` {编号:$编号, label:'O''Neil; // \u5317\U0001F99A', hint:null}),
        (:V {id:-9223372036854775808}),(:V {id:9223372036854775807}) /* ; */;"#,
    );
    let Clause::Create(nodes) = &statement[0] else {
        panic!()
    };
    assert_eq!(nodes[0].start.label.as_deref(), Some("图`谱"));
    assert_eq!(nodes[0].start.props[0].1, Expr::Param("编号".into()));
    assert_eq!(
        nodes[0].start.props[1].1,
        Expr::Literal(json!("O'Neil; // 北🦚"))
    );
    assert_eq!(nodes[0].start.props[2].1, Expr::Literal(Value::Null));
    assert_eq!(nodes[1].start.props[0].1, Expr::Literal(json!(i64::MIN)));
    assert_eq!(nodes[2].start.props[0].1, Expr::Literal(json!(i64::MAX)));
}

#[test]
fn pattern_list_and_direction() {
    let statement = clauses(
        "MATCH (a:V),(b:V) WHERE a.id=1 AND b.id=2 CREATE (a)-[:E]->(b), (b)<-[r:E {w:.5}]-(a)",
    );
    let Clause::Match {
        patterns,
        filter: Some(Expr::Binary(_, op, _)),
        ..
    } = &statement[0]
    else {
        panic!()
    };
    assert_eq!(op, "AND");
    assert_eq!(patterns.len(), 2);
    let Clause::Create(edges) = &statement[1] else {
        panic!()
    };
    assert_eq!(edges[0].hops[0].0.direction, Direction::Out);
    assert_eq!(edges[1].hops[0].0.direction, Direction::In);
}

#[test]
fn path_modes_and_optional() {
    for (text, mode) in [
        ("", Mode::Walk),
        ("TRAIL", Mode::Trail),
        ("ACYCLIC", Mode::Acyclic),
        ("SHORTEST", Mode::Shortest),
        ("ALL SHORTEST", Mode::AllShortest),
    ] {
        let statement = clauses(&format!(
            "OPTIONAL MATCH p=(a)-[:E* {text} 0..3]->(b)--() RETURN p"
        ));
        let Clause::Match {
            patterns,
            optional: true,
            ..
        } = &statement[0]
        else {
            panic!()
        };
        assert_eq!(
            patterns[0].hops[0].0.range,
            Some(Range {
                mode,
                min: 0,
                max: Some(3)
            })
        );
        assert_eq!(patterns[0].hops[1].0.direction, Direction::Both);
    }
}

#[test]
fn projections_and_precedence() {
    let statement = clauses(
        "UNWIND [1,2] AS x WITH x WHERE NOT x IS NULL RETURN DISTINCT x + 2 * 3, count(*) AS n ORDER BY n DESC SKIP 0 LIMIT $limit // end",
    );
    let Clause::With(proj) = &statement[1] else {
        panic!()
    };
    assert!(matches!(&proj.filter,Some(Expr::Unary(op,_)) if op=="NOT"));
    let Clause::Return(proj) = &statement[2] else {
        panic!()
    };
    assert!(proj.distinct && proj.order[0].1);
    assert_eq!(proj.items[0].1, "x + 2 * 3");
    let Expr::Binary(_, op, rhs) = &proj.items[0].0 else {
        panic!()
    };
    assert_eq!(op, "+");
    assert!(matches!(rhs.as_ref(),Expr::Binary(_,op,_) if op=="*"));
    assert_eq!(proj.items[1].1, "n");
    assert_eq!(proj.limit, Some(Expr::Param("limit".into())));
}

#[test]
fn updates_and_introspection() {
    assert!(matches!(
        &clauses("MATCH (a:V) MERGE (a)-[:E]->(a)")[1],
        Clause::Merge(_)
    ));
    assert!(matches!(
        &clauses("MATCH (a) DETACH DELETE a")[1],
        Clause::Delete { detach: true, .. }
    ));
    let Statement::Call { name, args } = parse("CALL table_info('V') RETURN *").unwrap() else {
        panic!()
    };
    assert_eq!(name, "table_info");
    assert_eq!(args, vec![Expr::Literal(json!("V"))]);
}

#[test]
fn rejects_incomplete_or_ambiguous_input() {
    let bad = parse("RETURN '中', ?").unwrap_err();
    assert_eq!(bad.stage, "parse");
    assert!(bad.message.contains("byte 14:"), "{bad}");
    for input in [
        "",
        "// nothing",
        "CALL show_tables() RETURN name",
        "MATCH (a)",
        "CREATE (:V {id:1,id:2})",
        "RETURN 1; CREATE ()",
        "RETURN 1;;",
        "RETURN 'oops",
        "RETURN /*",
        "RETURN 1e+",
        "RETURN 1e9999",
        "RETURN 9223372036854775808",
        "RETURN -9223372036854775809",
        "MATCH ()-[:E*4..2]-() RETURN *",
        "CREATE NODE TABLE V(id INT PRIMARY KEY,PRIMARY KEY(id))",
        "CREATE REL TABLE E(foo INT)",
    ] {
        assert_eq!(parse(input).unwrap_err().stage, "parse", "{input}");
    }
}

#[test]
fn bounded_input_and_recursion() {
    for input in [
        " ".repeat(1_048_577),
        format!("RETURN {}0", "-".repeat(1000)),
        format!("RETURN {}1", "1+".repeat(1000)),
        format!("RETURN {}1{}", "[".repeat(1000), "]".repeat(1000)),
    ] {
        assert!(parse(&input).is_err());
    }
}

#[test]
fn namespaced_calls_and_property_writes_have_distinct_effects() {
    let stmt = parse("CALL algo.pagerank($options) RETURN *").unwrap();
    assert!(!stmt.is_write());
    assert_eq!(
        stmt,
        Statement::Call {
            name: "algo.pagerank".into(),
            args: vec![Expr::Param("options".into())]
        }
    );
    let stmt =
        parse("MATCH (n) SET n.title = $title, n.`score` = 7 REMOVE n.old RETURN n").unwrap();
    assert!(stmt.is_write());
    let Statement::Query(clauses) = stmt else {
        panic!()
    };
    let Clause::Set { assignments, .. } = &clauses[1] else {
        panic!()
    };
    assert_eq!(
        assignments[0].change,
        PropertyChange::Field("title".into(), Expr::Param("title".into()))
    );
    assert!(matches!(&assignments[1].change, PropertyChange::Field(k,_) if k=="score"));
    let Clause::Set { assignments, .. } = &clauses[2] else {
        panic!()
    };
    assert_eq!(
        assignments[0].change,
        PropertyChange::Field("old".into(), Expr::Literal(json!(null)))
    );
    assert!(parse("MATCH (n) REMOVE n.old").unwrap().is_write());
}

#[test]
fn merge_actions_are_unambiguous() {
    let stmt = clauses("MERGE (n:V {id:$id}) ON MATCH SET n.title=$title ON CREATE SET n.score=0");
    let Clause::Merge(action) = &stmt[0] else {
        panic!()
    };
    assert!(matches!(&action.on_create[0].change, PropertyChange::Field(k,_) if k=="score"));
    assert!(matches!(&action.on_match[0].change, PropertyChange::Field(k,_) if k=="title"));
    for bad in [
        "CALL algo.()",
        "CALL .algo()",
        "MATCH (n) SET n.name",
        "MATCH (n) REMOVE n.name=7",
        "MERGE (v:V {id:1}) ON MATCH SET v.x=1 ON MATCH SET v.y=2",
        "MERGE (v:V {id:1}) ON CREATE DELETE v",
    ] {
        assert_eq!(parse(bad).unwrap_err().stage, "parse", "{bad}");
    }
}

#[test]
fn compound_source_offsets_and_boundaries() {
    use pavodb_language::{Parsed, UnionMode, parse_compound};
    let text = "RETURN 'x UNION y' AS `Union` // UNION\n uNiOn /* ALL */ AlL RETURN $union;";
    let Parsed::Union { branches, mode } = parse_compound(text).unwrap() else {
        panic!("expected UNION ALL");
    };
    assert_eq!(branches.len(), 2);
    assert_eq!(mode, UnionMode::All);
    assert!(parse(text).is_err());
    assert!(matches!(
        parse_compound("RETURN 1 UNION RETURN 1 UNION ALL RETURN 1"),
        Ok(Parsed::Union {
            mode: UnionMode::Mixed,
            ..
        })
    ));
    let bad = "RETURN '中' UNION ALL RETURN (1 + )";
    assert!(
        parse_compound(bad)
            .unwrap_err()
            .message
            .contains(&format!("byte {}:", bad.find(')').unwrap()))
    );
    for input in [
        "UNION RETURN 1",
        "RETURN 1 UNION",
        "RETURN 1 UNION ALL;",
        "RETURN 1; UNION RETURN 2",
        "RETURN 1 UNION RETURN 2; RETURN 3",
        "RETURN 1 UNION UNION RETURN 2",
    ] {
        assert_eq!(parse_compound(input).unwrap_err().stage, "parse", "{input}");
    }
    let max = format!("{}RETURN 1", "RETURN 1 UNION ".repeat(255));
    assert!(parse_compound(&max).is_ok());
    assert!(parse_compound(&format!("{max} UNION RETURN 2")).is_err());
}

#[test]
fn parameter_discovery_uses_the_original_lexer() {
    use pavodb_language::parameter_names;
    let query = r#"RETURN $编号, $`a``b`, $z, $`two words`, "$ignore", 'it\'s $fake' AS `$quoted`
        // $line
        UNION ALL RETURN $z, $编号, $ /* $block */ foo, 'a''$b', 1, 2"#;
    assert_eq!(
        parameter_names(query).unwrap(),
        ["a`b", "foo", "two words", "z", "编号"]
    );
    assert!(
        parameter_names("RETURN '$x' AS `$name`")
            .unwrap()
            .is_empty()
    );
    for bad in ["RETURN $", "RETURN $123", "RETURN $``", "RETURN $'quoted'"] {
        assert_eq!(parameter_names(bad).unwrap_err().stage, "parse");
    }
}

#[test]
fn case_is_an_expression_with_ordered_arms() {
    let q = clauses(
        "RETURN 2 * CaSe $x WHEN 'END' THEN CASE WHEN $ok THEN 1 END \
         WHEN 'WHEN' THEN 2 ELSE 3 eNd + 4 AS n",
    );
    let Clause::Return(p) = &q[0] else { panic!() };
    let Expr::Binary(lhs, plus, _) = &p.items[0].0 else {
        panic!()
    };
    let Expr::Binary(_, times, rhs) = lhs.as_ref() else {
        panic!()
    };
    assert_eq!(plus, "+");
    assert_eq!(times, "*");
    let Expr::Case(case) = rhs.as_ref() else {
        panic!()
    };
    assert_eq!(case.subject, Some(Expr::Param("x".into())));
    assert_eq!(case.branches.len(), 2);
    assert_eq!(case.fallback, Some(Expr::Literal(json!(3))));
    let Expr::Case(inner) = &case.branches[0].1 else {
        panic!()
    };
    assert_eq!(inner.subject, None);
    assert_eq!(inner.fallback, None);
}

#[test]
fn case_requires_complete_arms_and_respects_expression_limits() {
    for bad in [
        "RETURN CASE END",
        "RETURN CASE 1 ELSE 2 END",
        "RETURN CASE WHEN true THEN END",
        "RETURN CASE x WHEN 1 2 END",
        "RETURN CASE WHEN true THEN 1 ELSE 2",
        "RETURN CASE WHEN true THEN 1 ELSE 2 WHEN false THEN 3 END",
    ] {
        assert_eq!(parse(bad).unwrap_err().stage, "parse", "{bad}");
    }
    let arms = |n| format!("RETURN CASE {} END", "WHEN true THEN 1 ".repeat(n));
    assert!(parse(&arms(256)).is_ok());
    assert!(parse(&arms(257)).is_err());
    let nested = format!(
        "RETURN {}1{}",
        "CASE WHEN true THEN ".repeat(32),
        " END".repeat(32)
    );
    assert!(parse(&nested).is_err());
    let operators = format!("RETURN CASE {} END", "WHEN 1=1 THEN 1 ".repeat(65));
    assert!(parse(&operators).is_err());
}

#[test]
fn combined_parse_preserves_parameter_names_and_error_order() {
    use pavodb_language::{Parsed, parameter_names, parse_compound, parse_with_parameters};

    fn separate(text: &str) -> Result<(Parsed, Vec<String>)> {
        let parsed = parse_compound(text)?;
        let names = if text.as_bytes().contains(&b'$') {
            parameter_names(text)?
        } else {
            Vec::new()
        };
        Ok((parsed, names))
    }

    let union = "RETURN $编号, $`a``b`, '$fake' AS `$alias` // $line\n\
                 UNION ALL RETURN $ /* $hidden */ x, $编号, $`two words`;";
    // A later malformed parameter must not mask the first syntax error.
    let first = "RETURN '中', ) UNION RETURN $123";
    for text in [
        "RETURN 42",
        "RETURN '$x' AS `$quoted` /* $comment */",
        "MATCH (n:V {id:$id}) WHERE n.score > $min RETURN n.id LIMIT $limit",
        "CREATE (:V {id:$key, score:$key})",
        "RETURN $x UNION RETURN $`x` UNION ALL RETURN $X",
        union,
        first,
        "RETURN $ok UNION ALL RETURN $",
        "RETURN $``",
        "RETURN $'quoted'",
        "RETURN $x; RETURN $bad",
        "RETURN $x /*",
    ] {
        assert_eq!(parse_with_parameters(text), separate(text), "{text}");
    }
    assert_eq!(
        parse_with_parameters(union).unwrap().1,
        ["a`b", "two words", "x", "编号"]
    );
    let error = parse_with_parameters(first).unwrap_err();
    assert_eq!(
        error.message,
        format!("byte {}: expected identifier", first.find(')').unwrap())
    );
}
