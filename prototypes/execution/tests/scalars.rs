use pavodb_binder::plan;
use pavodb_contracts::*;
use pavodb_execution::{execute, read};
use pavodb_language::parse;

fn query(q: &str, budget: &Budget) -> Result<Value> {
    let g = Graph::default();
    let p = Params::new();
    let stmt = parse(q)?;
    let bound = plan(&stmt, &g, &p)?;
    Ok(json!(read(&bound, &g, &p, budget)?.rows))
}

fn run(q: &str) -> Result<Value> {
    query(q, &Budget::default())
}

#[test]
fn container_predicates_and_map_properties_retain_their_types() -> Result<()> {
    assert_eq!(
        run("RETURN [1]+2 IN [3]+4,[1]+[2] IN [3]+[4],[1]+(2 IN [3])+4,
            1+2 IN [3], 1+null IS NULL, 'a'+'b' STARTS WITH 'ab',
            'a'+'b' ENDS WITH 'b', 'a'+'b' CONTAINS 'a'")?,
        json!([[false, false, [1, false, 4], true, true, true, true, true]])
    );
    assert_eq!(
        run("RETURN properties({a:[1,null],b:{k:2},_private:0}),properties(null)")?,
        json!([[{"a":[1,null],"b":{"k":2}},null]])
    );
    assert_eq!(
        run("WITH properties({_id:1}) AS a MATCH (a) RETURN a")
            .unwrap_err()
            .stage,
        "bind"
    );
    Ok(())
}

#[test]
fn decimal_text_truncates_toward_zero_without_double_rounding() -> Result<()> {
    assert_eq!(
        run("WITH [2,2.9,'1.7','-2.9','foo',' 5.0 ','.5','3.','+7.9',
             '0002.5','-1.23e1','2E+3','12e-1','-1e-1000000','1e1000000'] AS xs
             RETURN [n IN xs | toInteger(n)]")?,
        json!([[[2, 2, 1, -2, null, 5, 0, 3, 7, 2, -12, 2000, 1, 0, null]]])
    );
    assert_eq!(
        run(
            "RETURN toInteger('9007199254740993.9'),toInteger('9223372036854775807.0'),
             toInteger('-9.223372036854775808e18'),toInteger('9223372036854775807.1'),
             toInteger('-9223372036854775808.01'),toInteger('9223372036854775808.0')"
        )?,
        json!([[9007199254740993_i64, i64::MAX, i64::MIN, null, null, null]])
    );
    for invalid in [
        ".", "e2", "-.", "-1x", "1.1.1", "1.e", "1e1.1", "1.0e-", "1.2e2x", "3E3E3", "NaN", "Inf",
        "1.甲",
    ] {
        assert_eq!(
            run(&format!("RETURN toInteger('{invalid}')"))?,
            json!([[null]])
        );
    }
    Ok(())
}

#[test]
fn limited_unwind_of_an_integer_range_charges_only_a_pure_prefix() -> Result<()> {
    assert_eq!(
        run("UNWIND range(1,1000001) AS n WITH n LIMIT 3000 RETURN sum(n)")?,
        json!([[4501500]])
    );
    let small = || Budget::new(50, 4096);
    for (query_text, expected) in [
        (
            "UNWIND range(-9223372036854775808,9223372036854775807) AS n RETURN n LIMIT 2",
            json!([[i64::MIN], [i64::MIN + 1]]),
        ),
        (
            "UNWIND range(9223372036854775807,-9223372036854775808,-1) AS x RETURN x SKIP 1 LIMIT 2",
            json!([[i64::MAX - 1], [i64::MAX - 2]]),
        ),
        (
            "UNWIND range(0,-9223372036854775808,-9223372036854775808) AS x RETURN x LIMIT 2",
            json!([[0], [i64::MIN]]),
        ),
        ("UNWIND range(1,10,-1) AS x RETURN x LIMIT 1", json!([])),
        ("UNWIND range(4,4,-1) AS x RETURN x LIMIT 9", json!([[4]])),
        ("UNWIND range(1,100000) AS x RETURN x LIMIT 0", json!([])),
        ("UNWIND range(null,10,0) AS x RETURN x LIMIT 1", json!([])),
    ] {
        assert_eq!(query(query_text, &small())?, expected, "{query_text}");
    }
    let graph = Graph::default();
    let params = Params::from_iter([("end".into(), json!(1000000)), ("limit".into(), json!(2))]);
    let stmt = parse("UNWIND range(10,$end,2) AS x WITH x AS y LIMIT $limit RETURN y")?;
    let bound = plan(&stmt, &graph, &params)?;
    assert_eq!(
        json!(read(&bound, &graph, &params, &small())?.rows),
        json!([[10], [12]])
    );
    assert_eq!(
        read(&bound, &graph, &params, &Budget::new(50, 16))
            .unwrap_err()
            .stage,
        "budget"
    );
    let cancel = small();
    cancel.cancel();
    assert_eq!(
        read(&bound, &graph, &params, &cancel).unwrap_err().stage,
        "cancelled"
    );
    Ok(())
}

#[test]
fn range_prefix_never_masks_errors_or_changes_nontrivial_projections() -> Result<()> {
    for q in [
        "UNWIND range(1,2,0) AS n RETURN n LIMIT 0",
        "UNWIND range(1,2) AS n RETURN 1/(2-n) LIMIT 1",
        "UNWIND range(1,2) AS n WITH n LIMIT 2 WHERE 1/(2-n)>0 RETURN n",
        "UNWIND [1,0] AS x UNWIND range(1,2,x) AS n RETURN n LIMIT 1",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "execute", "{q}");
    }
    for suffix in [
        "RETURN n ORDER BY n DESC LIMIT 1",
        "RETURN DISTINCT n LIMIT 1",
        "RETURN count(n) LIMIT 1",
        "RETURN rand() LIMIT 1",
        "WITH n LIMIT 1 WHERE n>0 RETURN n",
        "RETURN n LIMIT 1+1",
    ] {
        let q = format!("UNWIND range(1,1000) AS n {suffix}");
        assert_eq!(
            query(&q, &Budget::new(100, 8192)).unwrap_err().stage,
            "budget",
            "{q}"
        );
    }
    let mut graph = Graph::default();
    let params = Params::new();
    let Statement::CreateTable { schema, .. } = parse("CREATE NODE TABLE V(id INT64 PRIMARY KEY)")?
    else {
        panic!()
    };
    graph.create_table(schema, false)?;
    let stmt = parse("UNWIND range(1,1000) AS n WITH n LIMIT 1 CREATE (:V {id:n})")?;
    let bound = plan(&stmt, &graph, &params)?;
    assert_eq!(
        execute(&bound, &mut graph, &params, &Budget::new(100, 8192))
            .unwrap_err()
            .stage,
        "budget"
    );
    assert!(graph.nodes.is_empty());
    Ok(())
}

