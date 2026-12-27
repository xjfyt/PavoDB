//! Read-only GraphRAG over a single projection. The caller supplies all embeddings.
use super::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

mod global;
pub(crate) mod lexical;
#[cfg(test)]
mod tests;
pub(crate) mod vectors;

pub const NAMES: &[&str] = &["rag.search", "rag.context", "rag.global"];

#[derive(Clone, Default)]
struct Hit {
    index: usize,
    score: f64,
    bm25: Option<f64>,
    cosine: Option<f64>,
    // Field ordinal and byte offset in the original text, before case folding.
    anchor: Option<(usize, usize)>,
}

struct Config<'a> {
    fields: Vec<&'a str>,
    seed_labels: Vec<&'a str>,
    source: &'a str,
    excerpt: usize,
    top_k: usize,
}

fn names<'a>(opts: &'a Props, key: &str, defaults: &[&'a str]) -> Result<Vec<&'a str>> {
    let Some(v) = opts.get(key) else {
        return Ok(defaults.to_vec());
    };
    let bad = || invalid(format!("{key} must contain 1..32 distinct nonempty names"));
    let list = v
        .as_array()
        .filter(|x| (1..=32).contains(&x.len()))
        .ok_or_else(bad)?;
    let mut out = Vec::new();
    for item in list {
        let s = item
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(bad)?;
        if out.contains(&s) {
            return Err(bad());
        }
        out.push(s);
    }
    Ok(out)
}

fn property<'a>(opts: &'a Props, key: &str, default: &'a str) -> Result<&'a str> {
    let s = text(opts, key, default)?;
    if s.trim().is_empty() || s.starts_with('_') {
        return Err(invalid(format!("{key} must be a user property")));
    }
    Ok(s)
}

pub fn run(name: &str, g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    let mut keys = vec![
        "query",
        "fields",
        "seedLabels",
        "vector",
        "embeddingField",
        "vectors",
        "minCosine",
        "topK",
        "rrfK",
        "snippetChars",
        "sourceField",
        "maxPerSource",
    ];
    if name == "rag.context" {
        keys.extend(["maxNodes", "hops", "maxChars", "evidenceField"]);
    }
    if name == "rag.global" {
        keys.extend([
            "maxChars",
            "evidenceField",
            "maxEvidence",
            "perCommunity",
            "resolution",
            "maxIterations",
            "maxLevels",
        ]);
    }
    check_keys(opts, &keys)?;
    let cfg = Config {
        fields: names(
            opts,
            "fields",
            &["name", "title", "text", "content", "description"],
        )?,
        seed_labels: names(opts, "seedLabels", &[])?,
        source: property(opts, "sourceField", "source")?,
        excerpt: limit(opts, "snippetChars", 240, 4096)?,
        top_k: limit(opts, "topK", 5, 1000)?,
    };
    if cfg.fields.iter().any(|s| s.starts_with('_')) {
        return Err(invalid("fields must name user properties"));
    }
    let mut hits = score_hits(g, opts, &cfg, budget)?;
    let order = |a: &Hit, b: &Hit| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index));
    let quota = opts.contains_key("maxPerSource");
    if quota || name == "rag.global" {
        // A quota can refill from lower ranks, and every hit contributes to its group.
        hits.sort_unstable_by(order);
        if quota {
            let cap = limit(opts, "maxPerSource", 1, 1000)?;
            hits = diversify(hits, g, &cfg, cap, budget)?;
        }
        if name == "rag.global" {
            return global::aggregate(g, opts, &cfg, hits, budget);
        }
        hits.truncate(cfg.top_k);
    } else {
        index::top_k(&mut hits, cfg.top_k, order);
    }
    if name == "rag.context" {
        return context(g, opts, &cfg, hits, budget);
    }
    let mut rows = Vec::new();
    for hit in hits {
        let node = g.nodes[hit.index];
        let mut remaining = cfg.excerpt;
        let snippet = excerpt(node, &cfg, hit.anchor, &mut remaining, budget)?;
        budget.charge(256 + str_len(&node["_label"]))?;
        rows.push(vec![
            json!(g.ids[hit.index]),
            node["_label"].clone(),
            json!(hit.score),
            json!(hit.bm25),
            json!(hit.cosine),
            json!(snippet),
            source(node, &cfg, budget)?,
        ]);
    }
    Ok(output(
        &[
            "nodeId", "label", "score", "bm25", "cosine", "snippet", "source",
        ],
        rows,
    ))
}

