//! Retain a bounded prefix for ORDER BY with a known nonnegative LIMIT.
//! The general path evaluates all expressions, even for rows outside the page.
use super::*;

// A column alias can be compared in place. Only keys computed against the
// combined input/output scope need an extra value per row.
struct SortPlan<'a> {
    keys: Vec<(Slot, bool)>,
    expressions: Vec<&'a Expr>,
}

enum Slot {
    Column(usize),
    Extra(usize),
}

struct Candidate {
    values: Vec<Value>,
    extra: Vec<Value>,
    ordinal: usize,
}

impl Candidate {
    fn get(&self, key: &Slot) -> &Value {
        match *key {
            Slot::Column(i) => &self.values[i],
            Slot::Extra(i) => &self.extra[i],
        }
    }
}

impl<'a> SortPlan<'a> {
    fn new(order: &'a [(Expr, bool)], columns: &[String]) -> Self {
        let mut expressions = Vec::new();
        let mut keys = Vec::with_capacity(order.len());
        for (expr, desc) in order {
            let slot = if let Expr::Var(name) = expr
                && let Some(i) = columns.iter().rposition(|c| c == name)
            {
                Slot::Column(i)
            } else {
                expressions.push(expr);
                Slot::Extra(expressions.len() - 1)
            };
            keys.push((slot, *desc));
        }
        Self { keys, expressions }
    }

    fn compare(&self, a: &Candidate, b: &Candidate) -> Ordering {
        for (slot, desc) in &self.keys {
            let cmp = compare(a.get(slot), b.get(slot));
            if !cmp.is_eq() {
                return if *desc { cmp.reverse() } else { cmp };
            }
        }
        // Preserve stable ties at both the selection boundary and the final sort.
        a.ordinal.cmp(&b.ordinal)
    }
}

fn hint(expr: Option<&Expr>, params: &Params) -> Option<usize> {
    let v = match expr? {
        Expr::Literal(v) => v,
        Expr::Param(k) => params.get(k)?,
        _ => return None,
    };
    usize::try_from(v.as_u64()?).ok()
}

/// Static SKIP and LIMIT for a projection with no filtering or reordering.
/// Only safe for projections that cannot fail on the omitted rows.
pub(crate) fn unordered_page(proj: &Projection, params: &Params) -> Option<(usize, usize)> {
    let take = hint(proj.limit.as_ref(), params)?;
    if proj.distinct || proj.filter.is_some() || !proj.order.is_empty() || proj.items.is_empty() {
        return None;
    }
    let skip = match &proj.skip {
        Some(e) => hint(Some(e), params)?,
        None => 0,
    };
    Some((skip, take))
}

pub(crate) fn bounds(
    proj: &Projection,
    params: &Params,
    budget: &Budget,
) -> Result<(usize, usize)> {
    let bound = |expr: &Option<Expr>, default| -> Result<usize> {
        if let Some(e) = expr {
            eval_with_budget(e, &Row::new(), params, budget)?
                .as_u64()
                .and_then(|x| usize::try_from(x).ok())
                .ok_or_else(invalid)
        } else {
            Ok(default)
        }
    };
    budget.check()?;
    Ok((bound(&proj.skip, 0)?, bound(&proj.limit, usize::MAX)?))
}

fn select<T>(rows: &mut Vec<T>, capacity: usize, cmp: &impl Fn(&T, &T) -> Ordering) {
    if rows.len() > capacity {
        rows.select_nth_unstable_by(capacity, cmp);
        rows.truncate(capacity);
    }
}

// The caller supplies a total order with stable ties. Keep the skipped prefix
// in place so that discarding it does not shift the selected page.
fn sort_page<T>(
    rows: &mut Vec<T>,
    skip: usize,
    take: usize,
    cmp: &impl Fn(&T, &T) -> Ordering,
    budget: &Budget,
) -> Result<()> {
    budget.check()?;
    if take == 0 || skip >= rows.len() {
        rows.clear();
        return Ok(());
    }
    select(rows, skip.saturating_add(take), cmp);
    if skip > 0 {
        rows.select_nth_unstable_by(skip, cmp);
        budget.check()?;
    }
    rows[skip..].sort_unstable_by(cmp);
    budget.check()
}

// The fused path only admits direct property reads. Borrow the first key,
// resolving additional keys only on ties. Input ordinals preserve duplicates.
pub(crate) fn node_page<'g>(
    graph: &'g Graph,
    label: Option<&str>,
    keys: &[(&str, bool)],
    skip: usize,
    take: usize,
    budget: &Budget,
    accepts: impl Fn(&Value) -> Result<bool>,
) -> Result<impl Iterator<Item = &'g Value>> {
    type Entry<'g> = (usize, &'g Value, &'g Value);
    let (first, desc) = keys[0];
    let cmp = |a: &Entry<'_>, b: &Entry<'_>| {
        let order = compare(a.2, b.2);
        if !order.is_eq() {
            return if desc { order.reverse() } else { order };
        }
        for &(key, desc) in &keys[1..] {
            let order = compare(&a.1[key], &b.1[key]);
            if !order.is_eq() {
                return if desc { order.reverse() } else { order };
            }
        }
        a.0.cmp(&b.0)
    };
    let capacity = skip.saturating_add(take);
    let mut candidates = Vec::new();
    if take != 0 && skip < graph.node_count(label) {
        for (ordinal, node) in graph.nodes.values().enumerate() {
            budget.tick(1)?;
            if label.is_some_and(|name| node["_label"].as_str() != Some(name)) || !accepts(node)? {
                continue;
            }
            // Charge only allocated candidate slots. Selection reuses the
            // same backing vector even when scanning millions of rows.
            if candidates.len() == candidates.capacity() {
                let growth = candidates
                    .capacity()
                    .max(1)
                    .min(capacity.saturating_mul(2) - candidates.len());
                budget.charge(growth.saturating_mul(size_of::<Entry<'_>>()))?;
                candidates.reserve_exact(growth);
            }
            candidates.push((ordinal, node, &node[first]));
            if candidates.len() >= capacity.saturating_mul(2) {
                select(&mut candidates, capacity, &cmp);
                budget.check()?;
            }
        }
    }
    sort_page(&mut candidates, skip, take, &cmp, budget)?;
    Ok(candidates.into_iter().skip(skip).map(|(_, node, _)| node))
}

pub(crate) struct Window<'a> {
    plan: SortPlan<'a>,
    skip: usize,
    capacity: usize,
    accepted: usize,
    plain: Vec<Vec<Value>>,
    candidates: Vec<Candidate>,
}

