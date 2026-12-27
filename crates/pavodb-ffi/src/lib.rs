//! Version 1 of the C embedding interface. See include/pavodb.h.
//! No Rust pointers or allocator-owned buffers escape the library.
#![deny(unsafe_op_in_unsafe_fn)]

use pavodb::{Budget, Database, Error, Output, Params, Prepared, Result, Session, json};
use std::collections::HashMap;
use std::ffi::c_char;
use std::io::{self, Write};
use std::panic::{UnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex, TryLockError};

const OK: u32 = 0;
const ERROR: u32 = 1;
const INTERNAL: u32 = 2;
const MIB: usize = 1024 * 1024;

#[repr(C)]
pub struct Reply {
    status: u32,
    reserved: u32,
    handle: u64,
}

fn invalid(reason: &str) -> Error {
    Error::new("ffi", reason)
}

struct State {
    session: Session,
    // Request decoding and result encoding can fail outside of Session::run.
    rollback_only: bool,
}

struct Connection {
    state: Mutex<State>,
    active: Mutex<Option<Budget>>,
}

enum Object {
    Database(Database),
    Connection(Box<Connection>),
    Plan(Box<Prepared>),
    Document(Vec<u8>),
}

// IDs are never recycled in one loaded instance of the library. The mutex
// guards only the mapping, never parsing, engine calls, I/O, or object drops.
#[derive(Default)]
struct Registry {
    last: u64,
    objects: HashMap<u64, Arc<Object>>,
}
static OBJECTS: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

fn register(obj: Object) -> Result<u64> {
    let mut registry = OBJECTS
        .lock()
        .map_err(|_| invalid("registry unavailable"))?;
    let id = registry
        .last
        .checked_add(1)
        .ok_or_else(|| invalid("handle exhaustion"))?;
    registry.last = id;
    registry.objects.insert(id, Arc::new(obj));
    Ok(id)
}

fn get(id: u64) -> Result<Arc<Object>> {
    OBJECTS
        .lock()
        .map_err(|_| invalid("registry unavailable"))?
        .objects
        .get(&id)
        .cloned()
        .ok_or_else(|| invalid("invalid handle"))
}

fn guard<T>(fallback: T, f: impl FnOnce() -> T + UnwindSafe) -> T {
    match catch_unwind(f) {
        Ok(value) => value,
        Err(payload) => {
            // A foreign panic payload may itself have a panicking destructor.
            std::mem::forget(payload);
            fallback
        }
    }
}

fn reply(f: impl FnOnce() -> Result<u64> + UnwindSafe) -> Reply {
    let fatal = || Reply {
        status: INTERNAL,
        reserved: 0,
        handle: 0,
    };
    guard(fatal(), || match f() {
        Ok(handle) => Reply {
            status: OK,
            reserved: 0,
            handle,
        },
        Err(error) => {
            let mut bytes = json!({"stage":error.stage, "error":error.message})
                .to_string()
                .into_bytes();
            bytes.push(0);
            match register(Object::Document(bytes)) {
                Ok(handle) => Reply {
                    status: ERROR,
                    reserved: 0,
                    handle,
                },
                Err(_) => fatal(),
            }
        }
    })
}

fn with_session(id: u64, f: impl FnOnce(&mut State, &Connection) -> Result<u64>) -> Result<u64> {
    let obj = get(id)?;
    let Object::Connection(conn) = obj.as_ref() else {
        return Err(invalid("expected session"));
    };
    let mut state = conn.state.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => invalid("session busy"),
        TryLockError::Poisoned(_) => invalid("session unavailable after panic"),
    })?;
    f(&mut state, conn)
}

// Safety: for nonzero len, ptr must refer to one readable, immutable byte
// range of length len for the returned borrow. Callers keep it inside the ABI call.
unsafe fn utf8<'a>(ptr: *const c_char, len: usize, limit: usize) -> Result<&'a str> {
    if len == 0 {
        return Ok("");
    }
    if len > limit || ptr.is_null() {
        return Err(invalid("null or oversized input"));
    }
    // SAFETY: the caller supplies a readable range, with len bounded below isize::MAX.
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) };
    std::str::from_utf8(bytes).map_err(|_| invalid("expected UTF-8"))
}

