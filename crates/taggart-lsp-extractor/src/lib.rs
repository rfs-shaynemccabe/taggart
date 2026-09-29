//! `extractor:lsp`: reads a TypeScript source tree through a language server.
//!
//! A revision's content is the tree as a ustar archive (the canonical pack,
//! as `:snapshot` records it). The extractor unpacks it into a scratch
//! directory, never into the taggart workspace, starts the language server
//! there, opens every `.ts`, `.tsx`, `.mts` and `.cts` file (not `.d.ts`),
//! and asks it:
//!
//! - `textDocument/documentSymbol` for each file's top-level declarations;
//! - `textDocument/references` for each of them, to find the files that use
//!   it, through re-exports and barrels. A declaration is exported when it
//!   says `export`, or when another module uses it, which covers
//!   `export { ... }` lists and `export default`;
//! - `textDocument/implementation` for each interface, to find the classes
//!   that implement it.
//!
//! It reports, in dialect/code:
//!
//! - `mod:<path> IS Module` for each file, `<path>` without its extension;
//! - `class:<path>#<Name> IS Class` and `interface:<path>#<Name> IS Interface`;
//! - for each exported declaration, `cap:<path>#<Name> IS Capability`, which
//!   its module `PROVIDES` and each module that uses it `REQUIRES`;
//! - `class:... IMPLEMENTS interface:...`.
//!
//! It also writes each file as a revision of its `mod:<path>`, named by its
//! content, which recipes that read a module's `content` summarize.
//!
//! The same tree and the same server give the same claims, in the same
//! order.

pub mod lsp;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use taggart_source_sdk::{Output, Produced, RevPoint, Revision};

use crate::lsp::Client;

/// How long the server may take over one request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

const EXTENSIONS: [&str; 4] = [".ts", ".tsx", ".mts", ".cts"];

/// LSP `SymbolKind`s the extractor distinguishes.
const CLASS: u64 = 5;
const INTERFACE: u64 = 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Class,
    Interface,
    Other,
}

/// A top-level declaration.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Decl {
    /// The module: the file's path without its extension.
    pub module: String,
    pub name: String,
    pub kind: Kind,
    pub exported: bool,
}

impl Decl {
    fn id(&self, prefix: &str) -> String {
        format!("{prefix}:{}#{}", id_part(&self.module), id_part(&self.name))
    }

    fn capability(&self) -> String {
        self.id("cap")
    }

    fn node(&self) -> Option<String> {
        match self.kind {
            Kind::Class => Some(self.id("class")),
            Kind::Interface => Some(self.id("interface")),
            Kind::Other => None,
        }
    }
}

/// What the server reported about a tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Findings {
    pub modules: BTreeSet<String>,
    pub decls: BTreeSet<Decl>,
    /// A module that uses a declaration of another module.
    pub uses: BTreeSet<(String, Decl)>,
    /// A class and an interface it implements.
    pub implements: BTreeSet<(Decl, Decl)>,
}

impl Findings {
    /// The findings as claim text, one claim per line.
    pub fn claims(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for m in &self.modules {
            lines.push(format!("mod:{} IS Module", id_part(m)));
        }
        for d in &self.decls {
            match (d.node(), d.kind) {
                (Some(n), Kind::Class) => lines.push(format!("{n} IS Class")),
                (Some(n), Kind::Interface) => lines.push(format!("{n} IS Interface")),
                _ => {}
            }
        }
        for d in self.decls.iter().filter(|d| d.exported) {
            lines.push(format!("{} IS Capability", d.capability()));
            lines.push(format!("mod:{} PROVIDES {}", id_part(&d.module), d.capability()));
        }
        for (m, d) in &self.uses {
            lines.push(format!("mod:{} REQUIRES {}", id_part(m), d.capability()));
        }
        for (class, interface) in &self.implements {
            if let (Some(c), Some(i)) = (class.node(), interface.node()) {
                lines.push(format!("{c} IMPLEMENTS {i}"));
            }
        }
        let mut seen = BTreeSet::new();
        lines.retain(|l| seen.insert(l.clone()));
        lines.join("\n")
    }
}

/// A path or name as part of a node name: characters a name may not hold
/// become `_`.
pub fn id_part(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || "_-/.~".contains(c) { c } else { '_' }).collect()
}

/// A source file's module: its path without the extension; `None` for what
/// the extractor does not read.
pub fn module_of(path: &str) -> Option<&str> {
    if path.ends_with(".d.ts") || path.split('/').any(|p| p == "node_modules") {
        return None;
    }
    EXTENSIONS.iter().find_map(|e| path.strip_suffix(e))
}

