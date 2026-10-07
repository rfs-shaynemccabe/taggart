//! The connection to the store's daemon: made when a call first needs it,
//! and made again when the daemon has gone away.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use taggart_wire::{connect_or_spawn, paths, Class, Client, Hello, Request, Response, Spawn, Transport};

pub struct Daemon {
    store: PathBuf,
    hello: Hello,
    spawn: Spawn,
    client: Option<Client>,
}

/// How long to wait for a daemon this shim starts: `$TAGGARTD_TIMEOUT`
/// seconds, else a minute.
fn timeout() -> Duration {
    Duration::from_secs(std::env::var("TAGGARTD_TIMEOUT").ok().and_then(|s| s.parse().ok()).unwrap_or(60))
}

/// `taggartd` beside this binary, unless `$TAGGARTD` names another.
pub fn taggartd() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("TAGGARTD") {
        return Ok(PathBuf::from(p));
    }
    let exe = std::env::current_exe().map_err(|e| format!("finding taggartd: {e}"))?;
    Ok(exe.with_file_name("taggartd"))
}

impl Daemon {
    /// The daemon for `store`, reached as `principal` at `tier`; started, if
    /// nobody is listening, as `taggartd --store STORE` with `flags` after.
    pub fn new(store: PathBuf, principal: &str, tier: Class, flags: Vec<OsString>) -> Result<Daemon, String> {
        let mut args: Vec<OsString> = vec!["--store".into(), store.clone().into()];
        args.extend(flags);
        let spawn = Spawn {
            program: taggartd()?,
            args,
            log: paths::log(&store),
            dir: std::env::current_dir().map_err(|e| e.to_string())?,
            timeout: timeout(),
        };
        let hello = Hello {
            protocol: taggart_wire::PROTOCOL.into(),
            client: format!("taggart-mcp {}", env!("CARGO_PKG_VERSION")),
            principal: principal.into(),
            tier,
        };
        Ok(Daemon { store, hello, spawn, client: None })
    }

    /// The tier asked for.
    pub fn tier(&self) -> Class {
        self.hello.tier
    }

    /// The tier the daemon granted, once connected.
    pub fn granted(&self) -> Option<Class> {
        self.client.as_ref().map(|c| c.welcome.tier)
    }

    fn connect(&mut self) -> Result<&mut Client, String> {
        if self.client.is_none() {
            let (client, spawned) = connect_or_spawn(&self.store, self.hello.clone(), &self.spawn)?;
            let w = &client.welcome;
            eprintln!(
                "taggart-mcp: {} taggartd {} for {} as {} at the {} tier",
                if spawned { "started" } else { "connected to" },
                w.pid,
                self.store.display(),
                w.principal,
                w.tier.name()
            );
            if !spawned && self.spawn.args.len() > 2 {
                eprintln!(
                    "taggart-mcp: note: taggartd was already running, booted with {:?}; the flags after -- apply only when taggart-mcp starts it",
                    w.boot
                );
            }
            self.client = Some(client);
        }
        Ok(self.client.as_mut().expect("connected"))
    }
}

impl Transport for Daemon {
    /// Sends `request`, connecting first if need be. If the daemon has gone
    /// away, a request that is safe to send twice is sent again over a new
    /// connection; anything else may have been done before it went, so it is
    /// not.
    fn call(&mut self, request: Request) -> Result<Response, String> {
        let first = self.connect()?.call(request.clone());
        let Err(e) = first else { return first };
        self.client = None;
        if !request.retry_safe() {
            let check = request.landed_by().unwrap_or("read what it would have changed");
            return Err(format!(
                "{e}; `{}` may or may not have taken effect: {check} before sending it again \
                 (a request_key is remembered only while the daemon runs)",
                request.op()
            ));
        }
        eprintln!("taggart-mcp: {e}; reconnecting");
        self.connect()?.call(request)
    }
}
