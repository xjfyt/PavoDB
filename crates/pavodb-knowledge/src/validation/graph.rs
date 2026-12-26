use super::*;
type Edges<'a> = BTreeMap<&'a str, BTreeMap<&'a str, BTreeSet<&'a str>>>;

#[derive(Default)]
pub(super) struct Graph<'a> {
    pub(super) out: Edges<'a>,
    incoming: Edges<'a>,
}
impl<'a> Graph<'a> {
    pub(super) fn new(facts: impl IntoIterator<Item = &'a Fact>, b: &Budget) -> Result<Self> {
        let mut g = Graph::default();
        for f in facts {
            b.tick(1)?;
            b.charge(640 + f.size())?;
            if f.graph.is_some() {
                return Err(invalid("validation requires a single default graph"));
            }
            f.check()?;
            g.out
                .entry(&f.subject)
                .or_default()
                .entry(&f.predicate)
                .or_default()
                .insert(&f.object);
            g.incoming
                .entry(&f.object)
                .or_default()
                .entry(&f.predicate)
                .or_default()
                .insert(&f.subject);
        }
        Ok(g)
    }
    pub(super) fn values(
        &self,
        id: &str,
        p: &str,
        reverse: bool,
    ) -> impl Iterator<Item = &'a str> + '_ {
        let index = if reverse { &self.incoming } else { &self.out };
        index
            .get(id)
            .and_then(|row| row.get(p))
            .into_iter()
            .flatten()
            .copied()
    }
    pub(super) fn optional(&self, id: &str, p: &str) -> Result<Option<&'a str>> {
        let mut values = self.values(id, p, false);
        let result = values.next();
        if values.next().is_some() {
            return Err(invalid(format!("multiple {p} on {id}")));
        }
        Ok(result)
    }
    pub(super) fn one(&self, id: &str, p: &str) -> Result<&'a str> {
        self.optional(id, p)?
            .ok_or_else(|| invalid(format!("missing {p} on {id}")))
    }
    pub(super) fn list(&self, id: &'a str, b: &Budget) -> Result<BTreeSet<String>> {
        let values = self.ordered_list(id, b)?;
        if values.iter().any(|v| v.starts_with("_:")) {
            return Err(invalid("cross-graph blank node in value list"));
        }
        Ok(values.into_iter().collect())
    }
    // Shape references are local to the shapes graph, and list occurrences
    // (including duplicate references in sh:xone) must be preserved.
    pub(super) fn ordered_list(&self, id: &'a str, b: &Budget) -> Result<Vec<String>> {
        Ok(self
            .ordered_terms(id, b)?
            .into_iter()
            .map(String::from)
            .collect())
    }
    pub(super) fn ordered_terms(&self, mut id: &'a str, b: &Budget) -> Result<Vec<&'a str>> {
        const FIRST: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#first>";
        const REST: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#rest>";
        let mut seen = BTreeSet::new();
        let mut values = Vec::new();
        while id != "<http://www.w3.org/1999/02/22-rdf-syntax-ns#nil>" {
            b.tick(1)?;
            if !seen.insert(id) {
                return Err(invalid("cyclic SHACL list"));
            }
            let value = self.one(id, FIRST)?;
            b.charge(192 + value.len())?;
            values.push(value);
            id = self.one(id, REST)?;
        }
        b.tick(1)?;
        if self.optional(id, FIRST)?.is_some() || self.optional(id, REST)?.is_some() {
            return Err(invalid("rdf:nil cannot extend a SHACL list"));
        }
        Ok(values)
    }
    // SHACL class membership includes the transitive superclass relation
    // even for a raw validation view. No other entailment is implicit.
    pub(super) fn instance(&self, id: &str, class: &str, b: &Budget) -> Result<bool> {
        let mut seen = BTreeSet::new();
        let mut queue = vec![];
        for ty in self.values(id, TYPE, false) {
            b.tick(1)?;
            b.charge(64)?;
            queue.push(ty);
        }
        while let Some(ty) = queue.pop() {
            b.tick(1)?;
            if ty == class {
                return Ok(true);
            }
            if !seen.insert(ty) {
                continue;
            }
            for parent in self.values(ty, SUB_CLASS, false) {
                b.tick(1)?;
                b.charge(64)?;
                queue.push(parent);
            }
        }
        Ok(false)
    }
    pub(super) fn targets<'s>(&'s self, t: &'s Targets, b: &Budget) -> Result<BTreeSet<&'s str>> {
        let mut out = BTreeSet::new();
        b.tick(t.nodes.len())?;
        b.charge(t.nodes.len() * 80)?;
        out.extend(t.nodes.iter().map(String::as_str));
        if t.classes.is_empty() && t.subjects.is_empty() && t.objects.is_empty() {
            return Ok(out);
        }
        for (&id, edges) in &self.out {
            b.tick(1 + t.subjects.len() + t.objects.len() + t.classes.len())?;
            if t.subjects.iter().any(|p| edges.contains_key(p.as_str())) {
                b.charge(64)?;
                out.insert(id);
            }
            for class in &t.classes {
                if self.instance(id, class, b)? {
                    b.charge(64)?;
                    out.insert(id);
                    break;
                }
            }
            for p in &t.objects {
                for v in self.values(id, p, false) {
                    b.tick(1)?;
                    b.charge(64)?;
                    out.insert(v);
                }
            }
        }
        Ok(out)
    }
}