/// Runs over one revision: its content must be a ustar archive of the tree.
/// Reports the claims, and each source file as a revision of its module.
pub fn extract(input: &Revision, server: &[String]) -> Result<Output, String> {
    if input.content.get(257..262) != Some(b"ustar".as_slice()) {
        return Err(format!("{}@{} is not a source tree: extractor:lsp reads a ustar archive (record one with :snapshot)", input.node, input.rev));
    }
    let scratch = Scratch::new()?;
    unpack(&input.content, &scratch.0)?;
    let claims = analyse(&scratch.0, server)?.claims();
    Ok(Output { claims, revisions: file_revisions(&scratch.0, input)? })
}

/// Each source file under `root` as a revision of `mod:<path>`, named by its
/// content (`f` and 12 hex of its sha256), so an unchanged file keeps its
/// revision. Each read the tree revision it came from.
pub fn file_revisions(root: &Path, tree: &Revision) -> Result<Vec<Produced>, String> {
    let mut out = Vec::new();
    for path in source_files(root)? {
        let Some(module) = module_of(&path) else { continue };
        let content = std::fs::read(root.join(&path)).map_err(|e| format!("{path}: {e}"))?;
        let hash = Sha256::digest(&content);
        let rev: String = hash.iter().take(6).map(|b| format!("{b:02x}")).collect();
        out.push(Produced {
            node: format!("mod:{}", id_part(module)),
            rev: format!("f{rev}"),
            parents: Vec::new(),
            content,
            inputs: vec![RevPoint { node: tree.node.clone(), rev: tree.rev.clone() }],
        });
    }
    Ok(out)
}

/// A scratch directory under the system's temporary directory, removed on
/// drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Scratch, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("taggart-lsp-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let dir = dir.canonicalize().map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Unpacks the regular files of a tar archive under `into`. An entry that
/// would land outside it is refused.
pub fn unpack(archive: &[u8], into: &Path) -> Result<(), String> {
    let mut a = tar::Archive::new(archive);
    for entry in a.entries().map_err(|e| format!("reading the archive: {e}"))? {
        let mut entry = entry.map_err(|e| format!("reading the archive: {e}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        if !entry.unpack_in(into).map_err(|e| format!("{}: {e}", path.display()))? {
            return Err(format!("{} would unpack outside the tree", path.display()));
        }
    }
    Ok(())
}

/// The source files under `root`, as `/`-separated relative paths, sorted.
pub fn source_files(root: &Path) -> Result<Vec<String>, String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            let kind = entry.file_type()?;
            if kind.is_dir() && name != "node_modules" && name != ".git" {
                walk(&entry.path(), &path, out)?;
            } else if kind.is_file() && module_of(&path).is_some() {
                out.push(path);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, "", &mut out).map_err(|e| format!("{}: {e}", root.display()))?;
    out.sort();
    Ok(out)
}

/// A top-level symbol and where its name is.
#[derive(Clone, Debug)]
struct Symbol {
    decl: Decl,
    at: (u64, u64),
}

