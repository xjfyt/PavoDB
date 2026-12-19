//! Authority is a single operator-managed local file. A connection pins the
//! exact policy it authenticated against. Replacements revoke existing grants.
use super::pack::MAX_RESPONSE;
use pavodb::{Budget, Params, ProjectedTable, Value};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use subtle::ConstantTimeEq;

const MAX_POLICY: u64 = 65_536;
const MAX_STEPS: usize = 2_000_000;
const MAX_BYTES: usize = 128 * 1024 * 1024;

pub(super) struct Policy {
    source: Vec<u8>,
    retired: AtomicBool,
    pub revision: u64,
    pub database: String,
    users: BTreeMap<String, Arc<Grant>>,
}

pub(super) struct Grant {
    token: String,
    pub write: bool,
    pub scope: Option<BTreeMap<String, ProjectedTable>>,
    pub procedures: BTreeSet<String>,
    pub timeout: Duration,
    pub output: usize,
    steps: usize,
    bytes: usize,
}

impl Grant {
    pub fn budget(&self) -> Budget {
        Budget::new(self.steps, self.bytes)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    version: u8,
    revision: u64,
    database: String,
    users: Vec<User>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Access {
    Write,
    Read,
    Projected,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct User {
    principal: String,
    token: String,
    access: Access,
    scope: Option<Vec<Table>>,
    procedures: Vec<String>,
    max_steps: Option<usize>,
    max_bytes: Option<usize>,
    max_output: Option<usize>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    table: String,
    fields: Vec<String>,
    #[serde(default)]
    equals: Vec<Predicate>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Predicate {
    field: String,
    value: Value,
}

fn scope(tables: Vec<Table>) -> Option<BTreeMap<String, ProjectedTable>> {
    let mut result = BTreeMap::new();
    for table in tables {
        let mut fields = BTreeSet::new();
        for f in table.fields {
            if f.is_empty() || f.starts_with('_') || !fields.insert(f) {
                return None;
            }
        }
        let mut equals = Params::new();
        for term in table.equals {
            if term.field.is_empty()
                || term.field.starts_with('_')
                || matches!(term.value, Value::Null | Value::Array(_) | Value::Object(_))
                || equals.insert(term.field, term.value).is_some()
            {
                return None;
            }
        }
        if table.table.is_empty()
            || result
                .insert(table.table, ProjectedTable { fields, equals })
                .is_some()
        {
            return None;
        }
    }
    Some(result)
}

fn read(path: &Path) -> Option<Vec<u8>> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_POLICY + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= MAX_POLICY as usize).then_some(bytes)
}

fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len()) && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}

impl Policy {
    pub fn load(path: &Path) -> Option<Self> {
        Self::parse(read(path)?)
    }

    pub fn current(&self, path: &Path) -> bool {
        // One connection may observe an invalid or intermediate file before
        // the monitor's next tick. Restoring the original bytes must never
        // reactivate any grant pinned to this generation.
        if self.retired.load(Ordering::Acquire) {
            return false;
        }
        if !read(path).is_some_and(|v| v == self.source) {
            self.retired.store(true, Ordering::Release);
            return false;
        }
        !self.retired.load(Ordering::Acquire)
    }

    pub fn writable(&self) -> bool {
        self.users.values().any(|u| u.write)
    }

    pub fn authenticate(&self, auth: &Params) -> Option<Arc<Grant>> {
        if auth.len() != 3 || auth.get("scheme")?.as_str()? != "basic" {
            return None;
        }
        let user = self.users.get(auth.get("principal")?.as_str()?)?;
        let credential = auth.get("credentials")?.as_str()?;
        bool::from(user.token.as_bytes().ct_eq(credential.as_bytes())).then(|| user.clone())
    }

