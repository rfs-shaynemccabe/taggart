//! Where a store's daemon listens, and the files beside the store.

use std::ffi::OsString;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The directory sockets live in: `$TAGGART_RUNTIME_DIR`, else
/// `taggart-$UID` under `$XDG_RUNTIME_DIR` or `$TMPDIR` (or `/tmp`),
/// created private to the user.
pub fn runtime_dir() -> io::Result<PathBuf> {
    let dir = match std::env::var_os("TAGGART_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d),
        None => {
            let base = std::env::var_os("XDG_RUNTIME_DIR")
                .or_else(|| std::env::var_os("TMPDIR"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"));
            // SAFETY: getuid has no preconditions and cannot fail.
            base.join(format!("taggart-{}", unsafe { libc::getuid() }))
        }
    };
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let perms = std::fs::metadata(&dir)?.permissions();
    if perms.mode() & 0o077 != 0 {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

/// The store's path with its directory resolved, whether or not the file
/// exists yet.
pub fn canonical_store(store: &Path) -> io::Result<PathBuf> {
    if let Ok(p) = store.canonicalize() {
        return Ok(p);
    }
    let name = store.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{} names no file", store.display())))?;
    let parent = match store.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    Ok(parent.canonicalize()?.join(name))
}

/// The socket the store's daemon listens on. It is named by a digest of
/// the store's canonical path, which keeps it short enough for a Unix
/// socket (104 bytes on macOS).
pub fn socket(store: &Path) -> io::Result<PathBuf> {
    let canonical = canonical_store(store)?;
    let digest = taggart_model::sha256_hex(canonical.as_os_str().as_encoded_bytes());
    Ok(runtime_dir()?.join(format!("{}.sock", &digest[..16])))
}

fn beside(store: &Path, suffix: &str) -> PathBuf {
    let mut s = OsString::from(store.as_os_str());
    s.push(suffix);
    PathBuf::from(s)
}

/// The file whose exclusive lock makes a process the store's one writer.
pub fn lock(store: &Path) -> PathBuf {
    beside(store, ".lock")
}

/// Where a daemon the client starts writes its log.
pub fn log(store: &Path) -> PathBuf {
    beside(store, ".taggartd.log")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_is_short_and_depends_only_on_the_store() {
        let dir = std::env::temp_dir();
        let a = socket(&dir.join("a.db")).unwrap();
        let b = socket(&dir.join("./a.db")).unwrap();
        let c = socket(&dir.join("b.db")).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.as_os_str().len() < 104, "{}", a.display());
    }

    #[test]
    fn files_sit_beside_the_store() {
        assert_eq!(lock(Path::new("/x/s.db")), PathBuf::from("/x/s.db.lock"));
        assert_eq!(log(Path::new("/x/s.db")), PathBuf::from("/x/s.db.taggartd.log"));
    }
}
