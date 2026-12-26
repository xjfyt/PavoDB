//! Offline SHACL property paths. Preserve the parsed tree for result paths,
//! even when two differently nested expressions reach the same values.
use super::*;

/// Expression returned by [Shapes::validate_with_paths]. Simple and
/// single-inverse predicates use the original [PropertyPath] representation.
#[derive(Debug, Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum ShapePath {
    Predicate(PropertyPath),
    Sequence { sequence: Vec<Self> },
    Alternative { alternative_path: Vec<Self> },
    Inverse { inverse_path: Box<Self> },
    Optional { zero_or_one_path: Box<Self> },
    Plus { one_or_more_path: Box<Self> },
    Star { zero_or_more_path: Box<Self> },
}

impl From<PropertyPath> for ShapePath {
    fn from(value: PropertyPath) -> Self {
        Self::Predicate(value)
    }
}

pub(super) trait ReportPath: Ord + From<PropertyPath> {
    fn project(path: &ShapePath) -> Result<Self>;
}

impl ReportPath for PropertyPath {
    fn project(path: &ShapePath) -> Result<Self> {
        match path {
            ShapePath::Predicate(p) => Ok(p.clone()),
            _ => Err(invalid("compound path in a simple SHACL report")),
        }
    }
}

impl ReportPath for ShapePath {
    fn project(path: &ShapePath) -> Result<Self> {
        Ok(path.clone())
    }
}

const MAX_DEPTH: usize = 16;
const FIRST: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#first>";
type Values<'a> = BTreeSet<&'a str>;

