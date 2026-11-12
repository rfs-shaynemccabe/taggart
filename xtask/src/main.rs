//! `cargo xtask <command>`
//!
//! - `build-laws`: build the law packages as wasm components into
//!   `target/laws/`, write their sha256 fingerprints, and stamp them into the
//!   pins (`{{kernel-laws}}`) of the shipped `kernel@1.tg`, written to
//!   `target/laws/kernel@1.tg`, and of the fixture texts, written under
//!   `target/laws/fixtures/`. The kernel's conformance suites go to
//!   `target/laws/blobs/<sha256>`, where a `DirSource` finds them. The law
//!   packages, with the fixture versions of the test laws, are published to
//!   the `file://target/registry` registry, and the test sources are built
//!   as processes and WASI components under `target/sources/` (this needs
//!   `rustup target add wasm32-wasip2`), with `extractor:lsp` and the
//!   language server npm installs for it (this needs `npm`),
//!   `extractor:cluster` with the embedding model `taggart-embed`'s
//!   `model.lock` pins (downloaded once into `target/embed-model`, about
//!   130 MB), and `producer:inference`. The plug-in kernels `kernel/cluster`
//!   and `kernel/generative` are law packages like the root kernel's; their
//!   fixture texts also get `{{prompt:NAME}}` stamped with the sha256 of a
//!   prompt a law crate ships in `prompts/`.
//! - `gen-tree-sitter [--no-test]`: emit tree-sitter grammars from the pest
//!   grammars, write the shared golden corpus as tree-sitter tests, then run
//!   `tree-sitter generate` and `tree-sitter test`.
//! - `gen-textmate [--check]`: write the VS Code extension's TextMate
//!   grammars (`editors/vscode/syntaxes/`) from the pest grammars and the
//!   suite and session vocabularies; with `--check`, fail if they are stale.
//! - `vscode`: build `taggart-ls` in release, bundle it into the extension,
//!   and package the extension as a `.vsix` (this needs `npm`).
//! - `bless`: rewrite the golden parse trees from the pest parsers.
//! - `litestream`: fetch the Litestream release `packaging/litestream.version`
//!   pins for this platform into `target/litestream/<version>/`, checked
//!   against the release's checksums (this needs `curl` and `tar`), for
//!   `taggart-hub` in dev and its tests.
//! - `test [--sqlite]`: all of the above checks, then the testkit's `attest`
//!   test, which runs every root law's conformance suite and records the
//!   passes in `target/law-cache`, then `cargo test` for the workspace, whose
//!   boots take those passes. Both runs set `TAGGART_PREBUILT`, so a test
//!   that boots a daemon takes the laws and sources built above rather than
//!   building them again. With `--sqlite`, the testkit's tests instead of the
//!   workspace's, with every harness on the SQLite backend. The workspace
//!   run fetches Litestream first and sets `LITESTREAM` for `taggart-hub`'s
//!   tests.

mod pest_tokens;
mod textmate;
mod treesitter;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

