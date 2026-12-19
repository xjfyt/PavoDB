use super::{
    CaseExpr, ComprehensionExpr, Expr, Kind, Parser, Quantifier, QuantifierExpr, Result, SliceExpr,
    Value, syntax,
};

fn operator(s: &str) -> Option<(u8, &'static str)> {
    const OPS: &[(u8, &str)] = &[
        (1, "OR"),
        (2, "XOR"),
        (3, "AND"),
        (5, "="),
        (5, "<>"),
        (5, "<"),
        (5, ">"),
        (5, "<="),
        (5, ">="),
        // M23 StringListNullPredicateExpression takes arithmetic operands
        // on both sides and binds more tightly than comparison.
        (6, "IS"),
        (6, "IN"),
        (6, "CONTAINS"),
        (6, "STARTS"),
        (6, "ENDS"),
        (7, "+"),
        (7, "-"),
        (8, "*"),
        (8, "/"),
        (8, "%"),
        (9, "^"),
    ];
    if s == "!=" {
        return Some((5, "<>"));
    }
    OPS.iter()
        .copied()
        .find(|(_, op)| op.eq_ignore_ascii_case(s))
}

impl Parser<'_> {
    pub(super) fn expr(&mut self) -> Result<Expr> {
        self.operators = 0;
        self.binary(1, 0)
    }

    fn count_operator(&mut self) -> Result<()> {
        self.operators += 1;
        if self.operators > 64 {
            return Err(self.err("too many expression operators"));
        }
        Ok(())
    }

    fn index(&mut self, list: Expr, depth: u8) -> Result<Expr> {
        let start = if self.raw() == ".." {
            None
        } else {
            let index = self.binary(1, depth)?;
            if self.take("]") {
                return Ok(Expr::Index(Box::new(list), Box::new(index)));
            }
            Some(index)
        };
        self.expect("..")?;
        let end = if self.raw() == "]" {
            if start.is_none() {
                return Err(self.err("a slice needs at least one bound"));
            }
            None
        } else {
            Some(self.binary(1, depth)?)
        };
        self.expect("]")?;
        Ok(Expr::Slice(Box::new(SliceExpr { list, start, end })))
    }

    // Depth limits recursive descent. The operator limit also covers left-deep
    // trees produced by a long, flat chain such as 1 + 2 + 3 + ...
    fn binary(&mut self, min: u8, depth: u8) -> Result<Expr> {
        if depth >= 32 {
            return Err(self.err("expression nested too deeply"));
        }
        let mut left = self.atom(depth + 1)?;
        while matches!(self.raw(), "[" | ".") {
            self.count_operator()?;
            if self.take("[") {
                left = self.index(left, depth + 1)?;
            } else {
                self.expect(".")?;
                let key = Expr::Literal(Value::String(self.ident()?));
                left = Expr::Index(Box::new(left), Box::new(key));
            }
        }
        while let Some((power, op)) = operator(self.raw()) {
            if power < min {
                break;
            }
            self.count_operator()?;
            self.pos += 1;
            if op == "IS" {
                let op = if self.take("NOT") {
                    "IS NOT NULL"
                } else {
                    "IS NULL"
                };
                self.expect("NULL")?;
                left = Expr::Unary(op.into(), Box::new(left));
                continue;
            }
            let name = if matches!(op, "STARTS" | "ENDS") {
                self.expect("WITH")?;
                format!("{op} WITH")
            } else {
                op.to_owned()
            };
            let right = self.binary(power + 1, depth + 1)?;
            left = Expr::Binary(Box::new(left), name, Box::new(right));
        }
        Ok(left)
    }

    pub(super) fn arguments(&mut self, end: &str, depth: u8) -> Result<Vec<Expr>> {
        if self.take(end) {
            return Ok(Vec::new());
        }
        let args = self.comma(|p| p.binary(1, depth))?;
        self.expect(end)?;
        Ok(args)
    }

    fn case_expr(&mut self, depth: u8) -> Result<Expr> {
        // All arms share the outer expression's operator and recursion limits.
        let subject = if self.raw().eq_ignore_ascii_case("WHEN") {
            None
        } else {
            Some(self.binary(1, depth)?)
        };
        self.expect("WHEN")?;
        let mut branches = Vec::new();
        loop {
            if branches.len() == 256 {
                return Err(self.err("too many CASE branches"));
            }
            let when = self.binary(1, depth)?;
            self.expect("THEN")?;
            let then = self.binary(1, depth)?;
            branches.push((when, then));
            if !self.take("WHEN") {
                break;
            }
        }
        let fallback = if self.take("ELSE") {
            Some(self.binary(1, depth)?)
        } else {
            None
        };
        self.expect("END")?;
        Ok(Expr::Case(Box::new(CaseExpr {
            subject,
            branches,
            fallback,
        })))
    }

    fn atom(&mut self, depth: u8) -> Result<Expr> {
        if self.take("CASE") {
            return self.case_expr(depth);
        }
        if self.take("(") {
            let expr = self.binary(1, depth)?;
            self.expect(")")?;
            return Ok(expr);
        }
        if self.take("[") {
            if self.starts_comprehension() {
                let var = self.ident()?;
                self.expect("IN")?;
                let input = self.binary(1, depth)?;
                let filter = self
                    .take("WHERE")
                    .then(|| self.binary(1, depth))
                    .transpose()?;
                let projection = self.take("|").then(|| self.binary(1, depth)).transpose()?;
                self.expect("]")?;
                return Ok(Expr::Comprehension(Box::new(ComprehensionExpr {
                    var,
                    input,
                    filter,
                    projection,
                })));
            }
            return Ok(Expr::List(self.arguments("]", depth)?));
        }
        if self.take("{") {
            let mut seen = std::collections::BTreeSet::new();
            let mut fields = Vec::new();
            if !self.take("}") {
                fields = self.comma(|p| {
                    let key = p.ident()?;
                    if !seen.insert(key.clone()) {
                        return Err(p.err("duplicate map key"));
                    }
                    p.expect(":")?;
                    Ok((key, p.binary(1, depth)?))
                })?;
                self.expect("}")?;
            }
            return Ok(Expr::Map(fields));
        }
        if self.take("NOT") {
            return Ok(Expr::Unary("NOT".into(), Box::new(self.binary(4, depth)?)));
        }
        if self.take("*") {
            return Ok(Expr::Star);
        }
        if self.take("$") {
            return Ok(Expr::Param(self.ident()?));
        }
        if self.take("NULL") {
            return Ok(Expr::Literal(Value::Null));
        }
        if self.take("TRUE") {
            return Ok(Expr::Literal(Value::Bool(true)));
        }
        if self.take("FALSE") {
            return Ok(Expr::Literal(Value::Bool(false)));
        }
        let start = self.token().start;
        if self.token().kind == Kind::String {
            let text = super::lexer::unquote(self.raw(), start)?;
            self.pos += 1;
            return Ok(Expr::Literal(Value::String(text)));
        }
        let negative = self.take("-");
        let signed = negative || self.take("+");
        if self.token().kind == Kind::Number {
            // Combine sign before integer conversion so i64::MIN is representable.
            if self.raw().starts_with("0x") || self.raw().starts_with("0o") {
                let radix = if self.raw().starts_with("0x") { 16 } else { 8 };
                let digits = &self.raw()[2..];
                let signed = if negative {
                    format!("-{digits}")
                } else {
                    digits.to_owned()
                };
                let number = i64::from_str_radix(&signed, radix)
                    .map_err(|_| syntax(start, "INT64 out of range"))?;
                self.pos += 1;
                return Ok(Expr::Literal(Value::from(number)));
            }
            let raw = if negative {
                format!("-{}", self.raw())
            } else {
                self.raw().to_owned()
            };
            let value = if raw.contains(['.', 'E', 'e']) {
                let n = raw
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| syntax(start, "invalid DOUBLE"))?;
                Value::from(n)
            } else {
                Value::from(
                    raw.parse::<i64>()
                        .map_err(|_| syntax(start, "INT64 out of range"))?,
                )
            };
            self.pos += 1;
            return Ok(Expr::Literal(value));
        }
        if signed {
            let op = if negative { "-" } else { "+" };
            return Ok(Expr::Unary(op.into(), Box::new(self.binary(10, depth)?)));
        }
        let name = self.ident()?;
        if self.take("{") {
            let kind = match name.to_ascii_lowercase().as_str() {
                "exists" => super::ReadKind::Exists,
                "count" => super::ReadKind::Count,
                _ => return Err(self.err("expected EXISTS or COUNT before read pattern")),
            };
            if self.in_subquery {
                return Err(self.err("nested read subqueries are not supported"));
            }
            self.in_subquery = true;
            // Pattern properties and the inner WHERE have their own expression
            // limits. Preserve the enclosing limit across those calls to expr().
            let operators = self.operators;
            if self.raw() != "(" {
                self.expect("MATCH")?;
            }
            let pattern = self.pattern()?;
            let filter = self.after("WHERE")?;
            self.expect("}")?;
            self.operators = operators;
            self.in_subquery = false;
            return Ok(Expr::Subquery(Box::new(super::ReadSubquery {
                kind,
                pattern,
                filter,
            })));
        }
        if self.take("(") {
            if matches!(
                name.to_ascii_lowercase().as_str(),
                "count" | "sum" | "avg" | "min" | "max" | "collect"
            ) && self.take("DISTINCT")
            {
                let arg = self.binary(1, depth)?;
                self.expect(")")?;
                return Ok(Expr::Call(name, vec![Expr::Distinct(Box::new(arg))]));
            }
            let kind = match name.to_ascii_lowercase().as_str() {
                "all" => Some(Quantifier::All),
                "any" => Some(Quantifier::Any),
                "none" => Some(Quantifier::None),
                "single" => Some(Quantifier::Single),
                _ => None,
            };
            if let Some(kind) = kind {
                let var = self.ident()?;
                self.expect("IN")?;
                let input = self.binary(1, depth)?;
                self.expect("WHERE")?;
                let predicate = self.binary(1, depth)?;
                self.expect(")")?;
                return Ok(Expr::Quantified(Box::new(QuantifierExpr {
                    kind,
                    var,
                    input,
                    predicate,
                })));
            }
            Ok(Expr::Call(name, self.arguments(")", depth)?))
        } else if self.take(".") {
            let field = self.ident()?;
            if self.take("(") {
                Ok(Expr::Call(
                    format!("{name}.{field}"),
                    self.arguments(")", depth)?,
                ))
            } else {
                Ok(Expr::Property(name, field))
            }
        } else {
            Ok(Expr::Var(name))
        }
    }

    // `[item IN values]` is a list containing a membership expression.
    // Look ahead for a top-level filter or projection, without recursively
    // reparsing the input for each ambiguous nested list.
    fn starts_comprehension(&self) -> bool {
        if !matches!(self.token().kind, Kind::Word | Kind::Quoted)
            || !self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| self.source[t.start..t.end].eq_ignore_ascii_case("IN"))
        {
            return false;
        }
        let mut depth = 0usize;
        for t in &self.tokens[self.pos + 2..] {
            let raw = &self.source[t.start..t.end];
            match raw {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" if depth == 0 => return false,
                ")" | "]" | "}" => depth -= 1,
                "," if depth == 0 => return false,
                _ if depth == 0 && (raw == "|" || raw.eq_ignore_ascii_case("WHERE")) => {
                    return true;
                }
                _ => {}
            }
        }
        false
    }
}
