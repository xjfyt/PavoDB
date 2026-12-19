use super::*;
use serde::Deserialize;
mod property;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Shape {
    relation: String,
    domain: String,
    range: String,
    #[serde(default)]
    min: usize,
    max: Option<usize>,
}

#[derive(Default)]
struct Rules {
    shapes: Vec<Shape>,
    properties: Vec<property::Property>,
    required: BTreeMap<String, Vec<String>>,
    disjoint: Vec<[String; 2]>,
}

fn option<T: serde::de::DeserializeOwned + Default>(
    opts: &Props,
    key: &str,
    budget: &Budget,
) -> Result<T> {
    let Some(v) = opts.get(key) else {
        return Ok(T::default());
    };
    budget.check()?;
    // Charge the requested rules before creating owned strings.
    let bytes = serde_json::to_vec(v)
        .map_err(|e| invalid(e.to_string()))?
        .len();
    budget.charge(bytes.saturating_mul(12))?;
    T::deserialize(v).map_err(|e| invalid(format!("{key}: {e}")))
}

impl Rules {
    fn parse(opts: &Props, budget: &Budget) -> Result<Self> {
        if let Some(properties) = opts.get("properties").and_then(Value::as_array) {
            for property in properties {
                budget.tick(1)?;
                if !property
                    .as_object()
                    .is_some_and(|p| p.values().all(|v| !v.is_null()))
                {
                    return Err(invalid("properties require objects with non-null values"));
                }
            }
        }
        let rules = Self {
            properties: option(opts, "properties", budget)?,
            shapes: option(opts, "shapes", budget)?,
            required: option(opts, "required", budget)?,
            disjoint: option(opts, "disjoint", budget)?,
        };
        for rule in &rules.properties {
            rule.check(budget)?;
        }
        for shape in &rules.shapes {
            budget.tick(1)?;
            identifier(&shape.relation)?;
            identifier(&shape.domain)?;
            identifier(&shape.range)?;
            if shape.max.is_some_and(|m| m < shape.min) {
                return Err(invalid("max below min"));
            }
        }
        for (class, fields) in &rules.required {
            identifier(class)?;
            for field in fields {
                budget.tick(1)?;
                if identifier(field)?.starts_with('_') {
                    return Err(invalid("reserved property"));
                }
            }
        }
        for [a, b] in &rules.disjoint {
            budget.tick(1)?;
            if identifier(a)? == identifier(b)? {
                return Err(invalid("disjoint classes must differ"));
            }
        }
        Ok(rules)
    }
}

struct Issues<'a> {
    rows: Vec<Vec<Value>>,
    budget: &'a Budget,
}
impl Issues<'_> {
    fn report(
        &mut self,
        id: u64,
        rule: &str,
        relation: Option<&str>,
        target: Option<u64>,
        detail: Value,
    ) -> Result<()> {
        self.budget.tick(1)?;
        self.budget
            .charge(512 + relation.map_or(0, str::len) + detail.to_string().len())?;
        self.rows.push(vec![
            json!(id),
            json!(rule),
            json!(relation),
            json!(target),
            detail,
        ]);
        Ok(())
    }
}

fn classes<'a>(
    g: &'a Projection<'_>,
    labels: &Labels<'_>,
    issues: &mut Issues<'_>,
) -> Result<Vec<BTreeSet<&'a str>>> {
    let budget = issues.budget;
    budget.charge(g.ids.len().saturating_mul(192))?;
    let mut memberships = Vec::with_capacity(g.ids.len());
    let mut names = BTreeMap::new();
    for (i, node) in g.nodes.iter().enumerate() {
        let mut kinds = BTreeSet::new();
        kinds.insert(
            node["_label"]
                .as_str()
                .ok_or_else(|| invalid("missing node label"))?,
        );
        for hop in ancestors(g, i, labels.instance, labels.parent, budget)? {
            let class = g.nodes[hop.node][labels.field].as_str().ok_or_else(|| {
                invalid(format!(
                    "missing text property {} on class {}",
                    labels.field, g.ids[hop.node]
                ))
            })?;
            let class = identifier(class)?;
            if names
                .insert(class, hop.node)
                .is_some_and(|id| id != hop.node)
            {
                return Err(invalid(format!("ambiguous class name {class}")));
            }
            budget.charge(96)?;
            kinds.insert(class);
        }
        memberships.push(kinds);
        let paths = ancestors(g, i, labels.parent, labels.parent, budget)?;
        if let Some(k) = paths.iter().position(|p| p.node == i) {
            issues.report(
                g.ids[i],
                "cycle",
                Some(labels.parent),
                Some(g.ids[i]),
                evidence(&paths, k, budget)?,
            )?;
        }
    }
    Ok(memberships)
}

pub(super) fn constraints(
    g: &Projection<'_>,
    labels: &Labels<'_>,
    opts: &Props,
    budget: &Budget,
) -> Result<Output> {
    let rules = Rules::parse(opts, budget)?;
    let mut issues = Issues {
        rows: Vec::new(),
        budget,
    };
    let kinds = classes(g, labels, &mut issues)?;
    for (i, &id) in g.ids.iter().enumerate() {
        budget.tick(1)?;
        for (index, rule) in rules.properties.iter().enumerate() {
            rule.validate(index, g, i, &kinds[i], &mut issues)?;
        }
        for [a, b] in &rules.disjoint {
            budget.tick(1)?;
            if kinds[i].contains(a.as_str()) && kinds[i].contains(b.as_str()) {
                issues.report(id, "disjoint", None, None, json!([a, b]))?;
            }
        }
        for (class, fields) in &rules.required {
            budget.tick(1)?;
            if kinds[i].contains(class.as_str()) {
                for key in fields {
                    budget.tick(1)?;
                    if g.nodes[i][key].is_null() {
                        issues.report(
                            id,
                            "required",
                            None,
                            None,
                            json!({"class":class,"property":key}),
                        )?;
                    }
                }
            }
        }
        for shape in &rules.shapes {
            budget.tick(1)?;
            let in_domain = kinds[i].contains(shape.domain.as_str());
            let rel = Some(shape.relation.as_str());
            let mut targets = BTreeSet::new();
            for edge in &g.adj[i] {
                budget.tick(1)?;
                if relation(g, edge.id)? != shape.relation {
                    continue;
                }
                budget.charge(64)?;
                targets.insert(edge.to);
                let dst = Some(g.ids[edge.to]);
                if !in_domain {
                    issues.report(
                        id,
                        "domain",
                        rel,
                        dst,
                        json!({"class":shape.domain,"edgeId":edge.id}),
                    )?;
                }
                if !kinds[edge.to].contains(shape.range.as_str()) {
                    issues.report(
                        id,
                        "range",
                        rel,
                        dst,
                        json!({"class":shape.range,"edgeId":edge.id}),
                    )?;
                }
            }
            if !in_domain {
                continue;
            }
            let count = targets.len();
            if count < shape.min || shape.max.is_some_and(|max| count > max) {
                issues.report(
                    id,
                    "cardinality",
                    rel,
                    None,
                    json!({"class":shape.domain,"count":count,"min":shape.min,"max":shape.max}),
                )?;
            }
        }
    }
    Ok(output(
        &["subject", "rule", "relation", "target", "detail"],
        issues.rows,
    ))
}
