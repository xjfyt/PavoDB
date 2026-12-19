//! Set identity uses RDF terms. Ordered pairs use typed operands.
use super::*;
use types::Operand;

#[derive(Debug, Clone, Copy)]
pub(super) enum Pair {
    Equals,
    Disjoint,
    LessThan,
    LessThanOrEquals,
}

impl Pair {
    pub(super) fn check(
        self,
        values: &BTreeSet<&str>,
        compared: Option<&BTreeSet<&str>>,
        b: &Budget,
        mut issue: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        if matches!(self, Self::LessThan | Self::LessThanOrEquals) {
            if values.is_empty() {
                return Ok(());
            }
            let Some(other) = compared else {
                return Ok(());
            };
            // Parse each term only once. Stream the Cartesian product and
            // retain one report per failed pair, including identical rows.
            let mut right = Vec::new();
            for &raw in other {
                right.push(Operand::parse(raw, b)?);
            }
            for &raw in values {
                let left = Operand::parse(raw, b)?;
                for rhs in &right {
                    let ordered = left.compare(rhs, b)?.is_some_and(|order| {
                        order.is_lt() || (matches!(self, Self::LessThanOrEquals) && order.is_eq())
                    });
                    if !ordered {
                        issue(raw)?;
                    }
                }
            }
            return Ok(());
        }
        for &value in values {
            b.tick(1)?;
            let present = compared.is_some_and(|set| set.contains(value));
            if present == matches!(self, Self::Disjoint) {
                issue(value)?;
            }
        }
        if matches!(self, Self::Equals)
            && let Some(other) = compared
        {
            for &value in other {
                b.tick(1)?;
                if !values.contains(value) {
                    issue(value)?;
                }
            }
        }
        Ok(())
    }
}
