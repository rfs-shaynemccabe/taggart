//! The runner: the host side of D12. It resolves what a source's `HAS
//! implementation:` pins, verifies the artifact against its fingerprint,
//! caches it by fingerprint, and runs exactly that, as a process speaking
//! JSON lines or as a WASI component. It resolves law pins the same way, into
//! a cache the engine's law source reads (section 2b of the runner plan).
//!
//! The engine stays pure: it sees only claims, fingerprints the runner
//! verified, and producers attached through its `Producer` trait.

pub mod adapter;
pub mod cache;
pub mod exec;
pub mod fetch;
pub mod laws;
pub mod manifest;
pub mod pack;
pub mod process;
pub mod registry;
pub mod sources;
pub mod spec;
pub mod wasi;

use std::path::{Path, PathBuf};

pub use adapter::{output, parse_claims, RunnerProducer};
pub use cache::Cache;
pub use exec::{Batch, Batches, Limits, Output, Produced, Revision, SourceKind, SourceRunner};
pub use process::ProcessRunner;
pub use sources::{Lent, SourceStatus, Sources};
pub use wasi::{WasiHost, WasiRunner};
pub use fetch::Fetcher;
pub use laws::{LawResolver, ResolvedSource, Vendored};
pub use manifest::{Entry, Manifest};
pub use registry::Registry;
pub use spec::{Form, Specifier};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("{0}")]
    Spec(String),
    #[error("fetching failed: {0}")]
    Fetch(String),
    #[error("the artifact is sha256:{got}, not the pinned sha256:{pinned}")]
    Mismatch { pinned: String, got: String },
    #[error("{0}")]
    Manifest(String),
    #[error("{0}")]
    Io(String),
}

/// An artifact the runner fetched and verified.
#[derive(Clone, Debug)]
pub struct Resolved {
    pub spec: Specifier,
    /// The artifact, unpacked in the cache.
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// The `taggart.json` entry the specifier selects.
    pub entry_name: String,
    pub entry: Entry,
    /// The artifact's state directory ([`Cache::state`]).
    pub state: PathBuf,
}

impl Resolved {
    pub fn fingerprint(&self) -> &str {
        &self.spec.fingerprint
    }
}

/// Resolves specifiers: from the cache when it has the fingerprint, else by
/// fetching and verifying.
#[derive(Clone, Debug)]
pub struct Resolver {
    pub cache: Cache,
    pub fetcher: Fetcher,
}

impl Resolver {
    pub fn new(cache: impl Into<PathBuf>, store_root: impl Into<PathBuf>, registry: Registry) -> Resolver {
        Resolver { cache: Cache::new(cache), fetcher: Fetcher { store_root: store_root.into(), registry } }
    }

    /// Resolves an implementation specifier to its verified artifact.
    pub fn resolve(&self, text: &str) -> Result<Resolved, ResolveError> {
        let spec = Specifier::parse(text).map_err(ResolveError::Spec)?;
        let dir = match self.cache.lookup(&spec.fingerprint) {
            Some(dir) => dir,
            None => {
                let staged = self.cache.staging()?;
                if let Err(e) = self.fetcher.fetch(&spec, &staged) {
                    let _ = std::fs::remove_dir_all(&staged);
                    return Err(e);
                }
                self.cache.admit(&staged, &spec.fingerprint)?
            }
        };
        let manifest = Manifest::read(&dir).map_err(ResolveError::Manifest)?;
        let (name, entry) = manifest.entry(spec.entry.as_deref()).map_err(ResolveError::Manifest)?;
        let (entry_name, entry) = (name.to_string(), entry.clone());
        let state = self.cache.state(&spec.fingerprint);
        Ok(Resolved { spec, dir, manifest, entry_name, entry, state })
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}-{n}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// A fresh, empty directory for a test.
#[doc(hidden)]
pub fn scratch(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join("taggart-runner-tests").join(format!("{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
