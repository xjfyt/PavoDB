use super::*;
use std::{
    fs::{File, remove_file},
    io::Write,
};

struct Test(Arc<Host>);
impl Drop for Test {
    fn drop(&mut self) {
        remove_file(&self.0.path).unwrap();
    }
}

impl Test {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("pavo-bolt-{}-{name}.json", std::process::id()));
        let config = json!({"database":"db","version":1,"revision":1,"users":[
            {"principal":"writer","token":"w".repeat(32),"access":"write","procedures":["pavo.stats"]},
            {"principal":"reader","token":"r".repeat(32),"access":"projected","procedures":[],
             "scope":[{"table":"V","fields":["id"]}]}
        ]});
        let mut file = File::create_new(&path).unwrap();
        file.write_all(config.to_string().as_bytes()).unwrap();
        drop(file);
        let policy = Policy::load(&path).unwrap();
        let db = Database::memory();
        db.session()
            .execute("CREATE NODE TABLE V(id INT64 PRIMARY KEY)", Params::new())
            .unwrap();
        Self(Arc::new(Host {
            db,
            policy,
            path,
            generation: Arc::new(Mutex::new(0)),
            published: tokio::sync::watch::channel(()).0,
        }))
    }
    fn count(&self) -> Value {
        self.0
            .db
            .session()
            .execute("MATCH (v:V) RETURN count(*)", Params::new())
            .unwrap()
            .rows[0][0]
            .clone()
    }
    fn login(&self, user: &str) -> Connection {
        let mut conn = Connection::new(self.0.clone(), 1);
        ok(
            &mut conn,
            Request::Hello(params(json!({"user_agent":"test"}))),
        );
        ok(
            &mut conn,
            Request::Logon(params(json!({"scheme":"basic","principal":user,
            "credentials":user[..1].repeat(32)}))),
        );
        conn
    }
}

fn params(v: Value) -> Params {
    v.as_object().unwrap().clone()
}

fn run(q: &str) -> Request {
    Request::Run(q.to_owned(), Params::new(), Params::new())
}

fn fetch(n: i64) -> Request {
    Request::Fetch(params(json!({"n":n})), false)
}

fn send(c: &mut Connection, req: Request) -> Reply {
    let (_, limit) = c.prepare(&[0xb0, 0x0f]);
    c.process(Ok(req), limit, false)
}

fn ok(c: &mut Connection, req: Request) -> Vec<Value> {
    let reply = send(c, req);
    assert!(!reply.close);
    let mut rest = reply.bytes.as_slice();
    let mut rows = Vec::new();
    loop {
        let n = u16::from_be_bytes([rest[0], rest[1]]) as usize;
        let (signature, mut fields) = pack::parse(&rest[2..n + 2]).unwrap();
        rest = &rest[n + 4..];
        if signature == 0x70 {
            assert!(rest.is_empty());
            return rows;
        }
        assert_eq!(signature, 0x71, "{fields:?}");
        rows.push(fields.pop().unwrap());
    }
}

#[test]
fn publish_only_after_last_pull_and_reset_on_error() {
    let fixture = Test::new("publish");
    let mut c = fixture.login("writer");
    let query = "UNWIND [1,2] AS i CREATE (v:V {id:i}) RETURN v.id ORDER BY v.id";
    ok(&mut c, run(query));
    assert_eq!(ok(&mut c, fetch(1)), [json!([1])]);
    assert_eq!(fixture.count(), 0);
    ok(&mut c, Request::Reset);
    assert_eq!(fixture.count(), 0);
    ok(&mut c, run(query));
    ok(&mut c, Request::Fetch(params(json!({"n":1})), true));
    assert_eq!(ok(&mut c, fetch(-1)), [json!([2])]);
    assert_eq!(fixture.count(), 2);
    ok(&mut c, Request::Begin(Params::new()));
    ok(&mut c, run("CREATE (:V {id:3})"));
    ok(&mut c, fetch(-1));
    assert_eq!(
        send(&mut c, run("RETURN $missing AS m")).bytes,
        Missing.frame()
    );
    assert_eq!(send(&mut c, Request::Finish(true)).bytes[3], 0x7e);
    assert_eq!(fixture.count(), 2);
    ok(&mut c, Request::Reset);
    ok(&mut c, Request::Logoff);
    assert!(send(&mut c, run("RETURN 1")).close);
}

