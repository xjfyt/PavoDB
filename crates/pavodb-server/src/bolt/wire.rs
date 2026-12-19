//! The receiver keeps polling while a database call runs. RESET jumps queued
//! messages; EOF, shutdown and dropped futures cancel the active shared budget.
use super::{
    pack,
    state::{Connection, Host},
};
use pavodb::Budget;
use std::{
    io::{self, ErrorKind},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    sync::{OwnedSemaphorePermit, mpsc, watch},
    time::{timeout, timeout_at},
};

const IO_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE: Duration = Duration::from_secs(300);

struct Cancel(Option<Budget>);
impl Drop for Cancel {
    fn drop(&mut self) {
        if let Some(ref b) = self.0 {
            b.cancel();
        }
    }
}

async fn read(stream: &TcpStream, mut target: &mut [u8]) -> io::Result<()> {
    while !target.is_empty() {
        stream.readable().await?;
        match stream.try_read(target) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => target = &mut target[n..],
            Err(e) if e.kind() == ErrorKind::WouldBlock => (),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(super) async fn write(
    stream: &TcpStream,
    mut data: &[u8],
    host: &Host,
    scope: Option<u64>,
    until: Instant,
) -> io::Result<()> {
    while !data.is_empty() {
        stream.writable().await?;
        if !host.policy.current(&host.path) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        // The short guard covers only one non-blocking send, never an await.
        let guard = match scope {
            None => None,
            Some(g) => {
                let guard = host
                    .generation
                    .try_read()
                    .map_err(|_| ErrorKind::PermissionDenied)?;
                if *guard != g {
                    return Err(ErrorKind::PermissionDenied.into());
                }
                Some(guard)
            }
        };
        // An immediately writable socket need never yield to timeout_at().
        // Also check after policy I/O, immediately before every send.
        if Instant::now() >= until {
            return Err(ErrorKind::TimedOut.into());
        }
        match stream.try_write(&data[..data.len().min(65_536)]) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == ErrorKind::WouldBlock => (),
            Err(e) => return Err(e),
        }
        drop(guard);
        if !data.is_empty() {
            // Give the receiver a chance to observe RESET and EOF even if
            // the peer drains each chunk as quickly as we can encode it.
            tokio::task::yield_now().await;
        }
    }
    Ok(())
}

async fn handshake(stream: &TcpStream, host: &Host) -> io::Result<bool> {
    let until = Instant::now() + IO_TIMEOUT;
    stream.set_nodelay(true)?;
    let mut bytes = [0; 20];
    read(stream, &mut bytes).await?;
    let Some(version) = pack::negotiate(&bytes) else {
        return Ok(false);
    };
    write(stream, &version, host, None, until).await?;
    Ok(version != [0; 4])
}

async fn body(stream: &TcpStream, mut size: [u8; 2]) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for _ in 0..=1024 {
        let n = u16::from_be_bytes(size) as usize;
        if n == 0 && !bytes.is_empty() {
            return Ok(bytes);
        }
        if n == 0 || n > pack::MAX_REQUEST - bytes.len() {
            break;
        }
        let from = bytes.len();
        bytes.resize(from + n, 0);
        read(stream, &mut bytes[from..]).await?;
        read(stream, &mut size).await?;
    }
    Err(ErrorKind::InvalidData.into())
}

type Frame = (u64, Vec<u8>);

async fn receive(
    stream: &TcpStream,
    queue: mpsc::Sender<Frame>,
    reset: watch::Sender<u64>,
) -> io::Result<()> {
    let mut generation = 0u64;
    let mut idle = IO_TIMEOUT;
    let mut initial = 2;
    loop {
        let mut size = [0; 2];
        timeout(idle, read(stream, &mut size)).await??;
        let data = timeout(IO_TIMEOUT, body(stream, size)).await??;
        if data == [0xb0, 0x0f] {
            generation = generation.checked_add(1).ok_or(ErrorKind::InvalidData)?;
            reset.send_replace(generation);
        }
        // Excess pipeline depth closes the connection instead of hiding RESET
        // or disconnect behind an unbounded inbound queue.
        queue
            .try_send((generation, data))
            .map_err(|_| ErrorKind::InvalidData)?;
        if initial > 0 {
            initial -= 1;
            if initial == 0 {
                idle = IDLE;
            }
        }
    }
}

async fn process(
    stream: &TcpStream,
    host: Arc<Host>,
    id: u64,
    slot: Arc<OwnedSemaphorePermit>,
    mut queue: mpsc::Receiver<Frame>,
    mut reset: watch::Receiver<u64>,
) -> io::Result<()> {
    let mut state = Connection::new(host.clone(), id);
    let mut published = host.published.subscribe();
    loop {
        let next = if let Some(until) = state.deadline() {
            tokio::select! {
                _ = published.changed(), if state.projected() => {
                    state.withdraw();
                    continue;
                },
                frame = timeout_at(until.into(), queue.recv()) => match frame {
                    Ok(frame) => frame,
                    Err(_) => {
                        state.expire();
                        continue;
                    }
                },
            }
        } else {
            queue.recv().await
        };
        let Some((generation, raw)) = next else {
            return Ok(());
        };
        let (request, limit) = state.prepare(&raw);
        drop(raw);
        let deadline = limit.deadline;
        let interrupted = generation != *reset.borrow_and_update();
        if !state.projected() {
            // A fresh transaction observes the new catalog and snapshot.
            published.borrow_and_update();
        }
        let projected = state.projected_operation(&request);
        let mut revoked = false;
        let budget = limit.budget.clone();
        let mut cancel = Cancel(Some(budget.clone()));
        let worker = slot.clone();
        let mut task = tokio::task::spawn_blocking(move || {
            let _slot = worker;
            let reply = state.process(request, limit, interrupted);
            (state, reply)
        });
        let done = tokio::select! {
            r=&mut task=>r,
            _=tokio::time::sleep_until(deadline.into())=>{budget.cancel();task.await},
            _=reset.changed()=>{budget.cancel();task.await},
            _=published.changed(), if projected => {
                revoked = true;
                budget.cancel();
                task.await
            },
        };
        let (next_state, mut reply) = done.map_err(io::Error::other)?;
        state = next_state;
        cancel.0 = None;
        if revoked {
            reply = state.revoked_reply();
        }
        let until = Instant::now() + IO_TIMEOUT;
        let until = state.deadline().map_or(until, |d| d.min(until));
        // A blocked peer may stop reading in the middle of a frame. Never
        // splice an interrupt response into those bytes or pin its writer.
        tokio::select! {
            biased;
            result = timeout_at(until.into(), write(stream, &reply.bytes, &host, reply.generation, until)) => result??,
            _ = reset.changed() => return Ok(()),
            _ = published.changed(), if reply.generation.is_some() => return Ok(()),
        }
        if reply.close {
            return Ok(());
        }
    }
}

pub(super) async fn connection(
    stream: TcpStream,
    host: Arc<Host>,
    id: u64,
    slot: Arc<OwnedSemaphorePermit>,
) {
    if !matches!(
        timeout(IO_TIMEOUT, handshake(&stream, &host)).await,
        Ok(Ok(true))
    ) {
        return;
    }
    let (tx, rx) = mpsc::channel(8);
    let (interrupt, events) = watch::channel(0);
    tokio::select! {
        _=receive(&stream,tx,interrupt)=>{},
        _=process(&stream,host,id,slot,rx,events)=>{},
    }
}
