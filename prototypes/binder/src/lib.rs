//! Validate against the same catalog snapshot and parameter set used for execution.
//! No data is read or written by this pass.

mod aggregate;
mod expr;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use expr::Kind;
use pavodb_contracts::*;

type Scope = BTreeMap<String, Kind>;

#[derive(Clone, Copy)]
struct Binder<'a> {
    graph: &'a Graph,
    params: &'a Params,
    checked: &'a RefCell<BTreeSet<&'a str>>,
    budget: &'a Budget,
    subqueries: bool,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new("bind", message)
}

// Inputs are ordinary JSON. Internal temporal tags must always be produced
// by a checked constructor, even inside lists or nested maps.
#[cfg(feature = "temporal")]
fn external(value: &Value, depth: usize) -> Result<()> {
    if depth > 128 {
        return Err(invalid("input value exceeds maximum depth"));
    }
    match value {
        Value::Object(map) if map.contains_key(TEMPORAL_TAG) => {
            Err(invalid("reserved temporal marker in external value"))
        }
        Value::Object(map) => map.values().try_for_each(|v| external(v, depth + 1)),
        Value::Array(items) => items.iter().try_for_each(|v| external(v, depth + 1)),
        _ => Ok(()),
    }
}

/// Validate the entire statement even if a preceding operator may produce no rows.
pub fn bind(stmt: &Statement, graph: &Graph, params: &Params) -> Result<()> {
    plan(stmt, graph, params).map(drop)
}

/// Expand wildcards from the bound scope even if no rows reach the projection.
/// Annotate updates with in-scope entity and path names. Split compound
/// aggregates before binding. Other statements reuse the parsed syntax.
pub fn plan<'a>(
    stmt: &'a Statement,
    graph: &Graph,
    params: &Params,
) -> Result<std::borrow::Cow<'a, Statement>> {
    plan_with_budget(stmt, graph, params, &Budget::default())
}

/// Validate a used list or map once per statement, including repeated
/// references across nested scopes. Scalar parameters need no extra walk.
pub fn plan_with_budget<'a>(
    stmt: &'a Statement,
    graph: &Graph,
    params: &Params,
    budget: &Budget,
) -> Result<std::borrow::Cow<'a, Statement>> {
    use std::borrow::Cow;
    budget.check()?;
    #[cfg(feature = "temporal")]
    params.values().try_for_each(|v| external(v, 0))?;
    let binder = Binder {
        graph,
        params,
        checked: &RefCell::default(),
        budget,
        subqueries: false,
    };
    let mut expanded = Cow::Borrowed(stmt);
    match stmt {
        Statement::CreateTable {
            schema,
            if_not_exists,
        } => graph.check_schema(schema, *if_not_exists),
        Statement::Call { name, args } => binder.procedure(name, args),
        Statement::Query(clauses) => binder.query(clauses, &mut expanded).map(drop),
    }?;
    Ok(expanded)
}

/// Column constraints shared across branches, including columns whose type
/// cannot be resolved until UNWIND or another dynamic expression produces a row.
pub struct UnionTypes {
    slots: Vec<Kind>,
    // JSON object encoding erases the difference between an entity and a
    // map. A branch may use entity encoding only for its own typed columns.
    references: Vec<Vec<bool>>,
}

impl UnionTypes {
    pub fn check_row(&mut self, branch: usize, values: &[Value]) -> Result<()> {
        let references = self
            .references
            .get(branch)
            .ok_or_else(|| invalid("unknown UNION branch"))?;
        if values.len() != self.slots.len() {
            return Err(invalid("unexpected UNION result width"));
        }
        for (index, (slot, value)) in self.slots.iter_mut().zip(values).enumerate() {
            let actual = Kind::value(value)?;
            // Entities and paths are returned as JSON objects. Never infer
            // entity identity by inspecting a user map's property names.
            if references[index] && actual == Kind::Map {
                continue;
            }
            Self::merge(index, slot, actual, "execute")?;
        }
        Ok(())
    }

    fn merge(index: usize, slot: &mut Kind, ty: Kind, stage: &str) -> Result<()> {
        if matches!(ty, Kind::Null | Kind::Dynamic) {
            return Ok(());
        }
        if matches!(slot, Kind::Null | Kind::Dynamic) {
            *slot = ty;
            return Ok(());
        } else if std::mem::discriminant(slot) != std::mem::discriminant(&ty) {
            return Err(Error::new(
                stage,
                format!(
                    "incompatible types in UNION column {}: {slot:?} and {ty:?}",
                    index + 1
                ),
            ));
        }
        #[cfg(feature = "temporal")]
        if let (Kind::Temporal(a), Kind::Temporal(b)) = (&*slot, &ty)
            && a != b
        {
            return Err(Error::new(stage, "incompatible temporal types in UNION"));
        }
        Ok(())
    }
}

