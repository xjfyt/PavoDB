//! Supported XSD lexical checks and exact integer/decimal comparison.
use super::*;
use oxrdf::Term;
use std::cmp::Ordering;

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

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
pub(super) fn compare(left: &Term, right: &Term) -> Option<Ordering> {
    Some(decimal_order(number(left)?, number(right)?))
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
            // A datatype such as dateTime can be ordered in SPARQL, but this
            // implementation cannot safely compare it. Reject the check.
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
fn valid_date(s: &str) -> bool {
    // Explicitly bounded calendar profile. Reject unsupported spellings at
    // validation time rather than certifying an unchecked wide year/timezone.
    if !s.is_ascii() || s.len() != 10 {
        return false;
    }
    let p = s.split('-').collect::<Vec<_>>();
    if p.len() != 3
        || p[0].len() != 4
        || p[1].len() != 2
        || p[2].len() != 2
        || !p
            .iter()
            .all(|part| part.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let (Ok(y), Ok(m), Ok(d)) = (
        p[0].parse::<u32>(),
        p[1].parse::<u32>(),
        p[2].parse::<u32>(),
    ) else {
        return false;
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    };
    y > 0 && d > 0 && d <= days
}
pub(super) fn datatype(iri: &str) -> Result<()> {
    match iri {
        "<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString>" => Ok(()),
        _ if iri
            .strip_prefix("<http://www.w3.org/2001/XMLSchema#")
            .is_some_and(|tail| {
                matches!(
                    tail,
                    "string>" | "integer>" | "decimal>" | "byte>" | "date>" | "boolean>"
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
        Some("date") => valid_date(l.value()),
        _ => l.language().is_some(),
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
