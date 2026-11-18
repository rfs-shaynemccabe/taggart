//! Code, read through a language server: modules, their declarations, who
//! uses them, and who implements what.
//!
//! A JavaScript and TypeScript tree is read in programs ([`program`]); a
//! tree of another language is opened file by file. For each file the
//! server is asked:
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
//! - for a global that several scripts of a page declare ([`program`]),
//!   `cap:<tree>/window#<Name> IS Capability`, which each declaration's
//!   capability `IMPLEMENTS` and each module that uses the global
//!   `REQUIRES`;
//! - and for JavaScript, what AMD modules define and require ([`crate::amd`]),
//!   the methods called through a dispatching RESTlet ([`crate::rpc`]), and
//!   the SDF records code names by id ([`crate::sdf`]).
//!
//! A class's members (`cap:<file>#<Class>.<member>`) are offered when the
//! class is.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::lsp::Client;
use crate::program::{self, Layout};

/// Where a page's globals are declared: the browser's global object.
pub const WINDOW: &str = "window";
use crate::{amd, csharp, packages, rpc, rust, sdf, typescript, uri, Claims, Language, Lines, Names, Span, REQUEST_TIMEOUT};

/// How long a server may take to load a tree before it is asked anything.
pub const SETTLE_BOUND: Duration = Duration::from_secs(300);

/// LSP `SymbolKind`s the extractors distinguish.
pub const NAMESPACE: u64 = 3;
pub const CLASS: u64 = 5;
pub const METHOD: u64 = 6;
pub const PROPERTY: u64 = 7;
pub const ENUM: u64 = 10;
pub const INTERFACE: u64 = 11;
pub const FUNCTION: u64 = 12;
pub const VARIABLE: u64 = 13;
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
    /// Each global several scripts of a page declare, by name, with the
    /// declarations that implement it.
    pub globals: BTreeMap<String, BTreeSet<Decl>>,
    /// A file that uses such a global, by name, and its first use.
    pub global_uses: BTreeMap<(String, String), Span>,
    pub amd: amd::Found,
    /// The compilation each file was read in, where the language has
    /// several ([`crate::csharp`]).
    pub projects: BTreeMap<String, String>,
    /// An SDF project's object records.
    pub records: Vec<sdf::Record>,
    /// A file that names a record, the record's path, and the first literal.
    pub named: BTreeMap<(String, String), Span>,
    /// Each declaration the language marks exported (`export`, `pub`), by
    /// its file and name, whoever uses it.
    pub marked: BTreeSet<(String, String)>,
    /// A file, a package outside the tree it imports, the name it takes
    /// (none for the package whole), and the first import
    /// ([`crate::packages`]).
    pub external: BTreeMap<(String, String, Option<String>), Span>,
    /// A file that declares what a package of the tree exports, the
    /// package, the exported name, and the entry's export.
    pub published: BTreeMap<(String, String, String), Span>,
}

impl Findings {
    fn is_marked(&self, d: &Decl) -> bool {
        self.marked.contains(&(d.module.clone(), d.name.clone()))
    }

    /// Exports the declarations named by file and name.
    pub(crate) fn export(&mut self, keys: &BTreeSet<(String, String)>) {
        if keys.is_empty() {
            return;
        }
        let fix = |d: &Decl| Decl { exported: d.exported || keys.contains(&(d.module.clone(), d.name.clone())), ..d.clone() };
        self.decls = self.decls.iter().map(fix).collect();
        self.uses = std::mem::take(&mut self.uses).into_iter().map(|((u, d), s)| ((u, fix(&d)), s)).collect();
        self.implements = std::mem::take(&mut self.implements).into_iter().map(|((c, i), s)| ((fix(&c), fix(&i)), s)).collect();
        self.globals = std::mem::take(&mut self.globals).into_iter().map(|(n, ds)| (n, ds.iter().map(fix).collect())).collect();
    }

