use super::pack;
use Fault::*;
use pavodb::{Params, Value, json};

pub(in crate::bolt) enum Request {
    Hello(Params),
    Logon(Params),
    Logoff,
    Reset,
    Quit,
    Run(String, Params, Params),
    Begin(Params),
    Fetch(Params, bool),
    Finish(bool),
}

pub(in crate::bolt) type Result<T> = std::result::Result<T, Fault>;

fn map(v: Option<Value>) -> Result<Params> {
    match v {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(Protocol),
    }
}

pub(super) fn decode(raw: &[u8]) -> Result<Request> {
    use Request::*;
    let (tag, fields) = pack::parse(raw)?;
    let mut args = fields.into_iter();
    Ok(match (tag, args.len()) {
        (0x01, 1) => Hello(map(args.next())?),
        (0x6a, 1) => Logon(map(args.next())?),
        (0x6b, 0) => Logoff,
        (0x02, 0) => Quit,
        (0x0f, 0) => Reset,
        (0x10, 3) => {
            let Some(Value::String(query)) = args.next() else {
                return Err(Protocol);
            };
            Run(query, map(args.next())?, map(args.next())?)
        }
        (0x11, 1) => Begin(map(args.next())?),
        (0x12 | 0x13, 0) => Finish(tag == 0x12),
        (0x2f | 0x3f, 1) => Fetch(map(args.next())?, tag == 0x2f),
        _ => return Err(Protocol),
    })
}

pub(super) fn success(meta: Value) -> Result<Vec<u8>> {
    Ok(pack::frame(0x70, Some(&meta), pack::MAX_RESPONSE)?)
}

#[derive(Clone, Copy, Debug)]
pub(in crate::bolt) enum Fault {
    Protocol,
    Unauthorized,
    Forbidden,
    Revoked,
    Timeout,
    BudgetExceeded,
    Invalid,
    Bookmark,
    Missing,
    Constraint,
    Unsupported,
    Syntax,
    Transaction,
    Storage,
    Execution,
    Goodbye,
}

impl From<pack::Fault> for Fault {
    fn from(f: pack::Fault) -> Self {
        match f {
            pack::Fault::Invalid => Protocol,
            pack::Fault::Unsupported => Unsupported,
            pack::Fault::Limit => BudgetExceeded,
        }
    }
}

impl From<pavodb::Error> for Fault {
    fn from(e: pavodb::Error) -> Self {
        match e.stage.as_str() {
            "parse" => Syntax,
            "bind" if e.message.starts_with("missing parameter ") => Missing,
            "bind" => Invalid,
            "cancelled" => Timeout,
            "budget" => BudgetExceeded,
            "constraint" => Constraint,
            "forbidden" => Forbidden,
            "unsupported" => Unsupported,
            "transaction" => Transaction,
            "storage" => Storage,
            _ => Execution,
        }
    }
}

impl Fault {
    pub(super) fn frame(self) -> Vec<u8> {
        // Do not disclose paths, hidden labels, values or policy details.
        let (code, message) = match self {
            Protocol => ("ClientError.Request.Invalid", "unexpected Bolt message"),
            Unauthorized => (
                "ClientError.Security.Unauthorized",
                "authentication rejected",
            ),
            Forbidden => ("ClientError.Security.Forbidden", "access denied"),
            Revoked => (
                "ClientError.Security.AuthorizationExpired",
                "session expired",
            ),
            Invalid => (
                "ClientError.Statement.SemanticError",
                "invalid statement or options",
            ),
            Bookmark => (
                "ClientError.Transaction.InvalidBookmark",
                "bookmarks unavailable",
            ),
            Timeout => (
                "ClientError.Transaction.TransactionTimedOut",
                "expired or cancelled",
            ),
            BudgetExceeded => ("ClientError.Request.Invalid", "transaction budget exceeded"),
            Missing => (
                "ClientError.Statement.ParameterMissing",
                "missing query parameter",
            ),
            Constraint => (
                "ClientError.Schema.ConstraintValidationFailed",
                "constraint violation",
            ),
            Unsupported => (
                "ClientError.Statement.TypeError",
                "unsupported type or operation",
            ),
            Syntax => (
                "ClientError.Statement.SyntaxError",
                "statement parse failed",
            ),
            Transaction => (
                "ClientError.Transaction.TransactionStartFailed",
                "transaction unavailable",
            ),
            Storage => (
                "DatabaseError.General.UnknownError",
                "storage failure, verify write outcome",
            ),
            Execution => ("ClientError.Statement.ExecutionFailed", "execution failed"),
            Goodbye => return Vec::new(),
        };
        pack::frame(
            0x7f,
            Some(&json!({"code":format!("Neo.{code}"),"message":message})),
            pack::MAX_RESPONSE,
        )
        .expect("bounded static failure")
    }
}
