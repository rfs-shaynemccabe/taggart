//! What a JavaScript or TypeScript tree takes from npm packages it does not
//! hold, and what the packages it publishes offer, under names every tree
//! shares.
//!
//! The language server resolves an import only to a file of the tree, so a
//! name taken from a package outside it (`import { createLogger } from
//! '@acme/logger'`) is read from the file's text instead. The file
//! `REQUIRES` the package, `pkg:npm/@acme/logger`, and each name it takes,
//! `cap:pkg:npm/@acme/logger#createLogger` (`#default` for a default
//! import).
//!
//! A package the tree publishes (a `package.json` with a name, not
//! `private`) offers what its entry file exports: the file that declares
//! each name, followed through `export * from` and `export { a } from`,
//! `PROVIDES` `cap:pkg:npm/<name>#<export>`. So when one tree uses a package
//! another tree publishes, `rule/satisfaction` derives the module that uses
//! a name `DEPENDS-ON` the module that declares it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::amd::{self, Tok, Token};
use crate::code::Findings;
use crate::segment::{Resolved, Specifiers};
use crate::{join, json, Lines, Span};

/// Node's own modules, which no package provides.
const BUILTINS: [&str; 42] = [
    "assert", "async_hooks", "buffer", "child_process", "cluster", "console", "constants", "crypto", "dgram", "diagnostics_channel",
    "dns", "domain", "events", "fs", "http", "http2", "https", "inspector", "module", "net", "os", "path", "perf_hooks", "process",
    "punycode", "querystring", "readline", "repl", "stream", "string_decoder", "sys", "test", "timers", "tls", "trace_events", "tty",
    "url", "util", "v8", "vm", "worker_threads", "zlib",
];

/// An `import`, a `require` or a dynamic `import()` of one specifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Import {
    pub spec: String,
    /// Each name taken, as the package exports it and as the file binds it.
    pub names: Vec<(String, String)>,
    pub line: u32,
}

/// One name, or every name, a file exports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Export {
    /// `export const name`, `export default`, `export { local as name }`.
    Local { name: String, local: String, line: u32 },
    /// `export { imported as name } from 'spec'`.
    From { spec: String, imported: String, name: String, line: u32 },
    /// `export * from 'spec'`.
    All { spec: String, line: u32 },
    /// `export * as name from 'spec'`.
    AllAs { spec: String, name: String, line: u32 },
}

/// The npm package a specifier names, when it names one: `@acme/logger`
/// for `@acme/logger/sub`, and nothing for a path, a URL, a `node:` or
/// builtin module, or a SuiteScript module (`N/record`, [`crate::amd`]'s).
pub fn package_of(spec: &str) -> Option<String> {
    if spec.is_empty() || spec.starts_with(['.', '/', '#']) || spec.contains(':') || spec.contains('!') {
        return None;
    }
    let mut parts = spec.split('/');
    let first = parts.next()?;
    let name = match first.starts_with('@') {
        true => format!("{first}/{}", parts.next().filter(|p| !p.is_empty())?),
        false => first.to_string(),
    };
    (name != "N" && !BUILTINS.contains(&name.as_str())).then_some(name)
}

fn ident(t: Option<&Token>) -> Option<&str> {
    match t.map(|t| &t.tok) {
        Some(Tok::Ident(w)) => Some(w),
        _ => None,
    }
}

fn punct(t: Option<&Token>, c: char) -> bool {
    matches!(t.map(|t| &t.tok), Some(Tok::Punct(p)) if *p == c)
}

fn string(t: Option<&Token>) -> Option<&str> {
    match t.map(|t| &t.tok) {
        Some(Tok::Str(s)) => Some(s),
        _ => None,
    }
}

/// `{ a, b as c, type d }` from the `{` at `i`: each name and what it is
/// called on the other side, and the index after the `}`.
fn braces(toks: &[Token], mut i: usize) -> Option<(Vec<(String, String)>, usize)> {
    if !punct(toks.get(i), '{') {
        return None;
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        if punct(toks.get(i), '}') {
            return Some((out, i + 1));
        }
        let mut name = ident(toks.get(i))?;
        if name == "type" && ident(toks.get(i + 1)).is_some_and(|w| w != "as") {
            i += 1;
            name = ident(toks.get(i))?;
        }
        i += 1;
        let other = match ident(toks.get(i)) {
            Some("as") => {
                i += 2;
                ident(toks.get(i - 1))?
            }
            _ => name,
        };
        out.push((name.to_string(), other.to_string()));
        match toks.get(i).map(|t| &t.tok) {
            Some(Tok::Punct(',')) => i += 1,
            Some(Tok::Punct('}')) => {}
            _ => return None,
        }
    }
}

