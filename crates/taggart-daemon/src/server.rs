//! Serving a [`Service`] on the store's Unix socket.
//!
//! The engine is not `Send`, so the thread that booted the service answers
//! every request, one at a time, in the order they arrive. An acceptor
//! thread and one reader thread per connection pass it what they read.

use std::collections::HashMap;
use std::io::{self, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use taggart_wire::{self as wire, decode_request, read_frame, write_frame, Error, ErrorCode, Response};

use crate::service::{ConnState, Service};

enum Msg {
    Open(u64, UnixStream),
    Line(u64, String),
    /// A frame that could not be read; the connection is closed after.
    Unreadable(u64, String),
    Close(u64),
}

/// The signal that asked the server to stop, or 0.
static SIGNALLED: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(signal: libc::c_int) {
    SIGNALLED.store(signal, Ordering::SeqCst);
}

/// SIGTERM, SIGINT and SIGHUP stop the server the way `shutdown` does.
fn catch_signals() {
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic, which is
        // async-signal-safe, and `action` is fully initialized.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

fn signal_name(signal: i32) -> &'static str {
    match signal {
        libc::SIGTERM => "SIGTERM",
        libc::SIGINT => "SIGINT",
        libc::SIGHUP => "SIGHUP",
        _ => "a signal",
    }
}

/// Removes the socket when the server stops, however it stops.
struct Bound(PathBuf);

impl Drop for Bound {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Serves until `shutdown`, a signal to stop, or until no client has been
/// connected for `idle`. The caller holds the store's lock, so a socket
/// already at `socket` is a stale one and is replaced.
pub fn serve(service: &mut Service, socket: &Path, idle: Option<Duration>) -> io::Result<()> {
    catch_signals();
    if socket.exists() {
        std::fs::remove_file(socket)?;
    }
    let listener = UnixListener::bind(socket)?;
    let _bound = Bound(socket.to_path_buf());
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    let (tx, rx) = mpsc::channel::<Msg>();
    std::thread::spawn(move || {
        for (id, stream) in (1u64..).zip(listener.incoming()) {
            let Ok(stream) = stream else { continue };
            let Ok(reader) = stream.try_clone() else { continue };
            if tx.send(Msg::Open(id, stream)).is_err() {
                return;
            }
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(reader);
                loop {
                    match read_frame(&mut reader) {
                        Ok(Some(line)) if line.trim().is_empty() => continue,
                        Ok(Some(line)) => {
                            if tx.send(Msg::Line(id, line)).is_err() {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = tx.send(Msg::Unreadable(id, e.to_string()));
                            break;
                        }
                    }
                }
                let _ = tx.send(Msg::Close(id));
            });
        }
    });

    let mut conns: HashMap<u64, (UnixStream, ConnState)> = HashMap::new();
    let mut idle_since = Some(Instant::now());
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Msg::Open(id, stream)) => {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                conns.insert(id, (stream, ConnState::default()));
                service.connections = conns.len();
                idle_since = None;
            }
            Ok(Msg::Line(id, line)) => {
                let Some((stream, conn)) = conns.get_mut(&id) else { continue };
                let (response, close) = match decode_request(&line) {
                    Ok((rid, request)) => {
                        let hello = !conn.ready;
                        let r = service.handle(conn, rid, request);
                        let close = hello && r.error.is_some();
                        (r, close)
                    }
                    Err((rid, e)) => (Response::err(rid, e), false),
                };
                let failed = write_frame(stream, &response).is_err();
                if close || failed {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                if service.shutdown {
                    println!("taggartd: shutting down, as asked");
                    break;
                }
            }
            Ok(Msg::Unreadable(id, why)) => {
                if let Some((stream, _)) = conns.get_mut(&id) {
                    let _ = write_frame(stream, &Response::err(0, Error::new(ErrorCode::Protocol, why)));
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
            }
            Ok(Msg::Close(id)) => {
                conns.remove(&id);
                service.connections = conns.len();
                if conns.is_empty() {
                    idle_since = Some(Instant::now());
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let signal = SIGNALLED.load(Ordering::SeqCst);
        if signal != 0 {
            println!("taggartd: stopping on {}", signal_name(signal));
            break;
        }
        if let (Some(limit), Some(since)) = (idle, idle_since) {
            if since.elapsed() >= limit {
                println!("taggartd: no clients for {}s; stopping", limit.as_secs());
                break;
            }
        }
    }
    service.close();
    Ok(())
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
