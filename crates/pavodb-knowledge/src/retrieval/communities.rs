use super::*;
use pavodb::BulkEdge;
use std::collections::BTreeSet;

/// Deterministic Louvain groups within a single named graph. No raw node IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Community {
    pub graph: Option<String>,
    pub members: BTreeSet<String>,
}

pub(super) fn partition(inference: &Inference, b: &Budget) -> Result<Vec<Community>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for conclusion in &inference.conclusions {
        let f = &conclusion.fact;
        b.tick(1)?;
        b.charge(96)?;
        groups.entry(&f.graph).or_default().push(f);
    }
    let mut answer = vec![];
    for (graph, items) in groups {
        let mut members = BTreeSet::new();
        let mut edges = vec![];
        for f in items {
            b.tick(1)?;
            b.charge(256 + 3 * f.size())?;
            members.insert(&f.subject);
            if !f.object.starts_with('"') {
                members.insert(&f.object);
                edges.push(BulkEdge {
                    label: "Link",
                    source: ("Term", json!(f.subject)),
                    target: ("Term", json!(f.object)),
                    properties: Params::new(),
                });
            }
        }
        let mut s = Database::memory().session();
        s.execute(
            "CREATE NODE TABLE Term(iri STRING PRIMARY KEY)",
            Params::new(),
        )?;
        s.execute("CREATE REL TABLE Link(FROM Term TO Term)", Params::new())?;
        let nodes = members.iter().map(|key| BulkNode {
            label: "Term",
            properties: Params::from_iter([("iri".into(), json!(key))]),
        });
        let ids = s.bulk_insert(nodes, [], b)?.nodes;
        let lookup: BTreeMap<_, _> = ids.into_iter().zip(members).collect();
        if !edges.is_empty() {
            s.bulk_insert([], edges, b)?;
        }
        let query = s.prepare("CALL algo.louvain($options) RETURN *")?;
        let output = s.run_with_budget(
            &query,
            Params::from_iter([("options".into(), json!({}))]),
            b,
        )?;
        let mut found = BTreeMap::<u64, BTreeSet<String>>::new();
        for row in output.rows {
            b.tick(1)?;
            let key = row[0]
                .as_u64()
                .and_then(|v| lookup.get(&v))
                .ok_or_else(|| invalid("unmapped community term"))?;
            let cluster = row[1]
                .as_u64()
                .ok_or_else(|| invalid("invalid community key"))?;
            if row[6] != true {
                return Err(Error::new(
                    "budget",
                    "community calculation did not converge",
                ));
            }
            found.entry(cluster).or_default().insert((*key).clone());
        }
        if found.values().map(BTreeSet::len).sum::<usize>() != lookup.len() {
            return Err(invalid("incomplete community projection"));
        }
        for members in found.into_values() {
            b.charge(144 + graph.as_ref().map_or(0, String::len))?;
            answer.push(Community {
                graph: graph.clone(),
                members,
            });
        }
    }
    b.check()?;
    Ok(answer)
}
