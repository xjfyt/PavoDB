//! Bolt v5.4 direct connection subset. The embedded database has no wire dependency.
mod pack;
mod policy;
mod state;
mod wire;

use pavodb::{Database, StoreOptions};
use policy::Policy;
use state::Host;
use std::{
    collections::BTreeSet,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::{net::TcpListener, sync::Semaphore, task::JoinSet, time::interval};

const HELP: &str = "pavodb-server bolt --database PATH --policy FILE [--create] [--listen 127.0.0.1:7669] [--workers 1..16] [--max-graph-bytes N]\nLocal direct Bolt 5.4 subset only. Use an owner-only policy file. No TLS, bookmarks or routing.";

struct Config {
    database: PathBuf,
    policy: PathBuf,
    create: bool,
    address: SocketAddr,
    workers: usize,
    options: StoreOptions,
}

impl Config {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut database = None;
        let mut policy = None;
        let mut create = false;
        let mut workers = 8;
        let mut address: SocketAddr = "127.0.0.1:7669".parse().unwrap();
        let mut options = StoreOptions::default();
        let mut seen = BTreeSet::new();
        while let Some(arg) = args.next() {
            if !seen.insert(arg.clone()) {
                return Err("duplicate argument".into());
            }
            let mut next = || args.next().ok_or(HELP);
            match arg.as_str() {
                "--database" => database = Some(PathBuf::from(next()?)),
                "--policy" => policy = Some(PathBuf::from(next()?)),
                "--listen" => address = next()?.parse().map_err(|_| HELP)?,
                "--create" => create = true,
                "--workers" => workers = next()?.parse().map_err(|_| HELP)?,
                "--max-graph-bytes" => {
                    options = StoreOptions::new(next()?.parse().map_err(|_| HELP)?)
                        .map_err(|e| e.to_string())?;
                }
                _ => return Err(HELP.to_owned()),
            }
        }
        let database = database.ok_or(HELP)?;
        let policy = policy.ok_or(HELP)?;
        if !address.ip().is_loopback()
            || !(1..=16).contains(&workers)
            || database.as_os_str().is_empty()
            || database.as_os_str() == ":memory:"
            || database == policy
        {
            return Err(HELP.to_owned());
        }
        Ok(Self {
            database,
            policy,
            create,
            address,
            workers,
            options,
        })
    }
}

pub(super) async fn serve() -> Result<(), String> {
    if std::env::args_os()
        .nth(2)
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        println!("{HELP}");
        return Ok(());
    }
    let config = Config::parse(std::env::args().skip(2))?;
    let policy = Policy::load(&config.policy).ok_or("invalid or unavailable Bolt policy")?;
    let writable = policy.writable();
    if config.create && !writable {
        return Err("creation requires a write grant".into());
    }
    let listener = TcpListener::bind(config.address)
        .await
        .map_err(|e| e.to_string())?;
    let stop = crate::stop().map_err(|e| e.to_string())?;
    let db = if config.create {
        Database::create_new_with_options(&config.database, config.options)
    } else if writable {
        Database::open_existing_with_options(&config.database, config.options)
    } else {
        Database::open_read_only_with_options(&config.database, config.options)
    }
    .map_err(|e| e.to_string())?;
    if writable && db.is_read_only() {
        return Err("read-only database cannot accept a write policy".into());
    }
    crate::catalog::ordinary(&mut db.session()).map_err(|e| e.to_string())?;
    let mut host = Arc::new(Host {
        db,
        policy,
        path: config.policy,
        generation: Arc::new(RwLock::new(0)),
        published: tokio::sync::watch::channel(()).0,
    });
    let mut tasks = JoinSet::new();
    let slots = Arc::new(Semaphore::new(config.workers));
    let mut refresh = interval(Duration::from_millis(100));
    let mut active = true;
    let mut id = 0u64;
    tokio::pin!(stop);
    println!(
        "listening bolt://{}",
        listener.local_addr().map_err(|e| e.to_string())?
    );
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty()=>{},
            _ = refresh.tick() => {
                if active && host.policy.current(&host.path) {
                    continue;
                }
                // Never keep using an old grant on missing, invalid or rolled-back policy.
                if active {
                    active=false;
                    tasks.abort_all();
                }
                if let Some(next) = Policy::load(&host.path)
                    && next.revision > host.policy.revision
                    && next.database == host.policy.database
                    && (!next.writable() || writable) {
                    host = Arc::new(Host { db:host.db.clone(),policy:next,
                        path:host.path.clone(),generation:host.generation.clone(),
                        published:host.published.clone() });
                    active=true;
                }
            }
            accepted = listener.accept() => {
                let (stream,_)=accepted.map_err(|e|e.to_string())?;
                if active && let Ok(slot) = slots.clone().try_acquire_owned() {
                    id = id.checked_add(1).ok_or("connection id exhausted")?;
                    tasks.spawn(wire::connection(stream,host.clone(),id,Arc::new(slot)));
                }
            }
        }
    }
    tasks.shutdown().await;
    Ok(())
}
