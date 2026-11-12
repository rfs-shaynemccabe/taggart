//! `taggartd`: one store's single writer (ARCHITECTURE D12).
//!
//! [`Service`] holds the store and its engine and answers `taggart/1`
//! requests. [`server::serve`] puts it on the store's Unix socket for any
//! number of clients; [`Local`] drives it in process, through the same
//! encoding, for a client that owns its store.

mod convert;
mod echo;
pub mod paging;
pub mod reader;
mod router;
pub mod server;
pub mod service;
mod writer;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use taggart_model::ClaimId;
use taggart_wire::{decode_request, decode_response, encode_request, Request, Response, Transport};

use crate::service::Activity;

pub use service::{stamp, BootError, ConnState, Options, Service};

/// How much of an id to show.
pub(crate) fn short(id: &ClaimId) -> &str {
    let s = id.as_str();
    &s[..s.len().min(8)]
}

/// A service in process: one connection, every message encoded and
/// decoded as it would be on the socket.
pub struct Local {
    service: Service,
    conn: ConnState,
    next: u64,
}

impl Local {
    pub fn new(mut service: Service) -> Local {
        service.connections = 1;
        Local { service, conn: ConnState::default(), next: 1 }
    }
}

impl Transport for Local {
    fn call(&mut self, request: Request) -> Result<Response, String> {
        let id = self.next;
        self.next += 1;
        let response = match decode_request(&encode_request(id, &request)) {
            Ok((id, request)) => self.service.handle(&mut self.conn, id, request),
            Err((id, e)) => Response::err(id, e),
        };
        while self.service.ops_running() {
            if self.service.ops_slice() == Activity::Waiting {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let line = serde_json::to_string(&response).map_err(|e| e.to_string())?;
        decode_response(&line)
    }
}

const USAGE: &str = "usage: taggartd --store FILE [--owner PRINCIPAL] [--no-genesis] [--root DIR] [--registry URL] [--embed] \
     [--refresh-concurrency N] [--prebuilt] [--upgrade-kernel] [--idle-timeout SECS]";

/// `taggartd`'s `main`: boots the store's service and serves it on the
/// store's socket. Exits with [`taggart_wire::LOCKED_EXIT`] if another
/// process holds the store.
pub fn run() -> ExitCode {
    run_with(std::env::args().skip(1))
}

/// [`run`] with `args` for its flags, for a binary that is `taggartd` as
/// one of its commands.
pub fn run_with(args: impl Iterator<Item = String>) -> ExitCode {
    let base = std::env::current_dir().unwrap_or_default();
    let mut options = Options::new(base.clone());
    let mut idle = server::default_idle();
    let mut it = args;
    while let Some(arg) = it.next() {
        match options.take_flag(&arg, &mut it, &base) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(e) => {
                eprintln!("taggartd: {e}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
        match arg.as_str() {
            "--idle-timeout" => match it.next().and_then(|s| s.parse::<u64>().ok()) {
                Some(s) => idle = (s > 0).then(|| Duration::from_secs(s)),
                None => {
                    eprintln!("taggartd: --idle-timeout takes a number of seconds\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
            "-h" | "--help" => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            other => {
                eprintln!("taggartd: unknown argument {other}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(store) = options.store.clone() else {
        eprintln!("taggartd: --store is required\n{USAGE}");
        return ExitCode::from(2);
    };
    let socket: PathBuf = match server::socket(&store) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("taggartd: the socket for {}: {e}", store.display());
            return ExitCode::FAILURE;
        }
    };
    println!("taggartd {}: booting {} for {}", env!("CARGO_PKG_VERSION"), taggart_kernel::LABEL, store.display());
    let mut service = match Service::boot(options) {
        Ok(s) => s,
        Err(BootError::Locked(e)) => {
            eprintln!("taggartd: {e}");
            return ExitCode::from(taggart_wire::LOCKED_EXIT as u8);
        }
        Err(BootError::Failed(e)) => {
            eprintln!("taggartd: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("taggartd: serving {} on {}", store.display(), socket.display());
    match server::serve(&mut service, &socket, idle) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("taggartd: {}: {e}", socket.display());
            ExitCode::FAILURE
        }
    }
}
