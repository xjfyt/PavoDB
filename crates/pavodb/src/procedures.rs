//! Procedures are read-only, including calls made within a writer's private snapshot.
use super::*;

fn bad(message: impl Into<String>) -> Error {
    Error::new("bind", message)
}

fn registry() -> Vec<&'static str> {
    let mut names = vec!["pavo.procedures", "pavo.stats", "pavo.tables"];
    #[cfg(feature = "analytics")]
    names.extend(pavodb_analytics::names());
    names.sort_unstable();
    names
}

pub(super) fn run(
    name: &str,
    args: &[Expr],
    params: &Params,
    graph: &Graph,
    budget: &Budget,
) -> Result<Output> {
    let empty = Params::new();
    let opts = match args {
        [] => &empty,
        [Expr::Param(key)] => params
            .get(key)
            .and_then(Value::as_object)
            .ok_or_else(|| bad(format!("expected object for ${key}")))?,
        _ => return Err(bad("expected no arguments or a single options parameter")),
    };
    let name = name.to_ascii_lowercase();
    budget.check()?;
    if !name.starts_with("pavo.") {
        #[cfg(feature = "analytics")]
        return pavodb_analytics::call(&name, graph, opts, budget);
        #[cfg(not(feature = "analytics"))]
        return Err(Error::new(
            "unsupported",
            "build with the analytics feature to enable procedures",
        ));
    }
    if !opts.is_empty() {
        return Err(bad("this procedure accepts no options"));
    }
    let table = |cols: &[&str], rows| Output {
        columns: cols.iter().map(|s| s.to_string()).collect(),
        rows,
    };
    match name.as_str() {
        "pavo.procedures" => Ok(table(
            &["name", "readOnly"],
            registry()
                .into_iter()
                .map(|s| vec![json!(s), json!(true)])
                .collect(),
        )),
        "pavo.stats" => Ok(table(
            &["nodes", "edges", "tables", "schemaEpoch"],
            vec![vec![
                json!(graph.nodes.len()),
                json!(graph.edges.len()),
                json!(graph.tables.len()),
                json!(graph.epoch),
            ]],
        )),
        "pavo.tables" => {
            let mut counts = std::collections::BTreeMap::new();
            for entity in graph.nodes.values().chain(graph.edges.values()) {
                budget.tick(1)?;
                let label = entity["_label"]
                    .as_str()
                    .ok_or_else(|| Error::new("storage", "missing label"))?;
                *counts.entry(label).or_insert(0usize) += 1;
            }
            Ok(table(
                &["name", "kind", "count", "primaryKey", "endpoints"],
                graph
                    .tables
                    .values()
                    .map(|s| {
                        vec![
                            json!(s.name),
                            json!(if s.is_node() { "NODE" } else { "REL" }),
                            json!(counts.get(s.name.as_str()).copied().unwrap_or_default()),
                            json!(s.primary_key),
                            json!(s.endpoints),
                        ]
                    })
                    .collect(),
            ))
        }
        _ => Err(bad(format!("unknown procedure {name}"))),
    }
}