/// The test in `taggart-testkit/tests/attest.rs` that runs every root law's
/// suite and records the passes; `test` runs it first, and not again.
const ATTEST: &str = "every_root_law_passes_its_suite";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    match args.first().map(String::as_str) {
        Some("build-laws") => build_laws(),
        Some("gen-tree-sitter") => gen_tree_sitter(!flag("--no-test")),
        Some("gen-textmate") => textmate::generate(&syntaxes(), flag("--check")),
        Some("vscode") => vscode(),
        Some("bless") => bless(),
        Some("litestream") => litestream().map(|p| println!("{}", p.display())),
        Some("test") => {
            build_laws()?;
            gen_tree_sitter(true)?;
            textmate::generate(&syntaxes(), true)?;
            grammar_snapshots(false)?;
            let mut packages: Vec<&str> = Vec::new();
            let litestream = if flag("--sqlite") { None } else { Some(litestream()?) };
            if flag("--sqlite") {
                packages.extend(["-p", "taggart-testkit", "--features", "taggart-testkit/sqlite"]);
            } else {
                packages.push("--workspace");
                for (_, krate, _) in taggart_lawbuild::PACKAGES {
                    packages.extend(["--exclude", krate]);
                }
            }
            let test = |args: &[&str]| {
                let mut cmd = Command::new(env!("CARGO"));
                cmd.arg("test").args(&packages).args(args);
                cmd.env(taggart_lawbuild::PREBUILT_ENV, "1").current_dir(root());
                if let Some(l) = &litestream {
                    cmd.env("LITESTREAM", l);
                }
                cmd
            };
            // One build for both runs, so the passes are recorded by the build
            // that takes them, and the attest binary is the only one started.
            let attest = test_executable(test(&["--no-run", "--message-format=json-render-diagnostics"]), "attest")?;
            run(Command::new(attest)
                .args(["--exact", ATTEST])
                .env(taggart_lawbuild::PREBUILT_ENV, "1")
                .current_dir(root().join("crates/taggart-testkit")))?;
            run(&mut test(&["--", "--skip", ATTEST]))
        }
        _ => bail!(
            "usage: cargo xtask <build-laws | gen-tree-sitter [--no-test] | gen-textmate [--check] | vscode | bless | litestream | test [--sqlite]>"
        ),
    }
}

fn build_laws() -> Result<()> {
    let built = taggart_lawbuild::build_all()?;
    for b in &built {
        println!("{:<12} sha256:{}  {}", b.name, b.fingerprint, b.path.display());
    }
    let kernel = taggart_lawbuild::out_dir().join(format!("{}.tg", taggart_kernel::LABEL));
    fs::write(&kernel, taggart_lawbuild::stamp(taggart_kernel::kernel_text(), &built))?;
    println!("stamped {}", kernel.display());
    let blobs = taggart_lawbuild::out_dir().join("blobs");
    fs::create_dir_all(&blobs)?;
    for (_, suite) in taggart_kernel::suites() {
        fs::write(blobs.join(taggart_model::sha256_hex(suite.as_bytes())), suite)?;
    }
    println!("wrote {} conformance suites to {}", taggart_kernel::suites().len(), blobs.display());
    let fixtures = root().join("crates/taggart-testkit/fixtures");
    let out = taggart_lawbuild::out_dir().join("fixtures");
    fs::create_dir_all(&out)?;
    for file in corpus_files(&fixtures, "tg")? {
        let stamped = taggart_lawbuild::stamp(&fs::read_to_string(&file)?, &built);
        fs::write(out.join(file.file_name().unwrap()), stamped)?;
    }
    println!("stamped fixtures in {}", out.display());
    let registry = taggart_lawbuild::publish_laws(&built)?;
    println!("published the law packages to file://{}", registry.display());
    taggart_lawbuild::check_wasip2()?;
    let sources = taggart_lawbuild::build_sources()?;
    for s in &sources {
        println!("{:<20} sha256:{}  {}", s.name, s.fingerprint, s.dir.display());
    }
    for (label, _) in taggart_lawbuild::KERNELS {
        let file = taggart_lawbuild::out_dir().join(format!("{}.tg", label.replace('/', "-")));
        let text = taggart_lawbuild::stamp(&taggart_lawbuild::kernel_text(label)?, &built);
        fs::write(&file, taggart_lawbuild::stamp_sources(&text, &sources))?;
        println!("stamped {}", file.display());
    }
    Ok(())
}

fn syntaxes() -> PathBuf {
    root().join("editors/vscode/syntaxes")
}

/// Builds `taggart-ls` in release, copies it into the extension's `server/`,
/// and packages the extension with vsce.
fn vscode() -> Result<()> {
    let ext = root().join("editors/vscode");
    textmate::generate(&syntaxes(), false)?;
    run(Command::new(env!("CARGO")).args(["build", "--release", "-p", "taggart-ls"]).current_dir(root()))?;
    let server = ext.join("server");
    fs::create_dir_all(&server)?;
    let bin = format!("taggart-ls{}", std::env::consts::EXE_SUFFIX);
    fs::copy(root().join("target/release").join(&bin), server.join(&bin))?;
    run(Command::new("npm").arg("ci").current_dir(&ext))?;
    run(Command::new("npm").args(["run", "compile"]).current_dir(&ext))?;
    run(Command::new("npx").args(["--no-install", "vsce", "package", "--skip-license", "--out", "taggart.vsix"]).current_dir(&ext))?;
    println!("packaged {}", ext.join("taggart.vsix").display());
    Ok(())
}

