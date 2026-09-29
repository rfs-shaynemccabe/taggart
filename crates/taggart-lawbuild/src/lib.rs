//! Builds law packages: `cargo build --target wasm32-unknown-unknown`, wraps
//! the core module as a component, and writes `target/laws/<name>.wasm` with
//! its sha256 fingerprint in `target/laws/<name>.sha256`.
//!
//! [`publish_laws`] writes the built packages into `target/registry/` in
//! registry layout, so law pins resolve through the runner with no network.
//!
//! Law crates build in their own target directory so a test can call this
//! while the outer `cargo test` holds the main one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use taggart_runner::manifest::{Entry, Manifest};

/// A built law package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltLaws {
    /// The package's short name: `kernel-laws`, `test-laws`, or a fixture
    /// version of one, `test-laws@1.1.0`. `{{name}}` stamps its fingerprint.
    pub name: String,
    pub path: PathBuf,
    pub fingerprint: String,
}

impl BuiltLaws {
    pub fn bytes(&self) -> Result<Vec<u8>> {
        fs::read(&self.path).with_context(|| self.path.display().to_string())
    }

    /// The package's short name, without a fixture version.
    pub fn package(&self) -> &str {
        self.name.split_once('@').map_or(&self.name, |(p, _)| p)
    }

    /// The version it publishes as.
    pub fn version(&self) -> &str {
        match self.name.split_once('@') {
            Some((_, v)) => v,
            None => PACKAGES.iter().find(|p| p.0 == self.name).map_or("0.1.0", |p| p.2),
        }
    }
}

/// The law packages in this workspace: (short name, crate, published version).
pub const PACKAGES: [(&str, &str, &str); 4] = [
    ("kernel-laws", "taggart-kernel-laws", "1.0.0"),
    ("test-laws", "taggart-test-laws", "0.1.0"),
    ("cluster-laws", "taggart-cluster-laws", "1.0.0"),
    ("generative-laws", "taggart-generative-laws", "1.0.0"),
];

/// The plug-in kernels shipped beside their laws: (label, kernel file,
/// relative to the workspace). Each installs with `:install`.
pub const KERNELS: [(&str, &str); 2] = [
    ("kernel/cluster", "crates/taggart-cluster-laws/kernel-cluster.tg"),
    ("kernel/generative", "crates/taggart-generative-laws/kernel-generative.tg"),
];

/// A plug-in kernel's text, by label, unstamped.
pub fn kernel_text(label: &str) -> Result<String> {
    let Some((_, file)) = KERNELS.iter().find(|(l, _)| *l == label) else {
        bail!("no plug-in kernel `{label}`");
    };
    let path = workspace_root().join(file);
    fs::read_to_string(&path).with_context(|| path.display().to_string())
}

/// Fixture versions of `@taggart/test-laws`, each built with
/// `TAGGART_TEST_LAWS_VERSION` set, for the law dependency tests.
pub const TEST_LAW_VERSIONS: [&str; 3] = ["1.0.0", "1.1.0", "2.0.0"];

/// The npm scope every workspace package publishes under.
pub const SCOPE: &str = "@taggart";

pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf()
}

/// Where built components go.
pub fn out_dir() -> PathBuf {
    workspace_root().join("target/laws")
}

/// The `file://` registry [`publish_laws`] writes.
pub fn registry_dir() -> PathBuf {
    workspace_root().join("target/registry")
}

/// An exclusive lock on `target/<name>.lock`, held until dropped. Test
/// binaries and REPLs run in parallel and build into the same target
/// directory, so one must not read an artifact another is rewriting.
fn target_lock(name: &str) -> Result<fs::File> {
    let path = workspace_root().join("target").join(format!("{name}.lock"));
    fs::create_dir_all(path.parent().unwrap())?;
    let file = fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).with_context(|| path.display().to_string())?;
    file.lock().with_context(|| format!("locking {}", path.display()))?;
    Ok(file)
}