/// `from 'spec'` at `i`.
fn from(toks: &[Token], i: usize) -> Option<String> {
    (ident(toks.get(i)) == Some("from")).then(|| string(toks.get(i + 1)).map(str::to_string)).flatten()
}

/// What a file imports and requires, and the names it takes.
pub fn imports(text: &str) -> Vec<Import> {
    let toks = amd::tokens(text);
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let after_dot = i > 0 && punct(toks.get(i - 1), '.');
        match &t.tok {
            Tok::Ident(w) if w == "import" && !after_dot => {
                if let Some(spec) = string(toks.get(i + 1)) {
                    out.push(Import { spec: spec.into(), names: Vec::new(), line: t.line });
                } else if punct(toks.get(i + 1), '(') {
                    if let Some(spec) = string(toks.get(i + 2)) {
                        out.push(Import { spec: spec.into(), names: Vec::new(), line: t.line });
                    }
                } else if let Some(import) = import_clause(&toks, i + 1, t.line) {
                    out.push(import);
                }
            }
            Tok::Ident(w) if w == "require" && !after_dot && punct(toks.get(i + 1), '(') => {
                let Some(spec) = string(toks.get(i + 2)) else { continue };
                let names = destructured(&toks, i).unwrap_or_default();
                out.push(Import { spec: spec.into(), names, line: t.line });
            }
            _ => {}
        }
    }
    out
}

/// What follows `import` at `i`: `type`, a default binding, `{ ... }` or
/// `* as ns`, then `from 'spec'`.
fn import_clause(toks: &[Token], mut i: usize, line: u32) -> Option<Import> {
    if ident(toks.get(i)) == Some("type") && !punct(toks.get(i + 1), ',') && ident(toks.get(i + 1)) != Some("from") {
        i += 1;
    }
    let mut names = Vec::new();
    if let Some(w) = ident(toks.get(i)).filter(|w| *w != "from") {
        names.push(("default".to_string(), w.to_string()));
        i += 1;
        if punct(toks.get(i), ',') {
            i += 1;
        }
    }
    if punct(toks.get(i), '*') {
        i += 3;
    } else if let Some((more, next)) = braces(toks, i) {
        names.extend(more);
        i = next;
    }
    if ident(toks.get(i)) == Some("require") {
        return None;
    }
    Some(Import { spec: from(toks, i)?, names, line })
}

/// The names of `const { a, b: c } = require(...)`, the `require` at `i`.
fn destructured(toks: &[Token], i: usize) -> Option<Vec<(String, String)>> {
    if !(i >= 2 && punct(toks.get(i - 1), '=') && punct(toks.get(i - 2), '}')) {
        return None;
    }
    let open = (0..i - 2).rev().find(|&j| punct(toks.get(j), '{'))?;
    let mut out = Vec::new();
    let mut j = open + 1;
    while j < i - 2 {
        let name = ident(toks.get(j))?;
        let local = match punct(toks.get(j + 1), ':') {
            true => {
                j += 2;
                ident(toks.get(j))?
            }
            false => name,
        };
        out.push((name.to_string(), local.to_string()));
        j += 1;
        if punct(toks.get(j), ',') {
            j += 1;
        }
    }
    Some(out)
}

/// What a file exports, as it says so.
pub fn exports(text: &str) -> Vec<Export> {
    let toks = amd::tokens(text);
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        if ident(Some(t)) != Some("export") || (i > 0 && punct(toks.get(i - 1), '.')) {
            continue;
        }
        let line = t.line;
        let mut j = i + 1;
        if ident(toks.get(j)) == Some("type") && punct(toks.get(j + 1), '{') {
            j += 1;
        }
        if punct(toks.get(j), '*') {
            if ident(toks.get(j + 1)) == Some("as") {
                if let (Some(name), Some(spec)) = (ident(toks.get(j + 2)), from(&toks, j + 3)) {
                    out.push(Export::AllAs { spec, name: name.into(), line });
                }
            } else if let Some(spec) = from(&toks, j + 1) {
                out.push(Export::All { spec, line });
            }
        } else if let Some((names, next)) = braces(&toks, j) {
            match from(&toks, next) {
                Some(spec) => out.extend(names.into_iter().map(|(imported, name)| Export::From { spec: spec.clone(), imported, name, line })),
                None => out.extend(names.into_iter().map(|(local, name)| Export::Local { name, local, line })),
            }
        } else if ident(toks.get(j)) == Some("default") {
            out.push(Export::Local { name: "default".into(), local: "default".into(), line });
        } else {
            while matches!(ident(toks.get(j)), Some("declare" | "abstract" | "async")) {
                j += 1;
            }
            if !matches!(ident(toks.get(j)), Some("const" | "let" | "var" | "function" | "class" | "interface" | "type" | "enum" | "namespace")) {
                continue;
            }
            j += 1;
            if punct(toks.get(j), '*') {
                j += 1;
            }
            if let Some(name) = ident(toks.get(j)) {
                out.push(Export::Local { name: name.into(), local: name.into(), line });
            }
        }
    }
    out
}

