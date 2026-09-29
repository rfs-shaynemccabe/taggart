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
//! - `bless`: rewrite the golden parse trees from the pest parsers.
//! - `test [--sqlite]`: all of the above checks, then `cargo test` for the
//!   workspace. With `--sqlite`, the testkit's tests instead, with every
//!   harness on the SQLite backend.

mod treesitter;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    match args.first().map(String::as_str) {
        Some("build-laws") => build_laws(),
        Some("gen-tree-sitter") => gen_tree_sitter(!flag("--no-test")),
        Some("bless") => bless(),
        Some("test") => {
            build_laws()?;
            gen_tree_sitter(true)?;
            let mut test = Command::new(env!("CARGO"));
            if flag("--sqlite") {
                test.args(["test", "-p", "taggart-testkit", "--features", "taggart-testkit/sqlite"]);
            } else {
                test.args(["test", "--workspace"]);
                for (_, krate, _) in taggart_lawbuild::PACKAGES {
                    test.args(["--exclude", krate]);
                }
            }
            run(test.current_dir(root()))
        }
        _ => bail!("usage: cargo xtask <build-laws | gen-tree-sitter [--no-test] | bless | test [--sqlite]>"),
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

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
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
        .current_dir(root()))
}
