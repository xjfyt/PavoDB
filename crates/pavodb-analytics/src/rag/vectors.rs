use super::*;

pub(crate) fn unit(value: &Value, dims: Option<usize>, budget: &Budget) -> Result<Vec<f64>> {
    let items = value
        .as_array()
        .filter(|a| (1..=4096).contains(&a.len()))
        .ok_or_else(|| invalid("expected 1..4096 vector components"))?;
    if dims.is_some_and(|dim| dim != items.len()) {
        return Err(invalid("vector dimension mismatch"));
    }
    budget.tick(items.len())?;
    budget.charge(items.len() * size_of::<f64>())?;
    let mut v = Vec::with_capacity(items.len());
    let mut scale = 0.0_f64;
    for value in items {
        let x = value
            .as_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(|| invalid("non-numeric vector component"))?;
        scale = scale.max(x.abs());
        v.push(x);
    }
    if scale == 0.0 {
        return Err(invalid("zero vector has no direction"));
    }
    // Scaling before squaring avoids over/underflow for finite nonzero input.
    let magnitude = v.iter().map(|x| (x / scale).powi(2)).sum::<f64>().sqrt();
    for x in &mut v {
        *x = (*x / scale) / magnitude;
    }
    Ok(v)
}

pub(super) fn score(
    hits: &mut [Hit],
    g: &Projection<'_>,
    opts: &Props,
    budget: &Budget,
) -> Result<()> {
    let query = unit(&opts["vector"], None, budget)?;
    let field = property(opts, "embeddingField", "embedding")?;
    let threshold = number(opts, "minCosine", -1.0)?;
    if !(-1.0..=1.0).contains(&threshold) {
        return Err(invalid("minCosine must be in [-1,1]"));
    }
    let mut overrides = BTreeMap::new();
    if let Some(v) = opts.get("vectors") {
        let map = v
            .as_object()
            .ok_or_else(|| invalid("vectors must map internal node IDs to arrays"))?;
        budget.charge(map.len().saturating_mul(64))?;
        for (key, values) in map {
            budget.tick(1)?;
            let id = key
                .parse::<u64>()
                .map_err(|_| invalid("invalid vectors key"))?;
            let i = g.index(id)?;
            if key != &id.to_string() || hits.binary_search_by_key(&i, |h| h.index).is_err() {
                return Err(invalid(
                    "vectors keys must be canonical IDs of eligible seeds",
                ));
            }
            overrides.insert(i, values);
        }
    }
    for hit in hits {
        budget.tick(1)?;
        let parsed;
        let stored = &g.nodes[hit.index][field];
        let value = if let Some(&v) = overrides.get(&hit.index) {
            v
        } else if stored.is_null() {
            continue;
        } else if let Some(s) = stored.as_str() {
            if s.len() > 256 * 1024 {
                return Err(invalid("embedding exceeds 256 KiB"));
            }
            budget.tick(1 + s.len() / 32)?;
            budget.charge(s.len() * 24)?;
            parsed =
                serde_json::from_str::<Value>(s).map_err(|_| invalid("invalid embedding JSON"))?;
            &parsed
        } else {
            stored
        };
        let vec = unit(value, Some(query.len()), budget)?;
        let cosine = query
            .iter()
            .zip(&vec)
            .map(|(x, y)| x * y)
            .sum::<f64>()
            .clamp(-1.0, 1.0);
        if cosine >= threshold {
            hit.cosine = Some(cosine);
        }
    }
    Ok(())
}
