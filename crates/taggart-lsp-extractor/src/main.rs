//! `taggart-lsp [--language ts|rust|csharp|json] SERVER [ARGS...]`: serves
//! `extractor:lsp` (TypeScript and JavaScript, the default) or one of its
//! siblings over `taggart-source/3` on stdin and stdout, running
//! `SERVER ARGS...` as the language server for each revision.
//!
//! It sends its claims in batches of [`BATCH`], the file revisions with the
//! first. With `TAGGART_SOURCE_STATE` set, as the runner sets it, it keeps
//! the last few analyses there by the tree's hash, so a run that resumes
//! after a pause or a crash sends the rest without starting the server.
//!
//! The server runs in the scratch tree, so a relative `SERVER` or argument
//! that names a file is taken from the working directory, which the runner
//! sets to the artifact.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};
use taggart_lsp_extractor::Language;
use taggart_source_sdk::{serve_stdio, Emitter, Extractor, Handlers, Input, Output, Revision};

/// How many claims go in a batch.
const BATCH: usize = 2000;
/// How many analyses the source state keeps.
const KEPT: usize = 2;

static SERVER: OnceLock<(Language, Vec<String>)> = OnceLock::new();

struct Lsp;

impl Extractor for Lsp {
    fn extract_batched(input: Input, _: Option<&[u8]>, emit: &mut Emitter<'_>) -> Result<Output, String> {
        let (language, server) = SERVER.get().ok_or("no language server")?;
        let kept = kept(&input.revision, *language);
        let resumed = input.resume().and_then(|_| kept.as_deref().and_then(|p| std::fs::read(p).ok()));
        let all = match resumed.and_then(|b| serde_json::from_slice::<Output>(&b).ok()) {
            Some(all) => all,
            None => {
                let all = taggart_lsp_extractor::extract(&input.revision, *language, server)?;
                if let Some(path) = &kept {
                    keep(path, &all);
                }
                all
            }
        };
        emit.in_batches(all, BATCH, input.resume())
    }
}

/// Where the analysis of `input` by `language` is kept, if anywhere.
fn kept(input: &Revision, language: Language) -> Option<PathBuf> {
    let state = std::env::var_os("TAGGART_SOURCE_STATE")?;
    let mut hash = Sha256::new();
    hash.update(language.extractor().as_bytes());
    hash.update([0]);
    hash.update(&input.node);
    hash.update([0]);
    hash.update(&input.content);
    let name: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Some(PathBuf::from(state).join("analyses").join(format!("{name}.json")))
}

/// Keeps `all` at `path`, and only the newest [`KEPT`] beside it.
fn keep(path: &Path, all: &Output) {
    let Some(dir) = path.parent() else { return };
    let Ok(bytes) = serde_json::to_vec(all) else { return };
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&tmp, bytes)).and_then(|_| std::fs::rename(&tmp, path)).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    let mut others: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    others.sort();
    for (_, old) in others.iter().rev().skip(KEPT) {
        let _ = std::fs::remove_file(old);
    }
}

fn usage() -> ! {
    eprintln!("usage: taggart-lsp [--language ts|rust|csharp|json] SERVER [ARGS...]");
    std::process::exit(2);
}

fn main() -> std::io::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut language = Language::TypeScript;
    if args.first().map(String::as_str) == Some("--language") {
        let Some(l) = args.get(1).and_then(|l| Language::from_flag(l)) else { usage() };
        language = l;
        args.drain(..2);
    }
    if args.is_empty() {
        usage();
    }
    for a in &mut args {
        if !a.starts_with('-') && Path::new(a.as_str()).is_relative() && Path::new(a.as_str()).is_file() {
            *a = std::fs::canonicalize(&*a)?.to_string_lossy().into_owned();
        }
    }
    SERVER.set((language, args)).unwrap();
    serve_stdio(Handlers::extractor::<Lsp>())
}
