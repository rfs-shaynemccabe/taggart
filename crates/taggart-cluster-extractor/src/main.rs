//! `taggart-cluster MODEL_DIR`: serves `extractor:cluster` over
//! `taggart-source/1` on stdin and stdout, embedding with the model in
//! `MODEL_DIR` (relative to the working directory, which the runner sets to
//! the artifact).

use std::path::PathBuf;
use std::sync::OnceLock;

use taggart_cluster_extractor::Params;
use taggart_embed::Bge;
use taggart_source_sdk::{serve_stdio, Extractor, Handlers, Output, Revision};

static MODEL: OnceLock<PathBuf> = OnceLock::new();
static BGE: OnceLock<Result<Bge, String>> = OnceLock::new();

struct Cluster;

impl Extractor for Cluster {
    fn extract(input: Revision, config: Option<&[u8]>) -> Result<Output, String> {
        let params = Params::parse(config)?;
        let dir = MODEL.get().ok_or("no model directory")?;
        let bge = BGE.get_or_init(|| Bge::load(dir).map_err(|e| format!("loading the model from {}: {e:#}", dir.display())));
        let bge = bge.as_ref().map_err(Clone::clone)?;
        taggart_cluster_extractor::extract(&input, bge, &params).map(Output::claims)
    }
}

fn main() -> std::io::Result<()> {
    let Some(dir) = std::env::args().nth(1) else {
        eprintln!("usage: taggart-cluster MODEL_DIR");
        std::process::exit(2);
    };
    MODEL.set(std::fs::canonicalize(&dir)?).unwrap();
    serve_stdio(Handlers::extractor::<Cluster>())
}
