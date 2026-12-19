//! Split a compound aggregate into a grouping WITH and a scalar projection.
//! Both stages are bound normally, including on empty input. Only explicit
//! grouping keys and projected aggregates survive the grouping boundary.
use super::*;

pub(super) fn function(lowercase: &str) -> bool {
    matches!(
        lowercase,
        "count" | "sum" | "min" | "max" | "avg" | "collect"
    )
}

fn aggregate(expr: &Expr) -> bool {
    matches!(expr, Expr::Call(name, _) if function(&name.to_ascii_lowercase()))
}

fn contains(expr: &Expr) -> bool {
    match expr {
        Expr::Call(_, args) => aggregate(expr) || args.iter().any(contains),
        Expr::List(items) => items.iter().any(contains),
        Expr::Map(items) => items.iter().any(|(_, e)| contains(e)),
        Expr::Index(a, b) | Expr::Binary(a, _, b) => contains(a) || contains(b),
        Expr::Unary(_, value) => contains(value),
        Expr::Slice(s) => contains(&s.list) || s.start.iter().chain(&s.end).any(contains),
        Expr::Quantified(q) => contains(&q.input),
        Expr::Comprehension(c) => contains(&c.input),
        // CASE arms, iteration bodies and subqueries have separate binding
        // rules. An aggregate there remains subject to the normal rejection.
        Expr::Literal(_)
        | Expr::Var(_)
        | Expr::Property(_, _)
        | Expr::Param(_)
        | Expr::Star
        | Expr::Case(_)
        | Expr::Distinct(_)
        | Expr::Subquery(_) => false,
    }
}

fn compound(clause: &Clause) -> bool {
    let (Clause::With(p) | Clause::Return(p)) = clause else {
        return false;
    };
    p.items.iter().any(|(e, _)| !aggregate(e) && contains(e))
        || p.order.iter().any(|(e, _)| contains(e))
        // Sorting on a raw input name after grouping must not read an
        // arbitrary first row. Alias-only sorts need no additional step.
        || (!p.order.is_empty()
            && p.items.iter().any(|(e, _)| aggregate(e))
            && !p.items.iter().any(|(e, _)| matches!(e, Expr::Star))
            && p.order.iter().any(|(e, _)| {
                !matches!(e, Expr::Var(var) if p.items.iter().any(|(_, name)| name == var))
            }))
}

// A scalar sort key may repeat a complete arithmetic grouping expression.
// Restrict this match to expressions without lexical or graph-local scopes.
fn scalar_key(e: &Expr) -> bool {
    match e {
        Expr::Literal(_) | Expr::Param(_) | Expr::Var(_) | Expr::Property(_, _) => true,
        Expr::Unary(_, arg) => scalar_key(arg),
        Expr::Binary(a, _, b) | Expr::Index(a, b) => scalar_key(a) && scalar_key(b),
        Expr::Call(_, args) => !aggregate(e) && args.iter().all(scalar_key),
        _ => false,
    }
}

pub(super) fn lower(clauses: &[Clause]) -> Result<Option<Vec<Clause>>> {
    if !clauses.iter().any(compound) {
        return Ok(None);
    }
    let mut plan = Vec::with_capacity(clauses.len() + 1);
    for clause in clauses {
        let mut next = clause.clone();
        if compound(clause)
            && let Clause::With(p) | Clause::Return(p) = &mut next
        {
            plan.push(Clause::With(split(p)?));
        }
        plan.push(next);
    }
    Ok(Some(plan))
}

#[derive(Default)]
struct Slots {
    items: Vec<(Expr, String)>,
    vars: BTreeMap<String, String>,
    properties: BTreeMap<(String, String), String>,
    aliases: BTreeSet<String>,
    locals: Vec<(String, String)>,
    serial: usize,
}

impl Slots {
    fn fresh(&mut self) -> String {
        // The parser accepts arbitrary nonempty quoted identifiers. Never
        // resolve a user variable against a slot by name: rewrite() maps
        // every such reference explicitly, or rejects it before binding.
        loop {
            let name = format!("\0agg{}", self.serial);
            self.serial += 1;
            if !self.aliases.contains(&name) {
                return name;
            }
        }
    }

    fn local(&mut self, name: &mut String) {
        let slot = self.fresh();
        let original = std::mem::replace(name, slot.clone());
        self.locals.push((original, slot));
    }

    fn push(&mut self, expr: &mut Expr) -> String {
        let slot = self.fresh();
        let input = std::mem::replace(expr, Expr::Var(slot.clone()));
        self.items.push((input, slot.clone()));
        slot
    }

    fn group(&mut self, expr: &mut Expr) -> Result<()> {
        match expr {
            Expr::Star => {
                return Err(invalid(
                    "compound aggregate requires explicit grouping keys",
                ));
            }
            Expr::Var(var) => {
                let key = var.clone();
                if let Some(slot) = self.vars.get(&key) {
                    *expr = Expr::Var(slot.clone());
                } else {
                    let slot = self.push(expr);
                    self.vars.insert(key, slot);
                }
            }
            Expr::Property(var, property) => {
                let key = (var.clone(), property.clone());
                if let Some(slot) = self.properties.get(&key) {
                    *expr = Expr::Var(slot.clone());
                } else {
                    let slot = self.push(expr);
                    self.properties.insert(key, slot);
                }
            }
            _ => {
                self.push(expr);
            }
        }
        Ok(())
    }

