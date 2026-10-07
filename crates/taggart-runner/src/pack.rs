//! The canonical pack (ARCHITECTURE 4.9): an artifact directory as a deterministic
//! ustar archive, whose sha256 is the artifact's fingerprint.
//!
//! Entries are regular files only, sorted by `/`-separated path, with mtime,
//! uid and gid 0, and mode 0644, or 0755 when the file is executable. A path
//! too long for a ustar header follows a GNU long-name entry. `.git/`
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
    walk(dir, "", &mut out, &mut |_, _| false)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// The file at a snapshot's root that leaves paths out of it, in
/// gitignore syntax.
pub const SNAPSHOT_IGNORE: &str = ".taggartignore";

/// The files a snapshot of `dir` packs, in pack order: an artifact's
/// files, less the paths `dir/.taggartignore` leaves out, which are not
/// walked; and how many paths it left out. An artifact's own pack does not
/// read the file, so its fingerprint does not depend on it.
pub fn snapshot_files(dir: &Path) -> io::Result<(Vec<PackedFile>, usize)> {
    let rules = dir.join(SNAPSHOT_IGNORE);
    if !rules.is_file() {
        return Ok((files(dir)?, 0));
    }
    let bad = |e: ignore::Error| io::Error::other(format!("{}: {e}", rules.display()));
    let mut builder = ignore::gitignore::GitignoreBuilder::new(dir);
    if let Some(e) = builder.add(&rules) {
        return Err(bad(e));
    }
    let ignore = builder.build().map_err(bad)?;
    let mut left_out = 0;
    let mut out = Vec::new();
    walk(dir, "", &mut out, &mut |path, is_dir| {
        let skip = ignore.matched(path, is_dir).is_ignore();
        left_out += usize::from(skip);
        skip
    })?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((out, left_out))
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<PackedFile>, skip: &mut dyn FnMut(&str, bool) -> bool) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        let meta = fs::symlink_metadata(entry.path())?;
        if (name == ".git" && meta.is_dir()) || skip(&path, meta.is_dir()) {
            continue;
        }
        if meta.is_dir() {
            walk(&entry.path(), &path, out, skip)?;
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
    pack_listed(&files(dir)?, prefix)
}

/// The canonical pack of `files`, which are in pack order.
pub fn pack_files(files: &[PackedFile]) -> io::Result<Vec<u8>> {
    pack_listed(files, "")
}

fn pack_listed(files: &[PackedFile], prefix: &str) -> io::Result<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    for f in files {
        let bytes = fs::read(&f.source)?;
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len() as u64);
        header.set_mode(if f.executable { 0o755 } else { 0o644 });
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_entry_type(tar::EntryType::Regular);
        builder.append_data(&mut header, format!("{prefix}{}", f.path), bytes.as_slice())?;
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
    fn a_snapshot_leaves_out_what_taggartignore_names() {
        let a = scratch("pack-ignore");
        write(&a, "src/lib.rs", "x");
        write(&a, "src/gen.rs", "x");
        write(&a, "target/debug/big", "x");
        write(&a, "fixtures/shop/a.ts", "x");
        write(&a, "notes.log", "x");
        write(&a, "keep.log", "x");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("src", a.join("target/link")).unwrap();
            assert!(snapshot_files(&a).is_err(), "without the file, a symlink is refused as it is by the pack");
        }

        let rules = "target/\n/fixtures\n*.log\n!keep.log\nsrc/gen.rs\n";
        write(&a, SNAPSHOT_IGNORE, rules);
        let (files, left_out) = snapshot_files(&a).unwrap();
        let kept: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(kept, vec![".taggartignore", "keep.log", "src/lib.rs"], "an ignored directory is not walked, so its symlink is not seen");
        assert_eq!(left_out, 4);

        let b = scratch("pack-ignore-kept");
        write(&b, SNAPSHOT_IGNORE, rules);
        write(&b, "keep.log", "x");
        write(&b, "src/lib.rs", "x");
        assert_eq!(pack_files(&files).unwrap(), pack(&b).unwrap(), "what is kept packs as a tree of only those files would");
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
    fn a_long_path_is_packed_whole() {
        let a = scratch("pack-long");
        let long = format!("{}/{}.js", ["spec"; 30].join("/"), "a".repeat(120));
        write(&a, &long, "x");
        write(&a, "short.js", "y");
        let out = scratch("pack-long-out");
        unpack_tarball(&tarball(&a).unwrap(), &out).unwrap();
        assert_eq!(fs::read_to_string(out.join(&long)).unwrap(), "x");
        assert_eq!(fingerprint(&a).unwrap(), fingerprint(&out).unwrap());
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