    /// A segment's first pass ([`crate::segment`]): what the files it owns
    /// are and declare, and what they export as the language marks it.
    /// Nothing here rests on another file.
    pub fn declared(&self, names: &Names, owned: &BTreeSet<String>) -> Claims {
        let mut c = Claims::default();
        for (m, last) in self.modules.iter().filter(|(m, _)| owned.contains(*m)) {
            c.add(format!("{} IS Module", names.module(m)), Some(Span::new(m, Lines::new(0, *last))));
        }
        let decls: Vec<&Decl> = self.decls.iter().filter(|d| owned.contains(&d.module)).collect();
        for d in &decls {
            match (d.node(names), d.kind) {
                (Some(n), Kind::Class) => c.add(format!("{n} IS Class"), Some(d.span())),
                (Some(n), Kind::Interface) => c.add(format!("{n} IS Interface"), Some(d.span())),
                _ => {}
            }
        }
        for d in decls.iter().filter(|d| self.is_marked(d)) {
            c.add(format!("{} IS Capability", d.capability(names)), Some(d.span()));
            c.add(format!("{} PROVIDES {}", names.module(&d.module), d.capability(names)), Some(d.span()));
        }
        for (m, lines) in self.amd.defines.iter().filter(|(m, _)| owned.contains(*m)) {
            let cap = names.decl("cap", m, "default");
            c.add(format!("{cap} IS Capability"), Some(Span::new(m, *lines)));
            c.add(format!("{} PROVIDES {cap}", names.module(m)), Some(Span::new(m, *lines)));
        }
        let records: Vec<sdf::Record> = self.records.iter().filter(|r| owned.contains(&r.path)).cloned().collect();
        sdf::claims(&records, &BTreeMap::new(), &BTreeMap::new(), names, &mut c);
        c
    }

    /// A segment's second pass: what the files it owns use and implement,
    /// and the capabilities that are offered because they use them (or,
    /// for a page's global, declare it), which their first pass could not
    /// know. The findings are of the owned files and what they read.
    pub fn linked(&self, names: &Names, owned: &BTreeSet<String>) -> Claims {
        let mut c = Claims::default();
        let key = |d: &Decl| (d.module.clone(), d.name.clone());
        let mut offered: BTreeSet<(String, String)> = self.uses.keys().filter(|(u, _)| owned.contains(u)).map(|(_, d)| key(d)).collect();
        offered.extend(self.globals.values().flatten().filter(|d| owned.contains(&d.module)).map(key));
        let classes = offered.clone();
        offered.extend(
            self.decls
                .iter()
                .filter(|d| d.exported && d.name.split_once('.').is_some_and(|(class, _)| classes.contains(&(d.module.clone(), class.to_string()))))
                .map(key),
        );
        for d in self.decls.iter().filter(|d| offered.contains(&key(d)) && !self.is_marked(d)) {
            c.add(format!("{} IS Capability", d.capability(names)), Some(d.span()));
            c.add(format!("{} PROVIDES {}", names.module(&d.module), d.capability(names)), Some(d.span()));
        }
        for ((m, d), span) in self.uses.iter().filter(|((m, _), _)| owned.contains(m)) {
            c.add(format!("{} REQUIRES {}", names.module(m), d.capability(names)), Some(span.clone()));
        }
        for ((class, interface), span) in self.implements.iter().filter(|(_, s)| owned.contains(&s.file)) {
            if let (Some(k), Some(i)) = (class.node(names), interface.node(names)) {
                c.add(format!("{k} IMPLEMENTS {i}"), Some(span.clone()));
            }
        }
        for (name, decls) in &self.globals {
            let declaring: Vec<&Decl> = decls.iter().filter(|d| owned.contains(&d.module)).collect();
            if declaring.is_empty() && !self.global_uses.keys().any(|(u, n)| n == name && owned.contains(u)) {
                continue;
            }
            let global = names.decl("cap", WINDOW, name);
            c.add(format!("{global} IS Capability"), None);
            for d in declaring {
                c.add(format!("{} IMPLEMENTS {global}", d.capability(names)), Some(d.span()));
            }
        }
        for ((m, name), span) in self.global_uses.iter().filter(|((m, _), _)| owned.contains(m)) {
            c.add(format!("{} REQUIRES {}", names.module(m), names.decl("cap", WINDOW, name)), Some(span.clone()));
        }
        let deps = amd::Found { defines: self.amd.defines.clone(), deps: self.amd.deps.iter().filter(|((m, _), _)| owned.contains(m)).map(|(k, s)| (k.clone(), s.clone())).collect() };
        for ((m, target), span) in &deps.deps {
            let needed = match target {
                amd::Target::Module(b) => {
                    let cap = names.decl("cap", b, "default");
                    if !deps.defines.contains_key(b) {
                        c.add(format!("{cap} IS Capability"), Some(span.clone()));
                    }
                    cap
                }
                amd::Target::Package(p) => {
                    c.add(format!("{p} IS Package"), Some(span.clone()));
                    p.clone()
                }
            };
            c.add(format!("{} REQUIRES {needed}", names.module(m)), Some(span.clone()));
        }
        for r in self.records.iter().filter(|r| owned.contains(&r.path)) {
            let doc = names.document(&r.path);
            for (script, line) in r.scripts.iter().filter(|(s, _)| self.amd.defines.contains_key(s)) {
                c.add(format!("{doc} REQUIRES {}", names.decl("cap", script, "default")), Some(Span::new(&r.path, Lines::one(*line))));
            }
        }
        let by_path: BTreeMap<&str, &sdf::Record> = self.records.iter().map(|r| (r.path.as_str(), r)).collect();
        for ((user, record), span) in self.named.iter().filter(|((u, _), _)| owned.contains(u)) {
            if let Some(r) = by_path.get(record.as_str()) {
                c.add(format!("{} REQUIRES {}", names.module(user), names.decl("cap", &r.path, &r.id.0)), Some(span.clone()));
            }
        }
        self.packages(names, |f| owned.contains(f), &mut c);
        c
    }

