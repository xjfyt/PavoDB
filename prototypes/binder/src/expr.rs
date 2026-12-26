use super::{Binder, Scope, invalid};
use pavodb_contracts::{Expr, Result, Schema, Value};
#[cfg(feature = "temporal")]
use pavodb_contracts::{TEMPORAL_TAG, TemporalClock, TemporalKind};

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
    #[cfg(feature = "temporal")]
    Temporal(TemporalKind),
    // One level of entity provenance, never inferred from a JSON value.
    List(Option<Box<Kind>>),
    Node(Option<String>),
    Edge(Option<String>),
    Path,
}

impl Kind {
    pub(super) fn entity_list(self) -> Self {
        match self {
            Self::Node(_) | Self::Edge(_) | Self::Path => Self::List(Some(Box::new(self))),
            _ => Self::List(None),
        }
    }

    pub(super) fn element(self) -> Self {
        match self {
            Self::List(Some(entity)) => *entity,
            _ => Self::Dynamic,
        }
    }

    pub(super) fn is_reference(&self) -> bool {
        matches!(self, Self::Node(_) | Self::Edge(_) | Self::Path)
    }

    // Preserve known entities through nullable expressions and lists. A
    // dynamic value can be an arbitrary user map and poisons provenance.
    fn common(self, other: Self) -> Self {
        match (&self, &other) {
            (Self::Null, _) => other,
            (_, Self::Null) => self,
            _ if self == other => self,
            (Self::Node(_), Self::Node(_)) => Self::Node(None),
            (Self::Edge(_), Self::Edge(_)) => Self::Edge(None),
            (Self::List(_), Self::List(_)) => self.element().common(other.element()).entity_list(),
            _ => Self::Dynamic,
        }
    }

    pub(super) fn value(value: &Value) -> Result<Self> {
        Ok(match value {
            Value::Null => Self::Null,
            Value::Bool(_) => Self::Bool,
            Value::Number(n) if n.is_i64() => Self::Int,
            Value::Number(n) if n.is_f64() => Self::Double,
            Value::Number(_) => return Err(invalid("integer outside INT64 range")),
            Value::String(_) => Self::String,
            Value::Array(_) => Self::List(None),
            #[cfg(feature = "temporal")]
            Value::Object(map) if map.contains_key(TEMPORAL_TAG) => Self::Temporal(
                map[TEMPORAL_TAG]
                    .as_str()
                    .and_then(TemporalKind::from_name)
                    .ok_or_else(|| invalid("invalid temporal kind"))?,
            ),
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
            || matches!((self, expected), (Self::List(_), Self::List(None)))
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
                right.expect(&Self::List(None), op)?;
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
            "+" if matches!(self, Self::List(_)) || matches!(right, Self::List(_)) => {
                let item = |v: &Self| match v {
                    Self::List(_) => v.clone().element(),
                    _ => v.clone(),
                };
                Ok(item(self).common(item(right)).entity_list())
            }
            "+" if *self == Self::String || *right == Self::String => {
                self.expect(&Self::String, op)?;
                right.expect(&Self::String, op)?;
                Ok(Self::String)
            }
            "+" | "-" | "*" | "/" | "%" | "^" => {
                self.expect(&Self::Double, op)?;
                right.expect(&Self::Double, op)?;
                Ok(match (self, right) {
                    _ if op == "^" => Self::Double,
                    (Self::Double, _) | (_, Self::Double) => Self::Double,
                    (Self::Int, Self::Int) if op != "/" => Self::Int,
                    _ => Self::Dynamic,
                })
            }
            _ => Err(invalid(format!("unknown operator {op}"))),
        }
    }
}

// Containers retain dynamic element types. Check their numeric domain
// before evaluation so an out-of-range unsigned integer can never be
// implicitly treated as a rounded DOUBLE in comparisons or DISTINCT.
fn check_container(value: &Value, depth: usize, budget: &pavodb_contracts::Budget) -> Result<()> {
    if depth > 128 {
        return Err(invalid("input value exceeds maximum depth"));
    }
    match value {
        Value::Array(items) => {
            budget.tick(items.len())?;
            items
                .iter()
                .try_for_each(|v| check_container(v, depth + 1, budget))
        }
        Value::Object(map) => {
            budget.tick(map.len())?;
            map.values()
                .try_for_each(|v| check_container(v, depth + 1, budget))
        }
        Value::Number(_) => Kind::value(value).map(drop),
        _ => Ok(()),
    }
}

impl Binder<'_> {
    pub(super) fn parameter(&self, key: &str) -> Result<&Value> {
        let (name, value) = self
            .params
            .get_key_value(key)
            .ok_or_else(|| invalid(format!("missing parameter ${key}")))?;
        if (value.is_array() || value.is_object()) && !self.checked.borrow().contains(key) {
            check_container(value, 0, self.budget)?;
            self.checked.borrow_mut().insert(name);
        }
        Ok(value)
    }