impl<'a> Window<'a> {
    pub(crate) fn new(proj: &'a Projection, columns: &[String], params: &Params) -> Self {
        let skip = match &proj.skip {
            None => Some(0),
            Some(expr) => hint(Some(expr), params),
        };
        let limit = hint(proj.limit.as_ref(), params);
        // This is only a retention hint. Evaluate the actual page bounds after
        // processing the input to preserve error precedence and budget checks.
        let capacity = match (skip, limit) {
            (_, Some(0)) => 0,
            (Some(offset), Some(len)) => offset.saturating_add(len),
            _ => usize::MAX,
        };
        Self::with_capacity(proj, columns, skip.unwrap_or_default(), capacity)
    }

    pub(crate) fn with_capacity(
        proj: &'a Projection,
        columns: &[String],
        skip: usize,
        capacity: usize,
    ) -> Self {
        Self {
            plan: SortPlan::new(&proj.order, columns),
            skip,
            capacity,
            accepted: 0,
            plain: Vec::new(),
            candidates: Vec::new(),
        }
    }

    pub(crate) fn needs_scope(&self) -> bool {
        !self.plan.expressions.is_empty()
    }

    pub(crate) fn push(
        &mut self,
        values: Vec<Value>,
        scope: &Row,
        params: &Params,
        budget: &Budget,
    ) -> Result<()> {
        self.push_with(values, budget, |expr| {
            eval_with_budget(expr, scope, params, budget)
        })
    }

    pub(crate) fn push_with(
        &mut self,
        values: Vec<Value>,
        budget: &Budget,
        key: impl Fn(&Expr) -> Result<Value>,
    ) -> Result<()> {
        let ordinal = self.accepted;
        self.accepted += 1;
        if self.plan.keys.is_empty() {
            if ordinal >= self.skip && ordinal < self.capacity {
                self.plain.push(values);
            }
            return Ok(());
        }

        let mut extra = Vec::with_capacity(self.plan.expressions.len());
        for expr in &self.plan.expressions {
            let v = key(expr)?;
            budget.charge(super::super::value_cost(&v))?;
            extra.push(v);
        }
        if self.capacity == 0 {
            return Ok(());
        }
        self.candidates.push(Candidate {
            values,
            extra,
            ordinal,
        });
        // No reservation based on a caller-supplied LIMIT. Each linear selection
        // drops at least half the accumulated rows, bounding the total work.
        if self.candidates.len() >= self.capacity.saturating_mul(2) {
            select(&mut self.candidates, self.capacity, &|a, b| {
                self.plan.compare(a, b)
            });
            budget.check()?;
        }
        Ok(())
    }

    pub(crate) fn finish(
        self,
        proj: &Projection,
        params: &Params,
        budget: &Budget,
    ) -> Result<Vec<Vec<Value>>> {
        let (skip, take) = bounds(proj, params, budget)?;
        self.finish_page(skip, take, budget)
    }

    pub(crate) fn finish_page(
        mut self,
        skip: usize,
        take: usize,
        budget: &Budget,
    ) -> Result<Vec<Vec<Value>>> {
        if self.plan.keys.is_empty() {
            // A known SKIP has already been applied to the unordered stream.
            if skip == self.skip && self.plain.len() <= take {
                return Ok(self.plain);
            }
            return Ok(self
                .plain
                .into_iter()
                .skip(skip - self.skip)
                .take(take)
                .collect());
        }
        sort_page(
            &mut self.candidates,
            skip,
            take,
            &|a, b| self.plan.compare(a, b),
            budget,
        )?;
        Ok(self
            .candidates
            .into_iter()
            .skip(skip)
            .take(take)
            .map(|row| row.values)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_page_bounds_limit_retained_rows_and_reuse_column_keys() -> Result<()> {
        let proj = Projection {
            items: vec![(Expr::Var("x".into()), "x".into())],
            distinct: false,
            order: vec![(Expr::Var("x".into()), false)],
            skip: Some(Expr::Literal(json!(3))),
            limit: Some(Expr::Literal(json!(2))),
            filter: None,
        };
        let params = Params::new();
        let budget = Budget::default();
        let mut window = Window::new(&proj, &["x".into()], &params);
        assert!(!window.needs_scope());
        for i in (0..400).rev() {
            window.push(vec![json!(i)], &Row::new(), &params, &budget)?;
            assert!(window.candidates.len() < 2 * (3 + 2));
            assert!(window.candidates.iter().all(|row| row.extra.is_empty()));
        }
        assert_eq!(
            window.finish(&proj, &params, &budget)?,
            vec![vec![json!(3)], vec![json!(4)]]
        );
        Ok(())
    }
}
