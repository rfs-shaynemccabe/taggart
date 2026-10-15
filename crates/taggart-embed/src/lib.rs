//! Text embeddings: bge-small-en-v1.5 on candle, in pure Rust.
//!
//! The model's files are pinned by sha256 in `model.lock`. [`fetch`]
//! downloads each once into a cache named by its hash (by default
//! `target/embed-model/<sha256>`) and refuses bytes that do not match, and
//! [`install`] lays them out under their names for an artifact to bundle.
//! [`Bge`] runs the model single-threaded, so a text's vector is the same
//! on every machine and replay sees the same cosines.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

/// The model's name, which keys its vectors.
pub const MODEL: &str = "bge-small-en-v1.5";
/// The most tokens the model reads; longer texts are cut.
pub const MAX_TOKENS: usize = 512;

const LOCK: &str = include_str!("../model.lock");

/// A pinned model file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub name: String,
    pub sha256: String,
    pub url: String,
}

/// The files `model.lock` pins.
pub fn pinned() -> Vec<Pinned> {
    parse_lock(LOCK)
}

/// One hash for the pinned model: of its files' hashes, in lock order. A
/// vector cached under it is the one the model gives.
pub fn model_sha() -> String {
    let mut h = Sha256::new();
    for p in pinned() {
        h.update(p.sha256.as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())
}

/// A lock's files: one `name sha256 url` per line, `#` comments.
pub fn parse_lock(text: &str) -> Vec<Pinned> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            Some(Pinned { name: parts.next()?.into(), sha256: parts.next()?.into(), url: parts.next()?.into() })
        })
        .collect()
}

/// Where fetched files are cached: `TAGGART_EMBED_MODEL_DIR`, or the
/// workspace's `target/embed-model`, the workspace being `TAGGART_HOME` when
/// set.
pub fn cache_dir() -> PathBuf {
    match (std::env::var_os("TAGGART_EMBED_MODEL_DIR"), std::env::var_os("TAGGART_HOME")) {
        (Some(dir), _) => PathBuf::from(dir),
        (None, Some(home)) => PathBuf::from(home).join("target/embed-model"),
        (None, None) => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/embed-model"),
    }
}

/// Each pinned file in `dir` as `<sha256>`, downloading what is missing.
/// Returns `(name, path)` in lock order.
pub fn fetch(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    fetch_pinned(&pinned(), dir)
}

/// Each of `pins` in `dir` as `<sha256>`, downloading what is missing and
/// refusing bytes that do not match. Returns `(name, path)` in order.
pub fn fetch_pinned(pins: &[Pinned], dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into();
    let mut out = Vec::new();
    for p in pins {
        let path = dir.join(&p.sha256);
        if !path.is_file() {
            let tmp = dir.join(format!(".{}-{}", p.sha256, std::process::id()));
            let mut bytes = Vec::new();
            agent
                .get(&p.url)
                .call()
                .with_context(|| format!("fetching {}", p.url))?
                .into_body()
                .into_reader()
                .read_to_end(&mut bytes)
                .with_context(|| format!("reading {}", p.url))?;
            let got = hex::encode(Sha256::digest(&bytes));
            if got != p.sha256 {
                bail!("{} is sha256:{got}, not the pinned sha256:{}", p.url, p.sha256);
            }
            fs::write(&tmp, &bytes)?;
            fs::rename(&tmp, &path).with_context(|| path.display().to_string())?;
        }
        out.push((p.name.clone(), path));
    }
    Ok(out)
}

/// Lays the pinned files out under their names in `into`, fetching them
/// first if needed. Hard links where it can, copies otherwise.
pub fn install(into: &Path) -> Result<()> {
    fs::create_dir_all(into)?;
    for (name, path) in fetch(&cache_dir())? {
        let dest = into.join(&name);
        let _ = fs::remove_file(&dest);
        if fs::hard_link(&path, &dest).is_err() {
            fs::copy(&path, &dest).with_context(|| dest.display().to_string())?;
        }
    }
    Ok(())
}

#[cfg(feature = "model")]
pub use model::Bge;

#[cfg(feature = "model")]
mod model {
    use std::path::Path;

