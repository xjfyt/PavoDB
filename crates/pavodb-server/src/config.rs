use pavodb::StoreOptions;
use std::{
    env,
    fs::File,
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

const HELP: &str = "pavodb-server --database PATH --read-token-file FILE [--write-token-file FILE] [--create] [--max-graph-bytes N] [--listen 127.0.0.1:7668] [--allow-network] [--workers 1..16] [--timeout-ms 10..120000]\nThe v2 logical value limit defaults to 256 MiB. Use distinct 32-256 byte printable random tokens. Existing files are read-only unless a write token file is configured. No TLS; use a trusted reverse proxy for network access.";

pub struct Config {
    pub database: PathBuf,
    pub create: bool,
    pub store: StoreOptions,
    pub listen: SocketAddr,
    pub workers: usize,
    pub millis: u64,
    read: TokenFile,
    write: Option<TokenFile>,
    sealed: watch::Sender<bool>,
}

struct TokenFile {
    path: PathBuf,
    value: Vec<u8>,
}

impl TokenFile {
    fn load(path: PathBuf) -> Result<Self, String> {
        Ok(Self {
            value: token(&path)?,
            path,
        })
    }

    fn matches(&self, candidate: &[u8]) -> bool {
        self.value.as_slice().ct_eq(candidate).into()
    }

    fn unchanged(&self) -> bool {
        token(&self.path).is_ok_and(|v| self.matches(&v))
    }
}

fn token(path: &Path) -> Result<Vec<u8>, String> {
    let mut value = Vec::new();
    let err = |_| "cannot read token file".to_owned();
    if !std::fs::metadata(path).map_err(err)?.is_file() {
        return Err("token must be a regular file".into());
    }
    let f = File::open(path).map_err(err)?;
    if !f.metadata().map_err(err)?.is_file() {
        return Err("token must be a regular file".into());
    }
    f.take(260).read_to_end(&mut value).map_err(err)?;
    if value.last() == Some(&b'\n') {
        value.pop();
        if value.last() == Some(&b'\r') {
            value.pop();
        }
    }
    if !(32..=256).contains(&value.len()) || !value.iter().all(u8::is_ascii_graphic) {
        return Err("invalid token format".into());
    }
    Ok(value)
}

impl Config {
    pub fn parse() -> Result<Self, String> {
        let mut args = env::args().skip(1);
        let mut database = None;
        let mut store = StoreOptions::default();
        let mut read = None;
        let mut write = None;
        let mut listen: SocketAddr = "127.0.0.1:7668".parse().unwrap();
        let mut workers = 4;
        let mut millis = 15_000;
        let (mut allow, mut create) = (false, false);
        let mut flags = std::collections::BTreeSet::new();
        while let Some(k) = args.next() {
            if !flags.insert(k.clone()) {
                return Err("duplicate argument".into());
            }
            let mut next = || args.next().ok_or_else(|| HELP.to_owned());
            match k.as_str() {
                "--help" | "-h" => {
                    println!("{HELP}");
                    std::process::exit(0)
                }
                "--listen" => listen = next()?.parse().map_err(|_| "invalid socket address")?,
                "--database" => database = Some(PathBuf::from(next()?)),
                "--read-token-file" => read = Some(TokenFile::load(next()?.into())?),
                "--write-token-file" => write = Some(TokenFile::load(next()?.into())?),
                "--allow-network" => allow = true,
                "--create" => create = true,
                "--max-graph-bytes" => {
                    let bytes = next()?.parse().map_err(|_| "invalid --max-graph-bytes")?;
                    store = StoreOptions::new(bytes).map_err(|err| err.to_string())?;
                }
                "--workers" => workers = next()?.parse().map_err(|_| "invalid worker count")?,
                "--timeout-ms" => millis = next()?.parse().map_err(|_| "invalid timeout")?,
                _ => return Err(HELP.into()),
            }
        }
        let read = read.ok_or(HELP)?;
        let database = database.ok_or(HELP)?;
        if database.as_os_str().is_empty() || database.as_os_str() == ":memory:" {
            return Err("--database requires a file path".into());
        }
        if !(1..=16).contains(&workers) || !(10..=120000).contains(&millis) {
            return Err(HELP.into());
        }
        if write.as_ref().is_some_and(|w| w.matches(&read.value)) {
            return Err("use separate read and write tokens".into());
        }
        if !listen.ip().is_loopback() && !allow {
            return Err("non-loopback listeners require --allow-network".into());
        }
        if create && write.is_none() {
            return Err("--create requires a write token".into());
        }
        Ok(Self {
            database,
            create,
            store,
            listen,
            workers,
            millis,
            read,
            write,
            sealed: watch::Sender::new(false),
        })
    }

    pub fn writable(&self) -> bool {
        self.write.is_some()
    }

    pub fn revoked(&self) -> watch::Receiver<bool> {
        self.sealed.subscribe()
    }

    // A pair of independently replaced token files cannot express one
    // atomic policy revision. Never grant new permissions from a partial
    // rotation or silently re-enable old credentials after a rollback.
    pub fn current(&self) -> bool {
        if *self.sealed.borrow() {
            return false;
        }
        if !self.read.unchanged() || self.write.as_ref().is_some_and(|w| !w.unchanged()) {
            self.sealed.send_if_modified(|sealed| {
                let changed = !*sealed;
                *sealed = true;
                changed
            });
            return false;
        }
        !*self.sealed.borrow()
    }

    pub fn authorize(&self, auth: &[u8]) -> Option<bool> {
        let candidate = auth.strip_prefix(b"Bearer ")?;
        let reader = self.read.matches(candidate);
        let writer = self.write.as_ref().is_some_and(|w| w.matches(candidate));
        ((reader || writer) && self.current()).then_some(writer)
    }
}
