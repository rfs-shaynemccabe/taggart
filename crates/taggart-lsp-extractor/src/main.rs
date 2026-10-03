//! `taggart-lsp [--language ts|rust|csharp|json] SERVER [ARGS...]`: serves
//! `extractor:lsp` (TypeScript and JavaScript, the default) or one of its
//! siblings over `taggart-source/1` on stdin and stdout, running
//! `SERVER ARGS...` as the language server for each revision.
//!
//! The server runs in the scratch tree, so a relative `SERVER` or argument
//! that names a file is taken from the working directory, which the runner
//! sets to the artifact.

use std::path::Path;
use std::sync::OnceLock;

use taggart_lsp_extractor::Language;
use taggart_source_sdk::{serve_stdio, Extractor, Handlers, Output, Revision};

static SERVER: OnceLock<(Language, Vec<String>)> = OnceLock::new();

struct Lsp;

impl Extractor for Lsp {
    fn extract(input: Revision, _: Option<&[u8]>) -> Result<Output, String> {
        let (language, server) = SERVER.get().ok_or("no language server")?;
        taggart_lsp_extractor::extract(&input, *language, server)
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
