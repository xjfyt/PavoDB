//! Provenance of graph entities and optional bindings at projection boundaries.
use pavodb::{Database, Params, Result, Session, Value, json};

fn fixture() -> Result<Session> {
    let mut session = Database::memory().session();
    for statement in [
        "CREATE NODE TABLE Person(id INT64 PRIMARY KEY, age INT64)",
        "CREATE NODE TABLE City(id INT64 PRIMARY KEY, code STRING)",
        "CREATE REL TABLE Lives(FROM Person TO City, since INT64)",
        "CREATE (:Person {id:1,age:18}),(:Person {id:2,age:23}),(:City {id:3,code:'L'})",
        "MATCH (a:Person {id:1}),(c:City) CREATE (a)-[:Lives {since:2010}]->(c)",
    ] {
        session.execute(statement, Params::new())?;
    }
    Ok(session)
}

fn run(s: &mut Session, query: &str) -> Result<Value> {
    Ok(json!(s.execute(query, Params::new())?.rows))
}

#[test]
fn known_null_is_a_failed_match_and_does_not_become_an_entity() -> Result<()> {
    let mut s = fixture()?;
    assert_eq!(
        run(
            &mut s,
            "WITH null AS a OPTIONAL MATCH p=(a)-[r]->(b)
                RETURN a,b,r,nodes(p),nodes(null),relationships(p),relationships(null),length(p)"
        )?,
        json!([[null, null, null, null, null, null, null, null]])
    );
    assert_eq!(
        run(
            &mut s,
            "WITH null AS a MATCH p=(a)-[r]->(b) RETURN count(p)"
        )?,
        json!([[0]])
    );
    for query in [
        "WITH null AS end OPTIONAL MATCH (a:Person)-[:Lives]->(end)
             RETURN a.id,end.code",
        "WITH null AS end OPTIONAL MATCH p=(a:Person)-[:Lives*1..2]->(end)
             RETURN a.id,nodes(p)",
        "WITH null AS a OPTIONAL MATCH (c:City),(a:Person)-[:Lives]->(c)
             RETURN a.id,c.id",
    ] {
        assert_eq!(run(&mut s, query)?, json!([[null, null]]), "{query}");
    }
    for query in [
        "WITH null AS a OPTIONAL MATCH (a:Missing) RETURN a",
        "WITH null AS a OPTIONAL MATCH (a:Person {invalid:7}) RETURN a",
        "OPTIONAL MATCH (a:Missing) RETURN a",
        "WITH null AS a CREATE (a:Person {id:4})",
        "WITH null AS a OPTIONAL MATCH (a) SET a.age=0",
        "WITH null AS a OPTIONAL MATCH (a) DELETE a",
        "WITH null AS a OPTIONAL MATCH (a) CREATE (a)-[:Lives]->(:City {id:4})",
        "WITH {_id:1} AS a OPTIONAL MATCH (a) RETURN a",
    ] {
        assert_eq!(run(&mut s, query).unwrap_err().stage, "bind", "{query}");
    }
    assert_eq!(run(&mut s, "MATCH (n) RETURN count(n)")?, json!([[3]]));
    Ok(())
}

#[test]
fn collect_unwind_retains_each_identity_across_with_and_named_paths() -> Result<()> {
    let mut s = fixture()?;
    let rows = run(
        &mut s,
        "MATCH (a:Person) WITH collect(a) AS people
         UNWIND people AS item WITH item AS a
         OPTIONAL MATCH p=(a)-[:Lives]->(c:City)
         RETURN a.id,c.code,length(p),size(nodes(p)) ORDER BY a.id",
    )?;
    assert_eq!(rows, json!([[1, "L", 1, 2], [2, null, null, null]]));
    let rows = run(
        &mut s,
        "MATCH (a:Person) WITH collect(a) AS people UNWIND people AS item
         WITH item MATCH (item)-[:Lives]->(c) RETURN item.id
         UNION ALL
         MATCH (c:City) WITH collect(c) AS cities UNWIND cities AS item
         WITH item MATCH (item)<-[:Lives]-(p) RETURN item.id",
    )?;
    assert_eq!(rows, json!([[1], [3]]));
    assert_eq!(
        run(
            &mut s,
            "MATCH (a:Person {id:2}) WITH collect(a) AS people
         UNWIND people AS item WITH item MATCH (item)-[:Lives]->(c) RETURN count(*)"
        )?,
        json!([[0]])
    );
    Ok(())
}

