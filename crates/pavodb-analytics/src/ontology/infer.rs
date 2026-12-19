use super::*;

// Every triple enters the queue at most once. Store evidence for its first
// derivation only, with physical edge IDs in traversal order.
type Triple<'a> = (usize, &'a str, usize);

struct Proof {
    rule: &'static str,
    edges: Vec<u64>,
}

#[derive(Default)]
struct Facts<'a> {
    queue: Vec<(Triple<'a>, Proof)>,
    seen: BTreeSet<Triple<'a>>,
    outgoing: BTreeMap<(usize, &'a str), Vec<usize>>,
    incoming: BTreeMap<(usize, &'a str), Vec<usize>>,
}

impl<'a> Facts<'a> {
    fn add(
        &mut self,
        triple: Triple<'a>,
        rule: &'static str,
        edges: impl Iterator<Item = u64>,
        budget: &Budget,
    ) -> Result<()> {
        budget.tick(1)?;
        if !self.seen.insert(triple) {
            return Ok(());
        }
        budget.charge(384)?;
        let mut proof = Proof {
            rule,
            edges: Vec::new(),
        };
        for e in edges {
            budget.tick(1)?;
            budget.charge(16)?;
            proof.edges.push(e);
        }
        let idx = self.queue.len();
        let (from, rel, to) = triple;
        self.outgoing.entry((from, rel)).or_default().push(idx);
        self.incoming.entry((to, rel)).or_default().push(idx);
        self.queue.push((triple, proof));
        Ok(())
    }

    fn join(&mut self, left: usize, right: usize, budget: &Budget) -> Result<()> {
        budget.tick(1)?;
        let ((from, rel, _), a) = &self.queue[left];
        let ((_, _, to), b) = &self.queue[right];
        let triple = (*from, *rel, *to);
        if self.seen.contains(&triple) {
            return Ok(());
        }
        budget.charge((a.edges.len() + b.edges.len()).saturating_mul(8))?;
        let path = a.edges.iter().chain(&b.edges).copied().collect::<Vec<_>>();
        self.add(triple, "transitive", path.into_iter(), budget)
    }

    fn derive(
        &mut self,
        inverse: &BTreeMap<&'a str, &'a str>,
        transitive: &BTreeSet<&'a str>,
        budget: &Budget,
    ) -> Result<()> {
        let mut idx = 0;
        while idx < self.queue.len() {
            budget.tick(1)?;
            let (from, rel, to) = self.queue[idx].0;
            if let Some(&back) = inverse.get(rel)
                && !self.seen.contains(&(to, back, from))
            {
                let rule = if rel == back { "symmetric" } else { "inverse" };
                budget.charge(self.queue[idx].1.edges.len().saturating_mul(8))?;
                let path = self.queue[idx].1.edges.clone();
                self.add((to, back, from), rule, path.into_iter().rev(), budget)?;
            }
            if transitive.contains(rel) {
                // Both directions matter when reverse facts are discovered late.
                // Newly inserted facts are processed on later iterations.
                let before = self.incoming.get(&(from, rel)).map_or(0, Vec::len);
                let after = self.outgoing.get(&(to, rel)).map_or(0, Vec::len);
                for i in 0..before {
                    self.join(self.incoming[&(from, rel)][i], idx, budget)?;
                }
                for i in 0..after {
                    self.join(idx, self.outgoing[&(to, rel)][i], budget)?;
                }
            }
            idx += 1;
        }
        Ok(())
    }
}

fn labels<'a>(opts: &'a Props, key: &str, budget: &Budget) -> Result<BTreeSet<&'a str>> {
    let mut names = BTreeSet::new();
    if let Some(v) = opts.get(key) {
        for item in v
            .as_array()
            .ok_or_else(|| invalid(format!("{key} expects a list")))?
        {
            budget.tick(1)?;
            budget.charge(64)?;
            names.insert(identifier(
                item.as_str()
                    .ok_or_else(|| invalid("expected relationship name"))?,
            )?);
        }
    }
    Ok(names)
}

pub(super) fn closure(g: &Projection<'_>, opts: &Props, budget: &Budget) -> Result<Output> {
    check_keys(
        opts,
        &["transitive", "symmetric", "inverse", "includeAsserted"],
    )?;
    let all = flag(opts, "includeAsserted", false)?;
    let transitive = labels(opts, "transitive", budget)?;
    let mut inverse = BTreeMap::new();
    for rel in labels(opts, "symmetric", budget)? {
        inverse.insert(rel, rel);
    }
    if let Some(map) = opts.get("inverse") {
        for (forward, backward) in map
            .as_object()
            .ok_or_else(|| invalid("inverse expects an object"))?
        {
            budget.tick(1)?;
            budget.charge(160)?;
            let a = identifier(forward)?;
            let b = identifier(
                backward
                    .as_str()
                    .ok_or_else(|| invalid("inverse values must be names"))?,
            )?;
            for (x, y) in [(a, b), (b, a)] {
                if inverse.insert(x, y).is_some_and(|prev| prev != y) {
                    return Err(invalid(format!("conflicting inverse for {x}")));
                }
            }
        }
    }
    if transitive.is_empty() && inverse.is_empty() {
        return Err(invalid("specify transitive, symmetric or inverse rules"));
    }
    let mut facts = Facts::default();
    for (from, links) in g.adj.iter().enumerate() {
        budget.tick(1)?;
        for edge in links {
            budget.tick(1)?;
            let rel = relation(g, edge.id)?;
            if transitive.contains(rel) || inverse.contains_key(rel) {
                facts.add(
                    (from, rel, edge.to),
                    "asserted",
                    std::iter::once(edge.id),
                    budget,
                )?;
            }
        }
    }
    facts.derive(&inverse, &transitive, budget)?;
    let mut rows = Vec::new();
    for ((from, rel, to), proof) in facts.queue {
        if !all && proof.rule == "asserted" {
            continue;
        }
        budget.tick(1 + proof.edges.len())?;
        budget.charge(256 + rel.len() + proof.edges.len() * size_of::<Value>())?;
        rows.push(vec![
            json!(g.ids[from]),
            json!(rel),
            json!(g.ids[to]),
            json!(proof.rule),
            json!(proof.edges),
        ]);
    }
    Ok(output(
        &["source", "relation", "target", "rule", "evidence"],
        rows,
    ))
}
