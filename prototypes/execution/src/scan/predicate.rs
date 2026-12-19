//! Small, total predicates over a single bound node. Never accept arbitrary
//! arithmetic or function calls here: LIMIT can end a scan before the last
//! row, and a later row could have raised an execution error.
use super::*;

#[derive(Clone, Copy)]
enum Input<'a> {
    Column(&'a str),
    Constant(&'a Value),
}

impl<'a> Input<'a> {
    fn resolve(expr: &'a Expr, var: &str, params: &'a Params) -> Option<Self> {
        let value = match expr {
            Expr::Property(name, key) if name == var => return Some(Self::Column(key)),
            Expr::Literal(v) => v,
            Expr::Param(k) => params.get(k)?,
            _ => return None,
        };
        // Arrays require three-valued element comparisons. Maps cannot
        // originate from the scalar property schema either.
        (!value.is_array() && !value.is_object()).then_some(Self::Constant(value))
    }

    fn read<'n>(self, node: &'n Value) -> &'n Value
    where
        'a: 'n,
    {
        match self {
            Self::Column(key) => &node[key],
            Self::Constant(value) => value,
        }
    }
}

pub(super) struct Predicate<'a>(Condition<'a>);

enum Condition<'a> {
    Bool(Input<'a>),
    Null(Input<'a>, bool),
    Compare(Input<'a>, &'a str, Input<'a>),
    Not(Box<Predicate<'a>>),
    Logical(Box<Predicate<'a>>, &'a str, Box<Predicate<'a>>),
}

impl<'a> Predicate<'a> {
    pub(super) fn compile(expr: &'a Expr, start: &NodePattern, params: &'a Params) -> Option<Self> {
        let var = start.var.as_deref()?;
        let input = |e| Input::resolve(e, var, params);
        let nested = |e| Self::compile(e, start, params).map(Box::new);
        // With an explicit label the binder has proven that boolean and
        // string operands have the required scalar type (or are NULL).
        // Without one, later rows can belong to unrelated schemas.
        let typed = start.label.is_some();
        Some(Self(match expr {
            Expr::Property(..) if typed => Condition::Bool(input(expr)?),
            Expr::Unary(op, arg) => match op.as_str() {
                "IS NULL" | "IS NOT NULL" => Condition::Null(input(arg)?, op == "IS NULL"),
                "NOT" => Condition::Not(nested(arg)?),
                _ => return None,
            },
            Expr::Binary(lhs, op, rhs) => match op.as_str() {
                "AND" | "OR" | "XOR" => Condition::Logical(nested(lhs)?, op, nested(rhs)?),
                "=" | "<>" | "<" | ">" | "<=" | ">=" => {
                    Condition::Compare(input(lhs)?, op, input(rhs)?)
                }
                "CONTAINS" | "STARTS WITH" | "ENDS WITH" if typed => {
                    Condition::Compare(input(lhs)?, op, input(rhs)?)
                }
                _ => return None,
            },
            _ => return None,
        }))
    }

    // Keep unknowns until the WHERE boundary. NOT NULL and NULL OR FALSE
    // must not be folded into true or false during nested evaluation.
    pub(super) fn evaluate(&self, node: &Value, budget: &Budget) -> Result<Option<bool>> {
        budget.tick(1)?;
        Ok(match &self.0 {
            Condition::Bool(input) => input.read(node).as_bool(),
            Condition::Null(input, is_null) => Some(input.read(node).is_null() == *is_null),
            Condition::Compare(lhs, op, rhs) => {
                let (a, b) = (lhs.read(node), rhs.read(node));
                if a.is_null() || b.is_null() {
                    return Ok(None);
                }
                Some(match *op {
                    "=" => expr::compare(a, b).is_eq(),
                    "<>" => !expr::compare(a, b).is_eq(),
                    "<" => expr::compare(a, b).is_lt(),
                    ">" => expr::compare(a, b).is_gt(),
                    "<=" => expr::compare(a, b).is_le(),
                    ">=" => expr::compare(a, b).is_ge(),
                    string_op => {
                        let (Some(a), Some(b)) = (a.as_str(), b.as_str()) else {
                            return Err(Error::new("execute", "expected STRING"));
                        };
                        match string_op {
                            "CONTAINS" => a.contains(b),
                            "STARTS WITH" => a.starts_with(b),
                            "ENDS WITH" => a.ends_with(b),
                            _ => unreachable!("compiled comparison"),
                        }
                    }
                })
            }
            Condition::Not(arg) => arg.evaluate(node, budget)?.map(|b| !b),
            Condition::Logical(lhs, op, rhs) => {
                let a = lhs.evaluate(node, budget)?;
                if matches!((*op, a), ("AND", Some(false)) | ("OR", Some(true))) {
                    return Ok(a);
                }
                let b = rhs.evaluate(node, budget)?;
                match (*op, a, b) {
                    ("AND", _, Some(false)) => Some(false),
                    ("OR", _, Some(true)) => Some(true),
                    (_, None, _) | (_, _, None) => None,
                    ("XOR", _, _) => Some(a != b),
                    _ => Some(*op == "AND"),
                }
            }
        })
    }
}