/// Keeps the earliest span for `key`.
fn first<K: Ord>(map: &mut BTreeMap<K, Span>, key: K, span: Span) {
    let e = map.entry(key).or_insert_with(|| span.clone());
    if span < *e {
        *e = span;
    }
}

/// Resolves what the files of a tree export, through their re-exports.
struct Exporter<'a> {
    specs: &'a Specifiers<'a>,
    texts: &'a BTreeMap<String, String>,
}

impl Exporter<'_> {
    /// The source file of the tree `spec` names from `from`, preferring a
    /// file over its declarations.
    fn target(&self, from: &str, spec: &str) -> Option<String> {
        let Resolved::Files(found) = self.specs.resolve(from, spec) else { return None };
        let read: Vec<&String> = found.iter().filter(|f| self.texts.contains_key(*f)).collect();
        read.iter().find(|f| !f.ends_with(".d.ts")).or(read.first()).map(|f| f.to_string())
    }

    /// The file that declares what `from` takes as `imported` from `spec`.
    fn declarer(&self, from: &str, spec: &str, imported: &str, seen: &mut BTreeSet<String>) -> Option<String> {
        let t = self.target(from, spec)?;
        Some(self.exported(&t, seen).remove(imported).map_or(t, |(d, _)| d))
    }

    /// Each name `file` exports, with the file that declares it and the
    /// line of `file` that exports it.
    fn exported(&self, file: &str, seen: &mut BTreeSet<String>) -> BTreeMap<String, (String, u32)> {
        let mut out = BTreeMap::new();
        let Some(text) = self.texts.get(file) else { return out };
        if !seen.insert(file.to_string()) {
            return out;
        }
        let bound: BTreeMap<String, (String, String)> =
            imports(text).into_iter().flat_map(|i| i.names.into_iter().map(move |(imported, local)| (local, (i.spec.clone(), imported)))).collect();
        for e in exports(text) {
            match e {
                Export::Local { name, local, line } => {
                    let d = bound.get(&local).and_then(|(spec, imported)| self.declarer(file, spec, imported, seen));
                    out.entry(name).or_insert((d.unwrap_or_else(|| file.to_string()), line));
                }
                Export::From { spec, imported, name, line } => {
                    let d = self.declarer(file, &spec, &imported, seen);
                    out.entry(name).or_insert((d.unwrap_or_else(|| file.to_string()), line));
                }
                Export::All { spec, line } => {
                    if let Some(t) = self.target(file, &spec) {
                        for (name, (d, _)) in self.exported(&t, seen).into_iter().filter(|(n, _)| n != "default") {
                            out.entry(name).or_insert((d, line));
                        }
                    }
                }
                Export::AllAs { spec, name, line } => {
                    let d = self.target(file, &spec).unwrap_or_else(|| file.to_string());
                    out.entry(name).or_insert((d, line));
                }
            }
        }
        seen.remove(file);
        out
    }
}

