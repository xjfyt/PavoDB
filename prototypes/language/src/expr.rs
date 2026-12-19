use super::{CaseExpr, Expr, Kind, Parser, Quantifier, QuantifierExpr, Result, Value, syntax};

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
        (6, "+"),
        (6, "-"),
        (7, "*"),
        (7, "/"),
        (7, "%"),
        (9, "IS"),
        (9, "IN"),
        (9, "CONTAINS"),
        (9, "STARTS"),
        (9, "ENDS"),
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

    // Depth limits recursive descent. The operator limit also covers left-deep
    // trees produced by a long, flat chain such as 1 + 2 + 3 + ...
    fn binary(&mut self, min: u8, depth: u8) -> Result<Expr> {
        if depth >= 32 {
            return Err(self.err("expression nested too deeply"));
        }
        let mut left = self.atom(depth + 1)?;
        while let Some((power, op)) = operator(self.raw()) {
            if power < min {
                break;
            }
            self.operators += 1;
            if self.operators > 64 {
                return Err(self.err("too many expression operators"));
            }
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
            return Ok(Expr::List(self.arguments("]", depth)?));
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
            return Ok(Expr::Unary(op.into(), Box::new(self.binary(8, depth)?)));
        }
        let name = self.ident()?;
        if self.take("(") {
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
            Ok(Expr::Property(name, self.ident()?))
        } else {
            Ok(Expr::Var(name))
        }
    }
}