/// Builds one package (by short name, or `test-laws@VERSION`), at most once
/// per process.
pub fn build(name: &str) -> Result<BuiltLaws> {
    static BUILT: OnceLock<Mutex<Vec<BuiltLaws>>> = OnceLock::new();
    let built = BUILT.get_or_init(|| Mutex::new(Vec::new()));
    let mut built = built.lock().unwrap();
    if let Some(b) = built.iter().find(|b| b.name == name) {
        return Ok(b.clone());
    }
    let _lock = target_lock("law-build")?;
    let b = build_uncached(name)?;
    built.push(b.clone());
    Ok(b)
}

/// Every package, then every fixture version of the test laws.
pub fn build_all() -> Result<Vec<BuiltLaws>> {
    all_names().map(|name| build(&name)).collect()
}

fn all_names() -> impl Iterator<Item = String> {
    let base = PACKAGES.iter().map(|(name, _, _)| name.to_string());
    base.chain(TEST_LAW_VERSIONS.iter().map(|v| format!("test-laws@{v}")))
}

/// What an earlier [`build_all`], [`build_sources`] and [`publish_laws`]
/// left under `target/`, read without building anything. A test harness
/// builds once, then starts each REPL on this, so parallel processes never
/// rewrite artifacts another is reading.
pub fn prebuilt() -> Result<(Vec<BuiltLaws>, Vec<BuiltSource>)> {
    let out = out_dir();
    let laws = all_names()
        .map(|name| {
            let sha = out.join(format!("{name}.sha256"));
            let fingerprint = fs::read_to_string(&sha).with_context(|| format!("{} (build first)", sha.display()))?;
            Ok(BuiltLaws { path: out.join(format!("{name}.wasm")), fingerprint: fingerprint.trim().to_string(), name })
        })
        .collect::<Result<_>>()?;
    let list = sources_dir().join("built.json");
    let text = fs::read_to_string(&list).with_context(|| format!("{} (build first)", list.display()))?;
    let pairs: Vec<(String, String)> = serde_json::from_str(&text).with_context(|| list.display().to_string())?;
    let sources = pairs.into_iter().map(|(name, fingerprint)| BuiltSource { dir: sources_dir().join(&name), name, fingerprint }).collect();
    Ok((laws, sources))
}

fn build_uncached(name: &str) -> Result<BuiltLaws> {
    let (short, version) = match name.split_once('@') {
        Some((s, v)) => (s, Some(v)),
        None => (name, None),
    };
    let Some((_, krate, _)) = PACKAGES.iter().find(|(n, _, _)| *n == short) else {
        bail!("unknown law package `{name}`");
    };
    if version.is_some() && short != "test-laws" {
        bail!("only test-laws has fixture versions, not `{name}`");
    }
    let root = workspace_root();
    let target_dir = match version {
        Some(v) => root.join("target/law-build-versions").join(v),
        None => root.join("target/law-build"),
    };
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args(["build", "--quiet", "--release", "--target", "wasm32-unknown-unknown", "-p", krate])
        .arg("--target-dir")
        .arg(&target_dir)
        .current_dir(&root)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("TAGGART_TEST_LAWS_VERSION");
    if let Some(v) = version {
        cmd.env("TAGGART_TEST_LAWS_VERSION", v);
    }
    let status = cmd.status().context("running cargo build for a law package")?;
    if !status.success() {
        bail!("building {krate} for wasm32-unknown-unknown failed");
    }
    let core = target_dir.join("wasm32-unknown-unknown/release").join(format!("{}.wasm", krate.replace('-', "_")));
    let module = fs::read(&core).with_context(|| core.display().to_string())?;
    let component = wit_component::ComponentEncoder::default()
        .module(&module)
        .context("reading the law module's component type")?
        .validate(true)
        .encode()
        .context("wrapping the law module as a component")?;
    let fingerprint = hex::encode(Sha256::digest(&component));

    let out = out_dir();
    fs::create_dir_all(&out)?;
    let path = out.join(format!("{name}.wasm"));
    write_atomic(&path, &component)?;
    write_atomic(&out.join(format!("{name}.sha256")), format!("{fingerprint}\n").as_bytes())?;
    Ok(BuiltLaws { name: name.to_string(), path, fingerprint })
}

