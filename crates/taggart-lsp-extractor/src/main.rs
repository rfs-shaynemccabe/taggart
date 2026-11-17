//! `taggart-lsp [--phase decl|link] [--language ts|rust|csharp|json|terraform] SERVER [ARGS...]`:
//! serves `extractor:lsp` (TypeScript and JavaScript, the default) or one of
//! its siblings over `taggart-source/3` on stdin and stdout, running
//! `SERVER ARGS...` as the language server for each revision. Terraform
//! runs no server, so `--language terraform` takes no `SERVER`. With
//! `--phase`, it serves a segment's first or second pass instead
//! ([`taggart_lsp_extractor::segment`]), whose manifest names the language.
//!
//! `taggart-lsp --phase segment [--cap N]` serves `extractor:segment`, which
//! starts no server, and sends the segments' revisions a few at a time.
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
/// How many segments' revisions go in a batch.
const SEGMENTS: usize = 8;
/// How many analyses the source state keeps.
const KEPT: usize = 2;

static SERVER: OnceLock<(Phase, Language, Vec<String>)> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The whole tree in one run.
    Single,
    Segment { cap: usize },
    Decl,
    Link,
}

struct Lsp;

impl Extractor for Lsp {
    fn extract_batched(input: Input, _: Option<&[u8]>, emit: &mut Emitter<'_>) -> Result<Output, String> {
        let (phase, language, server) = SERVER.get().ok_or("no language server")?;
        let kept = kept(&input.revision, *phase, *language);
        let resumed = input.resume().and_then(|_| kept.as_deref().and_then(|p| std::fs::read(p).ok()));
        let all = match resumed.and_then(|b| serde_json::from_slice::<Output>(&b).ok()) {
            Some(all) => all,
            None => {
                let all = match phase {
                    Phase::Single => taggart_lsp_extractor::extract(&input.revision, *language, server)?,
                    Phase::Segment { cap } => taggart_lsp_extractor::segment::segment(&input.revision, *cap)?,
                    Phase::Decl => taggart_lsp_extractor::declare(&input.revision, server)?,
                    Phase::Link => taggart_lsp_extractor::link(&input.revision, server)?,
                };
                if let Some(path) = &kept {
                    keep(path, &all);
                }
                all
            }
        };
        match phase {
            Phase::Segment { .. } => by_segments(all, emit, input.resume()),
            _ => emit.in_batches(all, BATCH, input.resume()),
        }
    }
}

/// Sends a segmenter's revisions [`SEGMENTS`] segments (two revisions
/// each) at a time, skipping what `resume` says the store has, and its
/// claims with the last.
fn by_segments(all: Output, emit: &mut Emitter<'_>, resume: Option<&str>) -> Result<Output, String> {
    let skip = resume.and_then(|r| r.strip_prefix("revisions:")).and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
    let mut revisions: Vec<_> = all.revisions.into_iter().skip(skip).collect();
    let mut sent = skip;
    while revisions.len() > 2 * SEGMENTS {
        let rest = revisions.split_off(2 * SEGMENTS);
        sent += revisions.len();
        emit.batch(Output { claims: String::new(), revisions: std::mem::replace(&mut revisions, rest) }, format!("revisions:{sent}"))?;
    }
    Ok(Output { claims: all.claims, revisions })
}

/// Where the analysis of `input` by `language` in `phase` is kept, if
/// anywhere.
fn kept(input: &Revision, phase: Phase, language: Language) -> Option<PathBuf> {
    let state = std::env::var_os("TAGGART_SOURCE_STATE")?;
    let mut hash = Sha256::new();
    hash.update(format!("{phase:?}").as_bytes());
    hash.update([0]);
    hash.update(language.extractor().as_bytes());
    hash.update([0]);
    hash.update(&input.node);
    hash.update([0]);
    hash.update(&input.content);
    for c in &input.context {
        hash.update([0]);
        hash.update(&c.node);
        hash.update([0]);
        hash.update(&c.rev);
    }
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
    eprintln!("usage: taggart-lsp [--phase decl|link] [--language ts|rust|csharp|json] SERVER [ARGS...]");
    eprintln!("       taggart-lsp [--phase decl|link] --language terraform");
    eprintln!("       taggart-lsp --phase segment [--cap N]");
    std::process::exit(2);
}

fn main() -> std::io::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut language = Language::TypeScript;
    let mut phase = Phase::Single;
    let mut cap = taggart_lsp_extractor::segment::CAP;
    loop {
        match args.first().map(String::as_str) {
            Some("--language") => {
                let Some(l) = args.get(1).and_then(|l| Language::from_flag(l)) else { usage() };
                language = l;
            }
            Some("--phase") => {
                phase = match args.get(1).map(String::as_str) {
                    Some("segment") => Phase::Segment { cap },
                    Some("decl") => Phase::Decl,
                    Some("link") => Phase::Link,
                    _ => usage(),
                };
            }
            Some("--cap") => {
                let Some(n) = args.get(1).and_then(|n| n.parse::<usize>().ok()).filter(|n| *n > 0) else { usage() };
                cap = n;
            }
            _ => break,
        }
        args.drain(..2);
    }
    if let Phase::Segment { .. } = phase {
        if !args.is_empty() {
            usage();
        }
        SERVER.set((Phase::Segment { cap }, language, Vec::new())).unwrap();
        return serve_stdio(Handlers::extractor::<Lsp>());
    }
    if args.is_empty() != language.serverless() {
        usage();
    }
    for a in &mut args {
        if !a.starts_with('-') && Path::new(a.as_str()).is_relative() && Path::new(a.as_str()).is_file() {
            *a = std::fs::canonicalize(&*a)?.to_string_lossy().into_owned();
        }
    }
    SERVER.set((phase, language, args)).unwrap();
    serve_stdio(Handlers::extractor::<Lsp>())
}
