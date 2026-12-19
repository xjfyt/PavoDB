use super::{Binder, Scope, invalid};
use pavodb_contracts::{Expr, Result, Schema, Value};

/// Dynamic values are checked by the executor or the graph mutation boundary.
/// Null represents a known null, not a missing parameter or identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Dynamic,
    Null,
    Int,
    Double,
    Bool,
    String,
    Map,
    List,
    Node(Option<String>),
    Edge(Option<String>),
    Path,
}

impl Kind {
    fn value(value: &Value) -> Result<Self> {
        Ok(match value {
            Value::Null => Self::Null,
            Value::Bool(_) => Self::Bool,
            Value::Number(n) if n.is_i64() => Self::Int,
            Value::Number(n) if n.is_f64() => Self::Double,
            Value::Number(_) => return Err(invalid("integer outside INT64 range")),
            Value::String(_) => Self::String,
            Value::Array(_) => Self::List,
            Value::Object(_) => Self::Map,
        })
    }

    pub(super) fn field(schema: &Schema, key: &str) -> Result<Self> {
        let field = schema
            .fields
            .iter()
            .find(|f| f.name == key)
            .ok_or_else(|| invalid(format!("unknown property {}.{key}", schema.name)))?;
        match field.ty.as_str() {
            "INT64" => Ok(Self::Int),
            "DOUBLE" => Ok(Self::Double),
            "STRING" => Ok(Self::String),
            "BOOLEAN" => Ok(Self::Bool),
            _ => Err(invalid(format!("unrecognized type {}", field.ty))),
        }
    }

    pub(super) fn expect(&self, expected: &Self, at: &str) -> Result<()> {
        if self == expected
            || matches!(self, Self::Dynamic | Self::Null)
            || (*self == Self::Int && *expected == Self::Double)
        {
            return Ok(());
        }
        Err(invalid(format!("{at} expects {expected:?}, got {self:?}")))
    }

    fn binary(&self, op: &str, right: &Self) -> Result<Self> {
        match op {
            "=" | "<>" | "<" | ">" | "<=" | ">=" => Ok(Self::Bool),
            "IN" => {
                right.expect(&Self::List, op)?;
                Ok(Self::Bool)
            }
            "AND" | "OR" | "XOR" => {
                self.expect(&Self::Bool, op)?;
                right.expect(&Self::Bool, op)?;
                Ok(Self::Bool)
            }
            "CONTAINS" | "STARTS WITH" | "ENDS WITH" => {
                self.expect(&Self::String, op)?;
                right.expect(&Self::String, op)?;
                Ok(Self::Bool)
            }
            "+" if *self == Self::String || *right == Self::String => {
                self.expect(&Self::String, op)?;
                right.expect(&Self::String, op)?;
                Ok(Self::String)
            }
            "+" | "-" | "*" | "/" | "%" => {
                self.expect(&Self::Double, op)?;
                right.expect(&Self::Double, op)?;
                Ok(match (self, right) {
                    (Self::Double, _) | (_, Self::Double) => Self::Double,
                    (Self::Int, Self::Int) if op != "/" => Self::Int,
                    _ => Self::Dynamic,
                })
            }
            _ => Err(invalid(format!("unknown operator {op}"))),
        }
    }
}

impl Binder<'_> {
    pub(super) fn parameter(&self, key: &str) -> Result<&Value> {
        self.params
            .get(key)
            .ok_or_else(|| invalid(format!("missing parameter ${key}")))
    }

    pub(super) fn infer(&self, scope: &Scope, expr: &Expr, allow_aggregate: bool) -> Result<Kind> {
        let variable = |name: &str| {
            scope
                .get(name)
                .cloned()
                .ok_or_else(|| invalid(format!("unknown variable {name}")))
        };
        match expr {
            Expr::Var(name) => variable(name),
            Expr::Property(name, key) => match variable(name)? {
                Kind::Node(Some(label)) | Kind::Edge(Some(label)) => {
                    Kind::field(self.table(&label)?, key)
                }
                Kind::Node(None) | Kind::Edge(None) | Kind::Map | Kind::Dynamic | Kind::Null => {
                    Ok(Kind::Dynamic)
                }
                _ => Err(invalid(format!("cannot read a property from {name}"))),
            },
            Expr::Literal(value) => Kind::value(value),
            Expr::Param(key) => Kind::value(self.parameter(key)?),
            Expr::Star => Err(invalid("* requires a projection or count(*)")),
            Expr::List(values) => {
                for x in values {
                    self.infer(scope, x, false)?;
                }
                Ok(Kind::List)
            }
            Expr::Binary(a, op, b) => self
                .infer(scope, a, false)?
                .binary(op, &self.infer(scope, b, false)?),
            Expr::Unary(op, value) => {
                let kind = self.infer(scope, value, false)?;
                match op.as_str() {
                    "IS NULL" | "IS NOT NULL" => Ok(Kind::Bool),
                    "NOT" => {
                        kind.expect(&Kind::Bool, op)?;
                        Ok(Kind::Bool)
                    }
                    "+" | "-" => {
                        kind.expect(&Kind::Double, op)?;
                        Ok(kind)
                    }
                    _ => Err(invalid(format!("unknown unary operator {op}"))),
                }
            }
            Expr::Call(name, args) => {
                self.function(scope, &name.to_ascii_lowercase(), args, allow_aggregate)
            }
        }
    }

    fn function(
        &self,
        scope: &Scope,
        name: &str,
        args: &[Expr],
        allow_aggregate: bool,
    ) -> Result<Kind> {
        if name == "coalesce" && !args.is_empty() {
            for arg in args {
                self.infer(scope, arg, false)?;
            }
            return Ok(Kind::Dynamic);
        }
        let [arg] = args else {
            return Err(invalid(format!("expected one argument for {name}")));
        };
        if matches!(name, "count" | "sum" | "min" | "max" | "avg" | "collect") && !allow_aggregate {
            return Err(invalid("aggregate must be a top-level projection"));
        }
        if name == "count" && matches!(arg, Expr::Star) {
            return Ok(Kind::Int);
        }
        let ty = self.infer(scope, arg, false)?;
        let entity = matches!(
            ty,
            Kind::Node(_) | Kind::Edge(_) | Kind::Null | Kind::Dynamic
        );
        match name {
            "sum" | "avg" => {
                ty.expect(&Kind::Double, name)?;
                Ok(if name == "avg" { Kind::Double } else { ty })
            }
            "min" | "max" => Ok(ty),
            "count" => Ok(Kind::Int),
            "collect" => Ok(Kind::List),
            "tostring" => Ok(Kind::String),
            "lower" | "upper" => {
                ty.expect(&Kind::String, name)?;
                Ok(Kind::String)
            }
            "nodes" | "relationships" => {
                ty.expect(&Kind::Path, name)?;
                Ok(Kind::List)
            }
            "length" | "size"
                if matches!(
                    ty,
                    Kind::Path | Kind::List | Kind::String | Kind::Null | Kind::Dynamic
                ) =>
            {
                Ok(Kind::Int)
            }
            "id" if entity => Ok(Kind::Int),
            "label" | "type" if entity => Ok(Kind::String),
            "labels" if entity => Ok(Kind::List),
            "properties" if entity => Ok(Kind::Map),
            _ => Err(invalid(format!(
                "unknown function or invalid argument for {name}"
            ))),
        }
    }
}
