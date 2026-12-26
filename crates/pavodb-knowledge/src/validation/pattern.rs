//! Bounded SHACL pattern subset. Compile once per shape. XPath flags, escapes,
//! and character classes differ from Rust's, so validate before translating.
use super::{Budget, Error, Result, Term, invalid, model};
use regex::{Regex, RegexBuilder};
use std::iter::Peekable;
use std::str::Chars;

const MAX_SOURCE: usize = 1024;
const MAX_FLAGS: usize = 32;
const MAX_DEPTH: usize = 16;
const MAX_REPEAT: usize = 256;
const MAX_COST: usize = 2048;
const PROGRAM: usize = 256 * 1024;
const CACHE: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Pattern {
    compiled: Regex,
    cost: usize,
}

fn literal(raw: &str, limit: usize, b: &Budget) -> Result<String> {
    // The RDF spelling may contain six-byte escapes for a single character.
    b.check()?;
    if raw.len() <= 6 * limit + 64 {
        b.tick(raw.len())?;
        b.charge(raw.len() * 3 + 128)?;
        if let Term::Literal(v) = model::term(raw, true)?
            && v.datatype().as_str() == "http://www.w3.org/2001/XMLSchema#string"
            && v.value().len() <= limit
        {
            return Ok(v.value().into());
        }
    }
    Err(invalid(
        "expected a bounded xsd:string for sh:pattern or sh:flags",
    ))
}

fn unsupported() -> Error {
    invalid("invalid or unsupported sh:pattern syntax")
}

fn escape(chars: &mut Peekable<Chars<'_>>, out: &mut String) -> Result<usize> {
    let ch = chars.next().ok_or_else(unsupported)?;
    // In particular, \w and \s are different in XML Schema, and Rust has
    // additional boundary assertions, hexadecimal escapes and class names.
    if !r"\nrt|.-^$?*+{}()[]dD".contains(ch) {
        return Err(unsupported());
    }
    out.push('\\');
    out.push(ch);
    // Give Unicode decimal classes a larger share of the work estimate.
    Ok(if matches!(ch, 'd' | 'D') { 16 } else { 1 })
}

fn class(chars: &mut Peekable<Chars<'_>>, out: &mut String) -> Result<usize> {
    out.push('[');
    if chars.next_if_eq(&'^').is_some() {
        out.push('^');
    }
    let mut cost = 0;
    while let Some(c) = chars.next() {
        match c {
            ']' if cost > 0 => {
                out.push(']');
                return Ok(cost);
            }
            ']' | '[' => return Err(unsupported()),
            '&' | '~' | '-' if chars.peek() == Some(&c) => return Err(unsupported()),
            '\\' => cost += escape(chars, out)?,
            _ => {
                out.push(c);
                cost += 1;
            }
        }
    }
    Err(unsupported())
}

fn repetition(chars: &mut Peekable<Chars<'_>>, out: &mut String) -> Result<usize> {
    let mut spec = String::new();
    loop {
        match chars.next() {
            Some(ch @ ('0'..='9' | ',')) => spec.push(ch),
            Some('}') => break,
            _ => return Err(unsupported()),
        }
    }
    let bound = |n: &str| {
        n.parse::<usize>()
            .ok()
            .filter(|&n| n <= MAX_REPEAT)
            .ok_or_else(unsupported)
    };
    let copies = if let Some((min, max)) = spec.split_once(',') {
        let min = bound(min)?;
        let max = if max.is_empty() { min + 1 } else { bound(max)? };
        if min > max {
            return Err(unsupported());
        }
        max
    } else {
        bound(&spec)?
    };
    out.push('{');
    out.push_str(&spec);
    out.push('}');
    Ok(copies.max(1))
}

fn translate(source: &str, dot_all: bool) -> Result<(String, usize)> {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut parents = Vec::new();
    let mut total = 0;
    let mut last = 0;
    while let Some(c) = chars.next() {
        // Weight the expanded pattern, including nested counted repetitions.
        // A zero last weight forbids applying a quantifier to another one.
        let weight = match c {
            '(' => {
                if parents.len() == MAX_DEPTH || chars.peek() == Some(&'?') {
                    return Err(unsupported());
                }
                parents.push(total);
                total = 0;
                out.push_str("(?:");
                0
            }
            ')' => {
                let group = total + 1;
                total = parents.pop().ok_or_else(unsupported)?;
                out.push(')');
                group
            }
            '^' | '$' | '|' => {
                out.push(c);
                total += 1;
                0
            }
            '+' | '?' | '*' | '{' => {
                if last == 0 {
                    return Err(unsupported());
                }
                if c == '{' {
                    total += last * (repetition(&mut chars, &mut out)? - 1);
                } else {
                    out.push(c);
                }
                total += 1;
                0
            }
            ']' | '}' => return Err(unsupported()),
            '[' => class(&mut chars, &mut out)?,
            '\\' => escape(&mut chars, &mut out)?,
            '.' if !dot_all => {
                out.push_str(r"[^\r\n]");
                1
            }
            _ => {
                out.push(c);
                1
            }
        };
        total += weight;
        if total > MAX_COST {
            return Err(invalid("sh:pattern exceeds expansion limit"));
        }
        last = weight;
    }
    if !parents.is_empty() {
        return Err(unsupported());
    }
    Ok((out, total.max(1)))
}

impl Pattern {
    pub(super) fn compile(raw: &str, flags: Option<&str>, b: &Budget) -> Result<Self> {
        let source = literal(raw, MAX_SOURCE, b)?;
        let flags = flags
            .map(|s| literal(s, MAX_FLAGS, b))
            .transpose()?
            .unwrap_or_default();
        if !flags.bytes().all(|ch| matches!(ch, b'i' | b's')) {
            return Err(invalid("unsupported sh:flags, expected i or s"));
        }
        // Reserve the policy ceilings, not an unmeasured heap estimate per
        // invocation. The compiled object and lazy cache are reused.
        b.charge(PROGRAM + CACHE + 16 * source.len())?;
        let dot_all = flags.contains('s');
        let (translated, cost) = translate(&source, dot_all)?;
        b.tick(cost)?;
        let compiled = RegexBuilder::new(&translated)
            .case_insensitive(flags.contains('i'))
            .dot_matches_new_line(dot_all)
            .size_limit(PROGRAM)
            .dfa_size_limit(CACHE)
            .nest_limit(64)
            .build()
            .map_err(|_| unsupported())?;
        b.check()?;
        Ok(Self { compiled, cost })
    }

    pub(super) fn matches(&self, value: &Term, b: &Budget) -> Result<bool> {
        b.tick(1)?;
        let text = match value {
            Term::Literal(l) => l.value(),
            Term::NamedNode(iri) => iri.as_str(),
            Term::BlankNode(_) => return Ok(false),
        };
        b.tick(self.cost.saturating_mul(text.len().div_ceil(8).max(1)))?;
        let matches = self.compiled.is_match(text);
        b.check()?;
        Ok(matches)
    }
}
