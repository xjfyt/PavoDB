//! A bounded, single-statement Cypher parser for the PavoDB prototype.
//! Error positions are zero-based byte offsets into the unmodified UTF-8 source.

mod expr;
mod lexer;
mod pattern;

use lexer::{Kind, Token};
use pavodb_contracts::*;

fn syntax(at: usize, msg: &str) -> Error {
    Error::new("parse", format!("byte {at}: {msg}"))
}

/// Parse a single query or table definition. No database access or parameter interpolation.
pub fn parse(query: &str) -> Result<Statement> {
    if query.len() > 1_048_576 {
        return Err(syntax(0, "statement exceeds 1 MiB"));
    }
    let mut p = Parser {
        source: query,
        tokens: lexer::lex(query)?,
        pos: 0,
        operators: 0,
    };
    let statement = if p.take("CALL") {
        let mut name = p.ident()?;
        while p.take(".") {
            name.push('.');
            name.push_str(&p.ident()?);
        }
        p.expect("(")?;
        let args = p.arguments(")", 0)?;
        if p.take("RETURN") {
            p.expect("*")?;
        }
        Statement::Call { name, args }
    } else if p.take("CREATE") {
        if p.take("NODE") {
            p.ddl(true)?
        } else if p.take("REL") {
            p.ddl(false)?
        } else {
            p.pos = 0;
            p.query()?
        }
    } else {
        p.query()?
    };
    p.take(";");
    if p.token().kind != Kind::End {
        return Err(p.err("unexpected input after statement"));
    }
    Ok(statement)
}

struct Parser<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    operators: usize,
}

