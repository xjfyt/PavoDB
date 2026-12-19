//! Rank communities by the reciprocal ranks of their best matching members.
//! All retrieval and partitioning work shares a single projection and budget.
use super::*;

struct Partition {
    // (minimum physical member id, number of vertices), in projection order.
    members: Vec<(u64, u64)>,
    converged: bool,
}

fn partition(g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Partition> {
    let mut tuning = Props::new();
    for key in ["resolution", "maxIterations", "maxLevels"] {
        if let Some(v) = opts.get(key) {
            if !v.is_number() {
                return Err(invalid(format!("{key} must be numeric")));
            }
            tuning.insert(key.into(), v.clone());
        }
    }
    let out = communities::run("algo.louvain", g, &tuning, budget)?;
    let unexpected = || Error::new("execute", "unexpected Louvain output");
    if out.rows.len() != g.ids.len() {
        return Err(unexpected());
    }
    let column = |name: &str| {
        out.columns
            .iter()
            .position(|c| c == name)
            .ok_or_else(unexpected)
    };
    let vertex = column("nodeId")?;
    let community = column("communityId")?;
    let size = column("size")?;
    let stable = column("converged")?;
    budget.charge(g.ids.len().saturating_mul(size_of::<(u64, u64)>()))?;
    let mut members = Vec::with_capacity(g.ids.len());
    let mut converged = true;
    for (&id, row) in g.ids.iter().zip(out.rows) {
        budget.tick(1)?;
        let read = |i: usize| row.get(i).and_then(Value::as_u64).ok_or_else(unexpected);
        if read(vertex)? != id {
            return Err(unexpected());
        }
        members.push((read(community)?, read(size)?));
        converged &= row
            .get(stable)
            .and_then(Value::as_bool)
            .ok_or_else(unexpected)?;
    }
    Ok(Partition { members, converged })
}

struct Group {
    id: u64,
    size: u64,
    count: usize,
    score: f64,
    best: Vec<(Hit, usize)>,
}

fn groups(
    hits: Vec<Hit>,
    partition: &Partition,
    per_community: usize,
    budget: &Budget,
) -> Result<Vec<Group>> {
    let mut communities = BTreeMap::new();
    let mut previous = None;
    let mut rank = 0;
    for (position, hit) in hits.into_iter().enumerate() {
        budget.tick(1)?;
        // Equal scores share competition rank so id order cannot boost a group.
        if previous != Some(hit.score) {
            rank = position + 1;
            previous = Some(hit.score);
        }
        let (id, size) = partition.members[hit.index];
        let group = communities.entry(id).or_insert_with(|| Group {
            id,
            size,
            count: 0,
            score: 0.0,
            best: Vec::new(),
        });
        if group.count == 0 {
            budget.charge(256)?;
        }
        group.count += 1;
        if group.best.len() < per_community {
            budget.charge(4 * size_of::<(Hit, usize)>())?;
            group.score += 1.0 / rank as f64;
            group.best.push((hit, rank));
        }
    }
    let mut ordered: Vec<_> = communities.into_values().collect();
    budget.tick(ordered.len())?;
    ordered.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
    Ok(ordered)
}

struct Evidence<'a> {
    field: &'a str,
    limit: usize,
}

impl Evidence<'_> {
    fn collect(
        &self,
        g: &Projection<'_>,
        cfg: &Config<'_>,
        partition: &Partition,
        group: &Group,
        remaining: &mut usize,
        budget: &Budget,
    ) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        let mut seen = BTreeSet::new();
        for (hit, _) in &group.best {
            for arc in &g.adj[hit.index] {
                if *remaining == 0 || items.len() == self.limit {
                    return Ok(items);
                }
                budget.tick(1)?;
                if arc.weight == 0.0
                    || partition.members[arc.to].0 != group.id
                    || !seen.insert(arc.id)
                {
                    continue;
                }
                let peer = g.nodes[arc.to];
                budget.charge(1024 + str_len(&peer["_label"]))?;
                let mut item = fact(
                    &g.graph.edges[&arc.id],
                    arc.id,
                    self.field,
                    cfg.excerpt,
                    remaining,
                    budget,
                )?;
                item["memberId"] = json!(g.ids[hit.index]);
                item["peerId"] = json!(g.ids[arc.to]);
                item["peerLabel"] = peer["_label"].clone();
                item["peerSource"] = source(peer, cfg, budget)?;
                items.push(item);
            }
        }
        Ok(items)
    }
}

pub(super) fn aggregate(
    g: &Projection<'_>,
    opts: &Props,
    cfg: &Config<'_>,
    hits: Vec<Hit>,
    budget: &Budget,
) -> Result<Output> {
    let per_community = limit(opts, "perCommunity", 3, 32)?;
    let edges = Evidence {
        field: property(opts, "evidenceField", "evidence")?,
        limit: limit(opts, "maxEvidence", 5, 64)?,
    };
    let mut remaining = limit(opts, "maxChars", 4096, 65536)?;
    let partition = partition(g, opts, budget)?;
    let mut rows = Vec::new();
    for group in groups(hits, &partition, per_community, budget)?
        .into_iter()
        .take(cfg.top_k)
    {
        if remaining == 0 {
            break;
        }
        budget.charge(512)?;
        let mut matches = Vec::new();
        for (hit, rank) in &group.best {
            // Keep all contributing ranks and provenance even when the final
            // group's text budget runs out midway through a snippet.
            budget.tick(1)?;
            let node = g.nodes[hit.index];
            budget.charge(1536 + str_len(&node["_label"]))?;
            let mut item = json!({
                "nodeId": g.ids[hit.index], "label":node["_label"],
                "rank":rank, "score":hit.score, "bm25":hit.bm25, "cosine":hit.cosine
            });
            item["snippet"] =
                Value::String(excerpt(node, cfg, hit.anchor, &mut remaining, budget)?);
            item["source"] = source(node, cfg, budget)?;
            matches.push(item);
        }
        let facts = edges.collect(g, cfg, &partition, &group, &mut remaining, budget)?;
        rows.push(vec![
            json!(group.id),
            json!(group.size),
            json!(group.count),
            json!(group.score),
            json!(partition.converged),
            Value::Array(matches),
            Value::Array(facts),
        ]);
    }
    Ok(output(
        &[
            "communityId",
            "size",
            "matchCount",
            "score",
            "converged",
            "matches",
            "evidence",
        ],
        rows,
    ))
}
