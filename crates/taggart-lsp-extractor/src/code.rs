//! Code, read through a language server: modules, their declarations, who
//! uses them, and who implements what.
//!
//! For each file the server is asked:
//!
//! - `textDocument/documentSymbol`, for its declarations (which ones count
//!   is the language's call: [`crate::typescript`], [`crate::rust`],
//!   [`crate::csharp`]);
//! - `textDocument/references` for each of them, to find the files that use
//!   it. A declaration is exported when the language marks it so, or when
//!   another file uses it;
//! - `textDocument/implementation` for each interface, to find the classes
//!   that implement it.
//!
//! It reports, in dialect/code:
//!
//! - `mod:<file> IS Module` for each file;
//! - `class:<file>#<Name> IS Class` and `interface:<file>#<Name> IS Interface`;
//! - for each exported declaration, `cap:<file>#<Name> IS Capability`, which
//!   its module `PROVIDES` and each module that uses it `REQUIRES`;
//! - `class:... IMPLEMENTS interface:...`;
//! - and for JavaScript, what AMD modules define and require ([`crate::amd`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::lsp::Client;
use crate::{amd, csharp, path_of, rust, typescript, uri, Claims, Language, Lines, Names, Span, REQUEST_TIMEOUT};

/// How long a server may take to load a tree before it is asked anything.
pub const SETTLE_BOUND: Duration = Duration::from_secs(300);

/// LSP `SymbolKind`s the extractors distinguish.
pub const NAMESPACE: u64 = 3;
pub const CLASS: u64 = 5;
pub const ENUM: u64 = 10;
pub const INTERFACE: u64 = 11;
pub const STRUCT: u64 = 23;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Class,
    Interface,
    Other,
}

/// A declaration in a file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Decl {
    /// The file it is in, its path in the tree.
    pub module: String,
    pub name: String,
    pub kind: Kind,
    pub exported: bool,
    /// The lines it spans.
    pub lines: Lines,
}

impl Decl {
    fn node(&self, names: &Names) -> Option<String> {
        match self.kind {
            Kind::Class => Some(names.decl("class", &self.module, &self.name)),
            Kind::Interface => Some(names.decl("interface", &self.module, &self.name)),
            Kind::Other => None,
        }
    }

    fn capability(&self, names: &Names) -> String {
        names.decl("cap", &self.module, &self.name)
    }

    fn span(&self) -> Span {
        Span::new(&self.module, self.lines)
    }
}

/// A declaration and where the server put it: its name (`at`) and its
/// whole range.
#[derive(Clone, Debug)]
pub struct Symbol {
    pub decl: Decl,
    pub at: (u64, u64),
    pub start: (u64, u64),
}

/// What the server, and for JavaScript the AMD scan, reported about a tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Findings {
    /// Each file, with its last line.
    pub modules: BTreeMap<String, u32>,
    pub decls: BTreeSet<Decl>,
    /// A file that uses a declaration of another file, and its first use.
    pub uses: BTreeMap<(String, Decl), Span>,
    /// A class, an interface it implements, and where.
    pub implements: BTreeMap<(Decl, Decl), Span>,
    pub amd: amd::Found,
    /// The compilation each file was read in, where the language has
    /// several ([`crate::csharp`]).
    pub projects: BTreeMap<String, String>,
}

impl Findings {
    /// The findings as claims, with their spans.
    pub fn claims(&self, names: &Names) -> Claims {
        let mut c = Claims::default();
        for (m, last) in &self.modules {
            c.add(format!("{} IS Module", names.module(m)), Some(Span::new(m, Lines::new(0, *last))));
        }
        for d in &self.decls {
            match (d.node(names), d.kind) {
                (Some(n), Kind::Class) => c.add(format!("{n} IS Class"), Some(d.span())),
                (Some(n), Kind::Interface) => c.add(format!("{n} IS Interface"), Some(d.span())),
                _ => {}
            }
        }
        for d in self.decls.iter().filter(|d| d.exported) {
            c.add(format!("{} IS Capability", d.capability(names)), Some(d.span()));
            c.add(format!("{} PROVIDES {}", names.module(&d.module), d.capability(names)), Some(d.span()));
        }
        for ((m, d), span) in &self.uses {
            c.add(format!("{} REQUIRES {}", names.module(m), d.capability(names)), Some(span.clone()));
        }
        for ((class, interface), span) in &self.implements {
            if let (Some(k), Some(i)) = (class.node(names), interface.node(names)) {
                c.add(format!("{k} IMPLEMENTS {i}"), Some(span.clone()));
            }
        }
        self.amd.claims(names, &mut c);
        for (file, project) in &self.projects {
            c.file_context(file, format!("@project:{}", crate::id_part(project)));
        }
        c
    }
}

