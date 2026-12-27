use super::*;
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
            members.insert(f.subject.as_str());
            if !f.object.starts_with('"') {
                members.insert(f.object.as_str());
                edges.push((f.subject.as_str(), f.object.as_str()));
            }
        }
        // Stable lexical order gives the same local IDs and Louvain tie breaks
        // as inserting the ordered terms into a fresh graph.
        let terms: Vec<_> = members.into_iter().collect();
        let (labels, converged) =
            pavodb::louvain_by_key(("Term", "iri"), "Link", &terms, &edges, b)?;
        if !converged {
            return Err(Error::new(
                "budget",
                "community calculation did not converge",
            ));
        }
        if labels.len() != terms.len() {
            return Err(invalid("incomplete community projection"));
        }
        let mut found = BTreeMap::<usize, BTreeSet<String>>::new();
        for (key, label) in terms.into_iter().zip(labels) {
            b.tick(1)?;
            found.entry(label).or_default().insert(key.to_owned());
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
