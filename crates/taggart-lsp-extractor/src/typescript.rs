//! What counts as a declaration in TypeScript and JavaScript, from what
//! `tsc --lsp` lists.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::code::{listed, text, words, Decl, Kind, Listed, Symbol, CLASS, FUNCTION, INTERFACE, METHOD, PROPERTY, VARIABLE};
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

/// The classes a file declares, with each one's public methods and getters
/// as `Class.member`. `decls` are its top-level declarations ([`symbol`]),
/// whose classes it adds the members of. It adds the classes an AMD factory
/// or a closure declares (`define(..., () => { class Order { ... } })`), and
/// the constructor functions there or at the top level that methods are
/// added to, through `Order.prototype.save = function` or, in the
/// constructor, `this.save = function` (or through an alias of `this`,
/// `var self = this; self.save = () => ...`). A factory's classes, like its
/// value, are its module's to offer.
pub fn members(top: &Value, module: &str, lines: &[&str], decls: &[Symbol]) -> Vec<Symbol> {
    let new = |l: &Listed, name: String, kind: Kind, exported: bool| Symbol {
        decl: Decl { module: module.to_string(), name, kind, exported, lines: Lines::new(l.start.0 as u32, l.end.0 as u32) },
        at: l.at,
        start: l.start,
    };
    let line = |l: &Listed| lines.get(l.start.0 as usize).copied().unwrap_or("").trim_start();
    let children = |s: &Value| s.get("children").and_then(Value::as_array).cloned().unwrap_or_default();
    let methods = |class: &Listed, s: &Value, exported: bool| -> Vec<Symbol> {
        let mut out: Vec<Symbol> = Vec::new();
        for child in children(s) {
            let Some(l) = listed(&child) else { continue };
            let public = !l.name.starts_with('#');
            let getter = l.kind == PROPERTY && words(&text(lines, l.start, l.at)).any(|w| w == "get");
            if public && (l.kind == METHOD || getter) && !out.iter().any(|m| m.decl.name.ends_with(&format!(".{}", l.name))) {
                out.push(new(&l, format!("{}.{}", class.name, l.name), Kind::Other, exported));
            }
        }
        out
    };
    // The server lists `F.prototype.m = function` as a variable `m`, on its
    // first line, holding the function; `this.m = function` and
    // `self.m = () => ...` as the function `m`.
    let constructed = |f: &Listed, s: &Value, exported: bool| -> Vec<Symbol> {
        let assigned = |owner: &str, name: &str, line: &str| {
            line.strip_prefix(&format!("{owner}.{name}")).is_some_and(|rest| rest.trim_start().starts_with('=') && !rest.trim_start().starts_with("=="))
        };
        let mut owners = vec!["this".to_string()];
        for child in children(s) {
            let Some(l) = listed(&child).filter(|l| l.kind == VARIABLE) else { continue };
            let w: Vec<&str> = words(line(&l)).collect();
            if matches!(w[..], ["var" | "let" | "const", n, "this"] if n == l.name) {
                owners.push(l.name.to_string());
            }
        }
        let mut out: Vec<Symbol> = Vec::new();
        for child in children(s) {
            let Some(l) = listed(&child) else { continue };
            let inner = children(&child);
            let function = inner.iter().filter_map(listed).find(|g| g.kind == FUNCTION);
            let member = match (l.kind, function) {
                (VARIABLE, Some(g)) if assigned(&format!("{}.prototype", f.name), l.name, line(&l)) => Some(Listed { end: g.end, ..l }),
                (FUNCTION, _) if owners.iter().any(|o| assigned(o, l.name, line(&l))) => Some(l),
                _ => None,
            };
            if let Some(m) = member.filter(|m| !out.iter().any(|o| o.decl.name.ends_with(&format!(".{}", m.name)))) {
                out.push(new(&m, format!("{}.{}", f.name, m.name), Kind::Other, exported));
            }
        }
        out
    };
    let mut out = Vec::new();
    for s in top.as_array().into_iter().flatten() {
        let Some(l) = listed(s) else { continue };
        let declared = decls.iter().find(|d| d.at == l.at && d.decl.name == l.name);
        let wrapper = l.kind == FUNCTION && (l.name.ends_with("callback") || l.name == "<function>");
        match (l.kind, declared) {
            (CLASS, Some(d)) if d.decl.kind == Kind::Class => out.extend(methods(&l, s, d.decl.exported)),
            (FUNCTION, Some(d)) if !wrapper => out.extend(constructed(&l, s, d.decl.exported)),
            (FUNCTION, _) if wrapper => {
                let factory = l.name.starts_with("define(");
                for child in children(s) {
                    let Some(c) = listed(&child) else { continue };
                    let found = match c.kind {
                        CLASS => methods(&c, &child, factory),
                        FUNCTION => constructed(&c, &child, factory),
                        _ => continue,
                    };
                    if c.kind == CLASS || !found.is_empty() {
                        out.push(new(&c, c.name.to_string(), Kind::Class, factory));
                        out.extend(found);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The names a file gives itself: its declarations, and the functions and
/// classes nested in what the server lists, such as a closure's.
///
/// tsc gives all scripts (files that neither import nor export) one global
/// scope, where same-named globals of different files are one symbol. A
/// SuiteScript 1.0 file is a script whose globals NetSuite loads only beside
/// its own libraries, and one that declares a name itself uses its own.
pub fn own_names(top: &Value, decls: &[Symbol]) -> BTreeSet<String> {
    fn nested(s: &Value, out: &mut BTreeSet<String>) {
        for child in s.get("children").and_then(Value::as_array).into_iter().flatten() {
            if let Some(l) = listed(child).filter(|l| matches!(l.kind, FUNCTION | CLASS)) {
                out.insert(l.name.to_string());
            }
            nested(child, out);
        }
    }
    let mut out: BTreeSet<String> = decls.iter().map(|s| s.decl.name.clone()).collect();
    for s in top.as_array().into_iter().flatten() {
        nested(s, &mut out);
    }
    out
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

    #[test]
    fn a_factorys_classes_are_read_with_their_public_methods_and_getters() {
        let lines = [
            "define(['./x'], (X) => {",
            "  class Session extends X {",
            "    #events = [];",
            "    constructor (p) { super(); }",
            "    get id () { return 1; }",
            "    set id (v) {}",
            "    static getInstance () { return new Session(); }",
            "    async save (a) { return this.#apply(a); }",
            "    #apply (e) { return e; }",
            "  }",
            "  function Old () {}",
            "  Old.prototype.run = function () {",
            "  };",
            "  Old.prototype.limit = 3;",
            "  return Session;",
            "});",
            "function ViewModel () {",
            "  var self = this;",
            "  this.load = function () {};",
            "  self.close = (done) => done();",
            "  function helper () {}",
            "  self.Total = ko.computed(() => 1);",
            "}",
        ];
        let with = |mut s: Value, children: Vec<Value>| {
            s["children"] = Value::Array(children);
            s
        };
        let session = with(
            listed("Session", CLASS, [1, 2, 9, 3], [1, 8]),
            vec![
                listed("#events", PROPERTY, [2, 4, 2, 17], [2, 4]),
                listed("constructor", 9, [3, 4, 3, 32], [3, 4]),
                listed("id", PROPERTY, [4, 4, 4, 27], [4, 8]),
                listed("id", PROPERTY, [5, 4, 5, 17], [5, 8]),
                listed("getInstance", METHOD, [6, 4, 6, 51], [6, 11]),
                listed("save", METHOD, [7, 4, 7, 46], [7, 10]),
                listed("#apply", METHOD, [8, 4, 8, 28], [8, 4]),
            ],
        );
        let old = with(
            listed("Old", FUNCTION, [10, 2, 10, 20], [10, 11]),
            vec![
                with(listed("run", VARIABLE, [11, 2, 11, 37], [11, 16]), vec![listed("run", FUNCTION, [11, 22, 12, 3], [11, 22])]),
                listed("limit", VARIABLE, [13, 2, 13, 25], [13, 16]),
            ],
        );
        let view = with(
            listed("ViewModel", FUNCTION, [16, 0, 22, 1], [16, 9]),
            vec![
                listed("self", VARIABLE, [17, 6, 17, 17], [17, 6]),
                listed("load", FUNCTION, [18, 2, 18, 28], [18, 7]),
                listed("close", FUNCTION, [19, 2, 19, 31], [19, 7]),
                listed("helper", FUNCTION, [20, 2, 20, 23], [20, 11]),
                listed("Total", VARIABLE, [21, 2, 21, 36], [21, 7]),
            ],
        );
        let top = serde_json::json!([with(listed("define() callback", FUNCTION, [0, 16, 15, 1], [0, 16]), vec![session, old]), view]);
        let decls: Vec<Symbol> = top.as_array().unwrap().iter().filter_map(|s| symbol(s, "m.js", &lines)).collect();
        let got: Vec<(String, Kind, bool, Lines)> = members(&top, "m.js", &lines, &decls).into_iter().map(|s| (s.decl.name, s.decl.kind, s.decl.exported, s.decl.lines)).collect();
        let want = |name: &str, kind, lines: (u32, u32)| (name.to_string(), kind, true, Lines::new(lines.0, lines.1));
        let top_level = |name: &str, lines: (u32, u32)| (name.to_string(), Kind::Other, false, Lines::new(lines.0, lines.1));
        assert_eq!(
            got,
            [
                want("Session", Kind::Class, (1, 9)),
                want("Session.id", Kind::Other, (4, 4)),
                want("Session.getInstance", Kind::Other, (6, 6)),
                want("Session.save", Kind::Other, (7, 7)),
                want("Old", Kind::Class, (10, 10)),
                want("Old.run", Kind::Other, (11, 12)),
                top_level("ViewModel.load", (18, 18)),
                top_level("ViewModel.close", (19, 19)),
            ],
            "no private member, constructor, setter, field, non-function prototype value, local function or observable"
        );
    }

    #[test]
    fn a_file_owns_its_declarations_and_the_functions_in_its_closures() {
        let lines = ["(function (global) {", "  global.f = f;", "  function f() {}", "  var x = 1;", "})(this);", "function g() {}", "const { r } = require(\"./r\");"];
        let mut closure = listed("<function>", FUNCTION, [0, 1, 4, 1], [0, 1]);
        closure["children"] = serde_json::json!([listed("f", FUNCTION, [2, 2, 2, 17], [2, 11]), listed("x", VARIABLE, [3, 6, 3, 11], [3, 6])]);
        let top = serde_json::json!([closure, listed("g", FUNCTION, [5, 0, 5, 15], [5, 9]), listed("r", VARIABLE, [6, 8, 6, 9], [6, 8])]);
        let decls: Vec<Symbol> = top.as_array().unwrap().iter().filter_map(|s| symbol(s, "m", &lines)).collect();
        let names = own_names(&top, &decls);
        assert!(names.contains("f") && names.contains("g"), "{names:?}");
        assert!(!names.contains("x"), "a closure's variable is no global");
        assert!(!names.contains("r"), "a CommonJS import binds another module's");
    }
}
