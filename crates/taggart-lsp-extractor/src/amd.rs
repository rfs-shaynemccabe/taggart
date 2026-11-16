//! AMD modules (RequireJS, and NetSuite SuiteScript 2.x, which is written
//! in it): what each `.js` file defines and which modules it names.
//!
//! tsc does not resolve `define([...], factory)`: a factory's parameters
//! are `any` to it, so it finds no uses between AMD modules. This module
//! reads the dependency lists itself, with a scanner that knows strings,
//! comments, template literals and regular expressions, so text inside them
//! is never taken for code.
//!
//! A dependency is a string-literal id in:
//!
//! - `define([ids], factory)` or `define('name', [ids], factory)`;
//! - `require('id')` inside the simplified CommonJS wrapper,
//!   `define(function (require, exports, module) { ... })`;
//! - `require([ids], callback)`, anywhere;
//! - `require.sync([ids])`, the synchronous load RF-SMART's
//!   `Util.extendRequire` adds to a module-local `require`.
//!
//! `require`, `exports` and `module` name the loader's own objects, not
//! modules, and are skipped. A computed id is not a dependency and is not
//! guessed at. An id resolves, in this order ([`Resolver`]):
//!
//! 1. `N/...`, the NetSuite API, to `pkg:netsuite/N/...`, except in a Karma
//!    page, whose paths may stand mocks in for it;
//! 2. through `paths` in the JSON file the module's `@NAmdConfig` tag
//!    names, against its `baseUrl` (by default the config's directory), or
//!    else in the `require.config` of the Karma run that reads the module
//!    ([`crate::karma`]);
//! 3. `./` and `../` against the module's directory;
//! 4. `/...` against the File Cabinet root: an SDF project's
//!    ([`crate::sdf`]), else the tree's root;
//! 5. with `.js` appended unless it ends so.
//!
//! An id that names no file of the tree is `pkg:amd/<id>`, so it is still
//! recorded. Each module that calls `define` provides `cap:<file>#default`,
//! its factory's value, which each module naming it requires.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::{join, package_part, parent, Claims, Lines, Names, Span};

/// What a dependency names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    /// A file of the tree.
    Module(String),
    /// A node outside it: `pkg:netsuite/N/record`, `pkg:amd/<id>`.
    Package(String),
}

/// What the AMD modules of a tree define and require.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Each file that calls `define`, and the lines of the call.
    pub defines: BTreeMap<String, Lines>,
    /// Each file's dependencies, each at its id's literal.
    pub deps: BTreeMap<(String, Target), Span>,
}

impl Found {
    pub fn claims(&self, names: &Names, c: &mut Claims) {
        for (m, lines) in &self.defines {
            let cap = names.decl("cap", m, "default");
            let span = Span::new(m, *lines);
            c.add(format!("{cap} IS Capability"), Some(span.clone()));
            c.add(format!("{} PROVIDES {cap}", names.module(m)), Some(span));
        }
        for ((m, target), span) in &self.deps {
            let needed = match target {
                Target::Module(b) => {
                    let cap = names.decl("cap", b, "default");
                    if !self.defines.contains_key(b) {
                        c.add(format!("{cap} IS Capability"), Some(span.clone()));
                    }
                    cap
                }
                Target::Package(p) => {
                    c.add(format!("{p} IS Package"), Some(span.clone()));
                    p.clone()
                }
            };
            c.add(format!("{} REQUIRES {needed}", names.module(m)), Some(span.clone()));
        }
    }
}

/// Scans the `.js` files among `files` (whose texts are `texts`) under
/// `root`, an absolute id resolving against `cabinet`. A module without an
/// `@NAmdConfig` tag resolves through its config in `pages`, the Karma run's
/// that reads it.
pub fn scan(root: &Path, files: &[String], texts: &BTreeMap<String, String>, cabinet: &str, pages: &BTreeMap<String, Config>) -> Result<Found, String> {
    let resolver = Resolver::new(cabinet, files);
    let mut found = Found::default();
    for f in files.iter().filter(|f| f.ends_with(".js")) {
        let module = parse(&texts[f]);
        let config = config_tag(&texts[f]).and_then(|c| resolver.config(root, f, &c)).or_else(|| pages.get(f).cloned());
        if let Some(lines) = module.define {
            found.defines.insert(f.clone(), lines);
        }
        for (id, line) in module.ids {
            let target = resolver.resolve(f, &id, config.as_ref());
            let span = Span::new(f, Lines::one(line));
            let e = found.deps.entry((f.clone(), target)).or_insert_with(|| span.clone());
            if span < *e {
                *e = span;
            }
        }
    }
    Ok(found)
}

