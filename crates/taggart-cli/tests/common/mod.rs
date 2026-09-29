//! What the CLI's tests share: the prebuilt laws and sources, and scratch
//! stores whose daemons are stopped when the test ends.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use taggart_wire::{self as wire, Class, Client, Hello, Request, Transport};

pub fn examples() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples")
}

/// Builds and publishes every law package and source once, before the
/// first REPL starts; each then boots `--prebuilt` on the result. Returns
/// `(fingerprint, placeholder)` for each.
pub fn fingerprints() -> &'static [(String, String)] {
    static FPS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    FPS.get_or_init(|| {
        let laws = taggart_lawbuild::build_all().expect("building law packages");
        let sources = taggart_lawbuild::build_sources().expect("building sources");
        taggart_lawbuild::publish_laws(&laws).expect("publishing laws");
        laws.into_iter()
            .map(|b| (b.fingerprint, b.name))
            .chain(sources.into_iter().map(|s| (s.fingerprint, s.name)))
            .map(|(fp, name)| (fp, format!("{{{{{name}}}}}")))
            .collect()
    })
}

pub fn hello(principal: &str, tier: Class) -> Hello {
    Hello { protocol: wire::PROTOCOL.into(), client: "taggart tests".into(), principal: principal.into(), tier }
}

/// A directory for a test's store, removed with its daemon, if one is
/// running, when the test ends.
pub struct Scratch {
    pub dir: PathBuf,
}

impl Scratch {
    pub fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("taggart-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch { dir }
    }

    pub fn store(&self) -> PathBuf {
        self.dir.join("store.db")
    }

    pub fn store_arg(&self) -> String {
        self.store().to_str().unwrap().to_string()
    }

    pub fn socket(&self) -> PathBuf {
        wire::paths::socket(&self.store()).unwrap()
    }

    /// The daemon's log, for a failing assertion.
    pub fn log(&self) -> String {
        std::fs::read_to_string(wire::paths::log(&self.store())).unwrap_or_default()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        stop(&self.store());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Stops the store's daemon, if one is listening, and waits for its
/// socket to go.
pub fn stop(store: &Path) {
    let Ok(socket) = wire::paths::socket(store) else { return };
    if let Ok(mut c) = Client::connect(&socket, hello("user:owner", Class::Operator)) {
        let _ = c.call(Request::Shutdown);
    }
    gone(&socket, Duration::from_secs(20));
}

/// Waits until `path` does not exist; whether it went within `limit`.
pub fn gone(path: &Path, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while path.exists() {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}
