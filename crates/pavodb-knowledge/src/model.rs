use crate::{Result, invalid, name};
use oxrdf::{NamedNode, Term};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// JSON integer, text and boolean have disjoint namespaces. No lossy floating keys.
#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Key {
    Integer(i64),
    Text(String),
    Boolean(bool),
}

#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceKey {
    pub dataset: String,
    pub system: String,
    pub kind: String,
    pub key: Key,
}

/// Replace the complete set of aliases. An empty set retires this ID forever.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub id: String,
    pub revision: u64,
    pub aliases: BTreeSet<SourceKey>,
}

#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub dataset: String,
    pub system: String,
    pub document: String,
}
impl Origin {
    pub fn check(&self) -> Result<()> {
        name(&self.dataset)?;
        name(&self.system)?;
        name(&self.document)
    }
}

/// All times are signed UTC Unix microseconds. Intervals are half-open.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Interval {
    pub start: Option<i64>,
    pub end: Option<i64>,
}
impl Interval {
    pub fn contains(&self, t: i64) -> bool {
        self.start.is_none_or(|a| t >= a) && self.end.is_none_or(|b| t < b)
    }
}

/// Canonical RDF 1.1 terms, including angle brackets and literal quotes.
/// A missing graph denotes the default graph. Blank names are document-local.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fact {
    pub subject: String,
    pub predicate: String,
    pub object: String,
    pub graph: Option<String>,
}

pub(crate) fn term(s: &str, literal: bool) -> Result<Term> {
    let t = s.parse::<Term>().map_err(|_| invalid("invalid RDF term"))?;
    if (!literal && t.is_literal()) || t.to_string() != s {
        return Err(invalid("expected canonical RDF term in this position"));
    }
    Ok(t)
}

impl Fact {
    pub fn check(&self) -> Result<()> {
        term(&self.subject, false)?;
        let p = self
            .predicate
            .parse::<NamedNode>()
            .map_err(|_| invalid("invalid predicate IRI"))?;
        if p.to_string() != self.predicate {
            return Err(invalid("expected a canonical predicate IRI"));
        }
        term(&self.object, true)?;
        if let Some(g) = &self.graph {
            term(g, false)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assertion {
    pub id: String,
    pub fact: Fact,
    pub locator: String,
    #[serde(default, deserialize_with = "qualifiers")]
    pub qualifiers: BTreeMap<String, String>,
    #[serde(default)]
    pub valid: Interval,
}

// A normal BTreeMap would silently replace evidence before the batch is recorded.
fn qualifiers<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<BTreeMap<String, String>, D::Error> {
    use serde::de::{Error as _, MapAccess, Visitor};
    use std::collections::btree_map::Entry;

    struct Qualifiers;
    impl<'de> Visitor<'de> for Qualifiers {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a map of unique qualifier names to strings")
        }

        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut fields = BTreeMap::new();
            while let Some(key) = map.next_key::<String>()? {
                let Entry::Vacant(slot) = fields.entry(key) else {
                    return Err(A::Error::custom("duplicate JSON field"));
                };
                slot.insert(map.next_value::<String>()?);
            }
            Ok(fields)
        }
    }
    de.deserialize_map(Qualifiers)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    #[serde(default)]
    pub assertions: Vec<Assertion>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub vector: Vec<f64>,
}

/// A revision replaces an entire source, so absence of a prior assertion
/// revokes it for this and later observation times. None withdraws the source.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub origin: Origin,
    pub revision: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub body: Option<Document>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Audience {
    Public,
    Only(BTreeSet<String>),
}
impl Audience {
    pub fn allows(&self, principal: &str) -> bool {
        match self {
            Self::Public => true,
            Self::Only(users) => users.contains(principal),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    pub origin: Origin,
    pub revision: u64,
    pub audience: Audience,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ValidationMode {
    Report,
    Enforce,
}

/// Validate all current sources in one graph as of the observation time.
/// This report is for trusted writers and must never be served as a reader view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ValidationProfile {
    pub mode: ValidationMode,
    pub graph: Option<String>,
    pub shapes: Vec<Fact>,
    /// None validates raw statements. An explicit version selects entailment.
    pub rules: Option<crate::RuleSet>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationPolicy {
    pub revision: u64,
    /// Explicit null disables validation without removing the audit history.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub profile: Option<ValidationProfile>,
}

/// One atomic observation, including mappings, evidence and current grants.
/// Source revisions without a grant remain private, including historical reads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Batch {
    pub id: String,
    pub recorded_at: i64,
    #[serde(default)]
    pub identities: Vec<Identity>,
    #[serde(default)]
    pub revisions: Vec<Revision>,
    #[serde(default)]
    pub access: Vec<Access>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<ValidationPolicy>,
}
impl Batch {
    pub fn new(id: impl Into<String>, recorded_at: i64) -> Self {
        Self {
            id: id.into(),
            recorded_at,
            identities: vec![],
            revisions: vec![],
            access: vec![],
            validation: None,
        }
    }
}

/// The principal must come from the embedding application's authenticated session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct View {
    pub principal: String,
    pub valid_at: i64,
    pub known_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Evidence {
    pub origin: Origin,
    pub revision: u64,
    pub batch: String,
    pub recorded_at: i64,
    pub assertion: Assertion,
}

#[cfg(test)]
#[test]
fn qualifiers_require_unique_decoded_names_per_assertion() {
    let source = r#"{"assertions":[{
        "id":"a","fact":{"subject":"<urn:s>","predicate":"<urn:p>","object":"<urn:o>"},
        "locator":"1","qualifiers":{FIELDS}
    }]}"#;
    let decode = |fields: &str| serde_json::from_str::<Document>(&source.replace("FIELDS", fields));
    for fields in [r#""甲":"x","甲":"x""#, r#""甲":"x","\u7532":"y""#] {
        let message = decode(fields).unwrap_err().to_string();
        assert!(message.contains("duplicate JSON field"));
        assert!(!message.contains('甲'));
    }
    assert!(decode(r#""k":1"#).is_err());
    let doc = decode(r#""甲":"值","k":"乙""#).unwrap();
    assert_eq!(
        serde_json::to_string(&doc.assertions[0].qualifiers).unwrap(),
        r#"{"k":"乙","甲":"值"}"#
    );
    let omitted = source.replace(r#","qualifiers":{FIELDS}"#, "");
    assert_eq!(
        decode("").unwrap(),
        serde_json::from_str::<Document>(&omitted).unwrap()
    );
}