/// What one file defines and names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Module {
    /// The lines of its first `define` call.
    pub define: Option<Lines>,
    /// Each dependency id and the line of its literal, in order.
    pub ids: Vec<(String, u32)>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Tok {
    Ident(String),
    Str(String),
    Punct(char),
    /// A number, a template literal, a regular expression, an operator.
    Other,
}

#[derive(Clone, Debug)]
pub(crate) struct Token {
    pub(crate) tok: Tok,
    pub(crate) line: u32,
}

/// The file's tokens, outside comments.
pub(crate) fn tokens(src: &str) -> Vec<Token> {
    let chars: Vec<char> = src.chars().collect();
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    let mut line = 0u32;
    let regex_may_start = |out: &Vec<Token>| match out.last().map(|t| &t.tok) {
        None => true,
        Some(Tok::Punct(c)) => "(,=:[!&|?{};+-*%<>~^".contains(*c),
        Some(Tok::Ident(w)) => {
            matches!(w.as_str(), "return" | "typeof" | "case" | "do" | "else" | "in" | "of" | "new" | "delete" | "void" | "throw" | "instanceof" | "yield" | "await")
        }
        Some(_) => false,
    };
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        let start = line;
        match c {
            '\n' => {
                line += 1;
                i += 1;
            }
            c if c.is_whitespace() => i += 1,
            '/' if next == Some('/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if next == Some('*') => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    line += (chars[i] == '\n') as u32;
                    i += 1;
                }
                i += 2;
            }
            '\'' | '"' => {
                let mut s = String::new();
                i += 1;
                while i < chars.len() && chars[i] != c && chars[i] != '\n' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                        line += (chars[i] == '\n') as u32;
                    }
                    s.push(chars[i]);
                    i += 1;
                }
                i += 1;
                out.push(Token { tok: Tok::Str(s), line: start });
            }
            '`' => {
                i = skip_template(&chars, i + 1, &mut line);
                out.push(Token { tok: Tok::Other, line: start });
            }
            '/' if regex_may_start(&out) => {
                i += 1;
                let mut class = false;
                while i < chars.len() && chars[i] != '\n' && (class || chars[i] != '/') {
                    match chars[i] {
                        '\\' => i += 1,
                        '[' => class = true,
                        ']' => class = false,
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
                while i < chars.len() && chars[i].is_ascii_alphabetic() {
                    i += 1;
                }
                out.push(Token { tok: Tok::Other, line: start });
            }
            c if c.is_alphabetic() || c == '_' || c == '$' => {
                let mut w = String::new();
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$') {
                    w.push(chars[i]);
                    i += 1;
                }
                out.push(Token { tok: Tok::Ident(w), line: start });
            }
            c if c.is_ascii_digit() => {
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '.' || chars[i] == '_') {
                    i += 1;
                }
                out.push(Token { tok: Tok::Other, line: start });
            }
            c => {
                out.push(Token { tok: Tok::Punct(c), line: start });
                i += 1;
            }
        }
    }
    out
}

/// Skips a template literal from just after its opening backtick, with the
/// `${...}` expressions in it, strings and nested templates included.
/// Returns the index after its closing backtick.
fn skip_template(chars: &[char], mut i: usize, line: &mut u32) -> usize {
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '`' => return i + 1,
            '$' if chars.get(i + 1) == Some(&'{') => {
                i += 2;
                let mut depth = 1;
                while i < chars.len() && depth > 0 {
                    match chars[i] {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        '`' => {
                            i = skip_template(chars, i + 1, line);
                            continue;
                        }
                        q @ ('\'' | '"') => {
                            i += 1;
                            while i < chars.len() && chars[i] != q {
                                i += if chars[i] == '\\' { 2 } else { 1 };
                            }
                        }
                        '\n' => *line += 1,
                        _ => {}
                    }
                    i += 1;
                }
            }
            c => {
                *line += (c == '\n') as u32;
                i += 1;
            }
        }
    }
    i
}

/// The index of the bracket that closes the one at `open`.
pub(crate) fn closing(toks: &[Token], open: usize) -> usize {
    let mut depth = 0i32;
    for (j, t) in toks.iter().enumerate().skip(open) {
        match t.tok {
            Tok::Punct('(' | '[' | '{') => depth += 1,
            Tok::Punct(')' | ']' | '}') => {
                depth -= 1;
                if depth == 0 {
                    return j;
                }
            }
            _ => {}
        }
    }
    toks.len().saturating_sub(1)
}