/// Bind every branch before execution and compare types by position, not
/// alias. The first branch supplies names, even when it produces no rows.
pub fn union_plans<'a>(
    branches: &'a [Statement],
    graph: &Graph,
    params: &Params,
    budget: &Budget,
) -> Result<(Vec<std::borrow::Cow<'a, Statement>>, UnionTypes)> {
    #[cfg(feature = "temporal")]
    params.values().try_for_each(|v| external(v, 0))?;
    let binder = Binder {
        graph,
        params,
        checked: &RefCell::default(),
        budget,
        subqueries: false,
    };
    let mut types = Vec::new();
    let mut plans = Vec::new();
    let mut references = Vec::new();
    for (index, branch) in branches.iter().enumerate() {
        budget.tick(1)?;
        let Statement::Query(clauses) = branch else {
            return Err(Error::new("unsupported", "UNION requires query branches"));
        };
        if branch.is_write() {
            return Err(Error::new("unsupported", "updating UNION branches"));
        }
        let mut plan = std::borrow::Cow::Borrowed(branch);
        let mut projected = binder.query(clauses, &mut plan)?;
        let Statement::Query(bound) = plan.as_ref() else {
            unreachable!()
        };
        let Some(Clause::Return(projection)) = bound.last() else {
            return Err(invalid("UNION requires RETURN in each branch"));
        };
        if index == 0 {
            types.resize(projection.items.len(), Kind::Dynamic);
        } else if types.len() != projection.items.len() {
            return Err(invalid(format!(
                "UNION branch {} has a different column count",
                index + 1
            )));
        }
        let mut typed = Vec::with_capacity(types.len());
        for (position, (slot, (_, name))) in types.iter_mut().zip(&projection.items).enumerate() {
            let ty = projected
                .remove(name)
                .ok_or_else(|| invalid("missing UNION column"))?;
            typed.push(ty.is_reference());
            UnionTypes::merge(position, slot, ty, "bind")?;
        }
        references.push(typed);
        plans.push(plan);
    }
    Ok((
        plans,
        UnionTypes {
            slots: types,
            references,
        },
    ))
}