impl<'a> Parser<'a> {
    fn token(&self) -> &Token {
        &self.tokens[self.pos]
    }
    fn raw(&self) -> &'a str {
        &self.source[self.token().start..self.token().end]
    }
    fn err(&self, msg: &str) -> Error {
        syntax(self.token().start, msg)
    }
    fn take(&mut self, s: &str) -> bool {
        if self.raw().eq_ignore_ascii_case(s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, s: &str) -> Result<()> {
        if self.take(s) {
            Ok(())
        } else {
            Err(self.err(&format!("expected {s}")))
        }
    }
    fn ident(&mut self) -> Result<String> {
        let text = match self.token().kind {
            Kind::Word => self.raw().to_owned(),
            Kind::Quoted => lexer::unquote(self.raw(), self.token().start)?,
            _ => return Err(self.err("expected identifier")),
        };
        if text.is_empty() {
            return Err(self.err("empty identifier"));
        }
        self.pos += 1;
        Ok(text)
    }
    fn comma<T>(&mut self, mut one: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let mut values = vec![one(self)?];
        while self.take(",") {
            values.push(one(self)?);
        }
        Ok(values)
    }

    fn ddl(&mut self, node: bool) -> Result<Statement> {
        self.expect("TABLE")?;
        if !node {
            self.take("GROUP");
        }
        let if_not_exists = self.take("IF");
        if if_not_exists {
            self.expect("NOT")?;
            self.expect("EXISTS")?;
        }
        let name = self.ident()?;
        self.expect("(")?;
        let mut fields = Vec::new();
        let mut endpoints = Vec::new();
        let mut primary_key = None;
        loop {
            if !node && self.take("FROM") {
                let src = self.ident()?;
                self.expect("TO")?;
                endpoints.push((src, self.ident()?));
            } else if node && self.take("PRIMARY") {
                self.expect("KEY")?;
                self.expect("(")?;
                if primary_key.replace(self.ident()?).is_some() {
                    return Err(self.err("duplicate primary key"));
                }
                self.expect(")")?;
            } else {
                let name = self.ident()?;
                let ty = match self.ident()?.to_ascii_uppercase().as_str() {
                    "INT" | "INTEGER" => "INT64".to_owned(),
                    "BOOL" => "BOOLEAN".to_owned(),
                    "FLOAT" => "DOUBLE".to_owned(),
                    other => other.to_owned(),
                };
                if node && self.take("PRIMARY") {
                    self.expect("KEY")?;
                    if primary_key.replace(name.clone()).is_some() {
                        return Err(self.err("duplicate primary key"));
                    }
                }
                fields.push(Field { name, ty });
            }
            if !self.take(",") {
                break;
            }
        }
        if !node && endpoints.is_empty() {
            return Err(self.err("expected FROM ... TO ..."));
        }
        self.expect(")")?;
        Ok(Statement::CreateTable {
            schema: Schema {
                name,
                fields,
                primary_key,
                endpoints,
            },
            if_not_exists,
        })
    }

    fn query(&mut self) -> Result<Statement> {
        let mut clauses = Vec::new();
        while self.token().kind != Kind::End && self.raw() != ";" {
            let optional = self.take("OPTIONAL");
            let clause = if optional || self.raw().eq_ignore_ascii_case("MATCH") {
                self.expect("MATCH")?;
                Clause::Match {
                    optional,
                    patterns: self.comma(Self::pattern)?,
                    filter: self.after("WHERE")?,
                }
            } else if self.take("CREATE") {
                Clause::Create(self.comma(Self::pattern)?)
            } else if self.take("MERGE") {
                self.merge()?
            } else if self.take("SET") {
                Clause::Set {
                    assignments: self.assignments(false)?,
                    references: Vec::new(),
                }
            } else if self.take("REMOVE") {
                Clause::Set {
                    assignments: self.assignments(true)?,
                    references: Vec::new(),
                }
            } else if self.take("UNWIND") {
                let expr = self.expr()?;
                self.expect("AS")?;
                Clause::Unwind {
                    expr,
                    var: self.ident()?,
                }
            } else if self.take("WITH") {
                Clause::With(self.projection(true)?)
            } else if self.take("RETURN") {
                clauses.push(Clause::Return(self.projection(false)?));
                break;
            } else if self.raw().eq_ignore_ascii_case("DELETE")
                || self.raw().eq_ignore_ascii_case("DETACH")
            {
                let detach = self.take("DETACH");
                self.expect("DELETE")?;
                Clause::Delete {
                    detach,
                    vars: self.comma(Self::ident)?,
                }
            } else {
                return Err(self.err("expected query clause"));
            };
            clauses.push(clause);
        }
        match clauses.last() {
            None => Err(self.err("expected statement")),
            Some(Clause::With(_) | Clause::Match { .. } | Clause::Unwind { .. }) => {
                Err(self.err("expected RETURN or update"))
            }
            _ => Ok(Statement::Query(clauses)),
        }
    }

    fn assignments(&mut self, remove: bool) -> Result<Vec<Assignment>> {
        self.comma(|p| {
            let var = p.ident()?;
            p.expect(".")?;
            let property = p.ident()?;
            let value = if remove {
                Expr::Literal(Value::Null)
            } else {
                p.expect("=")?;
                p.expr()?
            };
            Ok(Assignment {
                var,
                property,
                value,
            })
        })
    }

    fn merge(&mut self) -> Result<Clause> {
        let pattern = self.pattern()?;
        let mut on_create = Vec::new();
        let mut on_match = Vec::new();
        while self.take("ON") {
            let branch = if self.take("CREATE") {
                &mut on_create
            } else {
                self.expect("MATCH")?;
                &mut on_match
            };
            if !branch.is_empty() {
                return Err(self.err("duplicate MERGE branch"));
            }
            self.expect("SET")?;
            *branch = self.assignments(false)?;
        }
        Ok(Clause::Merge(Box::new(Merge {
            pattern,
            on_create,
            on_match,
            references: Vec::new(),
        })))
    }

    fn after(&mut self, keyword: &str) -> Result<Option<Expr>> {
        self.take(keyword).then(|| self.expr()).transpose()
    }

    fn projection(&mut self, with: bool) -> Result<Projection> {
        let distinct = self.take("DISTINCT");
        let items = self.comma(|p| {
            let start = p.token().start;
            let expr = p.expr()?;
            let name = if p.take("AS") {
                p.ident()?
            } else {
                p.source[start..p.tokens[p.pos - 1].end].to_owned()
            };
            Ok((expr, name))
        })?;
        let order = if self.take("ORDER") {
            self.expect("BY")?;
            self.comma(|p| {
                let expr = p.expr()?;
                let descending = p.take("DESC") || p.take("DESCENDING");
                if !descending && !p.take("ASC") {
                    p.take("ASCENDING");
                }
                Ok((expr, descending))
            })?
        } else {
            Vec::new()
        };
        let skip = self.after("SKIP")?;
        let limit = self.after("LIMIT")?;
        let filter = if with { self.after("WHERE")? } else { None };
        Ok(Projection {
            items,
            distinct,
            order,
            skip,
            limit,
            filter,
        })
    }
}
