//! Compare a caller-supplied vector query against a full scan on the same snapshot.
use pavodb::{Budget, Database, Params, Result, Value, json};
use std::time::Instant;
fn opts(v: Value) -> Params {
    v.as_object().unwrap().clone()
}

fn main() -> Result<()> {
    let mut s = Database::memory().session();
    s.execute(
        "CREATE NODE TABLE Paper(id INT64 PRIMARY KEY, title STRING, embedding STRING)",
        Params::new(),
    )?;
    // Reproducible 16-dimensional toy data. Replace with embeddings from one model.
    let mut state = 12345_u32;
    let mut vector = || {
        (0..16)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                state as f64 / 2147483648. - 1.
            })
            .collect::<Vec<_>>()
    };
    let data: Vec<_> = (0..1024)
        .map(|id| {
            json!({
                "id":id,"title":format!("研究文献 {id}"),"embedding":json!(vector()).to_string()
            })
        })
        .collect();
    s.execute(
        "UNWIND $rows AS r CREATE (:Paper {id:r.id,title:r.title,embedding:r.embedding})",
        opts(json!({"rows":data})),
    )?;
    s.begin(true)?;
    let start = Instant::now();
    let index = s.build_search_index(
        "Paper",
        &["title"],
        Some("embedding"),
        &Budget::new(10_000_000, 256 * 1024 * 1024),
    )?;
    println!("1024 vectors, build {:?}", start.elapsed());
    let mut matches = 0;
    let mut fast = std::time::Duration::ZERO;
    let mut full = std::time::Duration::ZERO;
    for _ in 0..32 {
        let query = opts(json!({"vector":vector(),"topK":10}));
        let start = Instant::now();
        let near = s.search_index(&index, query.clone(), &Budget::default())?;
        fast += start.elapsed();
        let start = Instant::now();
        let exact = s.call("rag.search", query)?;
        full += start.elapsed();
        assert_eq!(near.rows.len(), 10);
        assert_eq!(exact.rows.len(), 10);
        matches += near
            .rows
            .iter()
            .filter(|row| exact.rows.iter().any(|e| e[0] == row[0]))
            .count();
    }
    println!("32 queries, ef=64, recall@10 {matches}/320, indexed {fast:?}, scan {full:?}");
    let result = s.search_index(
        &index,
        opts(json!({"query":"612","topK":1})),
        &Budget::default(),
    )?;
    let ids: Vec<_> = result.rows.iter().map(|row| row[0].clone()).collect();
    let titles = s.execute(
        "MATCH (p:Paper) WHERE id(p) IN $ids RETURN p.title",
        opts(json!({"ids":ids})),
    )?;
    assert_eq!(json!(titles.rows), json!([["研究文献 612"]]));
    s.rollback()
}
