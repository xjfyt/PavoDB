#![allow(dead_code)]
use pavodb_knowledge::*;
use std::collections::{BTreeMap, BTreeSet};
pub fn origin(id: &str) -> Origin {
    Origin {
        dataset: "registry".into(),
        system: "licensing".into(),
        document: id.into(),
    }
}
pub fn fact(s: &str, p: &str, o: &str) -> Fact {
    Fact {
        subject: format!("<urn:{s}>"),
        predicate: format!("<urn:{p}>"),
        object: format!("<urn:{o}>"),
        graph: None,
    }
}
pub fn assertion(id: &str, fact: Fact) -> Assertion {
    Assertion {
        id: id.into(),
        fact,
        locator: "p2#4".into(),
        valid: Interval::default(),
        qualifiers: BTreeMap::new(),
    }
}
pub fn revision(id: &str, version: u64, facts: Vec<Fact>) -> Revision {
    Revision {
        origin: origin(id),
        revision: version,
        body: Some(Document {
            assertions: facts
                .into_iter()
                .enumerate()
                .map(|(i, f)| assertion(&format!("a{i}"), f))
                .collect(),
            ..Document::default()
        }),
    }
}
pub fn grant(id: &str, revision: u64, public: bool) -> Access {
    Access {
        origin: origin(id),
        revision,
        audience: if public {
            Audience::Public
        } else {
            Audience::Only(BTreeSet::from(["staff".into()]))
        },
    }
}
pub fn view(principal: &str, valid: i64, known: i64) -> View {
    View {
        principal: principal.into(),
        valid_at: valid,
        known_at: known,
    }
}
pub fn sample() -> Batch {
    let mut b = Batch::new("certify", 10);
    let f = fact("supplier", "has", "cert");
    b.revisions = vec![revision("A", 1, vec![f.clone()]), revision("B", 1, vec![f])];
    b.access = vec![grant("A", 1, true), grant("B", 1, false)];
    b
}