/// The Litestream binary `packaging/litestream.version` pins, fetched for
/// this platform into `target/litestream/<version>/` if it is not there.
fn litestream() -> Result<PathBuf> {
    let version = fs::read_to_string(root().join("packaging/litestream.version"))?.trim().to_string();
    let dir = root().join("target/litestream").join(&version);
    let bin = dir.join("litestream");
    if bin.is_file() {
        return Ok(bin);
    }
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        other => bail!("Litestream has no release for {other}"),
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => bail!("Litestream has no release for {other}"),
    };
    let base = format!("https://github.com/benbjohnson/litestream/releases/download/v{version}");
    let file = format!("litestream-{version}-{os}-{arch}.tar.gz");
    fs::create_dir_all(&dir)?;
    let archive = dir.join(&file);
    let sums = dir.join("checksums.txt");
    run(Command::new("curl").args(["-fsSL", "-o"]).arg(&archive).arg(format!("{base}/{file}")))?;
    run(Command::new("curl").args(["-fsSL", "-o"]).arg(&sums).arg(format!("{base}/checksums.txt")))?;
    let want = fs::read_to_string(&sums)?
        .lines()
        .find_map(|l| l.split_once("  ").filter(|(_, name)| name.trim() == file).map(|(sum, _)| sum.to_string()))
        .with_context(|| format!("{file} is not in the release's checksums"))?;
    let got = taggart_model::sha256_hex(&fs::read(&archive)?);
    if got != want {
        bail!("{file} has sha256 {got}, and the release says {want}");
    }
    run(Command::new("tar").arg("xzf").arg(&archive).arg("-C").arg(&dir).arg("litestream"))?;
    fs::remove_file(&archive)?;
    println!("fetched Litestream {version} into {}", dir.display());
    Ok(bin)
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Runs `build`, a `cargo test --no-run` with JSON messages, and returns the
/// executable of its integration test `name`.
fn test_executable(mut build: Command, name: &str) -> Result<PathBuf> {
    let out = build.stderr(std::process::Stdio::inherit()).output().with_context(|| format!("running {build:?}"))?;
    if !out.status.success() {
        bail!("{build:?} failed with {}", out.status);
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == name)
        .filter(|m| m["target"]["kind"].as_array().is_some_and(|k| k.iter().any(|k| k == "test")))
        .find_map(|m| m["executable"].as_str().map(PathBuf::from))
        .with_context(|| format!("{build:?} built no test `{name}`"))
}

pub fn run(cmd: &mut Command) -> Result<()> {
    let status = cmd.status().with_context(|| format!("running {cmd:?}"))?;
    if !status.success() {
        bail!("{cmd:?} failed with {status}");
    }
    Ok(())
}

struct TreeSitterGrammar {
    dir: &'static str,
    name: &'static str,
    title: &'static str,
    pest: &'static str,
    corpus: &'static str,
    ext: &'static str,
}

const GRAMMARS: [TreeSitterGrammar; 2] = [
    TreeSitterGrammar {
        dir: "tree-sitter-taggart",
        name: "taggart",
        title: "Taggart",
        pest: taggart_syntax::CLAIM_GRAMMAR,
        corpus: "claim",
        ext: "tg",
    },
    TreeSitterGrammar {
        dir: "tree-sitter-taggart-rule",
        name: "taggart_rule",
        title: "TaggartRule",
        pest: taggart_syntax::RULE_GRAMMAR,
        corpus: "rule",
        ext: "rule",
    },
];

