//! Dedicated HTTP/1.1 or Bolt service. No listener in the embedded crate.
#![forbid(unsafe_code)]
mod bolt;
mod catalog;
mod config;
mod request;
mod transaction;
use config::Config;
use http_body_util::{BodyExt, Full};
use hyper::{
    Request, Response,
    body::{Body, Bytes, Incoming},
    header,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use pavodb::{Budget, Database, json};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    sync::Semaphore,
    time::{timeout, timeout_at},
};

type Reply = Response<Full<Bytes>>;
const MAX_BODY: usize = 2 * 1024 * 1024;

struct Server {
    config: Config,
    db: Database,
    workers: Arc<Semaphore>,
    completed: AtomicU64,
    errors: AtomicU64,
}
fn reply(code: u16, data: Vec<u8>) -> Reply {
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Full::new(Bytes::from(data)))
        .expect("static headers")
}
fn reject(status: u16, stage: &str, reason: &str) -> Reply {
    reply(
        status,
        json!({"ok":false,"stage":stage,"error":reason})
            .to_string()
            .into_bytes(),
    )
}

fn unauthorized() -> Reply {
    let mut response = reject(401, "unauthorized", "bearer token required");
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        header::HeaderValue::from_static("Bearer"),
    );
    response
}
fn task_error(failure: transaction::Failure) -> Reply {
    let e = failure.error;
    let code = match e.stage.as_str() {
        "forbidden" => 403,
        "protocol" => 400,
        "budget" => 413,
        "cancelled" => 504,
        "transaction" | "constraint" => 409,
        "storage" => return reject(500, "storage", "storage error; verify write outcome"),
        _ => 422,
    };
    let mut body = json!({"ok":false,"stage":e.stage,"error":e.message});
    if let Some(index) = failure.statement_index {
        body["statementIndex"] = json!(index);
    }
    reply(code, body.to_string().into_bytes())
}

fn wrong_method(allowed: &'static str) -> Reply {
    let mut response = reject(405, "protocol", "method not allowed");
    response
        .headers_mut()
        .insert(header::ALLOW, header::HeaderValue::from_static(allowed));
    response
}

enum BodyError {
    TooLarge,
    Invalid,
}

async fn read_body(mut body: Incoming) -> Result<Vec<u8>, BodyError> {
    if body.size_hint().lower() > MAX_BODY as u64 {
        return Err(BodyError::TooLarge);
    }
    // Append per frame rather than retaining one buffer per chunk until EOF.
    let mut data = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| BodyError::Invalid)?;
        if let Ok(bytes) = frame.into_data() {
            if bytes.len() > MAX_BODY - data.len() {
                return Err(BodyError::TooLarge);
            }
            data.extend_from_slice(&bytes);
        }
    }
    Ok(data)
}

struct Cancel(Budget);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.cancel()
    }
}
async fn run(req: Request<Incoming>, state: Arc<Server>) -> Reply {
    let path = req.uri().path().to_owned();
    if req.uri().query().is_some() || req.headers().contains_key(header::ORIGIN) {
        return reject(403, "forbidden", "no URL parameters or browser origins");
    }
    if path == "/healthz" {
        if req.method() != hyper::Method::GET {
            return wrong_method("GET");
        }
        return reply(200, br#"{"ok":true}"#.to_vec());
    }
    let mut headers = req.headers().get_all(header::AUTHORIZATION).iter();
    let Some(writer) = headers
        .next()
        .filter(|_| headers.next().is_none())
        .and_then(|v| state.config.authorize(v.as_bytes()))
    else {
        return unauthorized();
    };
    if path == "/v1/status" {
        if req.method() != hyper::Method::GET {
            return wrong_method("GET");
        }
        return reply(
            200,
            json!({"ok":true,"version":1,"writable":writer,
                "maxGraphBytes":state.config.store.max_graph_bytes(),
                "workers":state.config.workers,"available":state.workers.available_permits(),
                "completed":state.completed.load(Relaxed),"errors":state.errors.load(Relaxed)
            })
            .to_string()
            .into_bytes(),
        );
    }
    if !matches!(
        path.as_str(),
        "/v1/query" | "/v1/transaction" | "/v1/explain"
    ) {
        return reject(404, "protocol", "unknown endpoint");
    }
    if req.method() != hyper::Method::POST {
        return wrong_method("POST");
    }
    if req.headers().contains_key(header::CONTENT_ENCODING)
        || req.headers().get_all(header::CONTENT_TYPE).iter().count() != 1
        || !req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
    {
        return reject(415, "protocol", "application/json required");
    }
    let Ok(permit) = state.workers.clone().try_acquire_owned() else {
        return reject(503, "busy", "worker limit reached");
    };
    let bytes = match timeout(Duration::from_secs(5), read_body(req.into_body())).await {
        Err(_) => return reject(408, "timeout", "body read timed out"),
        Ok(Err(BodyError::TooLarge)) => {
            return reject(413, "protocol", "request body exceeds 2 MiB");
        }
        Ok(Err(BodyError::Invalid)) => {
            return reject(400, "protocol", "invalid or incomplete body");
        }
        Ok(Ok(bytes)) => bytes,
    };
    let deadline = Instant::now() + Duration::from_millis(state.config.millis);
    let cancel = Cancel(Budget::default());
    let budget = cancel.0.clone();
    let guard = state.clone();
    let mut task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let result =
            transaction::execute(&state.db, &path, &bytes, writer, &budget, deadline, || {
                state.config.current()
            });
        if result.is_err() {
            state.errors.fetch_add(1, Relaxed);
        } else {
            state.completed.fetch_add(1, Relaxed);
        }
        result
    });
    // Always resolve a commit already in progress. Returning a deadline error
    // here before the database has confirmed rollback could invite a duplicate write.
    let result = match timeout_at(deadline.into(), &mut task).await {
        Ok(r) => r,
        Err(_) => {
            cancel.0.cancel();
            task.await
        }
    };
    if !guard.config.current() {
        return unauthorized();
    }
    match result {
        Ok(Ok(bytes)) => reply(200, bytes),
        Err(_) => reject(500, "internal", "worker failed; verify write outcome"),
        Ok(Err(e)) => task_error(e),
    }
}

