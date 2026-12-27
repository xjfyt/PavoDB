//! Optional persisted search accelerator. Reopen validates every indexed input.
//! Never alters the database and never creates files from query text.
use super::{invalid, limit, output, rag};
use pavodb_contracts::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Write},
    path::Path,
    time::{Duration, Instant},
};
mod hnsw;
const MAX: u64 = 64 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"PAVOIDX1";
fn corrupt() -> Error {
    Error::new("storage", "invalid or incomplete search index")
}
fn io(e: std::io::Error) -> Error {
    Error::new("storage", e.to_string())
}

#[derive(Serialize, Deserialize)]
struct Config {
    label: String,
    fields: Vec<String>,
    embedding: Option<String>,
}
#[derive(Serialize, Deserialize, PartialEq)]
struct Document {
    id: u64,
    text: Vec<String>,
    embedding: Option<String>,
}
struct Vector {
    doc: usize,
    values: Vec<f64>,
}
#[derive(Serialize, Deserialize)]
struct Data {
    cfg: Config,
    docs: Vec<Document>,
    lengths: Vec<usize>,
    postings: BTreeMap<String, Vec<(usize, usize)>>,
    layers: hnsw::Layers,
}
pub struct Index {
    data: Data,
    vectors: Vec<Vector>,
    count: usize,
    avg: f64,
}

/// Disjoint wall times within one successful index construction. No clocks
/// are sampled during an ordinary build or while visiting individual rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexBuildTiming {
    pub extract: Duration,
    pub embeddings: Duration,
    pub lexical: Duration,
    pub hnsw: Duration,
    pub finalize: Duration,
}

