use super::*;

// Every triple enters the queue at most once. Store evidence for its first
// derivation only, with physical edge IDs in traversal order.
type Triple<'a> = (usize, &'a str, usize);

struct Proof {
    rule: &'static str,
    edges: Vec<u64>,
    premises: Vec<usize>,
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
        premises: Vec<usize>,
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
            premises,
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

    fn explain(&self, root: usize, g: &Projection<'_>, budget: &Budget) -> Result<Value> {
        // Premises always predate their conclusion. Sorting the reachable
        // queue indices gives a topological order, even under cyclic rules.
        let mut stack = vec![root];
        let mut used = BTreeSet::new();
        while let Some(i) = stack.pop() {
            budget.tick(1)?;
            if used.insert(i) {
                budget.charge(192)?;
                stack.extend(&self.queue[i].1.premises);
            }
        }
        let mut steps = Vec::with_capacity(used.len());
        let mut indices = BTreeMap::new();
        for i in used {
            budget.tick(1)?;
            let ((from, rel, to), proof) = &self.queue[i];
            budget.charge(1024 + rel.len())?;
            let parents = proof
                .premises
                .iter()
                .map(|p| indices[p])
                .collect::<Vec<usize>>();
            indices.insert(i, steps.len());
            let mut step = json!({
                "source":g.ids[*from], "relation":rel, "target":g.ids[*to],
                "rule":proof.rule, "premises":parents
            });
            if proof.rule == "asserted" {
                step["edgeId"] = json!(proof.edges[0]);
            }
            steps.push(step);
        }
        Ok(Value::Array(steps))
    }

    fn join(
        &mut self,
        left: usize,
        right: usize,
        label: &'a str,
        rule: &'static str,
        budget: &Budget,
    ) -> Result<()> {
        budget.tick(1)?;
        let ((from, _, _), a) = &self.queue[left];
        let ((_, _, to), b) = &self.queue[right];
        let triple = (*from, label, *to);
        if self.seen.contains(&triple) {
            return Ok(());
        }
        budget.charge((a.edges.len() + b.edges.len()).saturating_mul(8))?;
        let path = a.edges.iter().chain(&b.edges).copied().collect::<Vec<_>>();
        self.add(triple, rule, path.into_iter(), vec![left, right], budget)
    }

    fn derive(
        &mut self,
        inverse: &BTreeMap<&'a str, &'a str>,
        chains: &Chains<'a>,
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
                self.add(
                    (to, back, from),
                    rule,
                    path.into_iter().rev(),
                    vec![idx],
                    budget,
                )?;
            }
            // The new fact may complete either side of the join. Process
            // both even if the other premise was derived on a previous pass.
            for &(left, label, rule) in chains.right.get(rel).into_iter().flatten() {
                budget.tick(1)?;
                let key = (from, left);
                let n = self.incoming.get(&key).map_or(0, Vec::len);
                for i in 0..n {
                    self.join(self.incoming[&key][i], idx, label, rule, budget)?;
                }
            }
            for &(right, label, rule) in chains.left.get(rel).into_iter().flatten() {
                budget.tick(1)?;
                let key = (to, right);
                let n = self.outgoing.get(&key).map_or(0, Vec::len);
                for i in 0..n {
                    self.join(idx, self.outgoing[&key][i], label, rule, budget)?;
                }
            }
            idx += 1;
        }
        Ok(())
    }
}

type Joins<'a> = BTreeMap<&'a str, Vec<(&'a str, &'a str, &'static str)>>;

#[derive(Default)]
struct Chains<'a> {
    left: Joins<'a>,
    right: Joins<'a>,
    labels: BTreeSet<&'a str>,
}

impl<'a> Chains<'a> {
    fn insert(
        &mut self,
        left: &'a str,
        right: &'a str,
        label: &'a str,
        rule: &'static str,
        budget: &Budget,
    ) -> Result<()> {
        budget.tick(1)?;
        budget.charge(512)?;
        self.left
            .entry(left)
            .or_default()
            .push((right, label, rule));
        self.right
            .entry(right)
            .or_default()
            .push((left, label, rule));
        // Seed already asserted conclusions too. They take precedence
        // over derived proofs and may be premises for a different rule.
        self.labels.extend([left, right, label]);
        Ok(())
    }

    fn parse(opts: &'a Props, budget: &Budget) -> Result<Self> {
        let mut chains = Self::default();
        for rel in labels(opts, "transitive", budget)? {
            chains.insert(rel, rel, rel, "transitive", budget)?;
        }
        if let Some(rules) = opts.get("chains") {
            for item in rules
                .as_array()
                .ok_or_else(|| invalid("chains requires an array"))?
            {
                let map = item
                    .as_object()
                    .filter(|m| m.len() == 3)
                    .ok_or_else(|| invalid("a chain requires left, right and relation"))?;
                let left = identifier(text(map, "left", "")?)?;
                let right = identifier(text(map, "right", "")?)?;
                let label = identifier(text(map, "relation", "")?)?;
                chains.insert(left, right, label, "chain", budget)?;
            }
        }
        Ok(chains)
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
        &[
            "transitive",
            "symmetric",
            "inverse",
            "chains",
            "includeAsserted",
            "explain",
        ],
    )?;
    let all = flag(opts, "includeAsserted", false)?;
    let explain = flag(opts, "explain", false)?;
    let chains = Chains::parse(opts, budget)?;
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
    if chains.labels.is_empty() && inverse.is_empty() {
        return Err(invalid(
            "specify chains, transitive, symmetric or inverse rules",
        ));
    }
    let mut facts = Facts::default();
    for (from, links) in g.adj.iter().enumerate() {
        budget.tick(1)?;
        for edge in links {
            budget.tick(1)?;
            let rel = relation(g, edge.id)?;
            if chains.labels.contains(rel) || inverse.contains_key(rel) {
                facts.add(
                    (from, rel, edge.to),
                    "asserted",
                    std::iter::once(edge.id),
                    Vec::new(),
                    budget,
                )?;
            }
        }
    }
    facts.derive(&inverse, &chains, budget)?;
    let mut rows = Vec::new();
    for (i, &((from, rel, to), ref proof)) in facts.queue.iter().enumerate() {
        if !all && proof.rule == "asserted" {
            continue;
        }
        budget.tick(1 + proof.edges.len())?;
        budget.charge(256 + rel.len() + proof.edges.len() * size_of::<Value>())?;
        let mut row = vec![
            json!(g.ids[from]),
            json!(rel),
            json!(g.ids[to]),
            json!(proof.rule),
            json!(proof.edges),
        ];
        if explain {
            row.push(facts.explain(i, g, budget)?);
        }
        rows.push(row);
    }
    let mut columns = vec!["source", "relation", "target", "rule", "evidence"];
    if explain {
        columns.push("proof");
    }
    Ok(output(&columns, rows))
}