// Subscribe before publishing the listening address. A new Windows
// console process group receives targeted Ctrl+Break instead of Ctrl+C.
fn stop() -> std::io::Result<impl std::future::Future<Output = ()>> {
    #[cfg(unix)]
    let (mut interrupt, mut terminate) = {
        use tokio::signal::unix::{SignalKind, signal};
        (
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        )
    };
    #[cfg(windows)]
    let (mut interrupt, mut terminate) = {
        use tokio::signal::windows::{ctrl_break, ctrl_c};
        (ctrl_c()?, ctrl_break()?)
    };
    Ok(async move {
        #[cfg(any(unix, windows))]
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
        #[cfg(not(any(unix, windows)))]
        let _ = tokio::signal::ctrl_c().await;
    })
}

// Hyper has flushed its response and shut down the write half. Closing a
// Windows socket with unread request data can reset it before the client
// reads a header-only rejection. Discard a bounded tail without parsing it
// or dispatching another request. Revocation and cancellation bypass this.
async fn finish_connection(stream: &tokio::net::TcpStream) {
    let drain = async {
        let mut buf = [0; 8192];
        let mut remaining = MAX_BODY;
        while remaining > 0 {
            if stream.readable().await.is_err() {
                return;
            }
            let limit = remaining.min(buf.len());
            match stream.try_read(&mut buf[..limit]) {
                Ok(0) => return,
                Ok(n) => remaining -= n,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(_) => return,
            }
        }
    };
    let _ = timeout(Duration::from_millis(250), drain).await;
}

async fn serve(config: Config) -> Result<(), String> {
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|e| e.to_string())?;
    let shutdown = stop().map_err(|e| e.to_string())?;
    let db = if config.create {
        Database::create_new_with_options(&config.database, config.store)
    } else if config.writable() {
        Database::open_existing_with_options(&config.database, config.store)
    } else {
        Database::open_read_only_with_options(&config.database, config.store)
    }
    .map_err(|e| e.to_string())?;
    if config.writable() && db.is_read_only() {
        return Err("file is read-only".into());
    }
    catalog::ordinary(&mut db.session()).map_err(|e| e.to_string())?;
    let state = Arc::new(Server {
        workers: Arc::new(Semaphore::new(config.workers)),
        db,
        config,
        completed: AtomicU64::new(0),
        errors: AtomicU64::new(0),
    });
    let mut tasks = tokio::task::JoinSet::new();
    let (closing, rx) = tokio::sync::watch::channel(false);
    let mut monitor = tokio::time::interval(Duration::from_millis(100));
    monitor.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut active = true;
    tokio::pin!(shutdown);
    println!(
        "listening http://{}",
        listener.local_addr().map_err(|e| e.to_string())?
    );
    loop {
        tokio::select! {
            biased;
            _=&mut shutdown=>break,
            _=monitor.tick(), if active=>active=state.config.current(),
            Some(_)=tasks.join_next(), if !tasks.is_empty()=>{},
            accepted=listener.accept(), if tasks.len()<128=>{
                let (mut stream,_)=accepted.map_err(|e|e.to_string())?;
                let shared=state.clone();
                let mut stopping=rx.clone();
                let mut revoked=state.config.revoked();
                tasks.spawn(async move{
                    let handler=service_fn(move|req|{
                        let state=shared.clone();
                        async move{Ok::<_,Infallible>(run(req,state).await)}
                    });
                    {
                        let conn=hyper::server::conn::http1::Builder::new()
                            .timer(hyper_util::rt::TokioTimer::new())
                            .header_read_timeout(Duration::from_secs(5))
                            .max_buf_size(32768)
                            .serve_connection(TokioIo::new(&mut stream),handler);
                        tokio::pin!(conn);
                        tokio::select!{
                            biased;
                            // Drop active requests (including slow clients),
                            // cancelling their budgets and private transactions.
                            _=revoked.changed()=>return,
                            result=&mut conn=>if result.is_err(){return},
                            _=tokio::time::sleep(Duration::from_secs(300))=>return,
                            _=stopping.changed()=>{
                                conn.as_mut().graceful_shutdown();
                                tokio::select! {
                                    _=revoked.changed()=>{},
                                    _=timeout(Duration::from_secs(10),conn)=>{},
                                }
                                return;
                            }
                        }
                    }
                    finish_connection(&stream).await;
                });
            }
        }
    }
    drop(listener);
    let _ = closing.send(true);
    while !tasks.is_empty() {
        tokio::select! {
            _=monitor.tick(), if active=>active=state.config.current(),
            _=tasks.join_next()=>{},
        }
    }
    Ok(())
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), String> {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "bolt") {
        return bolt::serve().await;
    }
    serve(Config::parse()?).await
}
