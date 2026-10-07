//! The fingerprint-keyed cache.
//!
//! - `artifacts/<fp>/`: a verified source artifact, unpacked;
//! - `laws/<fp>.wasm`: a verified law component;
//! - `blobs/<hex>`: a verified blob, such as a conformance suite;
//! - `staging/`: fetches in progress, moved into place once verified.
//!
//! Everything is content-addressed, so two stores that pin the same
//! fingerprint share one entry however the specifier was spelled.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::pack;
use crate::ResolveError;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cache {
    pub root: PathBuf,
}

impl Cache {
    pub fn new(root: impl Into<PathBuf>) -> Cache {
        Cache { root: root.into() }
    }

    pub fn artifact(&self, fingerprint: &str) -> PathBuf {
        self.root.join("artifacts").join(fingerprint)
    }

    /// Where a process source of this artifact may keep what it learns
    /// between runs, so a new artifact starts with none of it.
    pub fn state(&self, fingerprint: &str) -> PathBuf {
        self.root.join("state").join(fingerprint)
    }

    /// A verified artifact, if the cache has it.
    pub fn lookup(&self, fingerprint: &str) -> Option<PathBuf> {
        let dir = self.artifact(fingerprint);
        dir.is_dir().then_some(dir)
    }

    /// A fresh, empty staging directory.
    pub fn staging(&self) -> Result<PathBuf, ResolveError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = self.root.join("staging").join(format!("{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| ResolveError::Io(format!("{}: {e}", dir.display())))?;
        Ok(dir)
    }

    /// Verifies a staged artifact against its pin and moves it into place.
    /// A mismatch leaves nothing behind.
    pub fn admit(&self, staged: &Path, pinned: &str) -> Result<PathBuf, ResolveError> {
        let got = pack::fingerprint(staged).map_err(|e| ResolveError::Io(format!("packing {}: {e}", staged.display())));
        let got = match got {
            Ok(g) => g,
            Err(e) => {
                let _ = std::fs::remove_dir_all(staged);
                return Err(e);
            }
        };
        if got != pinned {
            let _ = std::fs::remove_dir_all(staged);
            return Err(ResolveError::Mismatch { pinned: pinned.to_string(), got });
        }
        let dest = self.artifact(pinned);
        if dest.is_dir() {
            let _ = std::fs::remove_dir_all(staged);
            return Ok(dest);
        }
        std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| ResolveError::Io(e.to_string()))?;
        if std::fs::rename(staged, &dest).is_err() && !dest.is_dir() {
            return Err(ResolveError::Io(format!("moving {} into the cache", staged.display())));
        }
        let _ = std::fs::remove_dir_all(staged);
        Ok(dest)
    }

    pub fn law(&self, fingerprint: &str) -> PathBuf {
        self.root.join("laws").join(format!("{fingerprint}.wasm"))
    }

    pub fn blob(&self, hex: &str) -> PathBuf {
        self.root.join("blobs").join(hex)
    }

    /// Stores bytes under their own sha256 at `path(hex)`, if they hash to `hex`.
    pub fn put_verified(&self, path: PathBuf, hex: &str, bytes: &[u8]) -> Result<(), ResolveError> {
        let got = taggart_model::sha256_hex(bytes);
        if got != hex {
            return Err(ResolveError::Mismatch { pinned: hex.to_string(), got });
        }
        if path.is_file() {
            return Ok(());
        }
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| ResolveError::Io(e.to_string()))?;
        crate::write_atomic(&path, bytes).map_err(|e| ResolveError::Io(format!("{}: {e}", path.display())))
    }
}
