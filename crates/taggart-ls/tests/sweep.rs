//! Every taggart file in the repository analyses without a diagnostic.

mod common;

use std::path::{Path, PathBuf};

use taggart_ls::analysis::Kind;
use taggart_ls::line_index::LineIndex;

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if !name.starts_with('.') && name != "target" && name != "node_modules" {
                files(&path, out);
            }
        } else if Kind::of_path(&name).is_some() {
            out.push(path);
        }
    }
}

/// The grammar's corpus: fixtures for the parser, in words no dialect declares.
const CORPUS: &str = "crates/taggart-syntax/corpus/";

/// Highlighting fixtures, with a mistake of each kind on purpose.
const HIGHLIGHTING: &str = "editors/vscode/test/fixtures/";

#[test]
fn every_file_in_the_repository_is_clean() {
    let root = common::repo();
    let mut paths = Vec::new();
    files(&root, &mut paths);
    paths.sort();
    let mut server = common::server();
    let mut found = Vec::new();
    let mut counts = [0usize; 3];
    for path in &paths {
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        if rel.starts_with(HIGHLIGHTING) {
            continue;
        }
        let uri = common::open(&mut server, path);
        let text = std::fs::read_to_string(path).unwrap();
        let index = LineIndex::new(&text);
        let diagnostics = &server.analysis(&uri).unwrap().diagnostics;
        let syntax = diagnostics.iter().filter(|d| d.code == "syntax").count();
        counts[Kind::of_path(&rel).unwrap() as usize] += 1;
        let shown: Vec<_> = if rel.starts_with(&format!("{CORPUS}claim-invalid/")) {
            if syntax == 0 {
                found.push(format!("{rel}: no syntax error"));
            }
            diagnostics.iter().filter(|d| d.code != "syntax").collect()
        } else if rel.starts_with(CORPUS) {
            diagnostics.iter().filter(|d| d.code == "syntax").collect()
        } else {
            diagnostics.iter().collect()
        };
        for d in shown {
            let at = index.position(d.start);
            found.push(format!("{rel}:{}:{}: [{}] {}", at.line + 1, at.character + 1, d.code, d.message));
        }
    }
    assert!(found.is_empty(), "{} diagnostics:\n{}", found.len(), found.join("\n"));
    let [claims, sessions, suites] = counts;
    assert!(claims >= 23 && sessions >= 13 && suites >= 36, "found {claims} .tg, {sessions} .tgr, {suites} .suite");
}