/// Fills in `findings.external` and `findings.published` from the text of
/// `files`, which are all of the tree's `all` that were read.
pub(crate) fn read(findings: &mut Findings, root: &Path, all: &[String], files: &[String], texts: &BTreeMap<String, String>) {
    let specs = Specifiers::new(root, all);
    for f in files {
        for import in imports(&texts[f]) {
            if !matches!(specs.resolve(f, &import.spec), Resolved::Outside) {
                continue;
            }
            let Some(package) = package_of(&import.spec) else { continue };
            let span = Span::new(f, Lines::one(import.line));
            first(&mut findings.external, (f.clone(), package.clone(), None), span.clone());
            for (name, _) in import.names {
                first(&mut findings.external, (f.clone(), package.clone(), Some(name)), span.clone());
            }
        }
    }
    let exporter = Exporter { specs: &specs, texts };
    for (name, dir) in &specs.packages {
        let manifest = join(dir, "package.json").unwrap_or_default();
        let private = std::fs::read_to_string(root.join(&manifest))
            .ok()
            .and_then(|t| json::parse(&t).ok())
            .is_some_and(|n| n.get("private").is_some_and(|p| p.value == json::Json::Bool(true)));
        if private {
            continue;
        }
        let entries: Vec<String> = specs.entry(dir).into_iter().filter(|e| texts.contains_key(e)).collect();
        let sources: Vec<&String> = entries.iter().filter(|e| !e.ends_with(".d.ts")).collect();
        for entry in if sources.is_empty() { entries.iter().collect() } else { sources } {
            for (export, (declarer, line)) in exporter.exported(entry, &mut BTreeSet::new()) {
                first(&mut findings.published, (declarer, name.clone(), export), Span::new(entry, Lines::one(line)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(i: &Import) -> Vec<(&str, &str)> {
        i.names.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect()
    }

    #[test]
    fn a_specifier_names_a_package_or_nothing() {
        assert_eq!(package_of("@acme/logger").as_deref(), Some("@acme/logger"));
        assert_eq!(package_of("@acme/logger/middleware").as_deref(), Some("@acme/logger"));
        assert_eq!(package_of("zod/v4").as_deref(), Some("zod"));
        for none in ["./x", "../x", "/abs", "node:fs", "fs", "fs/promises", "N/record", "https://x", "#internal", "@acme", "css!./a"] {
            assert_eq!(package_of(none), None, "{none}");
        }
    }

    #[test]
    fn imports_and_requires_name_what_they_take() {
        let text = "import Default, { a, b as c, type T } from '@acme/x';\n\
                    import type { U } from \"@acme/y\";\n\
                    import * as ns from 'ns';\n\
                    import 'side';\n\
                    import type Only from 'only';\n\
                    const { d, e: f } = require('cjs');\n\
                    const whole = require('whole');\n\
                    const later = await import('lazy');\n\
                    import x = require('ts-cjs');\n\
                    console.log(import.meta.url);\n";
        let got = imports(text);
        let specs: Vec<(&str, u32)> = got.iter().map(|i| (i.spec.as_str(), i.line)).collect();
        assert_eq!(specs, [("@acme/x", 0), ("@acme/y", 1), ("ns", 2), ("side", 3), ("only", 4), ("cjs", 5), ("whole", 6), ("lazy", 7), ("ts-cjs", 8)]);
        assert_eq!(names(&got[0]), [("default", "Default"), ("a", "a"), ("b", "c"), ("T", "T")]);
        assert_eq!(names(&got[1]), [("U", "U")]);
        assert!(got[2].names.is_empty() && got[3].names.is_empty(), "a namespace and a side effect take the package whole");
        assert_eq!(names(&got[4]), [("default", "Only")]);
        assert_eq!(names(&got[5]), [("d", "d"), ("e", "f")]);
        assert!(got[6].names.is_empty() && got[8].names.is_empty());
    }

    #[test]
    fn exports_say_what_and_from_where() {
        let text = "export * from './logger';\n\
                    export * as alerts from './alerter';\n\
                    export { requestLogger as middleware, type Options } from './middleware';\n\
                    export type { Level } from './types';\n\
                    export const VERSION = '1';\n\
                    export async function start() {}\n\
                    export default class App {}\n\
                    export declare abstract class Base {}\n\
                    export { helper as util };\n\
                    module.exports = {};\n";
        let l = |name: &str, local: &str, line| Export::Local { name: name.into(), local: local.into(), line };
        let f = |spec: &str, imported: &str, name: &str, line| Export::From { spec: spec.into(), imported: imported.into(), name: name.into(), line };
        assert_eq!(
            exports(text),
            [
                Export::All { spec: "./logger".into(), line: 0 },
                Export::AllAs { spec: "./alerter".into(), name: "alerts".into(), line: 1 },
                f("./middleware", "requestLogger", "middleware", 2),
                f("./middleware", "Options", "Options", 2),
                f("./types", "Level", "Level", 3),
                l("VERSION", "VERSION", 4),
                l("start", "start", 5),
                l("default", "default", 6),
                l("Base", "Base", 7),
                l("util", "helper", 8),
            ]
        );
    }
}
