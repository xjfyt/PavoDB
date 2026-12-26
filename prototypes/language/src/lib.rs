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

/// A complete input, preserving the single-statement AST for each branch.
#[derive(Clone, Debug, PartialEq)]
pub enum Parsed {
    Single(Statement),
    Union {
        branches: Vec<Statement>,
        mode: UnionMode,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnionMode {
    Distinct,
    All,
    /// The binder rejects chains that mix UNION with UNION ALL.
    Mixed,
}

impl Parsed {
    pub fn is_write(&self) -> bool {
        match self {
            Self::Single(stmt) => stmt.is_write(),
            Self::Union { branches, .. } => branches.iter().any(Statement::is_write),
        }
    }
}

/// Parse a single branch or table definition. Does not accept a compound query.
pub fn parse(query: &str) -> Result<Statement> {
    let mut parser = Parser::new(query)?;
    let statement = parser.statement()?;
    parser.end()?;
    Ok(statement)
}

/// Extract parameter tokens without interpreting strings, comments or quoted identifiers.
/// This is a lexical operation. Use parse_compound to validate the full syntax.
pub fn parameter_names(query: &str) -> Result<Vec<String>> {
    collect_parameters(&mut Parser::new(query)?)
}

fn collect_parameters(parser: &mut Parser<'_>) -> Result<Vec<String>> {
    let mut names = std::collections::BTreeSet::new();
    while parser.token().kind != Kind::End {
        if parser.take("$") {
            names.insert(parser.ident()?);
        } else {
            parser.pos += 1;
        }
    }
    Ok(names.into_iter().collect())
}

/// Parse one statement, optionally consisting of a chain of UNION branches.
/// The lexer, source positions and input limits are shared by all branches.
pub fn parse_compound(query: &str) -> Result<Parsed> {
    compound(&mut Parser::new(query)?)
}

/// Parse a complete statement and collect sorted, distinct parameter names.
/// Validate the grammar first so errors match [`parse_compound`]. Both
/// operations use the same tokens and byte offsets from the original input.
pub fn parse_with_parameters(query: &str) -> Result<(Parsed, Vec<String>)> {
    let mut parser = Parser::new(query)?;
    let parsed = compound(&mut parser)?;
    let names = if query.as_bytes().contains(&b'$') {
        // The lexer stores immutable spans. Only name extraction needs to
        // walk the tokens again, without reparsing the statement.
        parser.pos = 0;
        collect_parameters(&mut parser)?
    } else {
        Vec::new()
    };
    Ok((parsed, names))
}

fn compound(parser: &mut Parser<'_>) -> Result<Parsed> {
    let first = parser.statement()?;
    if !parser.take("UNION") {
        parser.end()?;
        return Ok(Parsed::Single(first));
    }
    let mut branches = vec![first];
    let mut mode = parser.union_mode();
    loop {
        if branches.len() >= 256 {
            return Err(parser.err("more than 256 UNION branches"));
        }
        branches.push(parser.statement()?);
        if !parser.take("UNION") {
            break;
        }
        if parser.union_mode() != mode {
            mode = UnionMode::Mixed;
        }
    }
    parser.end()?;
    Ok(Parsed::Union { branches, mode })
}

struct Parser<'a> {
    source: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    operators: usize,
    in_subquery: bool,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Result<Self> {
        if source.len() > 1_048_576 {
            return Err(syntax(0, "statement exceeds 1 MiB"));
        }
        Ok(Self {
            source,
            tokens: lexer::lex(source)?,
            pos: 0,
            operators: 0,
            in_subquery: false,
        })
    }

    fn union_mode(&mut self) -> UnionMode {
        if self.take("ALL") {
            UnionMode::All
        } else {
            UnionMode::Distinct
        }
    }

    fn statement(&mut self) -> Result<Statement> {
        if self.take("CALL") {
            let mut name = self.ident()?;
            while self.take(".") {
                name.push('.');
                name.push_str(&self.ident()?);
            }
            self.expect("(")?;
            let args = self.arguments(")", 0)?;
            if self.take("RETURN") {
                self.expect("*")?;
            }
            return Ok(Statement::Call { name, args });
        }
        if self.take("CREATE") {
            if self.take("NODE") {
                return self.ddl(true);
            }
            if self.take("REL") {
                return self.ddl(false);
            }
            self.pos -= 1;
        }
        self.query()
    }

    fn end(&mut self) -> Result<()> {
        self.take(";");
        if self.token().kind != Kind::End {
            return Err(self.err("unexpected input after statement"));
        }
        Ok(())
    }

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
        let mut constraints = Constraints::default();
        loop {
            if !node && self.take("FROM") {
                let src = self.ident()?;
                self.expect("TO")?;
                endpoints.push((src, self.ident()?));
            } else if self.raw().eq_ignore_ascii_case("UNIQUE")
                && self
                    .tokens
                    .get(self.pos + 1)
                    .is_some_and(|t| &self.source[t.start..t.end] == "(")
            {
                self.pos += 2;
                constraints.unique.push(self.comma(Self::ident)?);
                self.expect(")")?;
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
                if self.take("NOT") {
                    self.expect("NULL")?;
                    constraints.required.insert(name.clone());
                }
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
                constraints,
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
        while self.token().kind != Kind::End
            && self.raw() != ";"
            && !self.raw().eq_ignore_ascii_case("UNION")
        {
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
            let change = if p.take(".") {
                let property = p.ident()?;
                let expr = if remove {
                    Expr::Literal(Value::Null)
                } else {
                    p.expect("=")?;
                    p.expr()?
                };
                PropertyChange::Field(property, expr)
            } else if remove {
                return Err(p.err("REMOVE expects a property"));
            } else {
                let patch = p.take("+=");
                if !patch {
                    p.expect("=")?;
                }
                if p.raw() == "{" {
                    PropertyChange::Fields(p.properties()?)
                } else if patch {
                    PropertyChange::Patch(p.expr()?)
                } else {
                    return Err(p.err("use += for an object expression"));
                }
            };
            Ok(Assignment { var, change })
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
