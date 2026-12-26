//! Qualified cardinality counts distinct values, not successful constraints.
use super::*;

#[derive(Debug, Clone)]
pub(super) struct Qualified {
    target: String,
    excluded: BTreeSet<String>,
}

impl Qualified {
    pub(super) fn new(
        graph: &Graph<'_>,
        id: &str,
        target: &str,
        disjoint: bool,
        b: &Budget,
    ) -> Result<Self> {
        let mut excluded = BTreeSet::new();
        if disjoint {
            let property = sh("property");
            let qualifier = sh("qualifiedValueShape");
            // SHACL 4.7.3 takes the union over *all* parents. A sibling
            // need not use the same path or itself request disjointness.
            for parent in graph.values(id, &property, true) {
                b.tick(1)?;
                for other in graph.values(parent, &property, false) {
                    b.tick(1)?;
                    if let Some(sibling) = graph.optional(other, &qualifier)?
                        && sibling != target
                        && !excluded.contains(sibling)
                    {
                        b.charge(96 + sibling.len())?;
                        excluded.insert(sibling.to_owned());
                    }
                }
            }
        }
        Ok(Self {
            target: target.into(),
            excluded,
        })
    }

    pub(super) fn references(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.target.as_str()).chain(self.excluded.iter().map(String::as_str))
    }

    pub(super) fn count(
        &self,
        shapes: &Shapes,
        values: &BTreeSet<&str>,
        data: &Graph<'_>,
        b: &Budget,
    ) -> Result<usize> {
        let mut count = 0;
        for &value in values {
            b.tick(1)?;
            let mut qualifies = true;
            // The required shape must pass, all siblings must fail. Never
            // short-circuit: even an excluded value can expose a failure.
            for (i, id) in self.references().enumerate() {
                let mut inner = Vec::new();
                shapes.items[id].inspect(shapes, value, data, &mut inner, b)?;
                qualifies &= inner.is_empty() == (i == 0);
            }
            count += usize::from(qualifies);
        }
        Ok(count)
    }
}