/// What a language adds to the scratch tree before the server starts, and
/// how the server is told about it.
#[derive(Clone, Debug, Default)]
pub struct Setup {
    /// `initializationOptions`.
    pub options: Value,
    /// What `workspace/configuration` is answered with, by section.
    pub settings: Value,
    /// Arguments added to the server's command.
    pub args: Vec<String>,
    /// Whether to wait for the server to load the tree ([`Client::settle`]).
    pub settle: bool,
    /// The compilation each file is read in.
    pub projects: BTreeMap<String, String>,
}

fn setup(language: Language, root: &Path, files: &[String]) -> Result<Setup, String> {
    match language {
        Language::Rust => rust::setup(root, files),
        Language::CSharp => csharp::setup(root, files),
        _ => Ok(Setup::default()),
    }
}

/// The declarations the server listed for one file.
fn symbols(language: Language, listed: &Value, module: &str, lines: &[&str]) -> Vec<Symbol> {
    let top = listed.as_array().into_iter().flatten();
    match language {
        Language::Rust => top.filter_map(|s| rust::symbol(s, module, lines)).collect(),
        Language::CSharp => top.flat_map(|s| csharp::symbols(s, module, lines)).collect(),
        _ => top.filter_map(|s| typescript::symbol(s, module, lines)).collect(),
    }
}

