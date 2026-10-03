//! Every root law passes its suite, run here rather than taken from a
//! recorded pass, and the passes are recorded in the workspace's law cache,
//! where every other test's host takes them (D11). `cargo xtask test` runs
//! this first. It is alone in its process, so no other test's boot has
//! already checked a suite this one must run.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use taggart_host::Host;
use taggart_testkit::taggart_engine::{Engine, MemorySource};
use taggart_testkit::{kernel_text, package, KERNEL};

/// The kernel's laws and suites.
fn kernel_source() -> MemorySource {
    let source = MemorySource::default();
    source.insert(package("kernel-laws").bytes().unwrap());
    for (_, s) in taggart_kernel::suites() {
        source.insert(s.as_bytes().to_vec());
    }
    source
}

/// The files directly in `dir` that `keep` accepts.
fn files(dir: &Path, keep: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file() && keep(p)).collect();
    out.sort();
    out
}

#[test]
fn every_root_law_passes_its_suite() {
    let shared = taggart_lawbuild::workspace_root().join("target/law-cache");
    // An empty conformance cache, so every suite runs; the compiled code is
    // copied in, so no law is compiled again.
    let fresh = tempfile::tempdir().unwrap();
    for cwasm in files(&shared, |p| p.extension().is_some_and(|x| x == "cwasm")) {
        fs::copy(&cwasm, fresh.path().join(cwasm.file_name().unwrap())).unwrap();
    }
    let host = Arc::new(Host::new().expect("creating the law host").with_cache_dir(fresh.path()));
    let engine: Engine = Engine::bootstrap(host, Box::new(kernel_source()), KERNEL, &kernel_text()).unwrap();
    for (name, _) in taggart_kernel::suites() {
        let law = name.replacen('-', "/", 1);
        assert_eq!(engine.law_resolved(&law), Some(true), "{law}");
    }

    let minted = files(&fresh.path().join("conformance"), |p| !p.file_name().unwrap().to_string_lossy().starts_with('.'));
    assert_eq!(minted.len(), taggart_kernel::suites().len(), "a pass is recorded for each suite: {minted:?}");
    let into = shared.join("conformance");
    fs::create_dir_all(&into).unwrap();
    for record in minted {
        let name = record.file_name().unwrap().to_string_lossy().into_owned();
        let tmp = into.join(format!(".{name}.{}", std::process::id()));
        fs::copy(&record, &tmp).unwrap();
        fs::rename(&tmp, into.join(&name)).unwrap();
    }
}