impl Config {
    fn documents(&self, graph: &Graph, budget: &Budget) -> Result<Vec<Document>> {
        let schema = graph
            .tables
            .get(&self.label)
            .filter(|t| t.is_node())
            .ok_or_else(|| invalid("expected a node table"))?;
        if self.fields.len() > 32
            || self.fields.is_empty() && self.embedding.is_none()
            || self.fields.iter().collect::<BTreeSet<_>>().len() != self.fields.len()
        {
            return Err(invalid(
                "provide up to 32 distinct fields or an embedding field",
            ));
        }
        for field in self.fields.iter().chain(&self.embedding) {
            if !schema.fields.iter().any(|f| &f.name == field) {
                return Err(invalid(format!("unknown field {field}")));
            }
        }
        let mut docs = Vec::new();
        for (&id, node) in &graph.nodes {
            budget.tick(1)?;
            if node["_label"] != self.label {
                continue;
            }
            budget.charge(80 + self.fields.len() * 32)?;
            let read = |name: &String| -> Result<Option<String>> {
                let v = &node[name.as_str()];
                if v.is_null() {
                    return Ok(None);
                }
                let s = v
                    .as_str()
                    .ok_or_else(|| invalid(format!("expected STRING for {name}")))?;
                budget.charge(s.len())?;
                Ok(Some(s.to_owned()))
            };
            docs.push(Document {
                id,
                text: self
                    .fields
                    .iter()
                    .map(|k| read(k).map(Option::unwrap_or_default))
                    .collect::<Result<_>>()?,
                embedding: self.embedding.as_ref().map(read).transpose()?.flatten(),
            });
        }
        Ok(docs)
    }
}
fn vectors(docs: &[Document], budget: &Budget) -> Result<Vec<Vector>> {
    let mut output = Vec::new();
    let mut dim = None;
    for (doc, item) in docs.iter().enumerate() {
        if let Some(s) = &item.embedding {
            if s.len() > 256 * 1024 {
                return Err(invalid("embedding exceeds 256 KiB"));
            }
            budget.charge(24 * s.len())?;
            let json: Value = serde_json::from_str(s).map_err(|_| invalid("invalid embedding"))?;
            let values = rag::vectors::unit(&json, dim, budget)?;
            dim = Some(values.len());
            output.push(Vector { doc, values });
        }
    }
    Ok(output)
}
// Accidental damage detection only. Index files must come from a trusted source.
fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |a, &b| {
        (a ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

// A score and document position form a total key. Keep the same tied rows
// as a full sort while only sorting the prefix returned to the caller.
pub(super) fn top_k<T>(rows: &mut Vec<T>, k: usize, order: impl Fn(&T, &T) -> std::cmp::Ordering) {
    if rows.len() > k {
        rows.select_nth_unstable_by(k, &order);
        rows.truncate(k);
    }
    rows.sort_unstable_by(order);
}

impl Index {
    pub fn build(
        graph: &Graph,
        label: &str,
        fields: &[&str],
        embedding: Option<&str>,
        budget: &Budget,
    ) -> Result<Self> {
        Self::build_inner(graph, label, fields, embedding, budget, None).map(|(index, _)| index)
    }

    pub fn build_with_timing(
        graph: &Graph,
        label: &str,
        fields: &[&str],
        embedding: Option<&str>,
        budget: &Budget,
    ) -> Result<(Self, IndexBuildTiming)> {
        Self::build_inner(
            graph,
            label,
            fields,
            embedding,
            budget,
            Some(Instant::now()),
        )
    }

    fn build_inner(
        graph: &Graph,
        label: &str,
        fields: &[&str],
        embedding: Option<&str>,
        budget: &Budget,
        mut clock: Option<Instant>,
    ) -> Result<(Self, IndexBuildTiming)> {
        // An empty snapshot may reach finish without a single per-row debit.
        budget.check()?;
        let mut lap = || {
            clock.as_mut().map_or(Duration::ZERO, |last| {
                let now = Instant::now();
                now.duration_since(std::mem::replace(last, now))
            })
        };
        let cfg = Config {
            label: label.into(),
            fields: fields.iter().map(|s| s.to_string()).collect(),
            embedding: embedding.map(str::to_owned),
        };
        let docs = cfg.documents(graph, budget)?;
        let extract = lap();
        let vectors = vectors(&docs, budget)?;
        let embeddings = lap();
        let mut lengths = Vec::new();
        let mut postings: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
        for (i, doc) in docs.iter().enumerate() {
            let mut len = 0;
            for s in &doc.text {
                budget.charge(s.len().saturating_mul(64))?;
                len += rag::lexical::tokens(s, budget, |term, _| {
                    let list = postings.entry(term.into()).or_default();
                    match list.last_mut() {
                        Some((last, tf)) if *last == i => *tf += 1,
                        _ => list.push((i, 1)),
                    }
                })?;
            }
            lengths.push(len);
        }
        let lexical = lap();
        let layers = hnsw::Layers::build(&vectors, budget)?;
        let hnsw = lap();
        let index = Self::finish(
            Data {
                cfg,
                docs,
                lengths,
                postings,
                layers,
            },
            vectors,
            budget,
        )?;
        Ok((
            index,
            IndexBuildTiming {
                extract,
                embeddings,
                lexical,
                hnsw,
                finalize: lap(),
            },
        ))
    }
    fn finish(data: Data, vectors: Vec<Vector>, budget: &Budget) -> Result<Self> {
        let count = data.lengths.iter().filter(|&&l| l > 0).count();
        let sum = data
            .lengths
            .iter()
            .try_fold(0usize, |acc, n| acc.checked_add(*n))
            .ok_or_else(corrupt)?;
        budget.check()?;
        Ok(Self {
            data,
            vectors,
            count,
            avg: sum as f64 / count.max(1) as f64,
        })
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        let raw = serde_json::to_vec(&self.data).map_err(|_| corrupt())?;
        if raw.len() as u64 > MAX {
            return Err(Error::new("budget", "search index exceeds 64 MiB"));
        }
        let mut f = File::create_new(path).map_err(io)?;
        f.write_all(MAGIC).map_err(io)?;
        f.write_all(&checksum(&raw).to_le_bytes()).map_err(io)?;
        f.write_all(&raw).map_err(io)?;
        f.sync_all().map_err(io)
    }
    pub fn open(graph: &Graph, path: &Path, budget: &Budget) -> Result<Self> {
        budget.check()?;
        if !path.symlink_metadata().map_err(io)?.is_file() {
            return Err(corrupt());
        }
        let mut f = File::open(path).map_err(io)?;
        let mut header = [0; 16];
        f.read_exact(&mut header).map_err(io)?;
        if &header[..8] != MAGIC {
            return Err(corrupt());
        }
        let size = f.metadata().map_err(io)?.len().saturating_sub(16);
        if size > MAX {
            return Err(corrupt());
        }
        budget.charge(size as usize * 3)?;
        let mut raw = Vec::new();
        f.take(size + 1).read_to_end(&mut raw).map_err(io)?;
        if raw.len() as u64 != size || checksum(&raw).to_le_bytes() != header[8..] {
            return Err(corrupt());
        }
        let data: Data = serde_json::from_slice(&raw).map_err(|_| corrupt())?;
        if data.cfg.documents(graph, budget)? != data.docs {
            return Err(Error::new(
                "storage",
                "index inputs changed; rebuild required",
            ));
        }
        let vectors = vectors(&data.docs, budget)?;
        data.layers.validate(vectors.len())?;
        let mut check = vec![0usize; data.docs.len()];
        for list in data.postings.values() {
            budget.tick(1 + list.len())?;
            let mut prev = None;
            for &(i, n) in list {
                if n == 0 || i >= check.len() || prev.is_some_and(|p| p >= i) {
                    return Err(corrupt());
                }
                check[i] = check[i].checked_add(n).ok_or_else(corrupt)?;
                prev = Some(i);
            }
        }
        if check != data.lengths {
            return Err(corrupt());
        }
        Self::finish(data, vectors, budget)
    }

    fn lexical(&self, query: &str, k: usize, budget: &Budget) -> Result<Vec<(usize, f64)>> {
        let mut scores = BTreeMap::new();
        for term in rag::lexical::query_terms(query, budget)?.into_keys() {
            if let Some(list) = self.data.postings.get(&term) {
                let idf = rag::lexical::idf(self.count, list.len());
                budget.charge(list.len() * 96)?;
                for &(id, tf) in list {
                    budget.tick(1)?;
                    *scores.entry(id).or_insert(0.) +=
                        rag::lexical::bm25_term(idf, tf, self.data.lengths[id], self.avg);
                }
            }
        }
        let mut hits: Vec<_> = scores.into_iter().collect();
        top_k(&mut hits, k, |a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        Ok(hits)
    }
    pub fn search(&self, options: &Params, budget: &Budget) -> Result<Output> {
        budget.check()?;
        let lexical = options.get("query");
        let vector = options.get("vector");
        if lexical.is_none() && vector.is_none() {
            return Err(invalid("query or vector required"));
        }
        if options
            .keys()
            .any(|k| !matches!(k.as_str(), "query" | "vector" | "topK" | "ef"))
        {
            return Err(invalid("unknown search option"));
        }
        let k = limit(options, "topK", 5, 1000)?;
        let ef = limit(options, "ef", 64.max(k), 1_000_000)?;
        if ef < k || (options.contains_key("ef") && vector.is_none()) {
            return Err(invalid("ef requires vector and must be >= topK"));
        }
        // Only hybrid queries need to merge identities across channels.
        let hybrid = vector.is_some() && lexical.is_some();
        let mut scores = BTreeMap::new();
        let mut rows = Vec::new();
        if let Some(q) = lexical {
            if self.data.cfg.fields.is_empty() {
                return Err(invalid("no text index"));
            }
            for (rank, (i, score)) in self
                .lexical(
                    q.as_str().ok_or_else(|| invalid("query must be text"))?,
                    if hybrid { usize::MAX } else { k },
                    budget,
                )?
                .into_iter()
                .enumerate()
            {
                if hybrid {
                    scores.insert(i, (1. / (61 + rank) as f64, Some(score), None));
                } else {
                    rows.push((i, score, Some(score), None));
                }
            }
        }
        if let Some(v) = vector {
            if self.data.cfg.embedding.is_none() {
                return Err(invalid("no vector index"));
            }
            let q = rag::vectors::unit(v, self.vectors.first().map(|v| v.values.len()), budget)?;
            let mut nearest = self.data.layers.search(&self.vectors, &q, ef, budget)?;
            if !hybrid {
                // HNSW treats signed zero as equal during traversal. Apply the
                // public total order before retaining just the output rows.
                nearest.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
                nearest.truncate(k);
            }
            for (rank, (i, score)) in nearest.into_iter().enumerate() {
                if hybrid {
                    let hit = scores.entry(i).or_insert((0., None, None));
                    hit.0 += 1. / (61 + rank) as f64;
                    hit.2 = Some(score);
                } else {
                    rows.push((i, score, None, Some(score)));
                }
            }
        }
        if hybrid {
            rows.extend(
                scores
                    .into_iter()
                    .map(|(i, (rrf, bm, cos))| (i, rrf, bm, cos)),
            );
            top_k(&mut rows, k, |a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        }
        budget.charge(256 * rows.len())?;
        budget.check()?;
        Ok(output(
            &["nodeId", "score", "bm25", "cosine"],
            rows.into_iter()
                .map(|(i, s, b, c)| vec![json!(self.data.docs[i].id), json!(s), json!(b), json!(c)])
                .collect(),
        ))
    }
}

#[test]
fn empty_index_checks_cancellation_without_spending_quota() -> Result<()> {
    let mut graph = Graph::default();
    graph.create_table(
        Schema {
            name: "Doc".into(),
            fields: vec![Field {
                name: "title".into(),
                ty: "STRING".into(),
            }],
            primary_key: Some("title".into()),
            endpoints: vec![],
            constraints: Default::default(),
        },
        false,
    )?;
    let budget = Budget::new(0, 0);
    let build = || Index::build(&graph, "Doc", &["title"], None, &budget);
    let timed = || Index::build_with_timing(&graph, "Doc", &["title"], None, &budget);
    let index = build()?;
    timed()?;
    budget.cancel();
    assert!(matches!(build(), Err(e) if e.stage == "cancelled"));
    assert!(matches!(timed(), Err(e) if e.stage == "cancelled"));
    // A cancelled request must stop before inspecting the supplied path.
    let opened = Index::open(&graph, Path::new(""), &budget);
    assert!(matches!(opened, Err(e) if e.stage == "cancelled"));
    let searched = index.search(&Params::new(), &budget);
    assert!(matches!(searched, Err(e) if e.stage == "cancelled"));
    Ok(())
}
