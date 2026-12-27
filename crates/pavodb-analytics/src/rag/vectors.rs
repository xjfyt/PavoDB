use super::*;

pub(crate) fn unit(value: &Value, dims: Option<usize>, budget: &Budget) -> Result<Vec<f64>> {
    let mut v = Vec::new();
    unit_into(value, dims, budget, &mut v)?;
    Ok(v)
}

fn unit_into(value: &Value, dims: Option<usize>, budget: &Budget, v: &mut Vec<f64>) -> Result<()> {
    let items = value
        .as_array()
        .filter(|a| (1..=4096).contains(&a.len()))
        .ok_or_else(|| invalid("expected 1..4096 vector components"))?;
    if dims.is_some_and(|dim| dim != items.len()) {
        return Err(invalid("vector dimension mismatch"));
    }
    budget.tick(items.len())?;
    budget.charge(items.len() * size_of::<f64>())?;
    // Charge each vector in full even when its storage is reused.
    v.clear();
    v.reserve_exact(items.len());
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
    for x in v.iter_mut() {
        *x = (*x / scale) / magnitude;
    }
    Ok(())
}

fn parse_embedding(s: &str, parsed: &mut Value) -> serde_json::Result<()> {
    // Reuse only the outer array. Each element still goes through Value,
    // and the entire input must parse before any vector validation.
    if let Value::Array(items) = parsed
        && s.trim_ascii_start().starts_with('[')
    {
        let mut de = serde_json::Deserializer::from_str(s);
        serde::Deserialize::deserialize_in_place(&mut de, items)?;
        de.end()
    } else {
        // A non-array can be valid JSON, with a distinct shape error.
        *parsed = serde_json::from_str(s)?;
        Ok(())
    }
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
    let mut embedding = Vec::new();
    let mut parsed = Value::Array(Vec::new());
    for hit in hits {
        budget.tick(1)?;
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
            parse_embedding(s, &mut parsed).map_err(|_| invalid("invalid embedding JSON"))?;
            &parsed
        } else {
            stored
        };
        unit_into(value, Some(query.len()), budget, &mut embedding)?;
        let cosine = query
            .iter()
            .zip(&embedding)
            .map(|(x, y)| x * y)
            .sum::<f64>()
            .clamp(-1.0, 1.0);
        if cosine >= threshold {
            hit.cosine = Some(cosine);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsed_arrays_keep_storage_and_number_representations() -> serde_json::Result<()> {
        let mut parsed = Value::Array(Vec::with_capacity(8));
        let ptr = parsed.as_array().unwrap().as_ptr();
        for raw in [
            " \t\n[1,-0,-0.0,1.0,0.10000000000000002] \r",
            "[9007199254740993,-9223372036854775808,18446744073709551615]",
            "[5e-324,1.7976931348623157e308,1e-999,18446744073709551616]",
            "[]",
            "[1,2]",
        ] {
            parse_embedding(raw, &mut parsed)?;
            let expected: Value = serde_json::from_str(raw)?;
            assert_eq!(parsed.to_string(), expected.to_string());
            assert_eq!(parsed.as_array().unwrap().as_ptr(), ptr);
        }
        Ok(())
    }

    #[test]
    fn malformed_embeddings_preserve_json_before_shape_before_component_errors() {
        let nested = |n| format!("{}1{}", "[".repeat(n), "]".repeat(n));
        let (valid_depth, too_deep) = (nested(127), nested(128));
        let too_many = format!("[{}1]", "1,".repeat(4096));
        let graph = Graph::default();
        let opts = json!({"vector":[1,0]});
        for (raw, message, components) in [
            ("null", "expected 1..4096 vector components", 0),
            (r#"{"a":1}"#, "expected 1..4096 vector components", 0),
            (too_many.as_str(), "expected 1..4096 vector components", 0),
            ("[false]", "vector dimension mismatch", 0),
            ("[1,false]", "non-numeric vector component", 2),
            ("[0,0]", "zero vector has no direction", 2),
            ("[false] trailing", "invalid embedding JSON", 0),
            ("[1,2]\n[3,4]", "invalid embedding JSON", 0),
            ("null!", "invalid embedding JSON", 0),
            ("[null,1e999]", "invalid embedding JSON", 0),
            (valid_depth.as_str(), "vector dimension mismatch", 0),
            (too_deep.as_str(), "invalid embedding JSON", 0),
        ] {
            let doc = json!({"embedding":raw});
            let g = Projection {
                graph: &graph,
                ids: vec![1],
                nodes: vec![&doc],
                adj: vec![vec![]],
                rev: vec![vec![]],
                directed: true,
            };
            let run = |b: &Budget| score(&mut [Hit::default()], &g, opts.as_object().unwrap(), b);
            let (budget, meter) = Budget::default().metered();
            assert_eq!(run(&budget), Err(invalid(message)), "{raw}");
            let steps = 2 + 1 + 1 + raw.len() / 32 + components;
            let bytes = (2 + components) * size_of::<f64>() + raw.len() * 24;
            assert_eq!(meter.used(), (steps, bytes));
            assert_eq!(
                run(&Budget::new(steps - 1, bytes)).unwrap_err().stage,
                "budget"
            );
            assert_eq!(
                run(&Budget::new(steps, bytes - 1)).unwrap_err().stage,
                "budget"
            );
        }
    }

    #[test]
    fn normalization_reuses_storage_without_carrying_components_across_calls() -> Result<()> {
        let budget = Budget::default();
        let mut v = unit(&json!([3, 4, 0]), None, &budget)?;
        assert_eq!(v, [0.6, 0.8, 0.0]);
        let ptr = v.as_ptr();
        for (value, message) in [
            (json!([]), "expected 1..4096 vector components"),
            (json!([false]), "vector dimension mismatch"),
            (json!([1, null]), "non-numeric vector component"),
            (json!([0, 0]), "zero vector has no direction"),
        ] {
            assert_eq!(
                unit_into(&value, Some(2), &budget, &mut v),
                Err(invalid(message))
            );
        }
        unit_into(&json!([0, -1]), Some(2), &budget, &mut v)?;
        assert_eq!(v, [0.0, -1.0]);
        assert_eq!(v.as_ptr(), ptr);
        Ok(())
    }

    #[test]
    fn skipped_and_overridden_embeddings_preserve_scores_and_exact_debits() -> Result<()> {
        let graph = Graph::default();
        let docs = [
            json!({"embedding":"[3,4]"}),
            json!({}),
            json!({"embedding":null}),
            json!({"embedding":"invalid JSON"}),
            json!({"embedding":"[-1,0]"}),
        ];
        let g = Projection {
            graph: &graph,
            ids: vec![1, 2, 3, 4, 5],
            nodes: docs.iter().collect(),
            adj: vec![vec![]; docs.len()],
            rev: vec![vec![]; docs.len()],
            directed: true,
        };
        let opts = json!({"vector":[1,0],"vectors":{"4":[0,1]},"minCosine":0});
        let run = |budget: &Budget| -> Result<Vec<Option<f64>>> {
            let mut hits: Vec<_> = (0..docs.len())
                .map(|index| Hit {
                    index,
                    ..Hit::default()
                })
                .collect();
            score(&mut hits, &g, opts.as_object().unwrap(), budget)?;
            Ok(hits.into_iter().map(|h| h.cosine).collect())
        };
        // Query and three documents, one override, five hits, two JSON strings.
        let steps = 4 * 2 + 1 + 5 + 2;
        let bytes = 4 * 2 * size_of::<f64>() + 64 + (5 + 6) * 24;
        let (budget, meter) = Budget::new(steps, bytes).metered();
        assert_eq!(run(&budget)?, [Some(0.6), None, None, Some(0.0), None]);
        assert_eq!(meter.used(), (steps, bytes));
        for limit in [Budget::new(steps - 1, bytes), Budget::new(steps, bytes - 1)] {
            assert_eq!(run(&limit).unwrap_err().stage, "budget");
        }
        Ok(())
    }
}
