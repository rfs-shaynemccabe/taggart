//! `taggart-cluster MODEL_DIR`: serves `extractor:cluster` over
//! `taggart-source/3` on stdin and stdout, embedding with the model in
//! `MODEL_DIR` (relative to the working directory, which the runner sets to
//! the artifact). With `TAGGART_SOURCE_STATE` set, as the runner sets it,
//! each file's vector is cached under it. It sends its claims in batches of
//! [`BATCH`]; a resumed run embeds from the cache and skips what was sent.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use taggart_cluster_extractor::{Cached, Params};
use taggart_embed::Bge;
use taggart_source_sdk::{serve_stdio, Emitter, Extractor, Handlers, Input, Output, Revision};

/// How many claims go in a batch.
const BATCH: usize = 2000;

static MODEL: OnceLock<PathBuf> = OnceLock::new();
static BGE: OnceLock<Result<Bge, String>> = OnceLock::new();

struct Cluster;

impl Extractor for Cluster {
    fn extract_batched(input: Input, config: Option<&[u8]>, emit: &mut Emitter<'_>) -> Result<Output, String> {
        let resume = input.resume().map(str::to_string);
        let all = cluster(input.revision, config)?;
        emit.in_batches(all, BATCH, resume.as_deref())
    }
}

fn cluster(input: Revision, config: Option<&[u8]>) -> Result<Output, String> {
    let params = Params::parse(config)?;
    let dir = MODEL.get().ok_or("no model directory")?;
    let bge = BGE.get_or_init(|| Bge::load(dir).map_err(|e| format!("loading the model from {}: {e:#}", dir.display())));
    let bge = bge.as_ref().map_err(Clone::clone)?;
    match std::env::var_os("TAGGART_SOURCE_STATE") {
        Some(state) => {
            let cached = Cached::new(bge, &PathBuf::from(state).join("embeddings"), &taggart_embed::model_sha());
            let out = taggart_cluster_extractor::extract(&input, &cached, &params);
            taggart_source_sdk::progress(format!("{} vectors were cached", cached.hits.load(Ordering::Relaxed)));
            out.map(Output::claims)
        }
        None => taggart_cluster_extractor::extract(&input, bge, &params).map(Output::claims),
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