    /// What files take from packages outside the tree and what the tree's
    /// packages offer, for files and entries `keep` accepts.
    fn packages(&self, names: &Names, keep: impl Fn(&str) -> bool, c: &mut Claims) {
        let package = |p: &str| format!("pkg:npm/{}", crate::package_part(p));
        for ((m, p, name), span) in self.external.iter().filter(|((m, _, _), _)| keep(m)) {
            let needed = match name {
                None => {
                    c.add(format!("{} IS Package", package(p)), Some(span.clone()));
                    package(p)
                }
                Some(n) => {
                    let cap = format!("cap:{}#{}", package(p), crate::id_part(n));
                    c.add(format!("{cap} IS Capability"), Some(span.clone()));
                    cap
                }
            };
            c.add(format!("{} REQUIRES {needed}", names.module(m)), Some(span.clone()));
        }
        for ((m, p, name), span) in self.published.iter().filter(|(_, s)| keep(&s.file)) {
            let cap = format!("cap:{}#{}", package(p), crate::id_part(name));
            c.add(format!("{cap} IS Capability"), Some(span.clone()));
            c.add(format!("{} PROVIDES {cap}", names.module(m)), Some(span.clone()));
        }
    }

    /// Offers each member whose class is offered.
    fn offer_members(&mut self) {
        let offered: BTreeSet<(String, String)> = self.decls.iter().filter(|d| d.exported).map(|d| (d.module.clone(), d.name.clone())).collect();
        self.decls = std::mem::take(&mut self.decls)
            .into_iter()
            .map(|mut d| {
                if let Some((class, _)) = d.name.split_once('.') {
                    d.exported |= offered.contains(&(d.module.clone(), class.to_string()));
                }
                d
            })
            .collect();
    }