/// Replaces `{{name}}` placeholders in law pins with built fingerprints,
/// `{{suite:NAME}}` with the sha256 of a suite a plug-in package ships, and
/// `{{prompt:NAME}}` with the sha256 of a prompt file a law crate ships.
pub fn stamp(text: &str, built: &[BuiltLaws]) -> String {
    static SUITES: OnceLock<Vec<(String, String)>> = OnceLock::new();
    static PROMPTS: OnceLock<Vec<(String, PathBuf)>> = OnceLock::new();
    let mut out = text.to_string();
    for b in built {
        out = out.replace(&format!("{{{{{}}}}}", b.name), &b.fingerprint);
    }
    if out.contains("{{suite:") {
        for (name, hex) in SUITES.get_or_init(|| plugin_suites().unwrap_or_default()) {
            out = out.replace(&format!("{{{{suite:{name}}}}}"), hex);
        }
    }
    if out.contains("{{prompt:") {
        for (name, path) in PROMPTS.get_or_init(|| prompts().unwrap_or_default()) {
            let Ok(bytes) = fs::read(path) else { continue };
            out = out.replace(&format!("{{{{prompt:{name}}}}}"), &hex::encode(Sha256::digest(&bytes)));
        }
    }
    out
}

fn crate_of(package: &str) -> Option<&'static str> {
    PACKAGES.iter().find(|(n, _, _)| *n == package).map(|(_, k, _)| *k)
}

/// The files with extension `ext` directly in `dir`, as `(file name, path)`, sorted.
fn files_in(dir: &Path, ext: &str) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    if dir.is_dir() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == ext) {
                out.push((path.file_name().unwrap().to_string_lossy().into_owned(), path));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// The suites a package ships, as `(file name, text)`: the kernel's
/// conformance suites, or any other crate's `suites/*.suite`.
pub fn package_suites(package: &str) -> Result<Vec<(String, String)>> {
    if package == "kernel-laws" {
        return Ok(taggart_kernel::suites().iter().map(|(n, s)| (format!("{n}.suite"), s.to_string())).collect());
    }
    let Some(krate) = crate_of(package) else { return Ok(Vec::new()) };
    files_in(&workspace_root().join("crates").join(krate).join("suites"), "suite")?
        .into_iter()
        .map(|(file, path)| Ok((file, fs::read_to_string(&path)?)))
        .collect()
}

/// The suites every package but the kernel's ships, by file stem, as
/// `(stem, hex)`: what `{{suite:NAME}}` stamps.
pub fn plugin_suites() -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (package, _, _) in PACKAGES.iter().filter(|(p, _, _)| *p != "kernel-laws") {
        for (file, text) in package_suites(package)? {
            out.push((file.trim_end_matches(".suite").to_string(), hex::encode(Sha256::digest(text.as_bytes()))));
        }
    }
    Ok(out)
}

/// The suites the test-laws package ships, by file stem, as `(stem, hex)`.
pub fn test_law_suites() -> Result<Vec<(String, String)>> {
    Ok(package_suites("test-laws")?
        .into_iter()
        .map(|(file, text)| (file.trim_end_matches(".suite").to_string(), hex::encode(Sha256::digest(text.as_bytes()))))
        .collect())
}

/// The prompt files law crates ship in `prompts/`, by file stem, as
/// `(stem, path)`: what `{{prompt:NAME}}` stamps.
pub fn prompts() -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    for (_, krate, _) in PACKAGES {
        for (file, path) in files_in(&workspace_root().join("crates").join(krate).join("prompts"), "md")? {
            out.push((file.trim_end_matches(".md").to_string(), path));
        }
    }
    Ok(out)
}

