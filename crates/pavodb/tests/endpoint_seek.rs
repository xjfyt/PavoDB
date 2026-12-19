//! A sparse endpoint in a large graph must not require a scan. The fixture
//! deliberately makes node keys, edge IDs and orientation sort differently.
use pavodb::{Budget, BulkEdge, BulkNode, Database, Params, Result, Session, Value, json};

fn fixture(extra: usize) -> Result<Session> {
    let mut session = Database::memory().session();
    for ddl in [
        "CREATE NODE TABLE V(id INT64 PRIMARY KEY, seen INT64)",
        "CREATE REL TABLE E(FROM V TO V, w INT64)",
    ] {
        session.execute(ddl, Params::new())?;
    }
    let nodes = [21, 9, 11]
        .into_iter()
        .chain(100..100 + extra)
        .map(|key| BulkNode {
            label: "V",
            properties: Params::from_iter([("id".into(), json!(key))]),
        });
    let edges = [
        (11, 9, 11),
        (9, 21, 22),
        (21, 9, 33),
        (21, 9, 44),
        (9, 9, 55),
        (9, 11, 66),
    ]
    .into_iter()
    .map(|(a, b, w)| BulkEdge {
        label: "E",
        source: ("V", json!(a)),
        target: ("V", json!(b)),
        properties: Params::from_iter([("w".into(), json!(w))]),
    });
    session.bulk_insert(nodes, edges, &Budget::default())?;
    Ok(session)
}

fn limited(s: &mut Session, query: &str, params: Params) -> Result<Value> {
    let stmt = s.prepare(query)?;
    let result = s.run_with_budget(&stmt, params, &Budget::new(256, 128 * 1024))?;
    Ok(json!(result.rows))
}

#[test]
fn seek_by_right_key_identity_or_prior_binding_avoids_scanning_the_left() -> Result<()> {
    let mut s = fixture(4096)?;
    let params = Params::from_iter([("k".into(), json!(9))]);
    let expected = json!([[33], [44], [55], [11]]);
    for q in [
        "MATCH (a:V)-[r:E]->(b:V {id:$k}) RETURN r.w",
        "MATCH (a:V)-[r:E]->(b:V) WHERE $k=b.id RETURN r.w",
    ] {
        let stmt = s.prepare(q)?;
        assert_eq!(
            s.explain(&stmt, params.clone())?.rows[0][1],
            "EndpointPrimaryKeySeek"
        );
        assert_eq!(limited(&mut s, q, params.clone())?, expected);
    }
    let physical = s.execute("MATCH (n:V {id:9}) RETURN id(n)", Params::new())?;
    let args = Params::from_iter([("k".into(), physical.rows[0][0].clone())]);
    let q = "MATCH (a:V)-[r:E]->(b) WHERE id(b)=$k RETURN r.w";
    assert_eq!(
        s.explain(&s.prepare(q)?, args.clone())?.rows[0][1],
        "EndpointIdentitySeek"
    );
    assert_eq!(limited(&mut s, q, args)?, expected);
    for q in [
        "MATCH (b:V {id:9}) WITH b MATCH (a:V)-[r:E]->(b) RETURN r.w",
        "MATCH (b:V {id:9}), (a:V)-[r:E]->(b) RETURN r.w",
        "UNWIND [9,999] AS k MATCH (a:V)-[r:E]->(b:V) WHERE b.id=k RETURN r.w",
    ] {
        assert_eq!(limited(&mut s, q, Params::new())?, expected, "{q}");
    }
    let q = "MATCH (a:V)-[r:E]->(b:V) WHERE b.id=9 AND r.w > 33 RETURN r.w";
    assert_eq!(limited(&mut s, q, Params::new())?, json!([[44], [55]]));
    let q = "OPTIONAL MATCH (x:V {id:0}) OPTIONAL MATCH (a)-[r:E]->(x) RETURN a,r,x";
    assert_eq!(
        limited(&mut s, q, Params::new())?,
        json!([[null, null, null]])
    );
    let q = "MATCH (x:V {id:9}) OPTIONAL MATCH (a)-[r:E {w:0}]->(x) RETURN a,r,x.id";
    assert_eq!(limited(&mut s, q, Params::new())?, json!([[null, null, 9]]));
    Ok(())
}