    /// The findings of the files `layout` reads as findings of the tree's: a
    /// declaration read in several programs is exported if it is in any.
    fn in_tree(self, layout: &Layout) -> Findings {
        let key = |d: &Decl| (layout.tree(&d.module).to_string(), d.name.clone(), d.kind, d.lines);
        let mut exported: BTreeMap<(String, String, Kind, Lines), bool> = BTreeMap::new();
        for d in &self.decls {
            *exported.entry(key(d)).or_default() |= d.exported;
        }
        let decl = |d: &Decl| {
            let k = key(d);
            Decl { exported: exported[&k], module: k.0, ..d.clone() }
        };
        let span = |s: &Span| Span::new(layout.tree(&s.file), s.lines);
        let mut uses: BTreeMap<(String, Decl), Span> = BTreeMap::new();
        for ((user, d), s) in &self.uses {
            let s = span(s);
            let e = uses.entry((layout.tree(user).to_string(), decl(d))).or_insert_with(|| s.clone());
            if s < *e {
                *e = s;
            }
        }
        let mut global_uses: BTreeMap<(String, String), Span> = BTreeMap::new();
        for ((user, name), s) in &self.global_uses {
            let s = span(s);
            let e = global_uses.entry((layout.tree(user).to_string(), name.clone())).or_insert_with(|| s.clone());
            if s < *e {
                *e = s;
            }
        }
        Findings {
            decls: self.decls.iter().map(decl).collect(),
            uses,
            implements: self.implements.iter().map(|((c, i), s)| ((decl(c), decl(i)), span(s))).collect(),
            globals: self.globals.iter().map(|(n, ds)| (n.clone(), ds.iter().map(decl).collect())).collect(),
            global_uses,
            ..self
        }
    }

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
        for (name, decls) in &self.globals {
            let global = names.decl("cap", WINDOW, name);
            c.add(format!("{global} IS Capability"), None);
            for d in decls {
                c.add(format!("{} IMPLEMENTS {global}", d.capability(names)), Some(d.span()));
            }
        }
        for ((m, name), span) in &self.global_uses {
            c.add(format!("{} REQUIRES {}", names.module(m), names.decl("cap", WINDOW, name)), Some(span.clone()));
        }
        self.amd.claims(names, &mut c);
        sdf::claims(&self.records, &self.named, &self.amd.defines, names, &mut c);
        for (file, project) in &self.projects {
            c.file_context(file, format!("@project:{}", crate::id_part(project)));
        }
        self.packages(names, |_| true, &mut c);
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
    /// Files that several compilations include while the server reads each
    /// in one of them, with the folder their other users are in
    /// ([`rust::shared`]).
    pub shared: BTreeMap<String, String>,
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
        _ => {
            let decls: Vec<Symbol> = top.filter_map(|s| typescript::symbol(s, module, lines)).collect();
            let members = typescript::members(listed, module, lines, &decls);
            decls.into_iter().chain(members).collect()
        }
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
        let bytes = std::fs::read(root.join(f)).map_err(|e| format!("{f}: {e}"))?;
        texts.insert(f.clone(), String::from_utf8(bytes).unwrap_or_else(|e| e.into_bytes().iter().map(|&b| b as char).collect()));
    }
    let mut project = sdf::Project::default();
    let mut pages = BTreeMap::new();
    let layout = if language == Language::TypeScript {
        project = sdf::Project::read(root)?;
        let (programs, configs) = program::programs(root, &crate::all_files(root)?, files, &texts, &project)?;
        pages = configs;
        taggart_source_sdk::progress(format!("reading {} files in {} programs", files.len(), programs.len()));
        Layout::new(root, &programs)?
    } else {
        for f in files {
            client.notify(
                "textDocument/didOpen",
                Some(json!({ "textDocument": { "uri": uri(&root.join(f)), "languageId": language.language_id(f), "version": 1, "text": texts[f] } })),
            )?;
        }
        Layout::in_place(files)
    };
    let keys = layout.keys();
    let text = |key: &str| texts[layout.tree(key)].as_str();
    if setup.settle {
        client.settle(SETTLE_BOUND)?;
    }

    let mut findings = Findings { projects: setup.projects.clone(), ..Findings::default() };
    let mut symbols_of: BTreeMap<String, Vec<Symbol>> = BTreeMap::new();
    let mut listings: BTreeMap<String, Value> = BTreeMap::new();
    let docs = keys.iter().map(|f| Some(json!({ "textDocument": { "uri": uri(&root.join(f)) } }))).collect();
    for (f, listed) in keys.iter().zip(client.requests("textDocument/documentSymbol", docs)?) {
        let lines: Vec<&str> = text(f).lines().collect();
        findings.modules.insert(layout.tree(f).to_string(), lines.len().saturating_sub(1) as u32);
        symbols_of.insert(f.clone(), symbols(language, &listed, f, &lines));
        if language == Language::TypeScript {
            listings.insert(f.clone(), listed);
        }
    }

    // A `Location`, or a `LocationLink`: its file, start, and lines.
    let locate = |loc: &Value| -> Option<(String, (u64, u64), Lines)> {
        let uri = loc.get("uri").or_else(|| loc.get("targetUri"))?.as_str()?;
        let range = loc.get("range").or_else(|| loc.get("targetSelectionRange"))?;
        let start = position(range.get("start")?)?;
        let end = range.get("end").and_then(position).unwrap_or(start);
        Some((layout.key(uri, root)?, start, Lines::new(start.0 as u32, end.0 as u32)))
    };
    let at = |f: &str, p: (u64, u64)| json!({ "textDocument": { "uri": uri(&root.join(f)) }, "position": { "line": p.0, "character": p.1 } });

    // tsc lists `String` in `String.prototype.pad = ...`, and the keys of an
    // object a library type gives meaning (a property descriptor's `value`),
    // as symbols of the file; they are defined only outside the tree. A
    // member ([`typescript::members`]) is its class's, which tsc may not
    // give a definition (`Order.prototype.save = function`).
    let mut own: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut scripts: BTreeSet<&String> = BTreeSet::new();
    if language == Language::TypeScript {
        let batch = symbols_of.iter().flat_map(|(f, syms)| syms.iter().map(move |s| Some(at(f, s.at)))).collect();
        let mut defs = client.requests("textDocument/definition", batch)?.into_iter();
        for (f, syms) in &mut symbols_of {
            syms.retain(|s| {
                let targets = match defs.next() {
                    Some(Value::Array(a)) => a,
                    Some(Value::Null) | None => Vec::new(),
                    Some(one) => vec![one],
                };
                s.decl.name.contains('.') || targets.iter().filter_map(locate).any(|(path, _, _)| path == *f)
            });
            own.insert(f.clone(), typescript::own_names(&listings[f], syms));
        }
        scripts = files.iter().filter(|f| f.ends_with(".js") && amd::parse(&texts[*f]).define.is_none()).collect();
    }
    let marked: BTreeSet<(String, String)> =
        symbols_of.iter().flat_map(|(f, syms)| syms.iter().filter(|s| s.decl.exported).map(|s| (layout.tree(f).to_string(), s.decl.name.clone()))).collect();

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
            } else if language == Language::TypeScript && typescript::exports(text(&path).lines().nth(start.0 as usize).unwrap_or("")) {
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
    // A shared file's references come only from the compilation the server
    // read it in, so its users elsewhere are found from their side: each word
    // in its folder that names one of its declarations is followed to its
    // definition.
    if !setup.shared.is_empty() {
        let mut probes: Vec<(usize, String, (u64, u64))> = Vec::new();
        for (i, s) in symbols_of.values().flatten().enumerate() {
            let Some(folder) = setup.shared.get(&s.decl.module) else { continue };
            let prefix = format!("{folder}/");
            for f in keys.iter().filter(|f| f.starts_with(&prefix) && **f != s.decl.module) {
                for (l, line) in text(f).lines().enumerate() {
                    probes.extend(occurrences(line, &s.decl.name).map(|c| (i, f.clone(), (l as u64, c))));
                }
            }
        }
        let decls: Vec<&Decl> = symbols_of.values().flatten().map(|s| &s.decl).collect();
        let defs = client.requests("textDocument/definition", probes.iter().map(|(_, f, p)| Some(at(f, *p))).collect())?;
        for ((i, f, p), def) in probes.into_iter().zip(defs) {
            let targets = match def {
                Value::Array(a) => a,
                Value::Null => Vec::new(),
                one => vec![one],
            };
            let d = decls[i];
            if targets.iter().filter_map(locate).any(|(path, start, _)| path == d.module && (d.lines.first..=d.lines.last).contains(&(start.0 as u32))) {
                found[i].push((f, Lines::one(p.0 as u32)));
            }
        }
    }
    // A name that several scripts a page owns declare is one global of the
    // page, which tsc merges: who uses it uses the window's, not each of
    // theirs.
    let mut declaring: BTreeMap<(usize, &str), BTreeSet<&String>> = BTreeMap::new();
    for (key, syms) in &symbols_of {
        let Some(page) = layout.page(key) else { continue };
        if layout.owns(key) && !program::is_module(text(key)) {
            for s in syms.iter().filter(|s| !s.decl.name.contains('.')) {
                declaring.entry((page, s.decl.name.as_str())).or_default().insert(key);
            }
        }
    }
    let several: BTreeSet<(usize, String)> =
        declaring.into_iter().filter(|(_, keys)| keys.len() > 1).map(|((page, name), _)| (page, name.to_string())).collect();
    for (s, uses) in symbols_of.values_mut().flatten().zip(found) {
        let mut outside: BTreeMap<String, Span> = BTreeMap::new();
        for (path, lines) in uses {
            if !layout.owns(&path) || own.get(&path).is_some_and(|names| names.contains(&s.decl.name)) {
                continue;
            }
            // NetSuite gives a 1.0 script the globals of the libraries its
            // record lists, not of every script in the File Cabinet.
            let (user, module) = (layout.tree(&path), layout.tree(&s.decl.module));
            if scripts.contains(&module.to_string()) && !project.loads_beside(user, module) {
                continue;
            }
            let span = Span::new(&path, Lines::one(lines.first));
            let e = outside.entry(path).or_insert_with(|| span.clone());
            if span < *e {
                *e = span;
            }
        }
        let global = layout.page(&s.decl.module).is_some_and(|page| layout.owns(&s.decl.module) && several.contains(&(page, s.decl.name.clone())));
        if global {
            s.decl.exported = true;
            findings.decls.insert(s.decl.clone());
            findings.globals.entry(s.decl.name.clone()).or_default().insert(s.decl.clone());
            for (user, span) in outside {
                let e = findings.global_uses.entry((user, s.decl.name.clone())).or_insert_with(|| span.clone());
                if span < *e {
                    *e = span;
                }
            }
            continue;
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
                let source: Vec<&str> = text(&path).lines().collect();
                if let Some(target) = rust::impl_target(&source, start) {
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

    let mut findings = findings.in_tree(&layout);
    findings.marked = marked;
    findings.offer_members();
    if language == Language::TypeScript {
        findings.amd = amd::scan(root, files, &texts, &project.cabinet, &pages)?;
        rpc::link(&mut findings, &project, files, &texts);
        findings.named = project.named(files.iter().filter(|f| f.ends_with(".js")).map(|f| (f, amd::tokens(&texts[f]))));
        findings.records = std::mem::take(&mut project.records);
        packages::read(&mut findings, root, &crate::all_files(root)?, files, &texts);
    }
    Ok(findings)
}

/// Where `name` is a whole word in `line`, in characters.
fn occurrences<'a>(line: &'a str, name: &'a str) -> impl Iterator<Item = u64> + 'a {
    let chars: Vec<char> = line.chars().collect();
    let want: Vec<char> = name.chars().collect();
    let ident = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric() || *c == '_');
    (0..chars.len().saturating_sub(want.len().saturating_sub(1)))
        .filter(move |&i| {
            !want.is_empty()
                && chars[i..].starts_with(&want)
                && !(i > 0 && ident(chars.get(i - 1)))
                && !ident(chars.get(i + want.len()))
        })
        .map(|i| i as u64)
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
    fn a_name_is_found_as_a_whole_word() {
        let at = |line, name| occurrences(line, name).collect::<Vec<_>>();
        assert_eq!(at("let r = common::repo(); repo2(repo)", "repo"), [16, 30]);
        assert_eq!(at("repo", "repo"), [0]);
        assert_eq!(at("é repo_x", "repo"), Vec::<u64>::new());
        assert_eq!(at("", "repo"), Vec::<u64>::new());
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