/// Runs the language server over the tree at `root`.
pub fn analyse(root: &Path, server: &[String]) -> Result<Findings, String> {
    let files = source_files(root)?;
    let mut client = Client::start(server, root, REQUEST_TIMEOUT)?;
    let root_uri = uri(root);
    client.request(
        "initialize",
        Some(json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": "tree" }],
            "capabilities": { "textDocument": { "documentSymbol": { "hierarchicalDocumentSymbolSupport": true } } },
        })),
    )?;
    client.notify("initialized", Some(json!({})))?;

    let mut texts = BTreeMap::new();
    for f in &files {
        let text = std::fs::read_to_string(root.join(f)).map_err(|e| format!("{f}: {e}"))?;
        client.notify(
            "textDocument/didOpen",
            Some(json!({ "textDocument": { "uri": uri(&root.join(f)), "languageId": "typescript", "version": 1, "text": text } })),
        )?;
        texts.insert(f.clone(), text);
    }

    let mut findings = Findings::default();
    let mut symbols: BTreeMap<String, Vec<Symbol>> = BTreeMap::new();
    let docs = files.iter().map(|f| Some(json!({ "textDocument": { "uri": uri(&root.join(f)) } }))).collect();
    for (f, listed) in files.iter().zip(client.requests("textDocument/documentSymbol", docs)?) {
        let module = module_of(f).unwrap().to_string();
        findings.modules.insert(module.clone());
        let lines: Vec<&str> = texts[f].lines().collect();
        let found: Vec<Symbol> = listed.as_array().into_iter().flatten().filter_map(|s| symbol(s, &module, &lines)).collect();
        symbols.insert(f.clone(), found);
    }

    // A `Location`, or a `LocationLink`.
    let locate = |loc: &Value| -> Option<(String, (u64, u64))> {
        let uri = loc.get("uri").or_else(|| loc.get("targetUri"))?.as_str()?;
        let start = loc.pointer("/range/start").or_else(|| loc.pointer("/targetSelectionRange/start"))?;
        Some((path_of(uri, root, &files)?, position(start)?))
    };
    let at = |f: &str, s: &Symbol| json!({ "textDocument": { "uri": uri(&root.join(f)) }, "position": { "line": s.at.0, "character": s.at.1 } });

    // Every declaration's users. One used from another module is exported,
    // however it was: `export` on the declaration, an `export { ... }` list,
    // or `export default`.
    let batch = symbols
        .iter()
        .flat_map(|(f, syms)| syms.iter().map(move |s| (f, s)))
        .map(|(f, s)| {
            let mut params = at(f, s);
            params["context"] = json!({ "includeDeclaration": false });
            Some(params)
        })
        .collect();
    let mut refs = client.requests("textDocument/references", batch)?.into_iter();
    for s in symbols.values_mut().flatten() {
        let outside: BTreeSet<String> = refs
            .next()
            .unwrap()
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(locate)
            .map(|(path, _)| module_of(&path).unwrap().to_string())
            .filter(|user| *user != s.decl.module)
            .collect();
        s.decl.exported |= !outside.is_empty();
        findings.decls.insert(s.decl.clone());
        for user in outside {
            findings.uses.insert((user, s.decl.clone()));
        }
    }

    let interfaces: Vec<(&String, &Symbol)> =
        symbols.iter().flat_map(|(f, syms)| syms.iter().map(move |s| (f, s))).filter(|(_, s)| s.decl.kind == Kind::Interface).collect();
    let found = client.requests("textDocument/implementation", interfaces.iter().map(|(f, s)| Some(at(f, s))).collect())?;
    for ((_, interface), found) in interfaces.iter().zip(found) {
        let locations = match found {
            Value::Array(a) => a,
            Value::Null => Vec::new(),
            one => vec![one],
        };
        for (path, start) in locations.iter().filter_map(locate) {
            let class = symbols.get(&path).into_iter().flatten().find(|c| c.decl.kind == Kind::Class && c.at == start);
            if let Some(c) = class {
                findings.implements.insert((c.decl.clone(), interface.decl.clone()));
            }
        }
    }
    client.shutdown();
    Ok(findings)
}

/// A top-level `DocumentSymbol` as a declaration.
///
/// The server lists an import or export binding (`a`, `a as b`, `* as ns`,
/// `type a`) as a symbol too, of the kind it binds; it is not a declaration. It lists a type alias with the
/// class kind, so a class is told by its `class` keyword.
fn symbol(s: &Value, module: &str, lines: &[&str]) -> Option<Symbol> {
    let name = s.get("name")?.as_str()?.to_string();
    let kind = s.get("kind")?.as_u64()?;
    let start = position(s.pointer("/range/start")?)?;
    let end = position(s.pointer("/range/end")?)?;
    let at = position(s.pointer("/selectionRange/start")?)?;
    let line = lines.get(start.0 as usize).copied().unwrap_or("");
    if is_binding(&text(lines, start, end)) && !declares(line) {
        return None;
    }
    let kind = match kind {
        CLASS if words(&text(lines, start, at)).any(|w| w == "class") => Kind::Class,
        INTERFACE => Kind::Interface,
        _ => Kind::Other,
    };
    let exported = line.trim_start().starts_with("export ") || words(&text(lines, start, at)).any(|w| w == "export");
    Some(Symbol { decl: Decl { module: module.to_string(), name, kind, exported }, at })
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

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$' || c == '*')).filter(|w| !w.is_empty())
}