#[test]
fn reverse_expansion_reproduces_forward_order_and_write_effects() -> Result<()> {
    let mut s = fixture(0)?;
    for (pattern, expected) in [
        (
            "(a:V)-[r:E]-(b:V {id:9})",
            json!([
                [21, 33],
                [21, 44],
                [21, 22],
                [9, 55],
                [9, 55],
                [11, 11],
                [11, 66]
            ]),
        ),
        (
            "(a:V)<-[r:E]-(b:V {id:9})",
            json!([[21, 22], [9, 55], [11, 66]]),
        ),
        ("(a:V)-[r:E]-(a:V {id:9})", json!([[9, 55], [9, 55]])),
        ("(a:V)-[r:E {w:33}]->(b:V {id:9})", json!([[21, 33]])),
        ("(a:V)-[r:E]->(b:V {id:9,seen:0})", json!([])),
        ("(a:V {seen:0})-[r:E]->(b:V {id:9})", json!([])),
    ] {
        for prefix in ["", "p="] {
            let query = format!("MATCH {prefix}{pattern} RETURN a.id,r.w");
            assert_eq!(
                json!(s.execute(&query, Params::new())?.rows),
                expected,
                "{query}"
            );
        }
    }
    let q = "MATCH (a)-[r:E]-(b:V {id:9}) RETURN r.w SKIP 2 LIMIT 3";
    assert_eq!(
        limited(&mut s, q, Params::new())?,
        json!([[22], [55], [55]])
    );
    let q = "MATCH (a)-[r:E]-(b:V {id:9}) SET b.seen=r.w";
    s.execute(q, Params::new())?;
    let q = "MATCH (b:V {id:9}) RETURN b.seen";
    assert_eq!(limited(&mut s, q, Params::new())?, json!([[66]]));
    Ok(())
}

#[test]
fn endpoint_pruning_does_not_hide_errors_or_change_equality() -> Result<()> {
    let mut s = fixture(0)?;
    for q in [
        "MATCH (a:V)-[:E]->(b:V) WHERE 1/0=1 AND b.id=999 RETURN a",
        "MATCH (a:V)-[:E]->(b:V) WHERE b.id=NULL AND 1/0=1 RETURN a",
        "MATCH (a:V)-[:E {w:1/0}]->(b:V {id:999}) RETURN a",
        "MATCH (a:V)-[:E {w:1/0}]->(b:V) WHERE a.id=999 RETURN a",
        "MATCH (a:V)-[:E]->(b:V), (c:V {id:1/0}) WHERE b.id=999 RETURN a",
        "MATCH (a:V)-[:E]->(b:V), (c:V {id:1/0}) WHERE a.id=999 RETURN a",
    ] {
        assert_eq!(
            s.execute(q, Params::new()).unwrap_err().stage,
            "execute",
            "{q}"
        );
    }
    let q = "MATCH (a)-[:E]->(b:V) WHERE b.id=999 AND 1/0=1 RETURN a";
    assert!(s.execute(q, Params::new())?.rows.is_empty());
    let q = "UNWIND [9.0] AS k MATCH (a)-[r:E]->(b:V) WHERE b.id=k RETURN r.w";
    assert_eq!(
        limited(&mut s, q, Params::new())?,
        json!([[33], [44], [55], [11]])
    );
    let q = "MATCH (a)-[r:E]->(b:V) WHERE b.id=21 OR b.id=11 RETURN r.w";
    assert_eq!(limited(&mut s, q, Params::new())?, json!([[22], [66]]));
    Ok(())
}

#[test]
fn text_keys_and_endpoint_work_limits() -> Result<()> {
    let mut s = Database::memory().session();
    for q in [
        "CREATE NODE TABLE T(code STRING PRIMARY KEY)",
        "CREATE REL TABLE R(FROM T TO T)",
        "CREATE (a:T {code:'a'}),(b:T {code:'x'}),(a)-[:R]->(b)",
    ] {
        s.execute(q, Params::new())?;
    }
    let q = "MATCH (a)-[:R]->(:T {code:'x'}) RETURN a.code";
    assert_eq!(limited(&mut s, q, Params::new())?, json!([["a"]]));
    let mut s = fixture(32)?;
    let stmt = s.prepare("MATCH (a)-[r:E]-(b:V {id:9}) RETURN r.w")?;
    for budget in [Budget::new(5, 128 * 1024), Budget::new(256, 256)] {
        assert_eq!(
            s.run_with_budget(&stmt, Params::new(), &budget)
                .unwrap_err()
                .stage,
            "budget"
        );
    }
    let cancelled = Budget::default();
    cancelled.cancel();
    assert_eq!(
        s.run_with_budget(&stmt, Params::new(), &cancelled)
            .unwrap_err()
            .stage,
        "cancelled"
    );
    Ok(())
}