/// Lays out a law package as an artifact directory: its component, its
/// suites, and a `taggart.json` naming them.
fn package_dir(b: &BuiltLaws) -> Result<PathBuf> {
    let dir = workspace_root().join("target/registry-src").join(format!("{}-{}", b.name, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("suites"))?;
    let component = format!("{}.wasm", b.package());
    fs::copy(&b.path, dir.join(&component))?;
    let mut manifest = Manifest::default();
    manifest.entries.insert("default".into(), Entry::Law { component });
    for (file, text) in package_suites(b.package())? {
        fs::write(dir.join("suites").join(&file), &text)?;
        manifest.suites.insert(hex::encode(Sha256::digest(text.as_bytes())), format!("suites/{file}"));
    }
    manifest.write(&dir)?;
    Ok(dir)
}

/// Publishes built law packages into [`registry_dir`], at most once per
/// process: `@taggart/<package>` at each built version.
pub fn publish_laws(built: &[BuiltLaws]) -> Result<PathBuf> {
    static PUBLISHED: OnceLock<Mutex<bool>> = OnceLock::new();
    let mut done = PUBLISHED.get_or_init(|| Mutex::new(false)).lock().unwrap();
    let registry = registry_dir();
    if *done {
        return Ok(registry);
    }
    let _lock = target_lock("registry-publish")?;
    fs::create_dir_all(&registry)?;
    let mut packages: Vec<&str> = built.iter().map(BuiltLaws::package).collect();
    packages.dedup();
    for package in packages {
        let dirs: Vec<(String, PathBuf)> = built
            .iter()
            .filter(|b| b.package() == package)
            .map(|b| Ok((b.version().to_string(), package_dir(b)?)))
            .collect::<Result<_>>()?;
        let versions: Vec<(&str, &Path)> = dirs.iter().map(|(v, d)| (v.as_str(), d.as_path())).collect();
        taggart_runner::registry::publish_all(&registry, &format!("{SCOPE}/{package}"), &versions)
            .with_context(|| format!("publishing {SCOPE}/{package}"))?;
        for (_, dir) in dirs {
            let _ = fs::remove_dir_all(dir);
        }
    }
    *done = true;
    Ok(registry)
}

/// A built test source: an artifact directory under `target/sources/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltSource {
    /// `claim-text-process`, `echo-wasi`: what `{{name}}` stamps.
    pub name: String,
    pub dir: PathBuf,
    /// The canonical pack's sha256.
    pub fingerprint: String,
}

impl BuiltSource {
    /// `file://target/sources/<name>@sha256:<fp>`, relative to the workspace.
    pub fn specifier(&self) -> String {
        format!("file://target/sources/{}@sha256:{}", self.name, self.fingerprint)
    }
}

/// The test sources: (name, binary, feature for the component).
pub const SOURCES: [(&str, &str, &str); 2] = [("claim-text", "claim-text", "wasi-claim-text"), ("echo", "echo", "wasi-echo")];

/// Where [`build_sources`] assembles artifacts.
pub fn sources_dir() -> PathBuf {
    workspace_root().join("target/sources")
}

/// Fails with the fix when the `wasm32-wasip2` target is missing.
pub fn check_wasip2() -> Result<()> {
    let sysroot = Command::new("rustc").args(["--print", "sysroot"]).output().context("running rustc --print sysroot")?;
    let sysroot = PathBuf::from(String::from_utf8_lossy(&sysroot.stdout).trim());
    if !sysroot.join("lib/rustlib/wasm32-wasip2").is_dir() {
        bail!("the wasm32-wasip2 target is not installed; the WASI test sources need it: rustup target add wasm32-wasip2");
    }
    Ok(())
}

fn cargo_build(args: &[&str], target_dir: &Path) -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .args(["build", "--quiet", "--release"])
        .args(args)
        .arg("--target-dir")
        .arg(target_dir)
        .current_dir(workspace_root())
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_TARGET_DIR")
        .status()
        .context("running cargo build for the sources")?;
    if !status.success() {
        bail!("cargo build {} failed", args.join(" "));
    }
    Ok(())
}

