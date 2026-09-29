//! Fetching a specifier's artifact into a staging directory: a directory
//! under the store root, a git commit, or a registry package.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::registry::Registry;
use crate::spec::{Form, Specifier};
use crate::ResolveError;

#[derive(Clone, Debug)]
pub struct Fetcher {
    /// What `file://` paths are relative to.
    pub store_root: PathBuf,
    pub registry: Registry,
}

impl Fetcher {
    pub fn fetch(&self, spec: &Specifier, into: &Path) -> Result<(), ResolveError> {
        match &spec.form {
            Form::File { path } => {
                let dir = self.store_root.join(path);
                if !dir.is_dir() {
                    return Err(ResolveError::Fetch(format!("{} is not a directory", dir.display())));
                }
                crate::pack::copy_dir(&dir, into).map_err(|e| ResolveError::Fetch(format!("{}: {e}", dir.display())))
            }
            Form::Git { url, commit } => git(url, commit, into),
            Form::Package { name, version } => self.registry.fetch(name, version, into).map_err(ResolveError::Fetch),
        }
    }
}

fn fetch_err(why: impl Into<String>) -> ResolveError {
    ResolveError::Fetch(why.into())
}

fn git_command(git_dir: Option<&Path>) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0").env_remove("GIT_DIR").env_remove("GIT_WORK_TREE");
    if let Some(d) = git_dir {
        cmd.arg("--git-dir").arg(d);
    }
    cmd
}

/// Runs git and returns its stdout.
fn run_git(git_dir: Option<&Path>, args: &[&str]) -> Result<Vec<u8>, ResolveError> {
    let out = git_command(git_dir).args(args).output().map_err(|e| fetch_err(format!("running git: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(fetch_err(format!("git {}: {}", args[0], err.trim())));
    }
    Ok(out.stdout)
}

/// The files of a commit, read from git's objects rather than a checkout, so
/// no line-ending conversion, attribute or filter driver on this host can
/// change the bytes. The fingerprint is still the canonical pack of those
/// files, so a git artifact and the same files from a registry agree.
fn git(url: &str, commit: &str, into: &Path) -> Result<(), ResolveError> {
    let repo = into.join(".git");
    run_git(None, &["clone", "--quiet", "--bare", url, &repo.to_string_lossy()])?;
    let wanted = format!("{commit}^{{commit}}");
    let full = run_git(Some(&repo), &["rev-parse", "--verify", "--quiet", &wanted])
        .map_err(|_| fetch_err(format!("{url} has no commit {commit}")))?;
    let full = String::from_utf8_lossy(&full).trim().to_string();
    if !full.starts_with(commit) {
        return Err(fetch_err(format!("{commit} names {full} in {url}, not a commit it abbreviates")));
    }

    let listing = run_git(Some(&repo), &["ls-tree", "-r", "-z", "--full-tree", &full])?;
    let mut files: Vec<(String, String, bool)> = Vec::new();
    for entry in listing.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let entry = std::str::from_utf8(entry).map_err(|_| fetch_err(format!("a path in {full} is not UTF-8")))?;
        let (meta, path) = entry.split_once('\t').ok_or_else(|| fetch_err(format!("git ls-tree printed `{entry}`")))?;
        let meta: Vec<&str> = meta.split(' ').collect();
        let executable = match meta.as_slice() {
            ["100644", "blob", _] => false,
            ["100755", "blob", _] => true,
            ["120000", ..] => return Err(fetch_err(format!("{path} is a symlink; an artifact packs only files"))),
            ["160000", ..] => return Err(fetch_err(format!("{path} is a submodule; an artifact packs only files"))),
            _ => return Err(fetch_err(format!("{path} is `{}` in {full}, not a file", meta.join(" ")))),
        };
        if !Path::new(path).components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(fetch_err(format!("{path} in {full} leaves the artifact")));
        }
        files.push((path.to_string(), meta[2].to_string(), executable));
    }

    let blobs = cat_blobs(&repo, files.iter().map(|f| f.1.as_str()).collect())?;
    for ((path, _, executable), bytes) in files.iter().zip(blobs) {
        let dest = into.join(path);
        let io = |e: std::io::Error| ResolveError::Io(format!("{}: {e}", dest.display()));
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        std::fs::write(&dest, bytes).map_err(io)?;
        crate::pack::set_executable(&dest, *executable).map_err(io)?;
    }
    std::fs::remove_dir_all(&repo).map_err(|e| ResolveError::Io(e.to_string()))
}

/// Blob contents by object id, through one `git cat-file --batch`.
fn cat_blobs(repo: &Path, ids: Vec<&str>) -> Result<Vec<Vec<u8>>, ResolveError> {
    let io = |e: std::io::Error| fetch_err(format!("git cat-file: {e}"));
    let mut child = git_command(Some(repo))
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(io)?;
    let input: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut blobs = Vec::with_capacity(ids.len());
    for id in ids {
        let mut header = String::new();
        out.read_line(&mut header).map_err(io)?;
        let size = match header.split_whitespace().collect::<Vec<_>>().as_slice() {
            [_, "blob", size] => size.parse::<usize>().map_err(|_| fetch_err(format!("git cat-file printed `{}`", header.trim())))?,
            _ => return Err(fetch_err(format!("{id} is not a blob: `{}`", header.trim()))),
        };
        let mut bytes = vec![0; size + 1];
        out.read_exact(&mut bytes).map_err(io)?;
        bytes.pop();
        blobs.push(bytes);
    }
    writer.join().map_err(|_| fetch_err("git cat-file: the writer panicked"))?.map_err(io)?;
    child.wait().map_err(io)?;
    Ok(blobs)
}