impl Binder<'_> {
    fn table(&self, name: &str) -> Result<&Schema> {
        self.graph
            .tables
            .get(name)
            .ok_or_else(|| invalid(format!("unknown table {name}")))
    }

    fn procedure(&self, name: &str, args: &[Expr]) -> Result<()> {
        let connections = match name.to_ascii_lowercase().as_str() {
            "show_tables" if args.is_empty() => return Ok(()),
            "show_tables" => return Err(invalid("show_tables expects no arguments")),
            "table_info" | "show_constraints" => false,
            "show_connection" => true,
            _ => return Err(invalid(format!("unknown procedure {name}"))),
        };
        let [table] = args else {
            return Err(invalid(format!("{name} expects one table name")));
        };
        let value = match table {
            Expr::Literal(value) => value,
            Expr::Param(key) => self.parameter(key)?,
            _ => {
                return Err(invalid(
                    "expected a literal or parameter for the table name",
                ));
            }
        };
        let schema = self.table(
            value
                .as_str()
                .ok_or_else(|| invalid("expected a table name"))?,
        )?;
        if connections && schema.is_node() {
            return Err(invalid("show_connection expects a relationship table"));
        }
        Ok(())
    }

    fn query(
        &self,
        clauses: &[Clause],
        expanded: &mut std::borrow::Cow<Statement>,
    ) -> Result<Scope> {
        use std::borrow::Cow;
        let Some(lowered) = aggregate::lower(clauses)? else {
            return self.bind_query(clauses, expanded);
        };
        let statement = Statement::Query(lowered);
        let Statement::Query(clauses) = &statement else {
            unreachable!()
        };
        let mut bound = Cow::Borrowed(&statement);
        let scope = self.bind_query(clauses, &mut bound)?;
        *expanded = Cow::Owned(match bound {
            Cow::Borrowed(_) => statement,
            Cow::Owned(plan) => plan,
        });
        Ok(scope)
    }

    fn bind_query(
        &self,
        clauses: &[Clause],
        expanded: &mut std::borrow::Cow<Statement>,
    ) -> Result<Scope> {
        let mut scope = Scope::new();
        let read = Self {
            subqueries: !expanded.is_write(),
            ..*self
        };
        let mut reference_bytes = 8 * 1024 * 1024;
        for (i, clause) in clauses.iter().enumerate() {
            if let Clause::With(p) | Clause::Return(p) = clause
                && p.items.iter().any(|(e, _)| matches!(e, Expr::Star))
            {
                let Statement::Query(plan) = expanded.to_mut() else {
                    unreachable!()
                };
                let (Clause::With(proj) | Clause::Return(proj)) = &mut plan[i] else {
                    unreachable!()
                };
                for (expr, name) in std::mem::take(&mut proj.items) {
                    if matches!(expr, Expr::Star) {
                        proj.items
                            .extend(scope.keys().map(|k| (Expr::Var(k.clone()), k.clone())));
                    } else {
                        proj.items.push((expr, name));
                    }
                }
            }
            match clause {
                Clause::Match {
                    patterns,
                    filter,
                    optional,
                } => {
                    // A label on an outer node restricts this optional branch
                    // only. Failed matches keep the original node, which can
                    // belong to a different table. Restore just those names.
                    let mut restore = Vec::new();
                    if *optional {
                        for pattern in patterns {
                            for node in std::iter::once(&pattern.start)
                                .chain(pattern.hops.iter().map(|(_, n)| n))
                            {
                                if node.label.is_some()
                                    && let Some(var) = &node.var
                                    && matches!(scope.get(var), Some(Kind::Node(None)))
                                {
                                    restore.push(var);
                                }
                            }
                        }
                    }
                    for p in patterns {
                        self.pattern(&mut scope, p, false)?;
                    }
                    read.predicate(&scope, filter.as_ref())?;
                    for var in restore {
                        scope.insert(var.clone(), Kind::Node(None));
                    }
                }
                Clause::Create(patterns) => {
                    for p in patterns {
                        self.pattern(&mut scope, p, true)?;
                    }
                }
                Clause::Merge(merge) => {
                    self.pattern(&mut scope, &merge.pattern, true)?;
                    if !merge.on_create.is_empty() || !merge.on_match.is_empty() {
                        self.assignments(&scope, &merge.on_create)?;
                        self.assignments(&scope, &merge.on_match)?;
                        let Statement::Query(plan) = expanded.to_mut() else {
                            unreachable!()
                        };
                        let Clause::Merge(bound) = &mut plan[i] else {
                            unreachable!()
                        };
                        bound.references = references(&scope, &mut reference_bytes)?;
                    }
                }
                Clause::Set { assignments, .. } => {
                    self.assignments(&scope, assignments)?;
                    let Statement::Query(plan) = expanded.to_mut() else {
                        unreachable!()
                    };
                    let Clause::Set {
                        references: names, ..
                    } = &mut plan[i]
                    else {
                        unreachable!()
                    };
                    *names = references(&scope, &mut reference_bytes)?;
                }
                Clause::Delete { vars, .. } => {
                    for name in vars {
                        if !matches!(scope.get(name), Some(Kind::Node(_) | Kind::Edge(_))) {
                            return Err(invalid(format!(
                                "DELETE expects a node or relationship variable, got {name}"
                            )));
                        }
                    }
                }
                Clause::Unwind { expr, var } => {
                    let list = self.infer(&scope, expr, false)?;
                    list.expect(&Kind::List(None), "UNWIND")?;
                    declare(&mut scope, var, list.element())?;
                }
                Clause::With(projection) => scope = read.project(&scope, projection)?,
                Clause::Return(projection) => {
                    if i + 1 != clauses.len() {
                        return Err(invalid("RETURN must be the last clause"));
                    }
                    return read.project(&scope, projection);
                }
            }
        }
        match clauses.last() {
            Some(Clause::Match { .. } | Clause::With(_) | Clause::Unwind { .. }) | None => {
                Err(invalid("query must end with RETURN or an update"))
            }
            _ => Ok(Scope::new()),
        }
    }

    fn assignments(&self, scope: &Scope, assignments: &[Assignment]) -> Result<()> {
        for Assignment { var, change } in assignments {
            let Some(Kind::Node(label) | Kind::Edge(label)) = scope.get(var) else {
                return Err(invalid(format!("expected node or relationship for {var}")));
            };
            let schema = label.as_deref().map(|name| self.table(name)).transpose()?;
            let check = |key: &str, kind: Kind| -> Result<()> {
                if key.starts_with('_') {
                    return Err(invalid(format!("reserved property {key}")));
                }
                if let Some(schema) = schema {
                    if schema.primary_key.as_deref() == Some(key) {
                        return Err(Error::new("constraint", "primary keys are immutable"));
                    }
                    kind.expect(&Kind::field(schema, key)?, key)?;
                }
                Ok(())
            };
            match change {
                PropertyChange::Field(key, expr) => check(key, self.infer(scope, expr, false)?)?,
                PropertyChange::Fields(items) => {
                    for (key, expr) in items {
                        check(key, self.infer(scope, expr, false)?)?;
                    }
                }
                PropertyChange::Patch(Expr::Param(name)) => {
                    let fields = self
                        .parameter(name)?
                        .as_object()
                        .ok_or_else(|| invalid("SET += expects an object"))?;
                    for (key, v) in fields {
                        check(key, Kind::value(v)?)?;
                    }
                }
                PropertyChange::Patch(expr) => {
                    if !matches!(self.infer(scope, expr, false)?, Kind::Map | Kind::Dynamic) {
                        return Err(invalid("SET += expects an object"));
                    }
                }
            }
        }
        Ok(())
    }

    fn project(&self, input: &Scope, p: &Projection) -> Result<Scope> {
        let mut output = Scope::new();
        for (expr, alias) in &p.items {
            if matches!(expr, Expr::Star) {
                if input.is_empty() {
                    return Err(invalid("no variables in scope for *"));
                }
                for (name, kind) in input {
                    declare(&mut output, name, kind.clone())?;
                }
            } else {
                // Aliases are simultaneous: a sibling projection sees only the input.
                declare(&mut output, alias, self.infer(input, expr, true)?)?;
            }
        }
        if output.is_empty() {
            return Err(invalid("empty projection"));
        }
        self.predicate(&output, p.filter.as_ref())?;
        let scalar = Self {
            subqueries: false,
            ..*self
        };
        if !p.order.is_empty() {
            let mut visible = input.clone();
            visible.extend(output.clone());
            for (expr, _) in &p.order {
                scalar.infer(&visible, expr, false)?;
            }
        }
        for expr in p.skip.iter().chain(&p.limit) {
            // Pagination must not depend on an individual row.
            scalar
                .infer(&Scope::new(), expr, false)?
                .expect(&Kind::Int, "SKIP/LIMIT")?;
        }
        Ok(output)
    }

    fn predicate(&self, scope: &Scope, filter: Option<&Expr>) -> Result<()> {
        if let Some(expr) = filter {
            self.infer(scope, expr, false)?
                .expect(&Kind::Bool, "WHERE")?;
        }
        Ok(())
    }

    fn subquery(&self, scope: &Scope, query: &ReadSubquery) -> Result<Kind> {
        if !self.subqueries {
            return Err(invalid(
                "subqueries require a read-only projection or WHERE",
            ));
        }
        let inner = Self {
            subqueries: false,
            ..*self
        };
        let mut local = scope.clone();
        inner.pattern(&mut local, &query.pattern, false)?;
        inner.predicate(&local, query.filter.as_ref())?;
        // Every invocation must start from a known identity or exact primary
        // key. A nested evaluation cannot silently multiply a graph scan.
        let start = &query.pattern.start;
        let bound = start.var.as_ref().is_some_and(|v| scope.contains_key(v));
        let keyed = start
            .label
            .as_ref()
            .and_then(|label| self.graph.tables.get(label))
            .and_then(|schema| schema.primary_key.as_ref())
            .is_some_and(|pk| start.props.iter().any(|(key, _)| key == pk));
        if !bound && !keyed {
            return Err(invalid(
                "read subquery requires a bound start node or a primary key",
            ));
        }
        if query
            .pattern
            .hops
            .iter()
            .any(|(rel, _)| rel.range.as_ref().is_some_and(|r| r.max.is_none()))
        {
            return Err(invalid("read subquery paths require an upper bound"));
        }
        Ok(match query.kind {
            ReadKind::Exists => Kind::Bool,
            ReadKind::Count => Kind::Int,
        })
    }

    fn pattern(&self, scope: &mut Scope, p: &Pattern, write: bool) -> Result<()> {
        let mut left = self.node(scope, &p.start, write)?;
        for (rel, node) in &p.hops {
            if write && (rel.direction == Direction::Both || rel.range.is_some()) {
                return Err(invalid(
                    "updates require a directed, fixed-length relationship",
                ));
            }
            if let Some(range) = &rel.range
                && range.max.is_some_and(|max| max < range.min)
            {
                return Err(invalid("invalid traversal bounds"));
            }
            let label = rel.label.as_deref();
            if write && label.is_none() {
                return Err(invalid("relationship creation requires a type"));
            }
            self.attributes(scope, label, false, &rel.props)?;
            if let Some(var) = &rel.var {
                let kind = if rel.range.is_some() {
                    Kind::Edge(rel.label.clone()).entity_list()
                } else {
                    Kind::Edge(rel.label.clone())
                };
                declare(scope, var, kind)?;
            }
            let right = self.node(scope, node, write)?;
            // In a variable-length read the endpoint labels need not be a direct pair.
            if rel.range.is_none()
                && let (Some(name), Some(a), Some(b)) = (label, &left, &right)
            {
                let valid = self.table(name)?.endpoints.iter().any(|(src, dst)| {
                    (rel.direction != Direction::In && src == a && dst == b)
                        || (rel.direction != Direction::Out && src == b && dst == a)
                });
                if !valid {
                    return Err(Error::new(
                        if write { "constraint" } else { "bind" },
                        format!("invalid endpoints for {name} between {a} and {b}"),
                    ));
                }
            }
            left = right;
        }
        if let Some(path) = &p.var {
            declare(scope, path, Kind::Path)?;
        }
        Ok(())
    }

    fn node(&self, scope: &mut Scope, node: &NodePattern, write: bool) -> Result<Option<String>> {
        let existing = node.var.as_ref().and_then(|name| scope.get(name));
        let label = match existing {
            // NULL never matches a node, so a mandatory match drops the row
            // and an optional match retains it. Keep the binding NULL: it
            // cannot grant an entity reference to subsequent writes.
            Some(Kind::Null) if !write => {
                self.attributes(scope, node.label.as_deref(), true, &node.props)?;
                return Ok(node.label.clone());
            }
            Some(Kind::Node(old)) => {
                if let (Some(current), Some(new)) = (old, &node.label)
                    && current != new
                {
                    return Err(invalid("conflicting labels for the same node"));
                }
                if write && !node.props.is_empty() {
                    return Err(invalid("cannot redeclare properties on a bound node"));
                }
                old.clone().or_else(|| node.label.clone())
            }
            Some(_) => return Err(invalid("node pattern requires a node variable")),
            None if write && node.label.is_none() => {
                return Err(invalid("node creation requires a label"));
            }
            None => node.label.clone(),
        };
        self.attributes(scope, label.as_deref(), true, &node.props)?;
        if let Some(var) = &node.var {
            scope.insert(var.clone(), Kind::Node(label.clone()));
        }
        Ok(label)
    }

    fn attributes(
        &self,
        scope: &Scope,
        label: Option<&str>,
        node: bool,
        props: &[(String, Expr)],
    ) -> Result<()> {
        let schema = label.map(|l| self.table(l)).transpose()?;
        if let Some(s) = schema
            && s.is_node() != node
        {
            return Err(invalid(format!("wrong table kind for {}", s.name)));
        }
        let mut keys = BTreeSet::new();
        for (key, expr) in props {
            if !keys.insert(key) {
                return Err(invalid(format!("duplicate property {key}")));
            }
            let ty = self.infer(scope, expr, false)?;
            if let Some(s) = schema {
                ty.expect(&Kind::field(s, key)?, key)?;
            }
        }
        Ok(())
    }
}

// One name in the query may occur in every update scope. Bound total
// annotations instead of multiplying long identifiers by the clause count.
fn references(scope: &Scope, bytes: &mut usize) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for (name, kind) in scope {
        if kind.is_reference() || matches!(kind, Kind::List(Some(_))) {
            *bytes = bytes
                .checked_sub(name.len() + size_of::<String>())
                .ok_or_else(|| Error::new("budget", "too many property update references"))?;
            names.push(name.clone());
        }
    }
    Ok(names)
}

fn declare(scope: &mut Scope, name: &str, kind: Kind) -> Result<()> {
    if scope.insert(name.to_owned(), kind).is_some() {
        return Err(invalid(format!("duplicate binding {name}")));
    }
    Ok(())
}