/// Builds each test source as a host binary (the `process` kind) and a
/// `wasm32-wasip2` component (the `wasi` kind), `extractor:lsp` as a process
/// with its language server ([`build_lsp`]), `extractor:cluster` as a
/// process with its model ([`build_cluster`]), and `producer:inference`
/// ([`build_inference`]). Each is assembled under
/// `target/sources/<name>-<kind>/` with its `taggart.json`, and packed for its
/// fingerprint. At most once per process.
pub fn build_sources() -> Result<Vec<BuiltSource>> {
    static BUILT: OnceLock<Mutex<Option<Vec<BuiltSource>>>> = OnceLock::new();
    let mut built = BUILT.get_or_init(|| Mutex::new(None)).lock().unwrap();
    if let Some(b) = built.as_ref() {
        return Ok(b.clone());
    }
    check_wasip2()?;
    let _lock = target_lock("source-build")?;
    let root = workspace_root();
    let host_dir = root.join("target/source-build");
    cargo_build(&["-p", "taggart-test-sources", "-p", "taggart-lsp-extractor", "-p", "taggart-cluster-extractor", "-p", "taggart-inference-producer", "--bins"], &host_dir)?;
    let mut out = Vec::new();
    for (name, bin, feature) in SOURCES {
        let wasm_dir = root.join(format!("target/source-build-{name}"));
        cargo_build(&["-p", "taggart-test-sources", "--lib", "--target", "wasm32-wasip2", "--features", feature], &wasm_dir)?;

        let exe = host_dir.join("release").join(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
        let process = assemble(&format!("{name}-process"), |dir| {
            fs::create_dir_all(dir.join("bin"))?;
            let dest = dir.join("bin").join(exe.file_name().unwrap());
            fs::copy(&exe, &dest).with_context(|| exe.display().to_string())?;
            taggart_runner::pack::set_executable(&dest, true)?;
            let mut m = Manifest::default();
            m.entries.insert("default".into(), Entry::Process { command: vec![format!("bin/{}", dest.file_name().unwrap().to_string_lossy())] });
            Ok(m)
        })?;
        let component = wasm_dir.join("wasm32-wasip2/release/taggart_test_sources.wasm");
        let wasi = assemble(&format!("{name}-wasi"), |dir| {
            fs::copy(&component, dir.join(format!("{name}.wasm"))).with_context(|| component.display().to_string())?;
            let mut m = Manifest::default();
            m.entries.insert("default".into(), Entry::Wasi { component: format!("{name}.wasm") });
            Ok(m)
        })?;
        out.extend([process, wasi]);
    }
    out.push(build_lsp(&host_dir.join("release"))?);
    out.push(build_cluster(&host_dir.join("release"))?);
    out.push(build_inference(&host_dir.join("release"))?);
    let list: Vec<(&str, &str)> = out.iter().map(|s| (s.name.as_str(), s.fingerprint.as_str())).collect();
    write_atomic(&sources_dir().join("built.json"), serde_json::to_string(&list)?.as_bytes())?;
    *built = Some(out.clone());
    Ok(out)
}

/// `extractor:cluster` as `cluster-process`: the `taggart-cluster` binary
/// from `bin_dir` and the embedding model under `model/`, exactly as
/// `taggart-embed`'s `model.lock` pins it, fetched once into
/// `target/embed-model`. The model is part of the fingerprint.
fn build_cluster(bin_dir: &Path) -> Result<BuiltSource> {
    let exe = bin_dir.join(format!("taggart-cluster{}", std::env::consts::EXE_SUFFIX));
    assemble("cluster-process", |dir| {
        fs::create_dir_all(dir.join("bin"))?;
        let dest = dir.join("bin").join(exe.file_name().unwrap());
        fs::copy(&exe, &dest).with_context(|| exe.display().to_string())?;
        taggart_runner::pack::set_executable(&dest, true)?;
        taggart_embed::install(&dir.join("model")).context("installing the embedding model for extractor:cluster")?;
        let command = vec![format!("bin/{}", dest.file_name().unwrap().to_string_lossy()), "model".into()];
        let mut m = Manifest::default();
        m.entries.insert("default".into(), Entry::Process { command });
        Ok(m)
    })
}

/// `producer:inference` as `inference-process`: the `taggart-inference`
/// binary from `bin_dir`. It reads its URL and token from the environment.
fn build_inference(bin_dir: &Path) -> Result<BuiltSource> {
    let exe = bin_dir.join(format!("taggart-inference{}", std::env::consts::EXE_SUFFIX));
    assemble("inference-process", |dir| {
        fs::create_dir_all(dir.join("bin"))?;
        let dest = dir.join("bin").join(exe.file_name().unwrap());
        fs::copy(&exe, &dest).with_context(|| exe.display().to_string())?;
        taggart_runner::pack::set_executable(&dest, true)?;
        let mut m = Manifest::default();
        m.entries.insert("default".into(), Entry::Process { command: vec![format!("bin/{}", dest.file_name().unwrap().to_string_lossy())] });
        Ok(m)
    })
}

/// Where the language server's npm package pins live.
pub fn lsp_server_dir() -> PathBuf {
    workspace_root().join("crates/taggart-lsp-extractor/server")
}

/// `extractor:lsp` as `lsp-process`: the `taggart-lsp` binary from `bin_dir`,
/// and TypeScript's native compiler under `tsc/`, run as `tsc --lsp --stdio`.
/// The compiler comes from npm, exactly as `server/package-lock.json` pins it,
/// so the artifact's fingerprint covers the server too. It is a platform
/// binary: the fingerprint differs per platform.
fn build_lsp(bin_dir: &Path) -> Result<BuiltSource> {
    let lock = fs::read(lsp_server_dir().join("package-lock.json")).context("reading the language server's package-lock.json")?;
    let installed = workspace_root().join("target/lsp-server").join(&hex::encode(Sha256::digest(&lock))[..16]);
    if !installed.join("node_modules").is_dir() {
        let stage = installed.with_extension(format!("stage{}", std::process::id()));
        let _ = fs::remove_dir_all(&stage);
        fs::create_dir_all(&stage)?;
        for f in ["package.json", "package-lock.json"] {
            fs::copy(lsp_server_dir().join(f), stage.join(f))?;
        }
        let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
        let status = Command::new(npm)
            .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund", "--silent"])
            .current_dir(&stage)
            .status()
            .context("running npm ci: extractor:lsp installs its language server with npm")?;
        if !status.success() {
            bail!("npm ci for extractor:lsp's language server failed in {}", stage.display());
        }
        if fs::rename(&stage, &installed).is_err() && !installed.join("node_modules").is_dir() {
            bail!("could not move {} into place", stage.display());
        }
        let _ = fs::remove_dir_all(&stage);
    }
    let natives = installed.join("node_modules/@typescript");
    let native = fs::read_dir(&natives)
        .with_context(|| natives.display().to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("typescript-")))
        .with_context(|| format!("npm installed no native TypeScript for this platform under {}", natives.display()))?;
    let exe = bin_dir.join(format!("taggart-lsp{}", std::env::consts::EXE_SUFFIX));
    assemble("lsp-process", |dir| {
        fs::create_dir_all(dir.join("bin"))?;
        let dest = dir.join("bin").join(exe.file_name().unwrap());
        fs::copy(&exe, &dest).with_context(|| exe.display().to_string())?;
        taggart_runner::pack::set_executable(&dest, true)?;
        taggart_runner::pack::copy_dir(&native.join("lib"), &dir.join("tsc"))?;
        let tsc = format!("tsc/tsc{}", std::env::consts::EXE_SUFFIX);
        let command = vec![format!("bin/{}", dest.file_name().unwrap().to_string_lossy()), tsc, "--lsp".into(), "--stdio".into()];
        let mut m = Manifest::default();
        m.entries.insert("default".into(), Entry::Process { command });
        Ok(m)
    })
}

