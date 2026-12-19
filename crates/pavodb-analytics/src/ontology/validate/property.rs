use super::*;
use std::cmp::Ordering;

/// A property contract targets either a class (including inherited membership)
/// or each explicit edge with a given relation name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Property {
    class: Option<String>,
    relation: Option<String>,
    property: String,
    datatype: String,
    #[serde(default)]
    required: bool,
    #[serde(rename = "in")]
    allowed: Option<Vec<Value>>,
    min_inclusive: Option<Value>,
    max_inclusive: Option<Value>,
    min_length: Option<usize>,
    max_length: Option<usize>,
}

fn datatype(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "STRING",
        Value::Bool(_) => "BOOLEAN",
        Value::Number(n) if n.is_i64() => "INT64",
        Value::Number(n) if n.is_f64() => "DOUBLE",
        _ => "unsupported",
    }
}

impl Property {
    // Only DOUBLE rules compare as floats, so INT64 bounds retain all bits.
    fn cmp(&self, a: &Value, b: &Value) -> Ordering {
        if self.datatype == "DOUBLE" {
            a.as_f64()
                .partial_cmp(&b.as_f64())
                .unwrap_or(Ordering::Equal)
        } else if self.datatype == "INT64" {
            a.as_i64().cmp(&b.as_i64())
        } else {
            Ordering::Equal
        }
    }

    pub(super) fn check(&self, budget: &Budget) -> Result<()> {
        budget.tick(1)?;
        match (&self.class, &self.relation) {
            (Some(name), None) | (None, Some(name)) => identifier(name)?,
            _ => return Err(invalid("specify exactly one of class or relation")),
        };
        if identifier(&self.property)?.starts_with('_') {
            return Err(invalid("reserved property"));
        }
        let ty = self.datatype.as_str();
        if !matches!(ty, "STRING" | "BOOLEAN" | "INT64" | "DOUBLE") {
            return Err(invalid("invalid property datatype"));
        }
        if (self.min_length.is_some() || self.max_length.is_some()) && ty != "STRING" {
            return Err(invalid("length constraints require STRING"));
        }
        if (self.min_inclusive.is_some() || self.max_inclusive.is_some())
            && !matches!(ty, "INT64" | "DOUBLE")
        {
            return Err(invalid("inclusive bounds require INT64 or DOUBLE"));
        }
        if self.allowed.as_ref().is_some_and(Vec::is_empty) {
            return Err(invalid("in requires a nonempty list"));
        }
        for v in self
            .allowed
            .iter()
            .flatten()
            .chain(&self.min_inclusive)
            .chain(&self.max_inclusive)
        {
            budget.tick(1)?;
            if datatype(v) != ty && !(ty == "DOUBLE" && v.is_number()) {
                return Err(invalid("property constraint value has wrong type"));
            }
        }
        if self
            .min_inclusive
            .as_ref()
            .zip(self.max_inclusive.as_ref())
            .is_some_and(|(a, b)| self.cmp(a, b).is_gt())
            || self
                .min_length
                .zip(self.max_length)
                .is_some_and(|(a, b)| a > b)
        {
            return Err(invalid("property maximum below minimum"));
        }
        Ok(())
    }

    pub(super) fn validate(
        &self,
        index: usize,
        g: &Projection<'_>,
        i: usize,
        classes: &BTreeSet<&str>,
        issues: &mut Issues<'_>,
    ) -> Result<()> {
        let budget = issues.budget;
        budget.tick(1)?;
        let mut inspect = |object: &Value, edge: Option<ArcEdge>| -> Result<()> {
            let value = &object[&self.property];
            let mut report = |rule: &str, actual: Value| {
                issues.report(
                    g.ids[i],
                    rule,
                    self.relation.as_deref(),
                    edge.map(|e| g.ids[e.to]),
                    json!({"index":index, "class":self.class, "property":self.property,
                           "datatype":self.datatype, "edgeId":edge.map(|e|e.id), "actual":actual}),
                )
            };
            if value.is_null() {
                if self.required {
                    report("required", Value::Null)?;
                }
                return Ok(());
            }
            if datatype(value) != self.datatype {
                return report("datatype", json!(datatype(value)));
            }
            if let Some(allowed) = &self.allowed {
                let mut matched = false;
                for candidate in allowed {
                    budget.tick(1)?;
                    if (self.datatype == "DOUBLE" && self.cmp(value, candidate).is_eq())
                        || candidate == value
                    {
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    // Look up the value by identity instead of leaking arbitrary text.
                    report("in", Value::Null)?;
                }
            }
            if self
                .min_inclusive
                .as_ref()
                .is_some_and(|v| self.cmp(value, v).is_lt())
            {
                report("minInclusive", value.clone())?;
            }
            if self
                .max_inclusive
                .as_ref()
                .is_some_and(|v| self.cmp(value, v).is_gt())
            {
                report("maxInclusive", value.clone())?;
            }
            if let Some(text) = value.as_str()
                && (self.min_length.is_some() || self.max_length.is_some())
            {
                budget.tick(text.len() / 64 + 1)?;
                let length = text.chars().count();
                if self.min_length.is_some_and(|n| length < n) {
                    report("minLength", json!(length))?;
                }
                if self.max_length.is_some_and(|n| length > n) {
                    report("maxLength", json!(length))?;
                }
            }
            Ok(())
        };
        if let Some(class) = &self.class
            && classes.contains(class.as_str())
        {
            inspect(g.nodes[i], None)?;
        }
        if let Some(label) = &self.relation {
            for &arc in &g.adj[i] {
                budget.tick(1)?;
                if relation(g, arc.id)? == label {
                    inspect(&g.graph.edges[&arc.id], Some(arc))?;
                }
            }
        }
        Ok(())
    }
}
