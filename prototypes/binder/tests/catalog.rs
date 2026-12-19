use pavodb_binder::bind;
use pavodb_contracts::{Graph, Params, Statement, json};
use pavodb_language::parse;

fn catalog() -> Graph {
    let mut g = Graph::default();
    for ddl in [
        "CREATE NODE TABLE V(id INT64, name STRING, PRIMARY KEY(id))",
        "CREATE NODE TABLE W(id INT64, PRIMARY KEY(id))",
        "CREATE REL TABLE E(FROM V TO V, FROM V TO W, kind STRING)",
    ] {
        let stmt = parse(ddl).unwrap();
        bind(&stmt, &g, &Params::new()).unwrap();
        let Statement::CreateTable {
            schema,
            if_not_exists,
        } = stmt
        else {
            panic!("expected DDL")
        };
        g.create_table(schema, if_not_exists).unwrap();
    }
    g
}

fn check(g: &Graph, q: &str) -> Result<(), String> {
    let stmt = parse(q).unwrap_or_else(|e| panic!("parse {q}: {e}"));
    bind(&stmt, g, &Params::new()).map_err(|e| e.stage)
}

#[test]
fn ddl_and_introspection_use_current_snapshot() {
    let g = catalog();
    for q in [
        "CALL show_tables() RETURN *",
        "CALL table_info('V') RETURN *",
        "CALL show_connection('E') RETURN *",
    ] {
        check(&g, q).unwrap();
    }
    for q in [
        "CREATE REL TABLE R(FROM V TO Unknown)",
        "CREATE NODE TABLE Bad(id INT64, PRIMARY KEY(missing))",
        "CALL table_info('Unknown') RETURN *",
        "CALL show_connection('V') RETURN *",
        "CALL show_tables('V') RETURN *",
    ] {
        assert!(check(&g, q).is_err(), "{q}");
    }
    assert_eq!(g.tables.len(), 3);
}

#[test]
fn endpoints_respect_direction_and_previously_bound_variables() {
    let g = catalog();
    for q in [
        "MATCH (a)-[r]->(b) RETURN a, r, b LIMIT 100",
        "MATCH (a:V)-[r:E]->(b:W) RETURN a.id, b.id, r.kind ORDER BY b.id",
        "MATCH (w:W)<-[:E]-(v:V) RETURN w",
        "MATCH (v:V), (w:W) MERGE (v)-[:E]->(w)",
        "CREATE (v:V {id:1})-[:E]->(v)",
        "MATCH p=(a:V)-[:E*1..3]->(b:V) RETURN length(p), nodes(p), relationships(p)",
    ] {
        assert_eq!(check(&g, q), Ok(()), "{q}");
    }
    let illegal = "MATCH (v:V), (w:W) CREATE (w)-[:E]->(v)";
    assert_eq!(check(&g, illegal).unwrap_err(), "constraint");
    for q in [
        "MATCH (e:E) RETURN e",
        "MATCH (a:V)-[:W]->(b:V) RETURN b",
        "MATCH (a:V)-[a:E]->(b:V) RETURN a",
        "MATCH (a:V),(b:V) CREATE (a)-[:E]-(b)",
        "MATCH (a:V),(b:V) CREATE (a)-[:E*1..2]->(b)",
    ] {
        assert!(check(&g, q).is_err(), "{q}");
    }
}

#[test]
fn parameters_distinguish_null_from_absence_and_type_mismatch() {
    let g = catalog();
    let mut params = Params::new();
    let stmt = parse("CREATE (:V {id:$key, name:$name})").unwrap();
    params.insert("key".into(), json!(i64::MAX));
    assert_eq!(bind(&stmt, &g, &params).unwrap_err().stage, "bind");
    params.insert("name".into(), json!(null));
    bind(&stmt, &g, &params).unwrap();
    params.insert("key".into(), json!("7"));
    assert_eq!(bind(&stmt, &g, &params).unwrap_err().stage, "bind");
    assert!(g.nodes.is_empty());
}

