//! The canonical pack (README 4.9): an artifact directory as a deterministic
//! ustar archive, whose sha256 is the artifact's fingerprint.
//!
//! Entries are regular files only, sorted by `/`-separated path, with mtime,
//! uid and gid 0, and mode 0644, or 0755 when the file is executable. `.git/`
//! is left out. A fetched directory, a git checkout, and an unpacked
//! registry tarball all go through this one procedure, so two spellings of
//! the same artifact have one fingerprint.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// A file in an artifact: its path inside the artifact, where it is, and
/// whether it is executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackedFile {
    pub path: String,
    pub source: PathBuf,
    pub executable: bool,
}

/// The files of an artifact directory, in pack order.
pub fn files(dir: &Path) -> io::Result<Vec<PackedFile>> {
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<PackedFile>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_dir() {
            if name != ".git" {
                walk(&entry.path(), &path, out)?;
            }
        } else if meta.is_file() {
            out.push(PackedFile { path, source: entry.path(), executable: executable(&meta) });
        } else {
            return Err(io::Error::other(format!("{path} is neither a file nor a directory; an artifact packs only files")));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable(_: &fs::Metadata) -> bool {
    false
}

/// The canonical pack of `dir`, each path under `prefix` (empty for none).
pub fn pack_with_prefix(dir: &Path, prefix: &str) -> io::Result<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    for f in files(dir)? {
        let bytes = fs::read(&f.source)?;
        let mut header = tar::Header::new_ustar();
        header.set_path(format!("{prefix}{}", f.path))?;
        header.set_size(bytes.len() as u64);
        header.set_mode(if f.executable { 0o755 } else { 0o644 });
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder.append(&header, bytes.as_slice())?;
    }
    builder.into_inner()
}

/// The canonical pack of an artifact directory.
pub fn pack(dir: &Path) -> io::Result<Vec<u8>> {
    pack_with_prefix(dir, "")
}

/// The hex sha256 of the canonical pack: the artifact's fingerprint.
pub fn fingerprint(dir: &Path) -> io::Result<String> {
    Ok(hex::encode(Sha256::digest(pack(dir)?)))
}

/// A gzipped tarball of `dir` under `package/`, as a registry serves one.
pub fn tarball(dir: &Path) -> io::Result<Vec<u8>> {
    use std::io::Write;
    let tar = pack_with_prefix(dir, "package/")?;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar)?;
    gz.finish()
}

/// Unpacks a registry tarball into `into`, stripping its top directory
/// (`package/`). Paths that would leave `into` are refused.
pub fn unpack_tarball(bytes: &[u8], into: &Path) -> io::Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let mut parts = path.components();
        parts.next();
        let rel: PathBuf = parts.collect();
        let safe = rel.components().all(|c| matches!(c, std::path::Component::Normal(_)));
        if rel.as_os_str().is_empty() || !safe {
            if entry.header().entry_type().is_dir() || rel.as_os_str().is_empty() {
                continue;
            }
            return Err(io::Error::other(format!("the tarball entry {} leaves the package", path.display())));
        }
        match entry.header().entry_type() {
            t if t.is_dir() => fs::create_dir_all(into.join(&rel))?,
            t if t.is_file() => {
                let dest = into.join(&rel);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mode = entry.header().mode().unwrap_or(0o644);
                let mut file = fs::File::create(&dest)?;
                io::copy(&mut entry, &mut file)?;
                set_executable(&dest, mode & 0o111 != 0)?;
            }
            _ => return Err(io::Error::other(format!("the tarball entry {} is not a file", path.display()))),
        }
    }
    Ok(())
}

/// Copies a directory's files, as the pack sees them, into `into`.
pub fn copy_dir(from: &Path, into: &Path) -> io::Result<()> {
    for f in files(from)? {
        let dest = into.join(&f.path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&f.source, &dest)?;
        set_executable(&dest, f.executable)?;
    }
    Ok(())
}

#[cfg(unix)]
pub fn set_executable(path: &Path, executable: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }))
}

#[cfg(not(unix))]
pub fn set_executable(_: &Path, _: bool) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch;

    fn write(dir: &Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn the_pack_ignores_mtimes_order_and_git() {
        let a = scratch("pack-a");
        write(&a, "taggart.json", "{}");
        write(&a, "bin/x", "x");
        let b = scratch("pack-b");
        write(&b, "bin/x", "x");
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&b, "taggart.json", "{}");
        write(&b, ".git/HEAD", "ref: main");
        assert_eq!(fingerprint(&a).unwrap(), fingerprint(&b).unwrap());
        let names: Vec<String> = files(&b).unwrap().into_iter().map(|f| f.path).collect();
        assert_eq!(names, vec!["bin/x", "taggart.json"]);

        write(&b, "bin/x", "y");
        assert_ne!(fingerprint(&a).unwrap(), fingerprint(&b).unwrap(), "content counts");
    }

    #[test]
    fn the_exec_bit_counts() {
        let a = scratch("pack-exec");
        write(&a, "bin/x", "x");
        let before = fingerprint(&a).unwrap();
        set_executable(&a.join("bin/x"), true).unwrap();
        let after = fingerprint(&a).unwrap();
        assert!(cfg!(not(unix)) || before != after);
        set_executable(&a.join("bin/x"), false).unwrap();
        assert_eq!(fingerprint(&a).unwrap(), before, "only the exec bit counts, not the rest of the mode");
    }

    #[test]
    fn a_tarball_round_trips_to_the_same_fingerprint() {
        let a = scratch("pack-tgz");
        write(&a, "taggart.json", "{}");
        write(&a, "lib/x.wasm", "\0asm");
        set_executable(&a.join("taggart.json"), true).unwrap();
        let out = scratch("pack-tgz-out");
        unpack_tarball(&tarball(&a).unwrap(), &out).unwrap();
        assert_eq!(fingerprint(&a).unwrap(), fingerprint(&out).unwrap());
    }
}
