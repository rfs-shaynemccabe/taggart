//! The shipped bundle declares what `kernel-draft.md`'s `kernel@1` section
//! declares: the same terms with the same types, and each law on the same hook.

use std::collections::BTreeSet;

fn draft_section() -> String {
    let draft = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../kernel-draft.md")).expect("kernel-draft.md");
    let start = draft.find("\n## kernel@1\n").expect("a kernel@1 section") + 1;
    let rest = &draft[start..];
    let end = rest[1..].find("\n## ").map_or(rest.len(), |i| i + 1);
    rest[..end].to_string()
}

/// `T IS X` for each top-level `T MUST IS X`, and `L hook H` for each law's
/// `HAS hook: H`.
fn declarations(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut law = None;
    for line in text.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if !line.starts_with(char::is_whitespace) {
            law = None;
            if let [term, "MUST", "IS", ty, ..] = words.as_slice() {
                out.insert(format!("{term} IS {ty}"));
                law = (*ty == "Law").then(|| term.to_string());
            }
        } else if let (Some(l), ["HAS", "hook:", hook, ..]) = (&law, words.as_slice()) {
            out.insert(format!("{l} hook {hook}"));
        }
    }
    out
}

#[test]
fn the_shipped_bundle_matches_the_draft() {
    let draft = declarations(&draft_section());
    let shipped = declarations(taggart_kernel::kernel_text());
    let only_draft: Vec<_> = draft.difference(&shipped).collect();
    let only_shipped: Vec<_> = shipped.difference(&draft).collect();
    assert!(
        only_draft.is_empty() && only_shipped.is_empty(),
        "only in kernel-draft.md: {only_draft:#?}\nonly in kernel@1.tg: {only_shipped:#?}"
    );
}
