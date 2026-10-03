//! What counts as a declaration in TypeScript and JavaScript, from what
//! `tsc --lsp` lists.

use serde_json::Value;

use crate::code::{listed, text, words, Decl, Kind, Symbol, CLASS, INTERFACE};
use crate::Lines;

/// A top-level `DocumentSymbol` as a declaration.
///
/// The server lists an import or export binding (`a`, `a as b`, `* as ns`,
/// `type a`) as a symbol too, of the kind it binds; it is not a
/// declaration. It lists a type alias with the class kind, so a class is
/// told by its `class` keyword.
pub fn symbol(s: &Value, module: &str, lines: &[&str]) -> Option<Symbol> {
    let l = listed(s)?;
    let line = lines.get(l.start.0 as usize).copied().unwrap_or("");
    if (is_binding(&text(lines, l.start, l.end)) && !declares(line)) || requires(line) {
        return None;
    }
    let kind = match l.kind {
        CLASS if words(&text(lines, l.start, l.at)).any(|w| w == "class") => Kind::Class,
        INTERFACE => Kind::Interface,
        _ => Kind::Other,
    };
    let exported = line.trim_start().starts_with("export ") || words(&text(lines, l.start, l.at)).any(|w| w == "export");
    let decl = Decl { module: module.to_string(), name: l.name.to_string(), kind, exported, lines: Lines::new(l.start.0 as u32, l.end.0 as u32) };
    Some(Symbol { decl, at: l.at, start: l.start })
}

/// `a`, `a as b`, `* as ns`, `type a`: an import or export specifier.
fn is_binding(text: &str) -> bool {
    let w: Vec<&str> = words(text).collect();
    let w = w.strip_prefix(&["type"]).filter(|rest| !rest.is_empty()).unwrap_or(&w);
    let ident = |s: &str| s == "*" || (!s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$'));
    match w {
        [a] => ident(a),
        [a, "as", b] => ident(a) && ident(b),
        _ => false,
    }
}

fn declares(line: &str) -> bool {
    words(line).any(|w| matches!(w, "const" | "let" | "var"))
}

/// `const { a } = require("./x")`: a CommonJS import, which binds what
/// another module declares.
fn requires(line: &str) -> bool {
    declares(line) && line.split_once('=').is_some_and(|(_, init)| init.trim_start().starts_with("require("))
}

/// A line that exports through CommonJS: `module.exports = ...` or
/// `exports.name = ...`.
pub fn exports(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("module.exports") || line.starts_with("exports.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::tests::listed;

    const VARIABLE: u64 = 13;

    #[test]
    fn symbols_are_told_apart_by_their_text() {
        let lines = [
            "export type Config = { port: number };",
            "@sealed",
            "export default abstract class Box {}",
            "import Box, { helper as h } from './a';",
            "export { inner as renamed };",
            "let pending;",
            "const { a, b } = pair;",
            "  type ContextBudget,",
            "module.exports.total = function total() {};",
            "const { formatAmount } = require(\"./format.cjs\");",
        ];
        let kind = |s: Option<Symbol>| s.map(|s| (s.decl.kind, s.decl.exported));
        assert_eq!(kind(symbol(&listed("Config", CLASS, [0, 0, 0, 38], [0, 12]), "m", &lines)), Some((Kind::Other, true)));
        assert_eq!(kind(symbol(&listed("Box", CLASS, [1, 0, 2, 36], [2, 30]), "m", &lines)), Some((Kind::Class, true)));
        assert!(symbol(&listed("h", VARIABLE, [3, 14, 3, 25], [3, 24]), "m", &lines).is_none(), "an import binding");
        assert!(symbol(&listed("renamed", VARIABLE, [4, 9, 4, 25], [4, 18]), "m", &lines).is_none(), "an export binding");
        assert!(symbol(&listed("pending", VARIABLE, [5, 4, 5, 11], [5, 4]), "m", &lines).is_some());
        assert!(symbol(&listed("a", VARIABLE, [6, 8, 6, 9], [6, 8]), "m", &lines).is_some());
        assert!(symbol(&listed("ContextBudget", CLASS, [7, 2, 7, 20], [7, 7]), "m", &lines).is_none(), "a re-exported type");
        assert!(symbol(&listed("formatAmount", VARIABLE, [9, 8, 9, 20], [9, 8]), "m", &lines).is_none(), "a CommonJS import");
        assert!(exports(lines[8]) && exports("  exports.x = 1;") && !exports("const exported = 1;"));
        let spans = symbol(&listed("Box", CLASS, [1, 0, 2, 36], [2, 30]), "m", &lines).unwrap().decl.lines;
        assert_eq!(spans, Lines::new(1, 2), "a declaration spans its decorators");
    }
}