#[test]
fn string_operations_count_unicode_scalars() -> Result<()> {
    assert_eq!(
        run(
            "WITH trim('  猫🐾a  ') AS s RETURN left(s,2), right(s,1), substring(s,1), substring(s,1,1), substring(s,10), reverse(s)"
        )?,
        json!([["猫🐾", "a", "🐾a", "🐾", "", "a🐾猫"]])
    );
    assert_eq!(
        run(
            "RETURN tOuPpEr(ltrim('  Straße ')), toLower(rtrim(' A ')), split('a||b|','|'), split('猫🐾',''), replace('甲甲乙','甲','B'), replace('猫','','x')"
        )?,
        json!([[
            "STRASSE ",
            " a",
            ["a", "", "b", ""],
            ["猫", "🐾"],
            "BB乙",
            "x猫x"
        ]])
    );
    Ok(())
}

#[test]
fn lists_and_inclusive_ranges() -> Result<()> {
    assert_eq!(
        run(
            "RETURN head([]), last([]), tail([]), reverse([1, null, 3]), tail([null,42]), isEmpty([]), isEmpty('')"
        )?,
        json!([[null, null, [], [3, null, 1], [42], true, true]])
    );
    assert_eq!(
        run(
            "RETURN range(5,1,-2), range(3,1), range(1,3,-1), range(9223372036854775807,9223372036854775807), range(0,-9223372036854775808,-9223372036854775808)"
        )?,
        json!([[[5, 3, 1], [], [], [i64::MAX], [0, i64::MIN]]])
    );
    assert_eq!(run("UNWIND range(1,5,2) AS n RETURN sum(n)")?, json!([[9]]));
    Ok(())
}