impl ShapePath {
    pub(super) fn compile<'a>(
        g: &Graph<'a>,
        term: &'a str,
        extended: bool,
        b: &Budget,
    ) -> Result<Self> {
        Self::parse(g, term, extended, &mut Vec::new(), b)
    }

    fn parse<'a>(
        g: &Graph<'a>,
        term: &'a str,
        extended: bool,
        stack: &mut Vec<&'a str>,
        b: &Budget,
    ) -> Result<Self> {
        if stack.len() >= MAX_DEPTH {
            return Err(invalid("SHACL path nesting exceeds 16 levels"));
        }
        if !stack.is_empty() {
            b.tick(1)?;
            b.charge(128 + term.len())?;
        }
        if term.starts_with('<') {
            return Ok(Self::Predicate(PropertyPath {
                predicate: term.into(),
                inverse: false,
            }));
        }
        if !term.starts_with("_:") || stack.contains(&term) {
            return Err(invalid("cyclic or invalid SHACL path expression"));
        }
        let edges = g
            .out
            .get(term)
            .ok_or_else(|| invalid("missing SHACL path expression"))?;
        stack.push(term);
        // A sequence is a list, which may have extra triples. In contrast
        // every operator below must be the sole triple on that blank node.
        let path = if extended && edges.contains_key(FIRST) {
            Self::Sequence {
                sequence: Self::members(g, term, stack, b)?,
            }
        } else {
            let (&predicate, _) = edges
                .first_key_value()
                .filter(|_| edges.len() == 1)
                .ok_or_else(|| invalid("unsupported SHACL property path"))?;
            let child = g.one(term, predicate)?;
            match short(predicate) {
                Some("inversePath") if child.starts_with('<') => {
                    if stack.len() >= MAX_DEPTH {
                        return Err(invalid("SHACL path nesting exceeds 16 levels"));
                    }
                    b.charge(child.len())?;
                    Self::Predicate(PropertyPath {
                        predicate: child.into(),
                        inverse: true,
                    })
                }
                _ if !extended => return Err(invalid("unsupported SHACL property path")),
                Some("alternativePath") => Self::Alternative {
                    alternative_path: Self::members(g, child, stack, b)?,
                },
                Some("inversePath") => Self::Inverse {
                    inverse_path: Box::new(Self::parse(g, child, true, stack, b)?),
                },
                Some("zeroOrOnePath") => Self::Optional {
                    zero_or_one_path: Box::new(Self::parse(g, child, true, stack, b)?),
                },
                Some("oneOrMorePath") => Self::Plus {
                    one_or_more_path: Box::new(Self::parse(g, child, true, stack, b)?),
                },
                Some("zeroOrMorePath") => Self::Star {
                    zero_or_more_path: Box::new(Self::parse(g, child, true, stack, b)?),
                },
                _ => return Err(invalid("unsupported SHACL property path")),
            }
        };
        stack.pop();
        Ok(path)
    }

    fn members<'a>(
        g: &Graph<'a>,
        head: &'a str,
        stack: &mut Vec<&'a str>,
        b: &Budget,
    ) -> Result<Vec<Self>> {
        let terms = g.ordered_terms(head, b)?;
        if terms.len() < 2 {
            return Err(invalid("a SHACL path list requires at least two members"));
        }
        terms
            .into_iter()
            .map(|term| Self::parse(g, term, true, stack, b))
            .collect()
    }

    // The path is included in each violation. Charge for the entire tree
    // before cloning it, including any repeated subexpression.
    pub(super) fn charge_copy(&self, b: &Budget) -> Result<()> {
        match self {
            Self::Predicate(p) => b.charge(p.predicate.len())?,
            Self::Sequence { sequence: items }
            | Self::Alternative {
                alternative_path: items,
            } => {
                b.charge(96usize.saturating_mul(items.len()))?;
                for item in items {
                    b.tick(1)?;
                    item.charge_copy(b)?;
                }
            }
            Self::Inverse { inverse_path: path }
            | Self::Optional {
                zero_or_one_path: path,
            }
            | Self::Plus {
                one_or_more_path: path,
            }
            | Self::Star {
                zero_or_more_path: path,
            } => {
                b.tick(1)?;
                b.charge(96)?;
                path.charge_copy(b)?;
            }
        }
        Ok(())
    }

    pub(super) fn values<'a>(
        &self,
        focus: &'a str,
        g: &Graph<'a>,
        b: &Budget,
    ) -> Result<Values<'a>> {
        if let Self::Predicate(p) = self {
            return step(g, [focus], p, false, b);
        }
        b.charge(96)?;
        self.apply(&BTreeSet::from([focus]), g, false, b)
    }

    fn apply<'a>(
        &self,
        seeds: &Values<'a>,
        g: &Graph<'a>,
        reverse: bool,
        b: &Budget,
    ) -> Result<Values<'a>> {
        b.tick(1)?;
        b.charge(96)?;
        let mut out = Values::new();
        if seeds.is_empty() {
            return Ok(out);
        }
        match self {
            Self::Predicate(p) => {
                b.tick(seeds.len())?;
                return step(g, seeds.iter().copied(), p, reverse, b);
            }
            Self::Inverse { inverse_path } => return inverse_path.apply(seeds, g, !reverse, b),
            Self::Sequence { sequence } => {
                // Reversing a sequence reverses both order and direction.
                let mut frontier = None;
                for i in 0..sequence.len() {
                    let i = if reverse { sequence.len() - 1 - i } else { i };
                    let previous = frontier.as_ref().unwrap_or(seeds);
                    if previous.is_empty() {
                        return Ok(out);
                    }
                    frontier = Some(sequence[i].apply(previous, g, reverse, b)?);
                }
                return frontier.ok_or_else(|| invalid("empty SHACL path sequence"));
            }
            Self::Alternative { alternative_path } => {
                for branch in alternative_path {
                    merge(&mut out, branch.apply(seeds, g, reverse, b)?, b)?;
                }
            }
            Self::Optional { zero_or_one_path } => {
                out = zero_or_one_path.apply(seeds, g, reverse, b)?;
                merge(&mut out, seeds.iter().copied(), b)?;
            }
            Self::Plus {
                one_or_more_path: path,
            }
            | Self::Star {
                zero_or_more_path: path,
            } => {
                if matches!(self, Self::Star { .. }) {
                    merge(&mut out, seeds.iter().copied(), b)?;
                }
                // A positive cycle can reach the seed on a nonempty walk.
                // Each reached value enters the next frontier at most once.
                let mut next = path.apply(seeds, g, reverse, b)?;
                loop {
                    b.tick(next.len())?;
                    next.retain(|v| !out.contains(v));
                    if next.is_empty() {
                        break;
                    }
                    merge(&mut out, next.iter().copied(), b)?;
                    next = path.apply(&next, g, reverse, b)?;
                }
            }
        }
        Ok(out)
    }
}

fn step<'a>(
    g: &Graph<'a>,
    seeds: impl IntoIterator<Item = &'a str>,
    path: &PropertyPath,
    reverse: bool,
    b: &Budget,
) -> Result<Values<'a>> {
    let mut out = Values::new();
    for seed in seeds {
        let targets = g.values(seed, &path.predicate, path.inverse ^ reverse);
        merge(&mut out, targets, b)?;
    }
    Ok(out)
}

fn merge<'a>(
    out: &mut Values<'a>,
    values: impl IntoIterator<Item = &'a str>,
    b: &Budget,
) -> Result<()> {
    for value in values {
        b.tick(1)?;
        b.charge(64)?;
        out.insert(value);
    }
    Ok(())
}