fn gen_tree_sitter(test: bool) -> Result<()> {
    let corpus_root = root().join("crates/taggart-syntax/corpus");
    for g in &GRAMMARS {
        let dir = root().join(g.dir);
        fs::create_dir_all(dir.join("test/corpus"))?;
        let js = treesitter::emit(g.name, g.pest).with_context(|| format!("translating grammar/{}", g.corpus))?;
        fs::write(dir.join("grammar.js"), js)?;
        fs::write(dir.join("tree-sitter.json"), tree_sitter_json(g))?;

        let mut golden = String::new();
        for input in corpus_files(&corpus_root.join(g.corpus), g.ext)? {
            let tree_file = input.with_extension("tree");
            let tree = fs::read_to_string(&tree_file)
                .with_context(|| format!("{} has no golden tree; run `cargo xtask bless`", input.display()))?;
            golden.push_str(&corpus_case(&input, &fs::read_to_string(&input)?, Some(&tree)));
        }
        fs::write(dir.join("test/corpus/golden.txt"), golden)?;

        let mut invalid = String::new();
        for input in corpus_files(&corpus_root.join(format!("{}-invalid", g.corpus)), g.ext)? {
            invalid.push_str(&corpus_case(&input, &fs::read_to_string(&input)?, None));
        }
        fs::write(dir.join("test/corpus/invalid.txt"), invalid)?;

        run(Command::new("tree-sitter").arg("generate").current_dir(&dir))?;
        if test {
            run(Command::new("tree-sitter").arg("test").current_dir(&dir))?;
        }
        println!("{}: grammar.js generated{}", g.dir, if test { " and corpus passes" } else { "" });
    }
    Ok(())
}

fn corpus_files(dir: &Path, ext: &str) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| dir.display().to_string())?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    files.retain(|p| p.extension().is_some_and(|x| x == ext));
    files.sort();
    Ok(files)
}

fn corpus_case(input: &Path, source: &str, tree: Option<&str>) -> String {
    let bar = "=".repeat(80);
    let name = input.file_stem().unwrap().to_string_lossy();
    let attrs = if tree.is_none() { ":error\n" } else { "" };
    format!(
        "{bar}\n{name}\n{attrs}{bar}\n\n{}\n\n{}\n\n{}\n\n",
        source.trim_end(),
        "-".repeat(80),
        tree.unwrap_or("").trim_end()
    )
}

fn tree_sitter_json(g: &TreeSitterGrammar) -> String {
    format!(
        r#"{{
  "grammars": [
    {{
      "name": "{name}",
      "camelcase": "{title}",
      "scope": "source.{name}",
      "path": ".",
      "file-types": ["{ext}"]
    }}
  ],
  "metadata": {{
    "version": "0.1.0",
    "license": "UNLICENSED",
    "description": "Generated from the Taggart pest grammar by cargo xtask gen-tree-sitter"
  }},
  "bindings": {{ "c": false, "go": false, "node": false, "python": false, "rust": false, "swift": false }}
}}
"#,
        name = g.name,
        title = g.title,
        ext = g.ext
    )
}

fn bless() -> Result<()> {
    run(Command::new(env!("CARGO"))
        .args(["test", "-p", "taggart-syntax", "--test", "corpus"])
        .env("TAGGART_BLESS", "1")
        .current_dir(root()))?;
    run(Command::new(env!("CARGO"))
        .args(["test", "-p", "taggart-ls", "--test", "golden"])
        .env("TAGGART_BLESS", "1")
        .current_dir(root()))?;
    grammar_snapshots(true)
}

/// The extension's TextMate snapshot tests, when its node modules are installed.
fn grammar_snapshots(update: bool) -> Result<()> {
    let ext = root().join("editors/vscode");
    if !ext.join("node_modules").exists() {
        println!("editors/vscode: node_modules missing, grammar snapshots skipped (npm ci there to run them)");
        return Ok(());
    }
    let mut snap = Command::new("npx");
    snap.args(["--no-install", "vscode-tmgrammar-snap", "test/fixtures/*.{tg,tgr,suite}"]);
    if update {
        snap.arg("--updateSnapshot");
    }
    run(snap.current_dir(&ext))
}
