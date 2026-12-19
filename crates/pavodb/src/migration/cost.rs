//! Conservative work and materialization estimates. Charge before copying
//! caller inputs or building a second catalogue, including on an empty graph.
use super::*;

pub(super) fn columns(fields: &BTreeMap<String, ColumnSource>, b: &Budget) -> Result<()> {
    for (key, source) in fields {
        b.tick(1)?;
        let bytes = match source {
            ColumnSource::Field(name) => name.len(),
            // A non-scalar constant is rejected by convert without copying it.
            ColumnSource::Constant(value) => value.as_str().map_or(0, str::len),
        };
        b.charge(96 + key.len() + bytes)?;
    }
    Ok(())
}

pub(super) fn schema(s: &Schema, b: &Budget) -> Result<()> {
    b.tick(1)?;
    b.charge(192 + s.name.len() * 2 + s.primary_key.as_ref().map_or(0, String::len))?;
    for f in &s.fields {
        b.tick(1)?;
        b.charge(96 + f.name.len() + f.ty.len())?;
    }
    for (src, dst) in &s.endpoints {
        b.tick(1)?;
        b.charge(96 + src.len() + dst.len())?;
    }
    for name in s
        .constraints
        .required
        .iter()
        .chain(s.constraints.unique.iter().flatten())
    {
        b.tick(1)?;
        b.charge(64 + name.len())?;
    }
    Ok(())
}

pub(super) fn record(props: &Params, b: &Budget) -> Result<()> {
    b.tick(1 + props.len())?;
    b.charge(160 + props.len() * 96)?;
    for (key, value) in props {
        b.charge(key.len() + value.as_str().map_or(0, str::len))?;
    }
    Ok(())
}

pub(super) fn unique_checks<'a>(
    schemas: impl Iterator<Item = &'a Schema>,
    nodes: usize,
    edges: usize,
    b: &Budget,
) -> Result<()> {
    // The final-state check visits the corresponding record collection
    // once for each UNIQUE constraint, even for an empty individual table.
    for s in schemas {
        let rows = if s.is_node() { nodes } else { edges };
        b.tick(rows.saturating_mul(s.constraints.unique.len()))?;
    }
    Ok(())
}

pub(super) fn parameters(params: &Params, b: &Budget) -> Result<()> {
    // Walk borrowed JSON without a recursive clone. Bound the pending items
    // before extending the stack with a large list or map.
    fn push_map<'a>(values: &'a Params, pending: &mut Vec<&'a Value>, b: &Budget) -> Result<()> {
        b.tick(values.len())?;
        b.charge(values.len().saturating_mul(96))?;
        for (key, value) in values {
            b.charge(key.len())?;
            pending.push(value);
        }
        Ok(())
    }
    let mut pending = Vec::new();
    push_map(params, &mut pending, b)?;
    while let Some(value) = pending.pop() {
        b.check()?;
        match value {
            Value::Object(map) => push_map(map, &mut pending, b)?,
            Value::Array(array) => {
                b.tick(array.len())?;
                b.charge(array.len().saturating_mul(size_of::<Value>()))?;
                pending.extend(array);
            }
            Value::String(text) => b.charge(text.len())?,
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn publication(graph: &Graph, b: &Budget) -> Result<()> {
    // Publication may have a different budget from planning. Account for
    // the graph that will be reopened before creating any staging directory.
    b.tick(1)?;
    b.charge(128)?;
    for s in graph.tables.values() {
        schema(s, b)?;
    }
    for row in graph.nodes.values().chain(graph.edges.values()) {
        record(row.as_object().ok_or_else(|| invalid("missing record"))?, b)?;
    }
    unique_checks(
        graph.tables.values(),
        graph.nodes.len(),
        graph.edges.len(),
        b,
    )
}
