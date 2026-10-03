//! Semantic tokens for a few representative files, against checked-in
//! goldens. `TAGGART_BLESS=1 cargo test -p taggart-ls --test golden`
//! rewrites them.

mod common;

use taggart_ls::analysis::{TOKEN_MODIFIERS, TOKEN_TYPES};
use taggart_ls::line_index::LineIndex;

const FILES: &[(&str, &str)] = &[
    ("crates/taggart-testkit/fixtures/dialect-code.tg", "dialect-code.tg.tokens"),
    ("crates/taggart-kernel/conformance/law-continuity-norms.suite", "law-continuity-norms.suite.tokens"),
    ("crates/taggart-cli/examples/basics.tgr", "basics.tgr.tokens"),
];

fn render(text: &str, analysis: &taggart_ls::analysis::Analysis) -> String {
    let index = LineIndex::new(text);
    let mut out = String::new();
    for t in &analysis.tokens {
        let at = index.position(t.start);
        let mods: Vec<&str> = (0..TOKEN_MODIFIERS.len()).filter(|i| t.mods & (1 << i) != 0).map(|i| TOKEN_MODIFIERS[i]).collect();
        let word = &text[t.start as usize..t.end as usize];
        let word = if word.len() > 40 { format!("{}…", &word[..word.char_indices().nth(39).map_or(word.len(), |c| c.0)]) } else { word.to_string() };
        let mods = if mods.is_empty() { String::new() } else { format!(" [{}]", mods.join(",")) };
        out.push_str(&format!("{}:{} {}{mods} {word:?}\n", at.line + 1, at.character + 1, TOKEN_TYPES[t.ty as usize]));
    }
    out
}

#[test]
fn semantic_tokens_match_the_goldens() {
    let root = common::repo();
    let dir = root.join("crates/taggart-ls/tests/golden");
    let bless = std::env::var_os("TAGGART_BLESS").is_some();
    let mut server = common::server();
    let mut stale = Vec::new();
    for (file, golden) in FILES {
        let path = root.join(file);
        let uri = common::open(&mut server, &path);
        let text = std::fs::read_to_string(&path).unwrap();
        let got = render(&text, server.analysis(&uri).unwrap());
        let golden = dir.join(golden);
        if bless {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&golden, &got).unwrap();
        } else if std::fs::read_to_string(&golden).ok().as_deref() != Some(got.as_str()) {
            stale.push(golden.display().to_string());
        }
    }
    assert!(stale.is_empty(), "tokens differ from {stale:?}; rerun with TAGGART_BLESS=1 and review the diff");
}
