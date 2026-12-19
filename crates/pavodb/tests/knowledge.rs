use pavodb::{Database, Output, Params, Result, Session};
#[cfg(feature = "analytics")]
use pavodb::{Value, json};

fn execute(s: &mut Session, q: &str) -> Result<Output> {
    s.execute(q, Params::new())
}
#[cfg(feature = "analytics")]
fn opts(v: Value) -> Params {
    v.as_object().unwrap().clone()
}

fn sample() -> Result<Session> {
    let mut s = Database::memory().session();
    for line in include_str!("../../../examples/knowledge.cypher").lines() {
        match line {
            ":begin" => s.begin(false)?,
            ":commit" => s.commit()?,
            _ => {
                execute(&mut s, line)?;
            }
        }
    }
    Ok(s)
}
#[test]
fn writes_are_atomic_across_analytics_and_properties() -> Result<()> {
    let mut s = sample()?;
    s.begin(false)?;
    execute(&mut s, "CREATE (:Topic {id:99,name:'temporary'})")?;
    assert_eq!(s.call("pavo.stats", Params::new())?.rows[0][0], 7);
    assert!(
        execute(
            &mut s,
            "MATCH (n:Topic) SET n.name='changed' WITH n RETURN 1 / 0"
        )
        .is_err()
    );
    assert!(s.commit().is_err());
    s.rollback()?;
    s.begin(true)?;
    assert!(execute(&mut s, "MATCH (p:Paper) SET p.name='forbidden'").is_err());
    s.rollback()?;
    assert_eq!(
        execute(&mut s, "MATCH (t:Topic {id:11}) RETURN t.name")?.rows[0][0],
        "树冠覆盖"
    );
    assert_eq!(s.call("pavo.stats", Params::new())?.rows[0][0], 6);
    Ok(())
}
#[cfg(feature = "analytics")]
#[test]
fn procedures_use_stable_keys_and_query_params() -> Result<()> {
    let mut s = sample()?;
    let paths = s.call(
        "algo.dijkstra",
        opts(json!({
            "source": {"label":"Paper","key":3},
            "target": {"label":"Paper","key":2},
            "edgeLabels":["Cites"]
        })),
    )?;
    assert_eq!(paths.rows[0][1].as_f64(), Some(2.0));
    let p = s.prepare("CALL rag.context($options) RETURN *")?;
    let results = s.run(
        &p,
        opts(json!({"options":{"query":"树冠覆盖","directed":false,"topK":1}})),
    )?;
    assert_eq!(results.rows.len(), 3);
    assert!(json!(results.rows).to_string().contains("图 1"));
    let check = s.call(
        "ontology.validate",
        opts(json!({
            "shapes":[{"relation":"Mentions","domain":"Paper","range":"Topic","min":1,"max":2}]
        })),
    )?;
    assert!(check.rows.is_empty());
    let inferred = s.call("ontology.infer", opts(json!({"transitive":["Cites"]})))?;
    assert_eq!(inferred.rows.len(), 1);
    assert!(s.call("algo.pagerank", opts(json!({"tpoK":1}))).is_err());
    assert!(
        s.call("algo.bfs", opts(json!({"source":1,"nodeLabels":["Topic"]})))
            .is_err()
    );
    Ok(())
}
#[cfg(feature = "analytics")]
#[test]
fn topic_seed_preserves_both_sources_when_a_paper_also_matches() -> Result<()> {
    let mut s = sample()?;
    execute(&mut s, "MATCH (p:Paper {id:1}) SET p.name='树冠覆盖率'")?;
    let out = s.call(
        "rag.context",
        opts(json!({
            "query":"树冠覆盖率", "seedLabels":["Topic"], "edgeLabels":["Mentions"],
            "directed":false, "topK":1, "hops":1, "maxChars":1800
        })),
    )?;
    let col = out.columns.iter().position(|c| c == "evidence").unwrap();
    let mut citations: Vec<_> = out
        .rows
        .iter()
        .filter_map(|row| row[col][0]["text"].as_str())
        .collect();
    citations.sort();
    assert_eq!(citations, ["图 1", "第 6 页"]);
    Ok(())
}

#[cfg(feature = "analytics")]
#[test]
fn interval_projection_is_half_open() -> Result<()> {
    let mut s = Database::memory().session();
    execute(
        &mut s,
        "CREATE NODE TABLE V(id INT64,validFrom INT64,validTo INT64,PRIMARY KEY(id))",
    )?;
    execute(
        &mut s,
        "CREATE (:V {id:1,validFrom:2,validTo:3}),(:V {id:2})",
    )?;
    for (time, n) in [(1, 1), (2, 2), (3, 1)] {
        assert_eq!(
            s.call("algo.degree", opts(json!({"asOf":time})))?
                .rows
                .len(),
            n
        );
    }
    Ok(())
}

#[test]
fn procedure_list_matches_this_build() -> Result<()> {
    let mut s = sample()?;
    let rows = execute(&mut s, "CALL pavo.procedures() RETURN *")?.rows;
    assert_eq!(rows.len(), if cfg!(feature = "analytics") { 34 } else { 3 });
    assert!(rows.iter().all(|row| row[1] == true));
    assert!(rows.windows(2).all(|w| w[0][0].as_str() < w[1][0].as_str()));
    assert_eq!(
        rows.iter().any(|r| r[0] == "algo.pagerank"),
        cfg!(feature = "analytics")
    );
    assert!(s.call("pavo.missing", Params::new()).is_err());
    Ok(())
}
