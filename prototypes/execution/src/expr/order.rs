//! Retain a bounded prefix for ORDER BY with a known nonnegative LIMIT.
//! Always evaluate every sort expression, including on rows outside the page.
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
        Self {
            plan: SortPlan::new(&proj.order, columns),
            skip: skip.unwrap_or_default(),
            capacity,
            accepted: 0,
            plain: Vec::new(),
            candidates: Vec::new(),
        }
    }

    pub(crate) fn full_unordered(&self) -> bool {
        self.plan.keys.is_empty() && self.accepted >= self.capacity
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
            let v = eval_with_budget(expr, scope, params, budget)?;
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
            self.select();
            budget.check()?;
        }
        Ok(())
    }

    fn select(&mut self) {
        if self.candidates.len() > self.capacity {
            self.candidates
                .select_nth_unstable_by(self.capacity, |a, b| self.plan.compare(a, b));
            self.candidates.truncate(self.capacity);
        }
    }

    pub(crate) fn finish(
        mut self,
        proj: &Projection,
        params: &Params,
        budget: &Budget,
    ) -> Result<Vec<Vec<Value>>> {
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
        let skip = bound(&proj.skip, 0)?;
        let take = bound(&proj.limit, usize::MAX)?;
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
        if take == 0 || skip >= self.candidates.len() {
            return Ok(Vec::new());
        }
        self.capacity = skip.saturating_add(take);
        self.select();
        // Partition away skipped rows, then sort only the requested page.
        if skip > 0 {
            self.candidates
                .select_nth_unstable_by(skip, |a, b| self.plan.compare(a, b));
            budget.check()?;
        }
        self.candidates[skip..].sort_unstable_by(|a, b| self.plan.compare(a, b));
        budget.check()?;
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
