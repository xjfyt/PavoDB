use super::{Direction, Expr, Kind, Mode, NodePattern, Parser, Pattern, Range, RelPattern, Result};
use std::collections::BTreeSet;

impl Parser<'_> {
    pub(super) fn pattern(&mut self) -> Result<Pattern> {
        let var = if self.raw() == "(" {
            None
        } else {
            let name = self.ident()?;
            self.expect("=")?;
            Some(name)
        };
        let start = self.node()?;
        let mut hops = Vec::new();
        while matches!(self.raw(), "-" | "<") {
            if hops.len() >= 64 {
                return Err(self.err("too many pattern hops"));
            }
            hops.push((self.edge()?, self.node()?));
        }
        Ok(Pattern { var, start, hops })
    }

    fn name_label(&mut self) -> Result<(Option<String>, Option<String>)> {
        let var = if matches!(self.token().kind, Kind::Word | Kind::Quoted) {
            Some(self.ident()?)
        } else {
            None
        };
        let label = if self.take(":") {
            Some(self.ident()?)
        } else {
            None
        };
        Ok((var, label))
    }

    pub(super) fn properties(&mut self) -> Result<Vec<(String, Expr)>> {
        if !self.take("{") || self.take("}") {
            return Ok(Vec::new());
        }
        let mut seen = BTreeSet::new();
        let props = self.comma(|p| {
            let key = p.ident()?;
            if !seen.insert(key.clone()) {
                return Err(p.err("duplicate property"));
            }
            p.expect(":")?;
            Ok((key, p.expr()?))
        })?;
        self.expect("}")?;
        Ok(props)
    }

    fn node(&mut self) -> Result<NodePattern> {
        self.expect("(")?;
        let (var, label) = self.name_label()?;
        let props = self.properties()?;
        self.expect(")")?;
        Ok(NodePattern { var, label, props })
    }

    fn edge(&mut self) -> Result<RelPattern> {
        let incoming = self.take("<");
        self.expect("-")?;
        let (var, label, range, props) = if self.take("[") {
            let (var, label) = self.name_label()?;
            let range = if self.take("*") {
                Some(self.range()?)
            } else {
                None
            };
            let props = self.properties()?;
            self.expect("]")?;
            (var, label, range, props)
        } else {
            (None, None, None, Vec::new())
        };
        self.expect("-")?;
        let direction = if incoming {
            Direction::In
        } else if self.take(">") {
            Direction::Out
        } else {
            Direction::Both
        };
        Ok(RelPattern {
            var,
            label,
            props,
            direction,
            range,
        })
    }

    fn bound(&mut self) -> Result<Option<usize>> {
        if self.token().kind != Kind::Number {
            return Ok(None);
        }
        let n = self
            .raw()
            .parse()
            .map_err(|_| self.err("invalid path bound"))?;
        self.pos += 1;
        Ok(Some(n))
    }

    fn range(&mut self) -> Result<Range> {
        let mode = if self.take("TRAIL") {
            Mode::Trail
        } else if self.take("ACYCLIC") {
            Mode::Acyclic
        } else if self.take("SHORTEST") {
            Mode::Shortest
        } else if self.take("ALL") {
            self.expect("SHORTEST")?;
            Mode::AllShortest
        } else {
            self.take("WALK");
            Mode::Walk
        };
        let first = self.bound()?;
        let min = first.unwrap_or(1);
        let max = if self.take("..") {
            self.bound()?
        } else {
            first
        };
        if max.is_some_and(|n| n < min) {
            return Err(self.err("reversed path interval"));
        }
        Ok(Range { min, max, mode })
    }
}
