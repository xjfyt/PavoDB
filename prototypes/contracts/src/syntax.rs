use super::Value;
use serde::{Deserialize, Serialize};
/// Reserved object key in queries built with temporal scalar support.
pub const TEMPORAL_TAG: &str = "_pavoTemporal";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TemporalKind {
    Date,
    LocalTime,
    Time,
    LocalDateTime,
    DateTime,
    Duration,
}

impl TemporalKind {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "date" => Self::Date,
            "localtime" => Self::LocalTime,
            "time" => Self::Time,
            "localdatetime" => Self::LocalDateTime,
            "datetime" => Self::DateTime,
            "duration" => Self::Duration,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Date => "date",
            Self::LocalTime => "localtime",
            Self::Time => "time",
            Self::LocalDateTime => "localdatetime",
            Self::DateTime => "datetime",
            Self::Duration => "duration",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    #[serde(default, skip_serializing_if = "Constraints::is_empty")]
    pub constraints: Constraints,
    pub name: String,
    pub fields: Vec<Field>,
    pub primary_key: Option<String>,
    pub endpoints: Vec<(String, String)>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub name: String,
    pub ty: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Statement {
    CreateTable { schema: Schema, if_not_exists: bool },
    Call { name: String, args: Vec<Expr> },
    Query(Vec<Clause>),
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Clause {
    Match {
        optional: bool,
        patterns: Vec<Pattern>,
        filter: Option<Expr>,
    },
    Create(Vec<Pattern>),
    Merge(Box<Merge>),
    Set {
        assignments: Vec<Assignment>,
        /// Bound entity and path variables. Never infer identity from a user map.
        references: Vec<String>,
    },
    Delete {
        detach: bool,
        vars: Vec<String>,
    },
    With(Projection),
    Return(Projection),
    Unwind {
        expr: Expr,
        var: String,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Assignment {
    pub var: String,
    pub change: PropertyChange,
}

/// A field assignment, literal patch, or an expression supplying an object.
/// A literal patch evaluates all fields against the same pre-update row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PropertyChange {
    Field(String, Expr),
    Fields(Vec<(String, Expr)>),
    Patch(Expr),
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Merge {
    pub pattern: Pattern,
    pub on_create: Vec<Assignment>,
    pub on_match: Vec<Assignment>,
    pub references: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Projection {
    pub items: Vec<(Expr, String)>,
    pub distinct: bool,
    pub order: Vec<(Expr, bool)>,
    pub skip: Option<Expr>,
    pub limit: Option<Expr>,
    pub filter: Option<Expr>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pattern {
    pub var: Option<String>,
    pub start: NodePattern,
    pub hops: Vec<(RelPattern, NodePattern)>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodePattern {
    pub var: Option<String>,
    pub label: Option<String>,
    pub props: Vec<(String, Expr)>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RelPattern {
    pub var: Option<String>,
    pub label: Option<String>,
    pub props: Vec<(String, Expr)>,
    pub direction: Direction,
    pub range: Option<Range>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Copy)]
pub enum Direction {
    Out,
    In,
    Both,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub min: usize,
    pub max: Option<usize>,
    pub mode: Mode,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Copy)]
pub enum Mode {
    Walk,
    Trail,
    Acyclic,
    Shortest,
    AllShortest,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Expr {
    Literal(Value),
    Param(String),
    Var(String),
    Property(String, String),
    Star,
    List(Vec<Expr>),
    Map(Vec<(String, Expr)>),
    Index(Box<Expr>, Box<Expr>),
    Slice(Box<SliceExpr>),
    Call(String, Vec<Expr>),
    Binary(Box<Expr>, String, Box<Expr>),
    Unary(String, Box<Expr>),
    Case(Box<CaseExpr>),
    Quantified(Box<QuantifierExpr>),
    Comprehension(Box<ComprehensionExpr>),
    Subquery(Box<ReadSubquery>),
    /// Only valid as the single argument of an aggregate call.
    Distinct(Box<Expr>),
}

/// A read-only pattern, with no representation for procedures or writes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadSubquery {
    pub kind: ReadKind,
    pub pattern: Pattern,
    pub filter: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadKind {
    Exists,
    Count,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComprehensionExpr {
    pub var: String,
    pub input: Expr,
    pub filter: Option<Expr>,
    pub projection: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SliceExpr {
    pub list: Expr,
    /// An omitted bound differs from an explicit NULL.
    pub start: Option<Expr>,
    pub end: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quantifier {
    All,
    Any,
    None,
    Single,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuantifierExpr {
    pub kind: Quantifier,
    /// Bound only in the predicate. The input sees the outer scope.
    pub var: String,
    pub input: Expr,
    pub predicate: Expr,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseExpr {
    /// Simple CASE compares this value to each WHEN. Searched CASE omits it.
    pub subject: Option<Expr>,
    pub branches: Vec<(Expr, Expr)>,
    pub fallback: Option<Expr>,
}

/// Local property constraints. Unique tuples containing NULL are not indexed.
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Constraints {
    pub required: std::collections::BTreeSet<String>,
    pub unique: Vec<Vec<String>>,
}

impl Constraints {
    pub fn is_empty(&self) -> bool {
        self.required.is_empty() && self.unique.is_empty()
    }
}

impl Schema {
    pub fn is_node(&self) -> bool {
        self.endpoints.is_empty()
    }
}
impl Statement {
    pub fn is_write(&self) -> bool {
        match self {
            Self::CreateTable { .. } => true,
            Self::Call { .. } => false,
            Self::Query(clauses) => clauses.iter().any(|c| {
                matches!(
                    c,
                    Clause::Create(_)
                        | Clause::Merge(_)
                        | Clause::Set { .. }
                        | Clause::Delete { .. }
                )
            }),
        }
    }
}
