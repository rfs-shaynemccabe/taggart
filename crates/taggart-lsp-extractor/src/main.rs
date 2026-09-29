//! `taggart-lsp SERVER [ARGS...]`: serves `extractor:lsp` over
//! `taggart-source/1` on stdin and stdout, running `SERVER ARGS...` as the
//! language server for each revision. A relative `SERVER` that exists is
//! taken from the working directory, which the runner sets to the artifact.

use std::path::Path;
use std::sync::OnceLock;

use taggart_source_sdk::{serve_stdio, Extractor, Handlers, Output, Revision};

static SERVER: OnceLock<Vec<String>> = OnceLock::new();

struct Lsp;

impl Extractor for Lsp {
    fn extract(input: Revision, _: Option<&[u8]>) -> Result<Output, String> {
        let server = SERVER.get().ok_or("no language server")?;
        taggart_lsp_extractor::extract(&input, server)
    }
}

fn main() -> std::io::Result<()> {
    let mut server: Vec<String> = std::env::args().skip(1).collect();
    let Some(program) = server.first_mut() else {
        eprintln!("usage: taggart-lsp SERVER [ARGS...]");
        std::process::exit(2);
    };
    if Path::new(program).is_relative() && Path::new(program).is_file() {
        *program = std::fs::canonicalize(&*program)?.to_string_lossy().into_owned();
    }
    SERVER.set(server).unwrap();
    serve_stdio(Handlers::extractor::<Lsp>())
}
