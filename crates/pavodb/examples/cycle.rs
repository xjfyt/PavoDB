//! Open a new in-memory graph and query the same two-node cycle as C15.
use pavodb::{Database, Params, Result, json};
fn main() -> Result<()> {
    let mut session = Database::memory().session();
    session.begin(false)?;
    for query in [
        "CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))",
        "CREATE REL TABLE E(FROM V TO V)",
        "CREATE (:V {id:1}), (:V {id:2})",
        "MATCH (a:V {id:1}), (b:V {id:2}) CREATE (a)-[:E]->(b), (b)-[:E]->(a)",
    ] {
        session.execute(query, Params::new())?;
    }
    session.commit()?;
    let query =
        session.prepare("MATCH (a:V {id:$start})-[:E*1..3]->(b:V) RETURN b.id ORDER BY b.id")?;
    let result = session.run(&query, Params::from_iter([("start".into(), json!(1))]))?;
    println!("{}", json!(result.rows));
    Ok(())
}