    fn list_item(&self, scope: &Scope, values: &[Expr]) -> Result<Kind> {
        let mut element = Kind::Null;
        for x in values {
            element = element.common(self.infer(scope, x, false)?);
        }
        Ok(element)
    }

    fn iteration_scope(&self, scope: &Scope, input: &Expr, var: &str) -> Result<(Scope, Kind)> {
        let item = if let Expr::List(values) = input {
            self.list_item(scope, values)?
        } else {
            let items = self.infer(scope, input, false)?;
            items.expect(&Kind::List(None), "iteration input")?;
            items.element()
        };
        let mut local = scope.clone();
        local.insert(var.to_owned(), item.clone());
        Ok((local, item))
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
                #[cfg(feature = "temporal")]
                Kind::Temporal(_) => Ok(Kind::Dynamic),
                Kind::Node(Some(label)) | Kind::Edge(Some(label)) => {
                    Kind::field(self.table(&label)?, key)
                }
                Kind::Node(None) | Kind::Edge(None) | Kind::Map | Kind::Dynamic | Kind::Null => {
                    Ok(Kind::Dynamic)
                }
                _ => Err(invalid(format!("cannot read a property from {name}"))),
            },
            Expr::Literal(value) => {
                #[cfg(feature = "temporal")]
                super::external(value, 0)?;
                if value.is_array() || value.is_object() {
                    check_container(value, 0, self.budget)?;
                }
                Kind::value(value)
            }
            Expr::Param(key) => Kind::value(self.parameter(key)?),
            Expr::Star => Err(invalid("* requires a projection or count(*)")),
            Expr::Distinct(_) => Err(invalid("DISTINCT requires an aggregate argument")),
            Expr::List(values) => Ok(self.list_item(scope, values)?.entity_list()),
            Expr::Map(fields) => {
                #[cfg(feature = "temporal")]
                if fields.iter().any(|(key, _)| key == TEMPORAL_TAG) {
                    return Err(invalid("reserved temporal marker in map"));
                }
                for (_, value) in fields {
                    self.infer(scope, value, false)?;
                }
                Ok(Kind::Map)
            }
            Expr::Index(expr, key) => {
                let input = self.infer(scope, expr, false)?;
                let key = self.infer(scope, key, false)?;
                match input {
                    #[cfg(feature = "temporal")]
                    Kind::Temporal(_) => {
                        key.expect(&Kind::String, "temporal component")?;
                        Ok(Kind::Dynamic)
                    }
                    Kind::List(_) => {
                        key.expect(&Kind::Int, "list index")?;
                        Ok(input.element())
                    }
                    Kind::Map | Kind::Node(_) | Kind::Edge(_) => {
                        key.expect(&Kind::String, "property key")?;
                        Ok(Kind::Dynamic)
                    }
                    Kind::Null | Kind::Dynamic => Ok(Kind::Dynamic),
                    _ => Err(invalid("expected a list, map or entity before index")),
                }
            }
            Expr::Slice(slice) => {
                let input = self.infer(scope, &slice.list, false)?;
                input.expect(&Kind::List(None), "slice")?;
                for bound in slice.start.iter().chain(&slice.end) {
                    self.infer(scope, bound, false)?
                        .expect(&Kind::Int, "slice bound")?;
                }
                Ok(input)
            }
            Expr::Quantified(q) => {
                let (local, _) = self.iteration_scope(scope, &q.input, &q.var)?;
                self.infer(&local, &q.predicate, false)?
                    .expect(&Kind::Bool, "quantifier predicate")?;
                Ok(Kind::Bool)
            }
            Expr::Subquery(query) => self.subquery(scope, query),
            Expr::Comprehension(c) => {
                let (local, item) = self.iteration_scope(scope, &c.input, &c.var)?;
                if let Some(filter) = &c.filter {
                    self.infer(&local, filter, false)?
                        .expect(&Kind::Bool, "list filter")?;
                }
                Ok(match &c.projection {
                    Some(expr) => self.infer(&local, expr, false)?,
                    None => item,
                }
                .entity_list())
            }
            Expr::Case(case) => {
                if case.branches.is_empty() {
                    return Err(invalid("CASE requires at least one WHEN"));
                }
                if let Some(subject) = &case.subject {
                    self.infer(scope, subject, false)?;
                }
                for (when, _) in &case.branches {
                    let condition = self.infer(scope, when, false)?;
                    if case.subject.is_none() {
                        condition.expect(&Kind::Bool, "CASE WHEN")?;
                    }
                }
                // Bind every result, including unreachable branches. Mixed types
                // need runtime checks because CASE does not coerce its result.
                let mut output = Kind::Null;
                for result in case
                    .branches
                    .iter()
                    .map(|(_, then)| then)
                    .chain(&case.fallback)
                {
                    let kind = self.infer(scope, result, false)?;
                    output = output.common(kind);
                }
                Ok(output)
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
            let mut output = Kind::Null;
            for arg in args {
                output = output.common(self.infer(scope, arg, false)?);
            }
            return Ok(
                if output.is_reference() || matches!(output, Kind::List(Some(_))) {
                    output
                } else {
                    Kind::Dynamic
                },
            );
        }
        use Kind::*;
        #[cfg(feature = "temporal")]
        if let Some((kind, _)) = TemporalClock::function(name, args.len()) {
            match args {
                [] => {}
                [zone] => self.infer(scope, zone, false)?.expect(&String, name)?,
                _ => return Err(invalid("clock expects at most one time zone")),
            }
            return Ok(Temporal(kind));
        }
        #[cfg(feature = "temporal")]
        if matches!(
            name,
            "duration.between" | "duration.inmonths" | "duration.indays" | "duration.inseconds"
        ) {
            if args.len() != 2 {
                return Err(invalid("duration difference requires two temporal values"));
            }
            for arg in args {
                let ty = self.infer(scope, arg, false)?;
                if !matches!(ty, Temporal(_) | Null | Dynamic)
                    || ty == Temporal(TemporalKind::Duration)
                {
                    return Err(invalid("expected a date or time"));
                }
            }
            return Ok(Temporal(TemporalKind::Duration));
        }
        #[cfg(feature = "temporal")]
        if let Some(kind) = name
            .strip_suffix(".truncate")
            .and_then(TemporalKind::from_name)
            .filter(|k| *k != TemporalKind::Duration)
        {
            let [unit, source, fields @ ..] = args else {
                return Err(invalid(
                    "expected truncation unit, temporal value and optional fields",
                ));
            };
            self.infer(scope, unit, false)?.expect(&String, name)?;
            if !matches!(
                self.infer(scope, source, false)?,
                Temporal(_) | Null | Dynamic
            ) {
                return Err(invalid("expected temporal value"));
            }
            match fields {
                [] => {}
                [fields] => self.infer(scope, fields, false)?.expect(&Map, name)?,
                _ => return Err(invalid("too many truncation arguments")),
            }
            return Ok(Temporal(kind));
        }
        let signature: Option<(&[Kind], Kind)> = match name {
            "rand" => Some((&[], Double)),
            #[cfg(feature = "temporal")]
            "timestamp" => Some((&[], Int)),
            #[cfg(feature = "temporal")]
            "datetime.fromepoch" => Some((&[Int, Int], Temporal(TemporalKind::DateTime))),
            #[cfg(feature = "temporal")]
            "datetime.fromepochmillis" => Some((&[Int], Temporal(TemporalKind::DateTime))),
            "substring" if args.len() == 3 => Some((&[String, Int, Int], String)),
            "left" | "right" | "substring" => Some((&[String, Int], String)),
            "split" | "string_split" => Some((&[String, String], List(None))),
            "substr" => Some((&[String, Int, Int], String)),
            "list_extract" => {
                let [items, index] = args else {
                    return Err(invalid("incorrect argument count for list_extract"));
                };
                let list = self.infer(scope, items, false)?;
                list.expect(&List(None), name)?;
                self.infer(scope, index, false)?.expect(&Int, name)?;
                return Ok(list.element());
            }
            "round" if args.len() == 2 => Some((&[Double, Int], Double)),
            "replace" => Some((&[String, String, String], String)),
            "range" if args.len() == 3 => Some((&[Int, Int, Int], List(None))),
            "range" => Some((&[Int, Int], List(None))),
            _ => None,
        };
        if let Some((inputs, output)) = signature {
            if inputs.len() != args.len() {
                return Err(invalid(format!("incorrect argument count for {name}")));
            }
            for (arg, expected) in args.iter().zip(inputs) {
                self.infer(scope, arg, false)?.expect(expected, name)?;
            }
            return Ok(output);
        }
        let [arg] = args else {
            return Err(invalid(format!("expected one argument for {name}")));
        };
        let aggregate = super::aggregate::function(name);
        if aggregate && !allow_aggregate {
            return Err(invalid("aggregate is not allowed in this expression"));
        }
        if name == "count" && matches!(arg, Expr::Star) {
            return Ok(Kind::Int);
        }
        let arg = match arg {
            Expr::Distinct(inner) if aggregate => inner.as_ref(),
            _ => arg,
        };
        let ty = self.infer(scope, arg, false)?;
        #[cfg(feature = "temporal")]
        if let Some(kind) = TemporalKind::from_name(name) {
            if !matches!(ty, Map | String | Temporal(_) | Null | Dynamic) {
                return Err(invalid(
                    "expected temporal fields, ISO text or a temporal value",
                ));
            }
            return Ok(Temporal(kind));
        }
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
            "collect" => Ok(ty.entity_list()),
            "tostring" => Ok(Kind::String),
            "tointeger" if matches!(ty, Int | Double | Bool | String | Null | Dynamic) => Ok(Int),
            "tofloat" if matches!(ty, Int | Double | String | Null | Dynamic) => Ok(Double),
            "toboolean" if matches!(ty, Bool | Int | String | Null | Dynamic) => Ok(Bool),
            "abs" | "sign" | "sqrt" | "ceil" | "floor" | "round" => {
                ty.expect(&Double, name)?;
                Ok(match name {
                    "abs" => ty,
                    "sign" => Int,
                    _ => Double,
                })
            }
            "head" | "last" | "tail" | "list_reverse" => {
                ty.expect(&List(None), name)?;
                Ok(if matches!(name, "head" | "last") {
                    ty.element()
                } else if matches!(ty, List(Some(_))) {
                    ty
                } else {
                    List(None)
                })
            }
            "reverse" if matches!(ty, String | List(_) | Null | Dynamic) => Ok(ty),
            "isempty" if matches!(ty, String | List(_) | Map | Null | Dynamic) => Ok(Bool),
            "keys" if entity || ty == Map => Ok(List(None)),
            "lower" | "upper" | "tolower" | "toupper" | "trim" | "ltrim" | "rtrim" => {
                ty.expect(&Kind::String, name)?;
                Ok(Kind::String)
            }
            "nodes" | "relationships" => {
                ty.expect(&Kind::Path, name)?;
                Ok(match (ty, name) {
                    (Path, "nodes") => Node(None).entity_list(),
                    (Path, _) => Edge(None).entity_list(),
                    _ => List(None),
                })
            }
            "length" | "size"
                if matches!(
                    ty,
                    Kind::Path | Kind::List(_) | Kind::String | Kind::Null | Kind::Dynamic
                ) =>
            {
                Ok(Kind::Int)
            }
            "id" if entity => Ok(Kind::Int),
            "label" | "type" if entity => Ok(Kind::String),
            "labels" if entity => Ok(Kind::List(None)),
            "properties" if entity || ty == Map => Ok(Kind::Map),
            _ => Err(invalid(format!(
                "unknown function or invalid argument for {name}"
            ))),
        }
    }
}