    fn parse(source: Vec<u8>) -> Option<Self> {
        let Rules {
            version,
            revision,
            database,
            users,
        } = serde_json::from_slice(&source).ok()?;
        if version != 1
            || revision == 0
            || !valid_name(&database)
            || users.is_empty()
            || users.len() > 128
        {
            return None;
        }
        let mut grants: BTreeMap<String, Arc<Grant>> = BTreeMap::new();
        for user in users {
            let token = user.token;
            let steps = user.max_steps.unwrap_or(MAX_STEPS);
            let bytes = user.max_bytes.unwrap_or(MAX_BYTES);
            let output = user.max_output.unwrap_or(MAX_RESPONSE);
            let millis = user.timeout_ms.unwrap_or(15_000);
            if !valid_name(&user.principal)
                || !(32..=256).contains(&token.len())
                || !token.bytes().all(|b| b.is_ascii_graphic())
                || grants.values().any(|g| g.token == token)
                || !(1..=MAX_STEPS).contains(&steps)
                || !(1..=MAX_BYTES).contains(&bytes)
                || !(64..=MAX_RESPONSE).contains(&output)
                || !(10..=120_000).contains(&millis)
            {
                return None;
            }
            let mut procedures = BTreeSet::new();
            for name in user.procedures {
                if !valid_name(&name) || !procedures.insert(name.to_ascii_lowercase()) {
                    return None;
                }
            }
            let scope = match (&user.access, user.scope) {
                (Access::Projected, Some(tables)) => Some(scope(tables)?),
                (Access::Read | Access::Write, None) => None,
                _ => return None,
            };
            let grant = Grant {
                token,
                write: user.access == Access::Write,
                scope,
                procedures,
                timeout: Duration::from_millis(millis),
                output,
                steps,
                bytes,
            };
            if grants.insert(user.principal, Arc::new(grant)).is_some() {
                return None;
            }
        }
        Some(Self {
            source,
            retired: AtomicBool::new(false),
            revision,
            database,
            users: grants,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pavodb::json;

    fn rules() -> Value {
        json!({"version":1,"revision":7,"database":"db",
            "users":[{"principal":"A","token":"x".repeat(32),"access":"projected",
             "scope":[{"table":"V","fields":["id"],"equals":[{"field":"org","value":"A"}]}],
             "procedures":["pavo.stats"],"maxSteps":2,"timeoutMs":300,"maxOutput":512}]})
    }

    fn policy(v: Value) -> Option<Policy> {
        Policy::parse(v.to_string().into_bytes())
    }

    #[test]
    fn explicit_identity_and_limits() {
        let path =
            std::env::temp_dir().join(format!("pavo-policy-{}-test.json", std::process::id()));
        let file = File::create_new(&path).unwrap();
        std::io::Write::write_all(&mut &file, rules().to_string().as_bytes()).unwrap();
        drop(file);
        let p = Policy::load(&path).unwrap();
        assert!(p.current(&path));
        std::fs::remove_file(&path).unwrap();
        assert!(!p.current(&path));
        assert_eq!(p.revision, 7);
        assert_eq!(p.database, "db");
        assert!(!p.writable());
        let mut auth = json!({"principal":"A","scheme":"basic","credentials":"x".repeat(32)});
        let g = p.authenticate(auth.as_object().unwrap()).unwrap();
        assert_eq!(g.timeout, Duration::from_millis(300));
        assert_eq!(g.output, 512);
        assert!(g.procedures.contains("pavo.stats"));
        assert_eq!(g.scope.as_ref().unwrap()["V"].equals["org"], "A");
        assert!(g.budget().tick(3).is_err());
        auth["credentials"] = json!("y".repeat(32));
        assert!(p.authenticate(auth.as_object().unwrap()).is_none());
        auth["credentials"] = json!("x".repeat(32));
        auth["principal"] = json!("B");
        assert!(p.authenticate(auth.as_object().unwrap()).is_none());
    }

    #[test]
    fn malformed_identity_or_scope_never_widens_access() {
        for (field, v) in [
            ("token", json!("short")),
            ("principal", json!("")),
            ("access", json!("read")),
            ("access", json!("write")),
            ("scope", Value::Null),
            (
                "scope",
                json!([{"table":"V","fields":[],"equals":[{"field":"org","value":null}]}]),
            ),
            ("maxSteps", json!(0)),
            ("maxBytes", json!(MAX_BYTES + 1)),
            ("maxOutput", json!(1)),
            ("timeoutMs", json!(1)),
            ("typo", json!(1)),
            ("procedures", json!(["a", "A"])),
        ] {
            let mut data = rules();
            data["users"][0][field] = v;
            assert!(policy(data).is_none(), "{field}");
        }
        let mut data = rules();
        let users = data["users"].as_array_mut().unwrap();
        users.push(users[0].clone());
        users[1]["principal"] = json!("B");
        assert!(policy(data.clone()).is_none());
        data["users"][1]["token"] = json!("y".repeat(32));
        assert!(policy(data.clone()).is_some());
        data["users"][1]["principal"] = json!("A");
        assert!(policy(data).is_none());
    }
}