    use anyhow::{anyhow, Context, Result};
    use candle_core::{DType, Device, Tensor};
    use candle_nn::VarBuilder;
    use candle_transformers::models::bert::{BertModel, Config};
    use taggart_ports::EmbedPort;
    use tokenizers::{Tokenizer, TruncationParams};

    use super::{cache_dir, fetch, MAX_TOKENS, MODEL};

    /// bge-small-en-v1.5: the `[CLS]` vector of the last layer, unit length.
    pub struct Bge {
        model: BertModel,
        tokenizer: Tokenizer,
        device: Device,
    }

    impl Bge {
        /// Loads the model from a directory holding `config.json`,
        /// `tokenizer.json` and `model.safetensors`, as [`super::install`]
        /// lays them out.
        pub fn load(dir: &Path) -> Result<Bge> {
            Bge::from_files(&dir.join("config.json"), &dir.join("tokenizer.json"), &dir.join("model.safetensors"))
        }

        /// Loads the model from the cache, fetching it first if needed.
        pub fn cached() -> Result<Bge> {
            let files = fetch(&cache_dir())?;
            let path = |name: &str| files.iter().find(|(n, _)| n == name).map(|(_, p)| p.clone()).unwrap();
            Bge::from_files(&path("config.json"), &path("tokenizer.json"), &path("model.safetensors"))
        }

        fn from_files(config: &Path, tokenizer: &Path, weights: &Path) -> Result<Bge> {
            // candle sizes its matmul thread pool from this on every call:
            // one thread keeps the float reductions in one order.
            std::env::set_var("RAYON_NUM_THREADS", "1");
            let device = Device::Cpu;
            let config: Config = serde_json::from_slice(&std::fs::read(config).with_context(|| config.display().to_string())?)?;
            let mut tokenizer = Tokenizer::from_file(tokenizer).map_err(|e| anyhow!("loading {}: {e}", tokenizer.display()))?;
            tokenizer
                .with_truncation(Some(TruncationParams { max_length: MAX_TOKENS, ..Default::default() }))
                .map_err(|e| anyhow!("{e}"))?;
            tokenizer.with_padding(None);
            let bytes = std::fs::read(weights).with_context(|| weights.display().to_string())?;
            let vb = VarBuilder::from_buffered_safetensors(bytes, DType::F32, &device)?;
            let model = BertModel::load(vb, &config)?;
            Ok(Bge { model, tokenizer, device })
        }

        fn vector(&self, text: &str) -> Result<Vec<f32>> {
            let encoding = self.tokenizer.encode(text, true).map_err(|e| anyhow!("{e}"))?;
            let ids = Tensor::new(encoding.get_ids(), &self.device)?.unsqueeze(0)?;
            let types = ids.zeros_like()?;
            let mask = ids.ones_like()?;
            let hidden = self.model.forward(&ids, &types, Some(&mask))?;
            let cls: Vec<f32> = hidden.get(0)?.get(0)?.to_vec1()?;
            let norm = cls.iter().map(|x| x * x).sum::<f32>().sqrt();
            Ok(if norm > 0.0 { cls.iter().map(|x| x / norm).collect() } else { cls })
        }
    }

    impl EmbedPort for Bge {
        fn model(&self) -> String {
            MODEL.to_string()
        }

        fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
            self.vector(text).map_err(|e| format!("{MODEL} could not embed the text: {e}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_pins_three_files() {
        let names: Vec<String> = pinned().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["config.json", "tokenizer.json", "model.safetensors"]);
        assert!(pinned().iter().all(|p| p.sha256.len() == 64 && p.url.starts_with("https://")));
    }

    #[cfg(feature = "model")]
    #[test]
    fn similar_texts_score_higher_and_vectors_repeat() {
        use taggart_ports::{cosine, EmbedPort};
        let bge = Bge::cached().expect("the embedding model (fetched once into target/embed-model)");
        let invoice = bge.embed("compute the invoice total with tax").unwrap();
        let billing = bge.embed("billing: sum line items and apply sales tax").unwrap();
        let weather = bge.embed("the forecast calls for rain over the mountains").unwrap();
        assert_eq!(invoice.len(), 384);
        assert!(cosine(&invoice, &billing) > cosine(&invoice, &weather));
        assert_eq!(invoice, bge.embed("compute the invoice total with tax").unwrap());
    }
}