#[test]
fn clauses_are_checked_even_when_the_graph_is_empty() {
    let g = catalog();
    for q in [
        "MATCH (v:V) WITH v AS a WHERE a.id > 0 RETURN a.name AS n ORDER BY n",
        "MATCH (v:V) RETURN count(*), sum(v.id), min(v.id), max(v.id), avg(v.id), collect(v.name)",
        "MATCH (v:V) RETURN *",
        "UNWIND [1,2] AS x RETURN x",
    ] {
        assert_eq!(check(&g, q), Ok(()), "{q}");
    }
    for q in [
        "MATCH (v:V) WITH v.id AS key RETURN v",
        "MATCH (v:V) RETURN v.missing",
        "MATCH (v:V) RETURN v LIMIT v.id",
        "MATCH (v:V) WHERE count(*) > 0 RETURN v",
        "MATCH (v:V) WHERE v.name RETURN v",
        "MATCH (v:V) RETURN lower(v.id)",
        "MATCH (v:V) RETURN count(sum(v.id))",
        "MATCH (v:V) RETURN unknown(v)",
        "MATCH (v:V) WITH v.name AS n DELETE n",
    ] {
        assert_eq!(check(&g, q).unwrap_err(), "bind", "{q}");
    }
}

#[test]
fn property_updates_bind_all_branches_before_any_match() {
    let g = catalog();
    for q in [
        "MATCH (a:V)-[r:E]->(b:V) SET a.name='a',r.kind=b.name REMOVE b.name",
        "MERGE (n:V {id:1}) ON CREATE SET n.name='new' ON MATCH SET n.name=NULL",
        "MATCH (n:V) WITH n AS x SET x.name=upper(x.name)",
    ] {
        assert_eq!(check(&g, q), Ok(()), "{q}");
    }
    for q in [
        "SET z.unknown = 1",
        "MATCH (n) SET n._id = 7",
        "MATCH (n:V) SET n.name = 2",
        "MATCH (n:V) WITH n.name AS x REMOVE x.name",
        "MATCH (a)-[r:E*1..2]->(b) SET r.kind = 'invalid'",
        "MERGE (n:V {id:1}) ON MATCH SET n.unknown = 'never'",
        "MERGE (n:V {id:1}) ON CREATE SET n.name = $missing",
    ] {
        assert_eq!(check(&g, q).unwrap_err(), "bind", "{q}");
    }
    for q in [
        "MATCH (n:V) SET n.id=2",
        "MATCH (n:V) REMOVE n.id",
        "MATCH (v:V) SET v.id=keys(v)",
    ] {
        assert_eq!(check(&g, q).unwrap_err(), "constraint", "{q}");
    }
}

#[test]
fn scalar_signatures_are_checked_without_rows() {
    let g = catalog();
    for q in [
        "MATCH (v:V) RETURN keys(v), head(keys(v)), substring(v.name,1)",
        "MATCH (v:V) WHERE isEmpty(trim(v.name)) SET v.name=toString(abs(v.id))",
        "UNWIND range(1,4,2) AS n RETURN toFloat(n)",
        "RETURN reverse(null), substring('abc',0,NULL), last([])",
    ] {
        assert_eq!(check(&g, q), Ok(()), "{q}");
    }
    for q in [
        "MATCH (v:V) RETURN abs(v.name)",
        "MATCH (v:V) RETURN substring(v.name,0,false)",
        "MATCH (v:V) SET v.name=keys(v)",
        "MATCH (v:V) SET v.name=split(v.name,',')",
        "RETURN left('a')",
        "RETURN range(0,1,2,3)",
        "RETURN range(0,1.5)",
        "RETURN replace('a','b',$missing)",
        "RETURN keys([1])",
        "RETURN head('abc')",
        "RETURN toBoolean(1.5)",
        "RETURN toInteger([])",
        "RETURN split(collect('abc'),',')",
    ] {
        assert_eq!(check(&g, q).unwrap_err(), "bind", "{q}");
    }
}