/// Runs `language`'s server over the tree at `root`, reading `files`.
pub fn analyse(root: &Path, files: &[String], language: Language, server: &[String]) -> Result<Findings, String> {
    let setup = setup(language, root, files)?;
    let mut command = server.to_vec();
    command.extend(setup.args.iter().cloned());
    let mut client = Client::start(&command, root, REQUEST_TIMEOUT).map_err(|e| match language {
        Language::CSharp => format!("{e}: extractor:lsp-csharp runs csharp-ls on the host's .NET SDK, so `dotnet` (10 or later) must be on PATH"),
        _ => e,
    })?;
    client.set_settings(setup.settings.clone());
    let root_uri = uri(root);
    client.request(
        "initialize",
        Some(json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": "tree" }],
            "initializationOptions": setup.options,
            "capabilities": {
                "textDocument": { "documentSymbol": { "hierarchicalDocumentSymbolSupport": true } },
                "window": { "workDoneProgress": true },
                "experimental": { "serverStatusNotification": true },
            },
        })),
    )?;
    client.notify("initialized", Some(json!({})))?;

    let mut texts = BTreeMap::new();
    for f in files {
        let text = std::fs::read_to_string(root.join(f)).map_err(|e| format!("{f}: {e}"))?;
        client.notify(
            "textDocument/didOpen",
            Some(json!({ "textDocument": { "uri": uri(&root.join(f)), "languageId": language.language_id(f), "version": 1, "text": text } })),
        )?;
        texts.insert(f.clone(), text);
    }
    if setup.settle {
        client.settle(SETTLE_BOUND)?;
    }

    let mut findings = Findings { projects: setup.projects.clone(), ..Findings::default() };
    let mut symbols_of: BTreeMap<String, Vec<Symbol>> = BTreeMap::new();
    let docs = files.iter().map(|f| Some(json!({ "textDocument": { "uri": uri(&root.join(f)) } }))).collect();
    for (f, listed) in files.iter().zip(client.requests("textDocument/documentSymbol", docs)?) {
        let lines: Vec<&str> = texts[f].lines().collect();
        findings.modules.insert(f.clone(), lines.len().saturating_sub(1) as u32);
        symbols_of.insert(f.clone(), symbols(language, &listed, f, &lines));
    }

    // A `Location`, or a `LocationLink`: its file, start, and lines.
    let locate = |loc: &Value| -> Option<(String, (u64, u64), Lines)> {
        let uri = loc.get("uri").or_else(|| loc.get("targetUri"))?.as_str()?;
        let range = loc.get("range").or_else(|| loc.get("targetSelectionRange"))?;
        let start = position(range.get("start")?)?;
        let end = range.get("end").and_then(position).unwrap_or(start);
        Some((path_of(uri, root, files)?, start, Lines::new(start.0 as u32, end.0 as u32)))
    };
    let at = |f: &str, p: (u64, u64)| json!({ "textDocument": { "uri": uri(&root.join(f)) }, "position": { "line": p.0, "character": p.1 } });

    // Every declaration's users. One used from another file is exported,
    // however the language says so or not.
    let batch = symbols_of
        .iter()
        .flat_map(|(f, syms)| syms.iter().map(move |s| (f, s)))
        .map(|(f, s)| {
            let mut params = at(f, s.at);
            params["context"] = json!({ "includeDeclaration": false });
            Some(params)
        })
        .collect();
    let refs = client.requests("textDocument/references", batch)?;
    // A CommonJS export (`module.exports = { name }`) is where tsc links a
    // `require` binding to, so the users of a declaration it exports are
    // found from there.
    let mut exports: Vec<(usize, String, (u64, u64))> = Vec::new();
    let mut found: Vec<Vec<(String, Lines)>> = Vec::new();
    for (i, (s, listed)) in symbols_of.values().flatten().zip(&refs).enumerate() {
        let mut uses = Vec::new();
        for (path, start, lines) in listed.as_array().into_iter().flatten().filter_map(locate) {
            if path != s.decl.module {
                uses.push((path, lines));
            } else if language == Language::TypeScript && typescript::exports(texts[&path].lines().nth(start.0 as usize).unwrap_or("")) {
                exports.push((i, path, start));
            }
        }
        found.push(uses);
    }
    if !exports.is_empty() {
        let batch = exports
            .iter()
            .map(|(_, f, p)| {
                let mut params = at(f, *p);
                params["context"] = json!({ "includeDeclaration": false });
                Some(params)
            })
            .collect();
        for ((i, module, _), listed) in exports.iter().zip(client.requests("textDocument/references", batch)?) {
            found[*i].extend(listed.as_array().into_iter().flatten().filter_map(locate).filter(|(p, _, _)| p != module).map(|(p, _, l)| (p, l)));
        }
    }
    for (s, uses) in symbols_of.values_mut().flatten().zip(found) {
        let mut outside: BTreeMap<String, Span> = BTreeMap::new();
        for (path, lines) in uses {
            let span = Span::new(&path, Lines::one(lines.first));
            let e = outside.entry(path).or_insert_with(|| span.clone());
            if span < *e {
                *e = span;
            }
        }
        s.decl.exported |= !outside.is_empty();
        findings.decls.insert(s.decl.clone());
        for (user, span) in outside {
            findings.uses.insert((user, s.decl.clone()), span);
        }
    }

    let class_at = |path: &str, p: (u64, u64)| -> Option<Decl> {
        symbols_of.get(path).into_iter().flatten().find(|c| c.decl.kind == Kind::Class && (c.at == p || c.start == p)).map(|c| c.decl.clone())
    };
    let interfaces: Vec<(String, Symbol)> = symbols_of
        .iter()
        .flat_map(|(f, syms)| syms.iter().map(move |s| (f.clone(), s.clone())))
        .filter(|(_, s)| s.decl.kind == Kind::Interface)
        .collect();
    let found = client.requests("textDocument/implementation", interfaces.iter().map(|(f, s)| Some(at(f, s.at))).collect())?;
    // Implementations that are not a class's name (a Rust `impl` block) are
    // followed to the declaration of the type they implement for.
    let mut follow: Vec<(Decl, String, (u64, u64), Lines)> = Vec::new();
    for ((_, interface), found) in interfaces.iter().zip(found) {
        let locations = match found {
            Value::Array(a) => a,
            Value::Null => Vec::new(),
            one => vec![one],
        };
        for (path, start, lines) in locations.iter().filter_map(locate) {
            if let Some(class) = class_at(&path, start) {
                let span = class.span();
                findings.implements.insert((class, interface.decl.clone()), span);
            } else if language == Language::Rust {
                let text: Vec<&str> = texts[&path].lines().collect();
                if let Some(target) = rust::impl_target(&text, start) {
                    follow.push((interface.decl.clone(), path, target, lines));
                }
            }
        }
    }
    if !follow.is_empty() {
        let defs = client.requests("textDocument/definition", follow.iter().map(|(_, f, p, _)| Some(at(f, *p))).collect())?;
        for ((interface, path, _, lines), def) in follow.into_iter().zip(defs) {
            let targets = match def {
                Value::Array(a) => a,
                Value::Null => Vec::new(),
                one => vec![one],
            };
            if let Some(class) = targets.iter().filter_map(locate).find_map(|(p, start, _)| class_at(&p, start)) {
                findings.implements.insert((class, interface), Span::new(&path, lines));
            }
        }
    }
    client.shutdown();

    if language == Language::TypeScript {
        findings.amd = amd::scan(root, files, &texts)?;
    }
    Ok(findings)
}

