//! Supported RDF and XSD lexical checks and exact range comparisons.
use super::*;
use oxrdf::Term;
use std::cmp::Ordering;

mod datetime;
use datetime::DateTime;

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const HTML: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#HTML>";

fn pieces(s: &str) -> Option<(bool, &str, &str)> {
    let sign = s.starts_with('-');
    let s = s.strip_prefix(['-', '+']).unwrap_or(s);
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    if (int.is_empty() && frac.is_empty())
        || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    Some((sign && (!int.is_empty() || !frac.is_empty()), int, frac))
}
fn number(t: &Term) -> Option<(bool, &str, &str)> {
    let Term::Literal(v) = t else {
        return None;
    };
    match v.datatype().as_str().strip_prefix(XSD)? {
        "integer" if !v.value().contains('.') => pieces(v.value()),
        "decimal" => pieces(v.value()),
        _ => None,
    }
}
pub(super) fn numeric(term: &Term) -> bool {
    number(term).is_some()
}
fn timestamp(term: &Term) -> Option<DateTime<'_>> {
    let Term::Literal(l) = term else {
        return None;
    };
    if l.datatype().as_str().strip_prefix(XSD)? != "dateTime" {
        return None;
    }
    DateTime::parse(l.value())
}
pub(super) fn bound(term: &Term) -> bool {
    numeric(term) || timestamp(term).is_some()
}
pub(super) fn compare(left: &Term, right: &Term) -> Option<Ordering> {
    if let Some(a) = number(left) {
        return Some(decimal_order(a, number(right)?));
    }
    timestamp(left)?.compare(timestamp(right)?)
}
fn decimal_order((neg, a, b): (bool, &str, &str), (other, c, d): (bool, &str, &str)) -> Ordering {
    let abs = a
        .len()
        .cmp(&c.len())
        .then_with(|| a.cmp(c))
        .then_with(|| b.cmp(d));
    other.cmp(&neg).then(if neg { abs.reverse() } else { abs })
}
pub(super) fn count(raw: &str) -> Result<usize> {
    if let Term::Literal(l) = model::term(raw, true)?
        && l.datatype().as_str() == "http://www.w3.org/2001/XMLSchema#integer"
        && let Ok(n) = l.value().parse()
    {
        return Ok(n);
    }
    Err(invalid("expected nonnegative xsd:integer"))
}
fn truth(text: &str) -> Option<bool> {
    match text {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}
pub(super) fn boolean(raw: &str) -> Result<bool> {
    if let Term::Literal(l) = model::term(raw, true)?
        && l.datatype().as_str() == "http://www.w3.org/2001/XMLSchema#boolean"
        && let Some(value) = truth(l.value())
    {
        return Ok(value);
    }
    Err(invalid("expected xsd:boolean"))
}

/// The supported SPARQL comparison domains. No total ordering on RDF terms.
pub(super) enum Operand {
    Number(bool, String, String),
    Text(String),
    Boolean(bool),
    Incomparable,
}
impl Operand {
    pub(super) fn parse(raw: &str, b: &Budget) -> Result<Self> {
        b.tick(1)?;
        b.charge(256usize.saturating_add(raw.len().saturating_mul(3)))?;
        let value = model::term(raw, true)?;
        let Term::Literal(l) = &value else {
            return Ok(Self::Incomparable);
        };
        if l.language().is_some() {
            return Ok(Self::Incomparable);
        }
        let text = l.value();
        let parts = match l.datatype().as_str().strip_prefix(XSD) {
            Some("integer" | "decimal") => number(&value),
            Some("byte") => text.parse::<i8>().ok().and_then(|_| pieces(text)),
            Some("string") => return Ok(Self::Text(text.into())),
            Some("boolean") => return Ok(truth(text).map_or(Self::Incomparable, Self::Boolean)),
            // Pair comparisons have their own supported domains. In
            // particular, dateTime is only supported for scalar bounds.
            _ => return Err(invalid("unsupported SHACL property comparison datatype")),
        };
        Ok(match parts {
            Some((sign, integer, fraction)) => Self::Number(sign, integer.into(), fraction.into()),
            None => Self::Incomparable,
        })
    }
    fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Number(_, integer, fraction) => integer.len() + fraction.len(),
            _ => 0,
        }
    }
    pub(super) fn compare(&self, rhs: &Self, b: &Budget) -> Result<Option<Ordering>> {
        // Include the possible common prefix in the cost of every pair.
        b.tick(1 + self.len().min(rhs.len()) / 64)?;
        Ok(match (self, rhs) {
            (Self::Text(a), Self::Text(c)) => Some(a.cmp(c)),
            (Self::Boolean(a), Self::Boolean(c)) => Some(a.cmp(c)),
            (Self::Number(neg, a, f), Self::Number(other, c, d)) => {
                Some(decimal_order((*neg, a, f), (*other, c, d)))
            }
            _ => None,
        })
    }
}
pub(super) fn datatype(iri: &str) -> Result<()> {
    match iri {
        "<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString>" | HTML => Ok(()),
        _ if iri
            .strip_prefix("<http://www.w3.org/2001/XMLSchema#")
            .is_some_and(|tail| {
                matches!(
                    tail,
                    "string>"
                        | "integer>"
                        | "decimal>"
                        | "byte>"
                        | "date>"
                        | "dateTime>"
                        | "boolean>"
                )
            }) =>
        {
            Ok(())
        }
        _ => Err(invalid("unsupported sh:datatype")),
    }
}
pub(super) fn matches_type(value: &Term, iri: &str) -> bool {
    let Term::Literal(l) = value else {
        return false;
    };
    if iri.strip_prefix('<').and_then(|v| v.strip_suffix('>')) != Some(l.datatype().as_str()) {
        return false;
    }
    match l.datatype().as_str().strip_prefix(XSD) {
        Some("string") => true,
        Some("integer" | "decimal") => numeric(value),
        Some("byte") => l.value().parse::<i8>().is_ok(),
        Some("boolean") => matches!(l.value(), "true" | "false" | "0" | "1"),
        Some("date") => datetime::day(l.value()).is_some(),
        Some("dateTime") => DateTime::parse(l.value()).is_some(),
        // The lexical space of rdf:HTML includes every Unicode string.
        // Datatype testing never parses markup or evaluates DOM equality.
        _ => iri == HTML || l.language().is_some(),
    }
}
pub(super) fn kind(value: &Term, kind: &str) -> bool {
    match kind {
        "BlankNode" => value.is_blank_node(),
        "Literal" => value.is_literal(),
        "IRI" => value.is_named_node(),
        "BlankNodeOrIRI" => !value.is_literal(),
        "BlankNodeOrLiteral" => !value.is_named_node(),
        "IRIOrLiteral" => !value.is_blank_node(),
        _ => false,
    }
}
pub(super) fn length(value: &Term) -> Option<usize> {
    match value {
        Term::Literal(l) => Some(l.value().chars().count()),
        Term::NamedNode(n) => Some(n.as_str().chars().count()),
        Term::BlankNode(_) => None,
    }
}
