//! `TAGGART_ENGINE_BUILD`: a digest of the code that runs a law and judges
//! its conformance cases, so a pass recorded on disk is trusted only by the
//! same build.

use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

fn files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(path).unwrap().map(|e| e.unwrap().path()).collect();
        entries.sort();
        for entry in entries {
            files(&entry, out);
        }
    } else if path.is_file() {
        out.push(path.to_path_buf());
    }
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../..");
    let mut inputs = vec![root.join("Cargo.lock"), root.join("wit")];
    for krate in ["taggart-engine", "taggart-model", "taggart-syntax", "taggart-ports", "taggart-host"] {
        inputs.push(root.join("crates").join(krate).join("Cargo.toml"));
        inputs.push(root.join("crates").join(krate).join("src"));
    }
    let mut hasher = Sha256::new();
    for input in &inputs {
        println!("cargo:rerun-if-changed={}", input.display());
        let mut found = Vec::new();
        files(input, &mut found);
        for file in found {
            let rel = file.strip_prefix(&root).unwrap_or(&file).to_string_lossy().replace('\\', "/");
            hasher.update(rel.as_bytes());
            hasher.update([0]);
            hasher.update(std::fs::read(&file).unwrap());
            hasher.update([0]);
        }
    }
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let version = Command::new(rustc).arg("-V").output().map(|o| o.stdout).unwrap_or_default();
    for part in [version, std::env::var("PROFILE").unwrap_or_default().into_bytes(), std::env::var("TARGET").unwrap_or_default().into_bytes()] {
        hasher.update(&part);
        hasher.update([0]);
    }
    println!("cargo:rustc-env=TAGGART_ENGINE_BUILD={}", hex::encode(hasher.finalize()));
}