fn score_hits(
    g: &Projection<'_>,
    opts: &Props,
    cfg: &Config<'_>,
    budget: &Budget,
) -> Result<Vec<Hit>> {
    let lexical = opts.contains_key("query");
    let vector = opts.contains_key("vector");
    if !lexical && !vector {
        return Err(invalid("rag requires query or vector"));
    }
    if !vector
        && ["vectors", "embeddingField", "minCosine"]
            .iter()
            .any(|key| opts.contains_key(*key))
    {
        return Err(invalid("vector-specific options require vector"));
    }
    if opts.contains_key("rrfK") && !(lexical && vector) {
        return Err(invalid("rrfK requires query and vector"));
    }
    let k = limit(opts, "rrfK", 60, 1_000_000)? as f64;
    let mut hits = Vec::new();
    for (index, node) in g.nodes.iter().enumerate() {
        budget.tick(1)?;
        if cfg.seed_labels.is_empty() || cfg.seed_labels.iter().any(|&s| node["_label"] == s) {
            budget.charge(2 * size_of::<Hit>())?;
            hits.push(Hit {
                index,
                ..Hit::default()
            });
        }
    }
    if lexical {
        lexical::score(&mut hits, g, text(opts, "query", "")?, cfg, budget)?;
    }
    if vector {
        vectors::score(&mut hits, g, opts, budget)?;
    }
    hits.retain(|hit| hit.bm25.is_some() || hit.cosine.is_some());
    if lexical && vector {
        // Ranks span all hits before the final topK truncation.
        for lexical_channel in [true, false] {
            let score = |hit: &Hit| {
                if lexical_channel {
                    hit.bm25
                } else {
                    hit.cosine
                }
            };
            hits.sort_unstable_by(|a, b| {
                score(b)
                    .partial_cmp(&score(a))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.index.cmp(&b.index))
            });
            for (rank, hit) in hits.iter_mut().enumerate() {
                budget.tick(1)?;
                if score(hit).is_some() {
                    hit.score += 1.0 / (k + rank as f64 + 1.0);
                }
            }
        }
    } else {
        for hit in &mut hits {
            hit.score = hit.bm25.or(hit.cosine).unwrap_or_default()
        }
    }
    budget.check()?;
    Ok(hits)
}

// Apply the quota after fusion, before topK. Do not collapse documents that
// have unknown provenance into a single source or merge numeric and text IDs.
fn diversify(
    hits: Vec<Hit>,
    g: &Projection<'_>,
    cfg: &Config<'_>,
    cap: usize,
    budget: &Budget,
) -> Result<Vec<Hit>> {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum Key<'a> {
        Text(&'a str),
        Id(i64),
    }
    let mut counts = BTreeMap::new();
    budget.charge(hits.len().saturating_mul(size_of::<Hit>()))?;
    let mut kept = Vec::with_capacity(hits.len());
    for hit in hits {
        budget.tick(1)?;
        let value = &g.nodes[hit.index][cfg.source];
        let key = match value {
            Value::Null => None,
            Value::String(s) => {
                budget.tick(s.len() / 32)?;
                (!s.trim().is_empty()).then_some(Key::Text(s))
            }
            _ => Some(Key::Id(value.as_i64().ok_or_else(|| {
                invalid("maxPerSource requires STRING or INT64 sources")
            })?)),
        };
        if let Some(key) = key {
            let count = counts.entry(key).or_insert(0);
            if *count == 0 {
                budget.charge(96)?;
            }
            if *count == cap {
                continue;
            }
            *count += 1;
        }
        kept.push(hit);
    }
    Ok(kept)
}

fn str_len(v: &Value) -> usize {
    v.as_str().map_or(0, str::len)
}

fn source(node: &Value, cfg: &Config<'_>, budget: &Budget) -> Result<Value> {
    let v = &node[cfg.source];
    budget.charge(str_len(v))?;
    Ok(v.clone())
}

fn clip(text: &str, max: usize, remaining: &mut usize, budget: &Budget) -> Result<String> {
    let count = max.min(*remaining);
    budget.charge(text.len().min(count * 4))?;
    let value: String = text.chars().take(count).collect();
    *remaining -= value.chars().count();
    Ok(value)
}