#[test]
fn optional_labels_do_not_escape_to_the_outer_binding() -> Result<()> {
    let mut s = fixture()?;
    assert_eq!(
        run(
            &mut s,
            "MATCH (a) OPTIONAL MATCH (a:Person)-[:Lives]->(c)
         RETURN a.id,a.code,c.code ORDER BY a.id"
        )?,
        json!([[1, null, "L"], [2, null, null], [3, "L", null]])
    );
    assert_eq!(
        run(
            &mut s,
            "MATCH (a) OPTIONAL MATCH (p:Person)-[:Lives]->(a:City)
         WITH a MATCH (a:Person) RETURN a.age ORDER BY a.age"
        )?,
        json!([[18], [23]])
    );
    assert_eq!(
        run(
            &mut s,
            "MATCH (a:Person),(b:Person)
         OPTIONAL MATCH (a)-[:Lives]->(x),(b)-[:Lives]->(y)
         RETURN a.id,b.id,x.id,y.id ORDER BY a.id,b.id"
        )?,
        json!([
            [1, 1, 3, 3],
            [1, 2, null, null],
            [2, 1, null, null],
            [2, 2, null, null]
        ])
    );
    Ok(())
}

#[test]
fn bare_bound_nodes_join_once_and_path_names_require_a_fresh_binding() -> Result<()> {
    let mut s = fixture()?;
    assert_eq!(
        run(
            &mut s,
            "MATCH (a:Person) WITH a MATCH (a),(b:Person) RETURN count(*)"
        )?,
        json!([[4]])
    );
    for q in [
        "WITH 1 AS p MATCH p=(a:Person) RETURN p",
        "MATCH p=(a:Person),p=(b:City) RETURN p",
        "MATCH p=(a:Person) MATCH p=(b:City) RETURN p",
        "MATCH (p:Person) WITH p MATCH p=(b:City) RETURN p",
        "MATCH (a:Person) WITH collect(a) AS people UNWIND people AS x RETURN x.unknown",
    ] {
        assert_eq!(run(&mut s, q).unwrap_err().stage, "bind", "{q}");
    }
    Ok(())
}

#[test]
fn typed_lists_refresh_aliases_including_paths_within_a_write() -> Result<()> {
    let mut s = fixture()?;
    let rows = run(
        &mut s,
        "MATCH p=(a:Person)-[r:Lives]->(c:City)
         WITH a,r,collect(a) AS people,collect(r) AS edges,collect(p) AS paths
         SET a.age=30,r.since=2020
         UNWIND people AS x UNWIND edges AS y UNWIND paths AS z
         WITH x,y,head(nodes(z)) AS start,head(relationships(z)) AS link
         MATCH (x)-[:Lives]->(city)
         RETURN x.age,y.since,start.age,link.since,city.id",
    )?;
    assert_eq!(rows, json!([[30, 2020, 30, 2020, 3]]));
    assert_eq!(
        run(
            &mut s,
            "MATCH (p:Person {id:1}) WITH collect(p) AS people
         WITH list_extract(list_reverse(people),1) AS item SET item.age=31 RETURN item.age"
        )?,
        json!([[31]])
    );
    Ok(())
}

#[test]
fn user_values_never_become_graph_references() -> Result<()> {
    let mut s = fixture()?;
    let fake = json!({"_id":1,"_label":"Person","id":1,"age":18});
    let params = Params::from_iter([
        ("fake".to_owned(), fake.clone()),
        ("items".to_owned(), json!([fake])),
        ("path".to_owned(), json!([{"_nodes":[fake],"_rels":[]}])),
    ]);
    for q in [
        "UNWIND $items AS p MATCH (p) RETURN p",
        "UNWIND $items AS p WITH collect(p) AS xs UNWIND xs AS a DELETE a",
        "MATCH (n:Person) WITH [n,$fake] AS xs UNWIND xs AS a SET a.age=0",
        "MATCH (n:Person) WITH CASE WHEN true THEN $items ELSE [n] END AS xs
         UNWIND xs AS a MATCH (a) RETURN a",
        "UNWIND $path AS p UNWIND nodes(p) AS a DELETE a",
        "WITH head($items) AS a SET a.age=0",
        "MATCH (n:Person) WITH coalesce($fake,n) AS a DELETE a",
    ] {
        assert_eq!(
            s.execute(q, params.clone()).unwrap_err().stage,
            "bind",
            "{q}"
        );
    }
    for q in [
        "MATCH (p:Person) RETURN p UNION ALL UNWIND $items AS p RETURN p",
        "UNWIND $items AS p RETURN p UNION MATCH (p:Person) RETURN p",
    ] {
        assert_eq!(
            s.execute(q, params.clone()).unwrap_err().stage,
            "execute",
            "{q}"
        );
    }
    let result = s.execute(
        "MATCH (p:Person {id:1}) WITH p,$items AS input SET p.age=27 RETURN input,p.age",
        params,
    )?;
    assert_eq!(json!(result.rows), json!([[[fake], 27]]));
    Ok(())
}