/// The text between two positions. Characters stand in for UTF-16 units,
/// which differ only outside the Basic Multilingual Plane.
pub fn text(lines: &[&str], from: (u64, u64), to: (u64, u64)) -> String {
    let mut out = String::new();
    for l in from.0..=to.0 {
        let chars: Vec<char> = lines.get(l as usize).copied().unwrap_or("").chars().collect();
        let a = if l == from.0 { (from.1 as usize).min(chars.len()) } else { 0 };
        let b = if l == to.0 { (to.1 as usize).min(chars.len()) } else { chars.len() };
        out.extend(chars.get(a..b.max(a)).unwrap_or(&[]));
        if l != to.0 {
            out.push('\n');
        }
    }
    out
}

pub fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$' || c == '*')).filter(|w| !w.is_empty())
}

pub fn position(p: &Value) -> Option<(u64, u64)> {
    Some((p.get("line")?.as_u64()?, p.get("character")?.as_u64()?))
}

/// A listed symbol's name, kind, whole range and name position.
pub struct Listed<'a> {
    pub name: &'a str,
    pub kind: u64,
    pub start: (u64, u64),
    pub end: (u64, u64),
    pub at: (u64, u64),
}

pub fn listed(s: &Value) -> Option<Listed<'_>> {
    Some(Listed {
        name: s.get("name")?.as_str()?,
        kind: s.get("kind")?.as_u64()?,
        start: position(s.pointer("/range/start")?)?,
        end: position(s.pointer("/range/end")?)?,
        at: position(s.pointer("/selectionRange/start")?)?,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn decl(module: &str, name: &str, kind: Kind, exported: bool, lines: (u32, u32)) -> Decl {
        Decl { module: module.into(), name: name.into(), kind, exported, lines: Lines::new(lines.0, lines.1) }
    }

    pub fn listed(name: &str, kind: u64, range: [u64; 4], at: [u64; 2]) -> Value {
        let pos = |l: u64, c: u64| json!({ "line": l, "character": c });
        json!({
            "name": name,
            "kind": kind,
            "range": { "start": pos(range[0], range[1]), "end": pos(range[2], range[3]) },
            "selectionRange": { "start": pos(at[0], at[1]), "end": pos(at[0], at[1] + name.len() as u64) },
        })
    }

    #[test]
    fn findings_become_dialect_code_claims_with_spans() {
        let ledger = decl("src/ledger.ts", "Ledger", Kind::Interface, true, (0, 3));
        let memory = decl("src/ledger.ts", "MemoryLedger", Kind::Class, false, (5, 9));
        let f = Findings {
            modules: [("src/ledger.ts".to_string(), 9), ("src/checkout.ts".to_string(), 4)].into(),
            decls: [ledger.clone(), memory.clone()].into(),
            uses: [(("src/checkout.ts".to_string(), ledger.clone()), Span::new("src/checkout.ts", Lines::one(0)))].into(),
            implements: [((memory.clone(), ledger), memory.span())].into(),
            ..Findings::default()
        };
        let revs: crate::Revs = [
            ("src/ledger.ts".to_string(), ("mod:t/src/ledger.ts".to_string(), "f1".to_string())),
            ("src/checkout.ts".to_string(), ("mod:t/src/checkout.ts".to_string(), "f2".to_string())),
        ]
        .into();
        assert_eq!(
            f.claims(&Names::new("t", Language::TypeScript)).render(&revs),
            "mod:t/src/checkout.ts IS Module @src:mod:t/src/checkout.ts@f2#L1-L5
mod:t/src/ledger.ts IS Module @src:mod:t/src/ledger.ts@f1#L1-L10
interface:t/src/ledger.ts#Ledger IS Interface @src:mod:t/src/ledger.ts@f1#L1-L4
class:t/src/ledger.ts#MemoryLedger IS Class @src:mod:t/src/ledger.ts@f1#L6-L10
cap:t/src/ledger.ts#Ledger IS Capability @src:mod:t/src/ledger.ts@f1#L1-L4
mod:t/src/ledger.ts PROVIDES cap:t/src/ledger.ts#Ledger @src:mod:t/src/ledger.ts@f1#L1-L4
mod:t/src/checkout.ts REQUIRES cap:t/src/ledger.ts#Ledger @src:mod:t/src/checkout.ts@f2#L1-L1
class:t/src/ledger.ts#MemoryLedger IMPLEMENTS interface:t/src/ledger.ts#Ledger @src:mod:t/src/ledger.ts@f1#L6-L10"
        );
    }
}