    fn rewrite(&mut self, expr: &mut Expr, order: bool, lift: bool) -> Result<()> {
        if order
            && self.locals.is_empty()
            && matches!(
                expr,
                Expr::Unary(_, _) | Expr::Binary(_, _, _) | Expr::Call(_, _) | Expr::Index(_, _)
            )
            && scalar_key(expr)
            && let Some((_, slot)) = self.items.iter().find(|(key, _)| key == expr)
        {
            *expr = Expr::Var(slot.clone());
            return Ok(());
        }
        if aggregate(expr) {
            if !lift {
                return Err(invalid("aggregate in a conditional or iteration body"));
            }
            if order {
                let slot = self
                    .items
                    .iter()
                    .find(|(candidate, _)| match (candidate, &*expr) {
                        (Expr::Call(a, xs), Expr::Call(b, ys)) => {
                            a.eq_ignore_ascii_case(b) && xs == ys
                        }
                        _ => false,
                    })
                    .ok_or_else(|| {
                        invalid("ORDER BY aggregate must also occur in the projection")
                    })?;
                *expr = Expr::Var(slot.1.clone());
            } else {
                self.push(expr);
            }
            return Ok(());
        }
        match expr {
            Expr::Var(var) | Expr::Property(var, _) => {
                if let Some((_, slot)) = self.locals.iter().rev().find(|(name, _)| name == var) {
                    *var = slot.clone();
                    return Ok(());
                }
                if order && self.aliases.contains(var) {
                    return Ok(());
                }
                if let Expr::Property(var, key) = expr
                    && let Some(slot) = self.properties.get(&(var.clone(), key.clone()))
                {
                    *expr = Expr::Var(slot.clone());
                    return Ok(());
                }
                let (Expr::Var(var) | Expr::Property(var, _)) = expr else {
                    unreachable!()
                };
                *var = self
                    .vars
                    .get(var)
                    .ok_or_else(|| invalid(format!("unprojected grouping variable {var}")))?
                    .clone();
            }
            Expr::List(args) | Expr::Call(_, args) => {
                for arg in args {
                    self.rewrite(arg, order, lift)?;
                }
            }
            Expr::Map(fields) => {
                for (_, value) in fields {
                    self.rewrite(value, order, lift)?;
                }
            }
            Expr::Index(a, b) | Expr::Binary(a, _, b) => {
                self.rewrite(a, order, lift)?;
                self.rewrite(b, order, lift)?;
            }
            Expr::Unary(_, value) => self.rewrite(value, order, lift)?,
            Expr::Slice(s) => {
                self.rewrite(&mut s.list, order, lift)?;
                for bound in s.start.iter_mut().chain(&mut s.end) {
                    self.rewrite(bound, order, lift)?;
                }
            }
            Expr::Case(c) => {
                for value in c.subject.iter_mut().chain(&mut c.fallback) {
                    self.rewrite(value, order, false)?;
                }
                for (when, then) in &mut c.branches {
                    self.rewrite(when, order, false)?;
                    self.rewrite(then, order, false)?;
                }
            }
            Expr::Quantified(q) => {
                self.rewrite(&mut q.input, order, lift)?;
                self.local(&mut q.var);
                self.rewrite(&mut q.predicate, order, false)?;
                self.locals.pop();
            }
            Expr::Comprehension(c) => {
                self.rewrite(&mut c.input, order, lift)?;
                self.local(&mut c.var);
                for value in c.filter.iter_mut().chain(&mut c.projection) {
                    self.rewrite(value, order, false)?;
                }
                self.locals.pop();
            }
            Expr::Subquery(_) => return Err(invalid("project a subquery before grouping")),
            Expr::Star | Expr::Distinct(_) => return Err(invalid("invalid aggregate argument")),
            Expr::Literal(_) | Expr::Param(_) => {}
        }
        Ok(())
    }
}

fn split(p: &mut Projection) -> Result<Projection> {
    let mut slots = Slots::default();
    slots
        .aliases
        .extend(p.items.iter().map(|(_, name)| name.clone()));
    let mut keys = Vec::new();
    for (expr, _) in &mut p.items {
        let key = !contains(expr);
        keys.push(key);
        if key {
            slots.group(expr)?;
        }
    }
    for ((expr, _), key) in p.items.iter_mut().zip(keys) {
        if !key {
            slots.rewrite(expr, false, true)?;
        }
    }
    for (expr, _) in &mut p.order {
        slots.rewrite(expr, true, true)?;
    }
    Ok(Projection {
        items: slots.items,
        distinct: false,
        order: vec![],
        filter: None,
        skip: None,
        limit: None,
    })
}