/// Lays out an artifact in a scratch directory and moves it into place,
/// leaving an existing copy with the same fingerprint untouched, so another
/// process reading it never sees a partial one.
fn assemble(name: &str, fill: impl FnOnce(&Path) -> Result<Manifest>) -> Result<BuiltSource> {
    let dest = sources_dir().join(name);
    let tmp = sources_dir().join(format!(".{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;
    let manifest = fill(&tmp)?;
    manifest.write(&tmp)?;
    let fingerprint = taggart_runner::pack::fingerprint(&tmp)?;
    let current = dest.is_dir().then(|| taggart_runner::pack::fingerprint(&dest).ok()).flatten();
    if current.as_deref() == Some(fingerprint.as_str()) {
        fs::remove_dir_all(&tmp)?;
    } else {
        let _ = fs::remove_dir_all(&dest);
        fs::rename(&tmp, &dest).with_context(|| format!("moving {} into place", dest.display()))?;
    }
    Ok(BuiltSource { name: name.to_string(), dir: dest, fingerprint })
}

/// Replaces `{{claim-text-process}}` and the like with source fingerprints.
pub fn stamp_sources(text: &str, sources: &[BuiltSource]) -> String {
    let mut out = text.to_string();
    for s in sources {
        out = out.replace(&format!("{{{{{}}}}}", s.name), &s.fingerprint);
    }
    out
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}