/// The string-literal elements of the array opening at `open`; an element
/// that is anything else is skipped.
fn literals(toks: &[Token], open: usize) -> Vec<(String, u32)> {
    let close = closing(toks, open);
    let mut out = Vec::new();
    let mut element: Vec<&Token> = Vec::new();
    let mut depth = 0;
    for t in &toks[open + 1..close] {
        match t.tok {
            Tok::Punct(',') if depth == 0 => {
                if let [Token { tok: Tok::Str(s), line }] = element[..] {
                    out.push((s.clone(), *line));
                }
                element.clear();
                continue;
            }
            Tok::Punct('(' | '[' | '{') => depth += 1,
            Tok::Punct(')' | ']' | '}') => depth -= 1,
            _ => {}
        }
        element.push(t);
    }
    if let [Token { tok: Tok::Str(s), line }] = element[..] {
        out.push((s.clone(), *line));
    }
    out
}

/// A call of `name(` that is not a method call (`x.define(`).
fn is_call(toks: &[Token], i: usize, name: &str) -> bool {
    matches!(&toks[i].tok, Tok::Ident(w) if w == name)
        && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Punct('(')))
        && !matches!(i.checked_sub(1).map(|p| &toks[p].tok), Some(Tok::Punct('.')))
}

/// A call of `require.sync(` that is not itself a property (`x.require.sync(`).
fn is_sync(toks: &[Token], i: usize) -> bool {
    matches!(&toks[i].tok, Tok::Ident(w) if w == "require")
        && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Punct('.')))
        && matches!(toks.get(i + 2).map(|t| &t.tok), Some(Tok::Ident(w)) if w == "sync")
        && matches!(toks.get(i + 3).map(|t| &t.tok), Some(Tok::Punct('(')))
        && !matches!(i.checked_sub(1).map(|p| &toks[p].tok), Some(Tok::Punct('.')))
}

/// What one file's text defines and names.
pub fn parse(src: &str) -> Module {
    let mut module = scan_ids(src);
    module.ids.retain(|(id, _)| !matches!(id.as_str(), "require" | "exports" | "module"));
    module
}

fn scan_ids(src: &str) -> Module {
    let toks = tokens(src);
    let mut module = Module::default();
    let mut wrappers: Vec<(usize, usize)> = Vec::new();
    for i in 0..toks.len() {
        if is_sync(&toks, i) {
            if matches!(toks.get(i + 4).map(|t| &t.tok), Some(Tok::Punct('['))) {
                module.ids.extend(literals(&toks, i + 4));
            }
        } else if is_call(&toks, i, "define") {
            let close = closing(&toks, i + 1);
            if module.define.is_none() {
                module.define = Some(Lines::new(toks[i].line, toks[close].line));
            }
            let mut j = i + 2;
            if matches!(toks.get(j).map(|t| &t.tok), Some(Tok::Str(_))) && matches!(toks.get(j + 1).map(|t| &t.tok), Some(Tok::Punct(','))) {
                j += 2;
            }
            match toks.get(j).map(|t| &t.tok) {
                Some(Tok::Punct('[')) => module.ids.extend(literals(&toks, j)),
                Some(Tok::Ident(w)) if w == "function" => wrappers.push((j, close)),
                Some(Tok::Punct('(')) => wrappers.push((j, close)),
                _ => {}
            }
        } else if is_call(&toks, i, "require") {
            match toks.get(i + 2).map(|t| &t.tok) {
                Some(Tok::Punct('[')) => module.ids.extend(literals(&toks, i + 2)),
                Some(Tok::Str(s))
                    if matches!(toks.get(i + 3).map(|t| &t.tok), Some(Tok::Punct(')')))
                        && wrappers.iter().any(|&(a, b)| a < i && i < b) =>
                {
                    module.ids.push((s.clone(), toks[i + 2].line));
                }
                _ => {}
            }
        }
    }
    module
}

/// The path an `@NAmdConfig` JSDoc tag names.
pub fn config_tag(src: &str) -> Option<String> {
    let at = src.find("@NAmdConfig")?;
    src[at + "@NAmdConfig".len()..].split_whitespace().next().map(|s| s.trim_end_matches("*/").to_string()).filter(|s| !s.is_empty())
}

/// A RequireJS config: an `@NAmdConfig` file's, or a Karma page's
/// ([`crate::karma`]). `base` is its `baseUrl`, a directory of the tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub base: String,
    pub paths: BTreeMap<String, String>,
    /// A page's loader, whose `paths` are paths of the tree and map `N/` too
    /// (NetSuite keeps `N/` for its own modules; a test page stands mocks in
    /// for them), and which looks a bare id up under `base`.
    pub browser: bool,
}

