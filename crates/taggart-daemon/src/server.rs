//! Serving a [`Service`] on the store's Unix socket.
//!
//! The I/O runs on tokio: an acceptor task, a task per connection that
//! reads its frames and answers them in order, and tasks for signals and
//! the idle timeout. They share nothing with the engine; they talk to its
//! actors over [`taggart_bus`] sockets. The engine is not `Send`, so the
//! thread that booted the service is the writer actor ([`crate::writer`]).

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use taggart_bus::{self as bus, Watch, Watcher};
use taggart_wire::{self as wire, decode_request, Error, ErrorCode, Response, MAX_FRAME};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{signal, SignalKind};

use crate::reader::{self, Change};
use crate::router::{Conn, Router};
use crate::service::Service;
use crate::writer::{self, Cmd};

/// How long a client has to take a response before its connection is closed.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long open connections have to finish once the server stops.
const DRAIN: Duration = Duration::from_secs(2);

/// Removes the socket when the server stops, however it stops.
struct Bound(PathBuf);

impl Drop for Bound {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What the I/O tasks share.
#[derive(Clone)]
struct Io {
    router: Router,
    /// How many connections are open.
    open: Watch<usize>,
    /// Set once the server stops.
    stopping: Watcher<bool>,
}

/// Serves until `shutdown`, a signal to stop, or until no client has been
/// connected for `idle`. The caller holds the store's lock, so a socket
/// already at `socket` is a stale one and is replaced. The calling thread
/// becomes the writer.
pub fn serve(service: &mut Service, socket: &Path, idle: Option<Duration>) -> io::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread().thread_name("taggartd-io").enable_all().build()?;
    if socket.exists() {
        std::fs::remove_file(socket)?;
    }
    let listener = {
        let _in = rt.enter();
        UnixListener::bind(socket)?
    };
    let _bound = Bound(socket.to_path_buf());
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;

    let (commands, inbox) = bus::req_rep::<Cmd, writer::Answer>(None);
    let (open, connections) = bus::watch(0usize);
    let (stop, stopping) = bus::watch(false);
    let changes = bus::pub_sub::<Change>(reader::BACKLOG);
    writer::publish(service, &changes);
    let readers = match (service.seed(), reader::count()) {
        (Some(seed), n) if n > 0 => {
            let (pool, jobs) = bus::req_rep::<reader::Read, writer::Answer>(None);
            let (ready, up) = bus::watch(0usize);
            reader::spawn(n, &seed, &jobs, &changes, &ready);
            Some((pool, up))
        }
        _ => None,
    };
    let io = Io { router: Router::new(commands.clone(), readers), open, stopping };
    rt.spawn(accept(listener, io.clone()));
    rt.spawn(signals(commands.clone()));
    if let Some(limit) = idle {
        rt.spawn(idle_timer(connections.clone(), limit, commands.clone()));
    }
    drop(commands);

    writer::run(service, inbox, &connections, &changes);

    stop.set(true);
    drop(io);
    let mut connections = connections;
    rt.block_on(async {
        let _ = tokio::time::timeout(DRAIN, connections.wait_until_async(|n| *n == 0)).await;
    });
    service.close();
    rt.shutdown_timeout(Duration::from_secs(1));
    Ok(())
}

async fn accept(listener: UnixListener, io: Io) {
    let mut stopping = io.stopping.clone();
    let mut next = 1u64;
    loop {
        let stream = tokio::select! {
            _ = stopping.wait_until_async(|s| *s) => return,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(_) => continue,
            },
        };
        let id = next;
        next += 1;
        io.open.update(|n| {
            *n += 1;
            true
        });
        tokio::spawn(connection(id, stream, io.clone()));
    }
}

/// One connection: its frames, answered in the order they came.
async fn connection(id: u64, stream: UnixStream, io: Io) {
    let mut stopping = io.stopping.clone();
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let mut conn = Conn::new(id);
    loop {
        let frame = tokio::select! {
            biased;
            _ = stopping.wait_until_async(|s| *s) => break,
            frame = read_frame(&mut read) => frame,
        };
        let line = match frame {
            Ok(Some(line)) if line.trim().is_empty() => continue,
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(e) => {
                let _ = send(&mut write, &Response::err(0, Error::new(ErrorCode::Protocol, e.to_string()))).await;
                break;
            }
        };
        let (response, close) = match decode_request(&line) {
            Ok((rid, request)) => {
                let answer = tokio::select! {
                    biased;
                    answer = io.router.call(&mut conn, rid, request) => answer,
                    _ = stopping.wait_until_async(|s| *s) => None,
                };
                match answer {
                    Some(a) => (a.response, a.close),
                    None => break,
                }
            }
            Err((rid, e)) => (Response::err(rid, e), false),
        };
        if send(&mut write, &response).await.is_err() || close {
            break;
        }
    }
    let _ = write.shutdown().await;
    io.router.closed(id);
    io.open.update(|n| {
        *n -= 1;
        true
    });
}

/// The next line, without its newline; `None` at the end of the stream.
/// A line longer than [`MAX_FRAME`] is an error, after which the stream is
/// out of step and is closed.
async fn read_frame<R: AsyncBufRead + Unpin>(r: &mut R) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let n = r.take(MAX_FRAME as u64 + 1).read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    } else if buf.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a frame is longer than {MAX_FRAME} bytes")));
    }
    String::from_utf8(buf).map(Some).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a frame is not UTF-8"))
}

async fn send(w: &mut OwnedWriteHalf, response: &Response) -> io::Result<()> {
    let mut line = serde_json::to_vec(response).map_err(io::Error::other)?;
    line.push(b'\n');
    match tokio::time::timeout(WRITE_TIMEOUT, w.write_all(&line)).await {
        Ok(written) => written,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "the client did not take its response")),
    }
}

/// SIGTERM, SIGINT and SIGHUP stop the server the way `shutdown` does.
async fn signals(writer: bus::Requester<Cmd, writer::Answer>) {
    let (Ok(mut term), Ok(mut int), Ok(mut hup)) =
        (signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup()))
    else {
        return;
    };
    let name = tokio::select! {
        _ = term.recv() => "SIGTERM",
        _ = int.recv() => "SIGINT",
        _ = hup.recv() => "SIGHUP",
    };
    let _ = writer.tell(Cmd::Stop(format!("taggartd: stopping on {name}")));
}

/// Stops the server once no client has been connected for `limit`.
async fn idle_timer(mut connections: Watcher<usize>, limit: Duration, writer: bus::Requester<Cmd, writer::Answer>) {
    loop {
        if connections.wait_until_async(|n| *n == 0).await.is_err() {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(limit) => {
                let _ = writer.tell(Cmd::Stop(format!("taggartd: no clients for {}s; stopping", limit.as_secs())));
                return;
            }
            _ = connections.wait_until_async(|n| *n > 0) => {}
        }
    }
}

/// The default idle timeout: `$TAGGARTD_IDLE_TIMEOUT` seconds, else ten
/// minutes; `0` means never.
pub fn default_idle() -> Option<Duration> {
    let secs = std::env::var("TAGGARTD_IDLE_TIMEOUT").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(600);
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// The socket for a store, as `taggart/1` clients find it.
pub fn socket(store: &Path) -> io::Result<PathBuf> {
    wire::paths::socket(store)
}