fn excerpt(
    node: &Value,
    cfg: &Config<'_>,
    anchor: Option<(usize, usize)>,
    remaining: &mut usize,
    budget: &Budget,
) -> Result<String> {
    let text = if let Some((field, pos)) = anchor {
        let value = node[cfg.fields[field]].as_str().unwrap_or_default();
        let lead = cfg.excerpt.min(*remaining) / 4;
        let start = if lead == 0 {
            pos
        } else {
            value[..pos]
                .char_indices()
                .rev()
                .nth(lead - 1)
                .map_or(0, |(i, _)| i)
        };
        &value[start..]
    } else {
        cfg.fields
            .iter()
            .filter_map(|&key| node[key].as_str())
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    };
    clip(text, cfg.excerpt, remaining, budget)
}

fn fact(
    edge: &Value,
    id: u64,
    field: &str,
    excerpt: usize,
    remaining: &mut usize,
    budget: &Budget,
) -> Result<Value> {
    budget.charge(512 + str_len(&edge["_label"]))?;
    let text = if let Some(s) = edge[field].as_str() {
        Value::String(clip(s, excerpt, remaining, budget)?)
    } else {
        Value::Null
    };
    let mut item =
        json!({"edgeId":id,"label":edge["_label"],"source":edge["_src"],"target":edge["_dst"]});
    item["text"] = text;
    Ok(item)
}

struct Visit {
    seed: usize,
    score: f64,
    nodes: Vec<u64>,
    edges: Vec<u64>,
    index: usize,
    anchor: Option<(usize, usize)>,
}

fn context(
    g: &Projection<'_>,
    opts: &Props,
    cfg: &Config<'_>,
    hits: Vec<Hit>,
    budget: &Budget,
) -> Result<Output> {
    let max_nodes = limit(opts, "maxNodes", 40, 1000)?;
    let hops = limit(opts, "hops", 1, 8)?;
    let mut remaining = limit(opts, "maxChars", 4096, 65536)?;
    let evidence = property(opts, "evidenceField", "evidence")?;
    let mut rows = Vec::new();
    let mut queue = VecDeque::new();
    let mut seen = BTreeSet::new();
    budget.charge(max_nodes * (256 + 16 * hops))?;
    for hit in hits.into_iter().take(max_nodes) {
        let i = hit.index;
        seen.insert(i);
        queue.push_back(Visit {
            seed: i,
            score: hit.score,
            index: i,
            nodes: vec![g.ids[i]],
            edges: Vec::new(),
            anchor: hit.anchor,
        });
    }
    // Multi-source BFS. Each node has a single shortest witness, with seed
    // order breaking ties. Edges retain their stored direction when reversed.
    while remaining > 0
        && let Some(path) = queue.pop_front()
    {
        budget.tick(1)?;
        let i = path.index;
        let node = g.nodes[i];
        let depth = path.edges.len();
        let snippet = excerpt(node, cfg, path.anchor, &mut remaining, budget)?;
        budget.charge(512 + str_len(&node["_label"]))?;
        let mut facts = Vec::new();
        for id in &path.edges {
            budget.tick(1)?;
            facts.push(fact(
                &g.graph.edges[id],
                *id,
                evidence,
                cfg.excerpt,
                &mut remaining,
                budget,
            )?);
        }
        rows.push(vec![
            json!(g.ids[i]),
            node["_label"].clone(),
            json!(g.ids[path.seed]),
            json!(depth),
            json!(path.score),
            json!(snippet),
            json!(path.nodes),
            json!(path.edges),
            Value::Array(facts),
            source(node, cfg, budget)?,
        ]);
        if depth >= hops || seen.len() == max_nodes || remaining == 0 {
            continue;
        }
        for arc in &g.adj[i] {
            budget.tick(1)?;
            if !seen.insert(arc.to) {
                continue;
            }
            let mut nodes = path.nodes.clone();
            let mut edges = path.edges.clone();
            nodes.push(g.ids[arc.to]);
            edges.push(arc.id);
            queue.push_back(Visit {
                seed: path.seed,
                score: path.score,
                nodes,
                edges,
                index: arc.to,
                anchor: None,
            });
            if seen.len() == max_nodes {
                break;
            }
        }
    }
    Ok(output(
        &[
            "nodeId", "label", "seedId", "hops", "score", "snippet", "nodeIds", "edgeIds",
            "evidence", "source",
        ],
        rows,
    ))
}