/// Resolves ids to files of the tree.
#[derive(Clone, Debug)]
pub struct Resolver {
    files: BTreeSet<String>,
    /// The File Cabinet root, a directory of the tree (`""` for its root).
    pub cabinet: String,
}

impl Resolver {
    /// `cabinet` is the File Cabinet root; `files` those a dependency may
    /// name.
    pub fn new(cabinet: &str, files: &[String]) -> Resolver {
        Resolver { files: files.iter().cloned().collect(), cabinet: cabinet.to_string() }
    }

    /// A path from the File Cabinet root (`/SuiteScripts/x.js`) as a path of
    /// the tree.
    fn absolute(&self, path: &str) -> Option<String> {
        join(&self.cabinet, path.trim_start_matches('/'))
    }

    /// The path of the config a module's `@NAmdConfig` tag names.
    pub fn config_path(&self, module: &str, tag: &str) -> Option<String> {
        if tag.starts_with('/') { self.absolute(tag) } else { join(parent(module), tag) }
    }

    /// The config a module's `@NAmdConfig` tag names, read from the tree.
    pub fn config(&self, root: &Path, module: &str, tag: &str) -> Option<Config> {
        let path = self.config_path(module, tag)?;
        let text = std::fs::read_to_string(root.join(&path)).ok()?;
        let value = crate::json::parse(&text).ok()?.to_value();
        let dir = parent(&path).to_string();
        let base = match value.get("baseUrl").and_then(|b| b.as_str()) {
            Some(b) if b.starts_with('/') => self.absolute(b)?,
            Some(b) => join(&dir, b)?,
            None => dir,
        };
        let paths = value
            .get("paths")
            .and_then(|p| p.as_object())
            .map(|p| p.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        Some(Config { base, paths, browser: false })
    }

    /// What `id`, named by `module`, depends on.
    pub fn resolve(&self, module: &str, id: &str, config: Option<&Config>) -> Target {
        let unresolved = || Target::Package(format!("pkg:amd/{}", package_part(id)));
        if id.contains('!') || id.contains("://") {
            return unresolved();
        }
        let netsuite = || Target::Package(format!("pkg:netsuite/{}", package_part(id)));
        if id.starts_with("N/") && !config.is_some_and(|c| c.browser) {
            return netsuite();
        }
        let mapped = config.and_then(|c| {
            let (key, to) = c.paths.iter().filter(|(k, _)| id == k.as_str() || id.starts_with(&format!("{k}/"))).max_by_key(|(k, _)| k.len())?;
            let rest = &id[key.len()..];
            let to = format!("{to}{rest}");
            if c.browser {
                Some(to)
            } else if to.starts_with('/') {
                self.absolute(&to)
            } else {
                join(&c.base, &to)
            }
        });
        let path = match mapped {
            Some(p) => Some(p),
            None if id.starts_with("./") || id.starts_with("../") => join(parent(module), id),
            None if id.starts_with('/') => self.absolute(id),
            None => config.filter(|c| c.browser).and_then(|c| join(&c.base, id)),
        };
        match path.map(|p| if p.ends_with(".js") { p } else { format!("{p}.js") }) {
            Some(p) if self.files.contains(&p) => Target::Module(p),
            _ if id.starts_with("N/") => netsuite(),
            _ => unresolved(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(src: &str) -> Vec<String> {
        parse(src).ids.into_iter().map(|(id, _)| id).collect()
    }

    #[test]
    fn define_lists_its_dependencies() {
        let src = "/**\n * @NApiVersion 2.1\n */\ndefine(['N/record', \"./lib/util\"], function (record, util) {\n  return {};\n});\n";
        let m = parse(src);
        assert_eq!(m.ids, [("N/record".to_string(), 3), ("./lib/util".to_string(), 3)]);
        assert_eq!(m.define, Some(Lines::new(3, 5)));
        assert_eq!(ids("define('shop/x', ['a', 'b'], function (a, b) {});"), ["a", "b"], "a named define");
        assert_eq!(parse("define({ answer: 42 });").define, Some(Lines::one(0)), "an object module defines");
    }

    #[test]
    fn text_that_only_looks_like_a_define_is_ignored() {
        let src = r#"
// define(['commented'], f)
/* require(['blocked'], f) */
var s = "define(['quoted'], f)";
var t = `define(['templated'], ${ "x" + `nested ${ 'require(["deep"])' }` })`;
var r = /define\(\['regex'\]/g;
x.define(['method'], f);
require([base + '/computed', 'kept'], function () {});
"#;
        assert_eq!(ids(src), ["kept"], "computed ids and text inside comments, strings, templates and regexes");
        assert_eq!(parse(src).define, None);
    }

    #[test]
    fn the_commonjs_wrapper_reads_its_requires() {
        let src = "define(function (require, exports, module) {\n  var fmt = require('./format');\n  var r = require('N/record');\n});\nrequire('./outside');\n";
        assert_eq!(parse(src).ids, [("./format".to_string(), 1), ("N/record".to_string(), 2)], "a require outside the wrapper is CommonJS, which tsc reads");
    }

    #[test]
    fn a_wrapped_local_require_reads_its_sync_loads() {
        let src = "define(['./a', 'require'], (a, require) => {\n  require = a.extendRequire({ require });\n  const b = require.lazy(() => require.sync(['./b', 'N/record'])[0]);\n  const [c] = require.sync([\n    './c',\n  ]);\n  x.require.sync(['./method']);\n  require.sync([base + '/computed']);\n});\n";
        assert_eq!(
            parse(src).ids,
            [("./a".to_string(), 0), ("./b".to_string(), 2), ("N/record".to_string(), 2), ("./c".to_string(), 4)],
            "each literal at its line; 'require' is the loader's, and a property or computed id is no dependency"
        );
    }

    #[test]
    fn the_loaders_own_ids_are_no_dependencies() {
        assert_eq!(ids("define(['require', 'exports', 'module', './a'], f);"), ["./a"]);
        assert_eq!(ids("require(['require', './b'], f);"), ["./b"]);
    }

    #[test]
    fn config_tags_are_found() {
        assert_eq!(config_tag("/**\n * @NApiVersion 2.1\n * @NAmdConfig /SuiteScripts/config.json\n */").as_deref(), Some("/SuiteScripts/config.json"));
        assert_eq!(config_tag("/** @NAmdConfig ./amd.json*/").as_deref(), Some("./amd.json"));
        assert_eq!(config_tag("define([], f)"), None);
    }

    #[test]
    fn ids_resolve_in_order() {
        let all: Vec<String> = [
            "suitecloud.config.js",
            "src/manifest.xml",
            "src/FileCabinet/SuiteScripts/ue/order.js",
            "src/FileCabinet/SuiteScripts/lib/util.js",
            "src/FileCabinet/SuiteScripts/shared/format.js",
            "src/FileCabinet/SuiteScripts/vendor/moment.min.js",
        ]
        .map(String::from)
        .into();
        let files: Vec<String> = all.iter().filter(|f| f.ends_with(".js") && *f != "suitecloud.config.js").cloned().collect();
        let r = Resolver::new(&crate::sdf::Project::new(&all, None, []).cabinet, &files);
        assert_eq!(r.cabinet, "src/FileCabinet");
        let m = "src/FileCabinet/SuiteScripts/ue/order.js";
        let config = Config { base: "src/FileCabinet/SuiteScripts".into(), paths: [("moment".to_string(), "vendor/moment.min".to_string())].into(), browser: false };
        let module = |p: &str| Target::Module(p.to_string());
        let package = |p: &str| Target::Package(p.to_string());
        for (id, want) in [
            ("N/record", package("pkg:netsuite/N/record")),
            ("moment", module("src/FileCabinet/SuiteScripts/vendor/moment.min.js")),
            ("../lib/util", module("src/FileCabinet/SuiteScripts/lib/util.js")),
            ("../lib/util.js", module("src/FileCabinet/SuiteScripts/lib/util.js")),
            ("/SuiteScripts/shared/format", module("src/FileCabinet/SuiteScripts/shared/format.js")),
            ("./missing", package("pkg:amd/./missing")),
            ("lodash", package("pkg:amd/lodash")),
            ("text!./tpl.html", package("pkg:amd/text_./tpl.html")),
        ] {
            assert_eq!(r.resolve(m, id, Some(&config)), want, "{id}");
        }
        assert_eq!(r.resolve(m, "moment", None), package("pkg:amd/moment"), "an alias needs the config");
        let bare = Resolver::new(&crate::sdf::Project::new(&["a.js".to_string()], None, []).cabinet, &["a.js".to_string()]);
        assert_eq!(bare.cabinet, "", "outside an SDF project the File Cabinet root is the tree's");
        assert_eq!(bare.resolve("x/b.js", "/a", None), module("a.js"));
    }
}