#[test]
fn stale_cursors_never_survive_scope_changes_or_reuse() {
    let fixture = Test::new("scope");
    let mut reader = fixture.login("reader");
    assert_eq!(
        send(&mut reader, run("CALL pavo.stats()")).bytes,
        Forbidden.frame()
    );
    ok(&mut reader, Request::Reset);
    ok(&mut reader, run("RETURN 7"));
    let mut writer = fixture.login("writer");
    ok(&mut writer, run("CREATE (:V {id:7})"));
    ok(&mut writer, fetch(-1));
    let stale = send(&mut reader, fetch(-1));
    assert_eq!(stale.bytes, Revoked.frame());
    assert!(stale.close);
    let mut reader = fixture.login("reader");
    ok(&mut reader, run("MATCH (v:V) RETURN v.id"));
    assert_eq!(send(&mut reader, fetch(-1)).generation, Some(1));
    ok(&mut writer, Request::Begin(Params::new()));
    ok(&mut writer, run("RETURN 1"));
    ok(&mut writer, run("RETURN 2"));
    assert_eq!(ok(&mut writer, fetch(-1)), [json!([2])]);
    let page = Request::Fetch(params(json!({"n":-1,"qid":0})), false);
    assert_eq!(ok(&mut writer, page), [json!([1])]);
    ok(&mut writer, Request::Finish(true));
    ok(&mut writer, Request::Begin(Params::new()));
    ok(&mut writer, run("RETURN 3"));
    let old = Request::Fetch(params(json!({"n":-1,"qid":0})), false);
    assert_eq!(send(&mut writer, old).bytes, Invalid.frame());
    ok(&mut writer, Request::Reset);
    assert!(send(&mut writer, Request::Quit).bytes.is_empty());
}

#[test]
fn publication_wakes_scoped_readers_and_withdrawal_drops_buffered_rows() {
    let f = Test::new("publication-interrupt");
    let mut changes = f.0.published.subscribe();
    let mut reader = f.login("reader");
    let mut writer = f.login("writer");
    assert!(!writer.projected_operation(&Ok(run("RETURN 1"))));
    assert!(reader.projected_operation(&Ok(run("RETURN 1"))));
    assert!(!reader.projected_operation(&Ok(Request::Reset)));
    ok(&mut reader, run("UNWIND [1,2,3] AS i RETURN i"));
    assert!(reader.projected());
    assert_eq!(ok(&mut reader, fetch(1)), [json!([1])]);
    ok(&mut writer, Request::Begin(Params::new()));
    ok(&mut writer, run("CREATE (:V {id:7})"));
    ok(&mut writer, fetch(-1));
    ok(&mut writer, Request::Finish(false));
    assert!(!changes.has_changed().unwrap());
    ok(&mut writer, run("CREATE (:V {id:8})"));
    assert!(!changes.has_changed().unwrap());
    ok(&mut writer, fetch(-1));
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    reader.withdraw();
    assert!(reader.tx.is_none());
    let stale = send(&mut reader, fetch(-1));
    assert_eq!(stale.bytes, Revoked.frame());
    assert!(stale.close);
    let mut fresh = f.login("reader");
    ok(&mut fresh, run("MATCH (v:V) RETURN v.id"));
    assert_eq!(ok(&mut fresh, fetch(-1)), [json!([8])]);
    assert!(!changes.has_changed().unwrap());
}

#[test]
fn expiry_rollback_disconnect_or_bad_policy_immediately_release_writer() {
    let f = Test::new("stop");
    for case in 0..5 {
        let mut c = f.login("writer");
        ok(&mut c, Request::Begin(Params::new()));
        ok(&mut c, run("CREATE (:V {id:42})"));
        ok(&mut c, fetch(-1));
        assert!(c.deadline().is_some());
        assert!(f.0.db.session().begin(false).is_err());
        match case {
            0 => ok(&mut c, Request::Finish(false)),
            1 => {
                drop(c);
                vec![]
            }
            2 => {
                c.expire();
                assert_eq!(send(&mut c, Request::Finish(true)).bytes, Timeout.frame());
                vec![]
            }
            3 => {
                let (_, limit) = c.prepare(&[0xb0, 0x12]);
                limit.budget.cancel();
                assert_eq!(send(&mut c, Request::Finish(true)).bytes, Timeout.frame());
                vec![]
            }
            _ => {
                std::fs::write(&f.0.path, "{}").unwrap();
                assert_eq!(send(&mut c, Request::Finish(true)).bytes, Revoked.frame());
                vec![]
            }
        };
        assert!(f.0.db.session().begin(false).is_ok());
        assert_eq!(f.count(), 0);
    }
}