struct Bounded(Vec<u8>);
impl Write for Bounded {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > 16 * MIB - self.0.len() {
            return Err(io::Error::other("encoded result exceeds 16 MiB"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn document(out: Output) -> Result<u64> {
    // Serialize by reference; avoid constructing a second graph-shaped Value.
    let mut dst = Bounded(Vec::new());
    let mut encode = || -> io::Result<()> {
        dst.write_all(b"{\"columns\":")?;
        serde_json::to_writer(&mut dst, &out.columns)?;
        dst.write_all(b",\"rows\":")?;
        serde_json::to_writer(&mut dst, &out.rows)?;
        dst.write_all(b"}")
    };
    encode().map_err(|e| Error::new("budget", e.to_string()))?;
    dst.0.push(0);
    register(Object::Document(dst.0))
}

fn run(state: &mut State, conn: &Connection, plan: &Prepared, parameters: &str) -> Result<u64> {
    if plan.is_write() && !state.session.in_transaction() {
        return Err(Error::new(
            "transaction",
            "writes require an explicit transaction",
        ));
    }
    let params = if parameters.is_empty() {
        Params::new()
    } else {
        pavodb::check_json_integers(parameters.as_bytes()).map_err(invalid)?;
        let Ok(pavodb::Value::Object(params)) = pavodb::unique_json(parameters.as_bytes()) else {
            return Err(invalid("expected JSON parameter object with unique fields"));
        };
        params
    };
    let budget = Budget::default();
    let active = || {
        conn.active
            .lock()
            .map_err(|_| invalid("session unavailable"))
    };
    *active()? = Some(budget.clone());
    let result = state.session.run_with_budget(plan, params, &budget);
    *active()? = None;
    document(result?)
}

fn execute(id: u64, f: impl FnOnce(&mut State, &Connection) -> Result<u64>) -> Result<u64> {
    with_session(id, |state, conn| {
        if state.rollback_only {
            return Err(Error::new("transaction", "rollback required"));
        }
        let result = f(state, conn);
        if result.is_err() && state.session.in_transaction() {
            // Decode and encode errors happen outside run_with_budget. They
            // must release the writer even if the host postpones rollback.
            state.session.mark_rollback_only();
            state.rollback_only = true;
        }
        result
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pavodb_v1_version() -> u32 {
    1
}

/// # Safety
/// A nonempty path must be readable and immutable for path_len bytes until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pavodb_v1_open(path: *const c_char, path_len: usize, mode: u32) -> Reply {
    reply(|| {
        // SAFETY: path is borrowed only during the call.
        let p = unsafe { utf8(path, path_len, 65536)? };
        let db = match mode {
            0 if p.is_empty() => Database::memory(),
            1 if !p.is_empty() => Database::open_read_only(p)?,
            2 if !p.is_empty() => Database::open(p)?,
            3 if !p.is_empty() => Database::create_new(p)?,
            4 if !p.is_empty() => Database::open_existing(p)?,
            _ => return Err(invalid("invalid open mode or path")),
        };
        register(Object::Database(db))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pavodb_v1_session(database: u64) -> Reply {
    reply(|| {
        let obj = get(database)?;
        let Object::Database(db) = obj.as_ref() else {
            return Err(invalid("expected database"));
        };
        register(Object::Connection(Box::new(Connection {
            state: Mutex::new(State {
                session: db.session(),
                rollback_only: false,
            }),
            active: Mutex::new(None),
        })))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pavodb_v1_begin(session: u64, read_only: u32) -> Reply {
    reply(|| {
        with_session(session, |state, _| {
            if read_only > 1 {
                return Err(invalid("read_only must be 0 or 1"));
            }
            state.session.begin(read_only == 1)?;
            Ok(0)
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pavodb_v1_commit(session: u64) -> Reply {
    reply(|| {
        with_session(session, |state, _| {
            if state.rollback_only {
                return Err(Error::new("transaction", "rollback required"));
            }
            state.session.commit()?;
            Ok(0)
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pavodb_v1_rollback(session: u64) -> Reply {
    reply(|| {
        with_session(session, |state, _| {
            state.session.rollback()?;
            state.rollback_only = false;
            Ok(0)
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pavodb_v1_cancel(session: u64) -> Reply {
    reply(|| {
        let obj = get(session)?;
        let Object::Connection(conn) = obj.as_ref() else {
            return Err(invalid("expected session"));
        };
        if let Some(b) = conn
            .active
            .lock()
            .map_err(|_| invalid("session unavailable"))?
            .as_ref()
        {
            b.cancel()
        }
        Ok(0)
    })
}

/// # Safety
/// The query byte range must remain readable and immutable until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pavodb_v1_prepare(
    session: u64,
    query: *const c_char,
    query_len: usize,
) -> Reply {
    reply(|| {
        with_session(session, |state, _| {
            // SAFETY: the parsed tree owns all fields and cannot retain the input.
            let text = unsafe { utf8(query, query_len, MIB)? };
            register(Object::Plan(Box::new(state.session.prepare(text)?)))
        })
    })
}

/// # Safety
/// Both nonempty byte ranges must remain readable and immutable until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pavodb_v1_query(
    session: u64,
    query: *const c_char,
    query_len: usize,
    params: *const c_char,
    params_len: usize,
) -> Reply {
    reply(|| {
        execute(session, |state, conn| {
            // SAFETY: both strings are consumed synchronously inside this call.
            let (text, parameters) = unsafe {
                (
                    utf8(query, query_len, MIB)?,
                    utf8(params, params_len, 4 * MIB)?,
                )
            };
            let plan = state.session.prepare(text)?;
            run(state, conn, &plan, parameters)
        })
    })
}

/// # Safety
/// The nonempty parameter range must remain readable and immutable until return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pavodb_v1_run(
    session: u64,
    plan: u64,
    params: *const c_char,
    params_len: usize,
) -> Reply {
    reply(|| {
        execute(session, |state, conn| {
            let obj = get(plan)?;
            let Object::Plan(plan) = obj.as_ref() else {
                return Err(invalid("expected plan"));
            };
            // SAFETY: parameter bytes are read only within this call.
            run(state, conn, plan, unsafe {
                utf8(params, params_len, 4 * MIB)?
            })
        })
    })
}

/// # Safety
/// If dst is non-null it must point to a writable region of capacity bytes,
/// exclusively owned by the caller until return. A null destination probes size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pavodb_v1_copy_json(
    document: u64,
    dst: *mut c_char,
    capacity: usize,
) -> usize {
    guard(0, || {
        let Ok(obj) = get(document) else { return 0 };
        let Object::Document(bytes) = obj.as_ref() else {
            return 0;
        };
        if !dst.is_null() && capacity >= bytes.len() {
            // SAFETY: the source is private Rust storage, pinned by obj, and the
            // caller owns a disjoint destination whose capacity we checked.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast(), bytes.len()) };
        }
        bytes.len()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pavodb_v1_release(handle: u64) -> u32 {
    guard(INTERNAL, || {
        let object = match OBJECTS.lock() {
            Ok(mut registry) => registry.objects.remove(&handle),
            Err(_) => return INTERNAL,
        };
        if object.is_some() { OK } else { ERROR }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_does_not_cross_the_boundary() {
        let failure = reply(|| panic!("private"));
        assert_eq!((failure.status, failure.handle), (INTERNAL, 0));
    }

    #[test]
    fn cancellation_does_not_acquire_the_active_session_lock() -> Result<()> {
        let id = register(Object::Database(Database::memory()))?;
        let session = pavodb_v1_session(id).handle;
        assert_eq!(pavodb_v1_release(id), OK);
        let active = Budget::default();
        with_session(session, |_, conn| {
            *conn.active.lock().unwrap() = Some(active.clone());
            std::thread::spawn(move || {
                let busy = pavodb_v1_begin(session, 1);
                assert_eq!(busy.status, ERROR);
                assert_eq!(pavodb_v1_release(busy.handle), OK);
                assert_eq!(pavodb_v1_cancel(session).status, OK);
            })
            .join()
            .unwrap();
            assert_eq!(active.check().unwrap_err().stage, "cancelled");
            Ok(0)
        })?;
        assert_eq!(pavodb_v1_release(session), OK);
        Ok(())
    }

    #[test]
    fn duplicate_parameters_are_rejected_and_the_plan_is_reusable() -> Result<()> {
        let db = register(Object::Database(Database::memory()))?;
        let session = pavodb_v1_session(db).handle;
        assert_eq!(pavodb_v1_release(db), OK);
        let query = b"RETURN $x";
        let plan = unsafe { pavodb_v1_prepare(session, query.as_ptr().cast(), query.len()) };
        assert_eq!(plan.status, OK);
        for (input, expected) in [
            (r#"{"x":1,"\u0078":2}"#, ERROR),
            (r#"{"x":[{"k":1,"k":2}]}"#, ERROR),
            (r#"{"x":42}"#, OK),
        ] {
            let result =
                unsafe { pavodb_v1_run(session, plan.handle, input.as_ptr().cast(), input.len()) };
            assert_eq!(result.status, expected);
            assert_eq!(pavodb_v1_release(result.handle), OK);
        }
        assert_eq!(pavodb_v1_release(plan.handle), OK);
        assert_eq!(pavodb_v1_release(session), OK);
        Ok(())
    }

    #[test]
    fn integer_overflow_is_a_parameter_error_not_a_double() -> Result<()> {
        let db = register(Object::Database(Database::memory()))?;
        let session = pavodb_v1_session(db).handle;
        assert_eq!(pavodb_v1_release(db), OK);
        let error = execute(session, |state, conn| {
            let plan = state.session.prepare("RETURN $x")?;
            run(state, conn, &plan, r#"{"x":[-9223372036854775809]}"#)
        })
        .unwrap_err();
        assert_eq!(error.stage, "ffi");
        assert_eq!(pavodb_v1_release(session), OK);
        Ok(())
    }

    #[test]
    fn invalid_parameters_discard_private_writes_and_release_writer() -> Result<()> {
        let db = register(Object::Database(Database::memory()))?;
        let first = pavodb_v1_session(db).handle;
        let second = pavodb_v1_session(db).handle;
        assert_eq!(pavodb_v1_release(db), OK);
        assert_eq!(pavodb_v1_begin(first, 0).status, OK);
        let ddl = "CREATE NODE TABLE V(id INT64 PRIMARY KEY)";
        let created = execute(first, |state, conn| {
            let plan = state.session.prepare(ddl)?;
            run(state, conn, &plan, "")
        })?;
        assert_eq!(pavodb_v1_release(created), OK);
        let e = execute(first, |state, conn| {
            let plan = state.session.prepare("RETURN 1")?;
            run(state, conn, &plan, "[]")
        })
        .unwrap_err();
        assert_eq!(e.stage, "ffi");
        // The first host still owes a rollback. The other session can write
        // and does not see the first session's table.
        assert_eq!(pavodb_v1_begin(second, 0).status, OK);
        let created = execute(second, |state, conn| {
            let plan = state.session.prepare(ddl)?;
            run(state, conn, &plan, "")
        })?;
        assert_eq!(pavodb_v1_release(created), OK);
        assert_eq!(pavodb_v1_commit(second).status, OK);
        let rejected = pavodb_v1_commit(first);
        assert_eq!(rejected.status, ERROR);
        assert_eq!(pavodb_v1_release(rejected.handle), OK);
        assert_eq!(pavodb_v1_rollback(first).status, OK);
        assert_eq!(pavodb_v1_release(first), OK);
        assert_eq!(pavodb_v1_release(second), OK);
        Ok(())
    }

    #[test]
    fn output_rejects_partial_json() {
        let mut out = Bounded(vec![0; 16 * MIB - 1]);
        assert!(out.write_all(b"ab").is_err());
        assert_eq!(out.0.len(), 16 * MIB - 1);
    }
}