/// The text between two positions. Characters stand in for UTF-16 units,
/// which differ only outside the Basic Multilingual Plane.
fn text(lines: &[&str], from: (u64, u64), to: (u64, u64)) -> String {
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

fn position(p: &Value) -> Option<(u64, u64)> {
    Some((p.get("line")?.as_u64()?, p.get("character")?.as_u64()?))
}

/// A `file://` URI for an absolute path.
pub fn uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The tree-relative path of one of `files`, from a URI the server gave.
/// Servers on case-insensitive file systems may change a path's case.
pub fn path_of(uri: &str, root: &Path, files: &[String]) -> Option<String> {
    let path = decode(uri.strip_prefix("file://")?);
    let root = format!("{}/", root.to_string_lossy());
    let rel = match path.strip_prefix(&root) {
        Some(r) => r.to_string(),
        None if path.len() > root.len() && path[..root.len()].eq_ignore_ascii_case(&root) => path[root.len()..].to_string(),
        None => return None,
    };
    files.iter().find(|f| **f == rel).or_else(|| files.iter().find(|f| f.eq_ignore_ascii_case(&rel))).cloned()
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(module: &str, name: &str, kind: Kind, exported: bool) -> Decl {
        Decl { module: module.into(), name: name.into(), kind, exported }
    }

    #[test]
    fn findings_become_dialect_code_claims() {
        let ledger = decl("src/ledger", "Ledger", Kind::Interface, true);
        let memory = decl("src/ledger", "MemoryLedger", Kind::Class, false);
        let f = Findings {
            modules: ["src/ledger".to_string(), "src/checkout".to_string()].into(),
            decls: [ledger.clone(), memory.clone()].into(),
            uses: [("src/checkout".to_string(), ledger.clone())].into(),
            implements: [(memory, ledger)].into(),
        };
        assert_eq!(
            f.claims(),
            "mod:src/checkout IS Module
mod:src/ledger IS Module
interface:src/ledger#Ledger IS Interface
class:src/ledger#MemoryLedger IS Class
cap:src/ledger#Ledger IS Capability
mod:src/ledger PROVIDES cap:src/ledger#Ledger
mod:src/checkout REQUIRES cap:src/ledger#Ledger
class:src/ledger#MemoryLedger IMPLEMENTS interface:src/ledger#Ledger"
        );
    }

    const VARIABLE: u64 = 13;

    fn listed(name: &str, kind: u64, range: [u64; 4], at: [u64; 2]) -> Value {
        let pos = |l: u64, c: u64| json!({ "line": l, "character": c });
        json!({
            "name": name,
            "kind": kind,
            "range": { "start": pos(range[0], range[1]), "end": pos(range[2], range[3]) },
            "selectionRange": { "start": pos(at[0], at[1]), "end": pos(at[0], at[1] + name.len() as u64) },
        })
    }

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
        ];
        let kind = |s: Option<Symbol>| s.map(|s| (s.decl.kind, s.decl.exported));
        assert_eq!(kind(symbol(&listed("Config", CLASS, [0, 0, 0, 38], [0, 12]), "m", &lines)), Some((Kind::Other, true)));
        assert_eq!(kind(symbol(&listed("Box", CLASS, [1, 0, 2, 36], [2, 30]), "m", &lines)), Some((Kind::Class, true)));
        assert!(symbol(&listed("h", VARIABLE, [3, 14, 3, 25], [3, 24]), "m", &lines).is_none(), "an import binding");
        assert!(symbol(&listed("renamed", VARIABLE, [4, 9, 4, 25], [4, 18]), "m", &lines).is_none(), "an export binding");
        assert!(symbol(&listed("pending", VARIABLE, [5, 4, 5, 11], [5, 4]), "m", &lines).is_some());
        assert!(symbol(&listed("a", VARIABLE, [6, 8, 6, 9], [6, 8]), "m", &lines).is_some());
        assert!(symbol(&listed("ContextBudget", CLASS, [7, 2, 7, 20], [7, 7]), "m", &lines).is_none(), "a re-exported type");
    }

    #[test]
    fn modules_are_paths_without_their_extension() {
        assert_eq!(module_of("src/a.ts"), Some("src/a"));
        assert_eq!(module_of("src/view.tsx"), Some("src/view"));
        assert_eq!(module_of("src/types.d.ts"), None);
        assert_eq!(module_of("node_modules/x/index.ts"), None);
        assert_eq!(module_of("README.md"), None);
        assert_eq!(id_part("src/my file$.ts"), "src/my_file_.ts");
    }

    #[test]
    fn uris_round_trip_and_tolerate_case() {
        let root = Path::new("/tmp/Tree x");
        let files = vec!["src/A.ts".to_string()];
        let u = uri(&root.join("src/A.ts"));
        assert_eq!(u, "file:///tmp/Tree%20x/src/A.ts");
        assert_eq!(path_of(&u, root, &files).as_deref(), Some("src/A.ts"));
        assert_eq!(path_of("file:///tmp/tree%20x/src/a.ts", root, &files).as_deref(), Some("src/A.ts"));
        assert_eq!(path_of("file:///elsewhere/src/A.ts", root, &files), None);
    }

    #[test]
    fn content_that_is_not_a_tree_is_refused() {
        let rev = Revision { node: "app:x".into(), rev: "r1".into(), parents: vec![], content: b"mod:a IS Module".to_vec() };
        assert!(extract(&rev, &["true".into()]).unwrap_err().contains("not a source tree"));
    }

    #[test]
    fn an_archive_unpacks_its_files_and_only_inside() {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_size(3);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h.clone(), "src/a.ts", &b"x;\n"[..]).unwrap();
        let bytes = b.into_inner().unwrap();
        let dir = Scratch::new().unwrap();
        unpack(&bytes, &dir.0).unwrap();
        assert_eq!(source_files(&dir.0).unwrap(), vec!["src/a.ts".to_string()]);
    }
}