#[test]
fn conversions_preserve_integer_bounds_and_reject_nonfinite_values() -> Result<()> {
    assert_eq!(
        run(
            "RETURN toInteger('9223372036854775807'), toInteger('9223372036854775808'), toInteger(toFloat('9223372036854775808')), toInteger(-2.9), toInteger(true), toFloat(' 1e2 '), toFloat('NaN')"
        )?,
        json!([[i64::MAX, null, null, -2, 1, 100.0, null]])
    );
    assert_eq!(
        run(
            "RETURN toBoolean(' TRUE '), toBoolean('false'), toBoolean('yes'), toBoolean(-1), toBoolean(0)"
        )?,
        json!([[true, false, null, true, false]])
    );
    assert_eq!(
        run(
            "RETURN abs(-3), abs(-0.5), sign(-2), sign(0), ceil(0.1), floor(-0.1), round(-2.5), round(2.5), sqrt(4)"
        )?,
        json!([[3, 0.5, -1, 0, 1.0, -1.0, -2.0, 3.0, 2.0]])
    );
    Ok(())
}

#[test]
fn nulls_lazy_fallback_and_runtime_errors() -> Result<()> {
    assert_eq!(
        run(
            "RETURN range(null,3), replace('a',null,'b'), reverse(null), isEmpty(null), coalesce(toInteger('oops'),7,sqrt(-1))"
        )?,
        json!([[null, null, null, null, 7]])
    );
    for q in [
        "RETURN range(1,4,0)",
        "RETURN substring('abc',-1)",
        "RETURN right('abc',-1)",
        "RETURN abs(-9223372036854775808)",
        "RETURN sqrt(-1)",
        "UNWIND [true] AS item RETURN left(item,1)",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "execute", "{q}");
    }
    Ok(())
}

#[test]
fn expansion_is_charged_before_using_an_intermediate_result() {
    for q in [
        "RETURN size(range(-9223372036854775808,9223372036854775807))",
        "RETURN size(range(1,1000))",
        "RETURN head(split('abcdefghijklmnop',''))",
        "RETURN size(replace('aaaaaaaaaaaa','a','abcdefghijklmno'))",
    ] {
        assert_eq!(
            query(q, &Budget::new(10_000, 128)).unwrap_err().stage,
            "budget",
            "{q}"
        );
    }
    assert_eq!(
        query(
            "UNWIND range(1,100) AS i RETURN i",
            &Budget::new(10, 1_000_000)
        )
        .unwrap_err()
        .stage,
        "budget"
    );
}

#[test]
fn graph_fields_and_parameterized_write() -> Result<()> {
    let mut g = Graph::default();
    let Statement::CreateTable { schema, .. } =
        parse("CREATE NODE TABLE V(id INT64 PRIMARY KEY, title STRING)")?
    else {
        panic!()
    };
    g.create_table(schema, false)?;
    let p = Params::from_iter([("text".into(), json!("  红,蓝 "))]);
    let stmt = parse(
        "CREATE (v:V {id:toInteger('1')}) SET v.title=last(split(trim($text),',')) RETURN keys(v), keys(properties(v)), v.title",
    )?;
    let bound = plan(&stmt, &g, &p)?;
    assert_eq!(
        json!(execute(&bound, &mut g, &p, &Budget::default())?.rows),
        json!([[["id", "title"], ["id", "title"], "蓝"]])
    );
    g.validate()
}

#[test]
fn original_dialect_functions_have_separate_semantics() -> Result<()> {
    assert_eq!(
        run(
            "RETURN substr('甲乙丙',1,2),substring('甲乙丙',1,2),string_split('a,,b',','),split('a,,b',',')"
        )?,
        json!([["甲乙", "乙丙", ["a", "b"], ["a", "", "b"]]])
    );
    assert_eq!(
        run("RETURN list_extract([1,2],-1),list_reverse([3,4]),round(-1.25,1),round(15,-1)")?,
        json!([[2, [4, 3], -1.3, 20.0]])
    );
    for q in [
        "RETURN list_extract([1],0)",
        "RETURN list_extract([1],2)",
        "RETURN round(1,400)",
        "RETURN string_split('abc','')",
    ] {
        assert_eq!(run(q).unwrap_err().stage, "execute");
    }
    Ok(())
}
