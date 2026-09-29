//! The golden corpus shared with the generated tree-sitter grammars.
//!
//! Each input under `corpus/claim` and `corpus/rule` has a `.tree` file with its
//! parse tree. Set `TAGGART_BLESS=1` to rewrite them after a grammar change.
//! Inputs under `*-invalid` must fail to parse.

use std::fs;
use std::path::{Path, PathBuf};

use taggart_syntax::sexpr::{claim_tree, rule_tree};

fn corpus(dir: &str, ext: &str) -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus").join(dir);
    let mut files: Vec<PathBuf> = fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == ext))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no corpus files in {}", root.display());
    files
}

fn check_golden(files: Vec<PathBuf>, tree: fn(&str) -> Result<String, taggart_syntax::SyntaxError>) {
    let bless = std::env::var_os("TAGGART_BLESS").is_some();
    let mut failures = Vec::new();
    for input in files {
        let src = fs::read_to_string(&input).unwrap();
        let actual = match tree(&src) {
            Ok(t) => t + "\n",
            Err(e) => {
                failures.push(format!("{}: {e}", input.display()));
                continue;
            }
        };
        let golden = input.with_extension("tree");
        if bless || !golden.exists() {
            fs::write(&golden, &actual).unwrap();
            continue;
        }
        let expected = fs::read_to_string(&golden).unwrap();
        if expected != actual {
            failures.push(format!("{} differs from its golden tree:\n{actual}", input.display()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

fn check_invalid(files: Vec<PathBuf>, tree: fn(&str) -> Result<String, taggart_syntax::SyntaxError>) {
    for input in files {
        let src = fs::read_to_string(&input).unwrap();
        assert!(tree(&src).is_err(), "{} should not parse", input.display());
    }
}

#[test]
fn claim_corpus() {
    check_golden(corpus("claim", "tg"), claim_tree);
}

#[test]
fn rule_corpus() {
    check_golden(corpus("rule", "rule"), rule_tree);
}

#[test]
fn invalid_claims() {
    check_invalid(corpus("claim-invalid", "tg"), claim_tree);
}

#[test]
fn invalid_rules() {
    check_invalid(corpus("rule-invalid", "rule"), rule_tree);
}
