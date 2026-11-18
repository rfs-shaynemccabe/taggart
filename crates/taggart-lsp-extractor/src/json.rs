//! JSON documents: a JSONC parser that keeps spans, what `taggart-json-ls`
//! serves from it, and what `extractor:lsp-json` reads through that server.
//!
//! The server lists a document's keys as `textDocument/documentSymbol`, a
//! string value in the symbol's `detail`, and the files it names as
//! `textDocument/documentLink`: `$schema`, `extends` and `references[].path`
//! (a `tsconfig.json`'s), each only when it is a file of the workspace.
//!
//! The extractor reports, in dialect/code:
//!
//! - `doc:<file> IS Document` for each file;
//! - for a `package.json`, `pkg:npm/<name> IS Package`, which the document
//!   `PROVIDES`, and `REQUIRES` of each package it depends on; the
//!   release line its `version` is on (`pkg:npm/<name>@<line>`), which it
//!   `RELEASES`, and the lines each dependency's range `TAKES`
//!   ([`release_line`], [`accepted_lines`]), which dialect/packages
//!   declares;
//! - `doc:<file> LINKS-TO doc:<file>` for each link.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use crate::lsp::Client;
use crate::{package_part, path_of, uri, Claims, Lines, Names, Span, REQUEST_TIMEOUT};

/// A place in a document: 0-based line and character.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

impl Pos {
    fn lsp(self) -> Value {
        json!({ "line": self.line, "character": self.col })
    }
}

fn range(start: Pos, end: Pos) -> Value {
    json!({ "start": start.lsp(), "end": end.lsp() })
}

/// A value and where it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub value: Json,
    pub start: Pos,
    pub end: Pos,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// A number, as written.
    Number(String),
    Str(String),
    Array(Vec<Node>),
    Object(Vec<Member>),
}

/// A key of an object, where it is, and its value.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub key: String,
    pub key_start: Pos,
    pub key_end: Pos,
    pub value: Node,
}

impl Node {
    /// The member `key` of an object.
    pub fn get(&self, key: &str) -> Option<&Node> {
        match &self.value {
            Json::Object(members) => members.iter().find(|m| m.key == key).map(|m| &m.value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match &self.value {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn to_value(&self) -> Value {
        match &self.value {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(*b),
            Json::Number(n) => serde_json::from_str(n).unwrap_or(Value::Null),
            Json::Str(s) => Value::String(s.clone()),
            Json::Array(items) => Value::Array(items.iter().map(Node::to_value).collect()),
            Json::Object(members) => Value::Object(members.iter().map(|m| (m.key.clone(), m.value.to_value())).collect()),
        }
    }
}

/// Parses JSON with comments and trailing commas (JSONC, as `tsconfig.json`
/// and VS Code settings are written).
pub fn parse(text: &str) -> Result<Node, String> {
    let mut p = Parser { chars: text.chars().collect(), i: 0, pos: Pos { line: 0, col: 0 } };
    p.skip();
    let node = p.value()?;
    p.skip();
    if p.i < p.chars.len() {
        return Err(p.error("text after the value"));
    }
    Ok(node)
}

struct Parser {
    chars: Vec<char>,
    i: usize,
    pos: Pos,
}

impl Parser {
    fn error(&self, what: &str) -> String {
        format!("line {}: {what}", self.pos.line + 1)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += 1;
        if c == '\n' {
            self.pos = Pos { line: self.pos.line + 1, col: 0 };
        } else {
            self.pos.col += c.len_utf16() as u32;
        }
        Some(c)
    }

    /// Skips whitespace and comments.
    fn skip(&mut self) {
        loop {
            match (self.peek(), self.chars.get(self.i + 1)) {
                (Some(c), _) if c.is_whitespace() || c == '\u{feff}' => {
                    self.bump();
                }
                (Some('/'), Some('/')) => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.bump();
                    }
                }
                (Some('/'), Some('*')) => {
                    self.bump();
                    self.bump();
                    while self.peek().is_some() && !(self.peek() == Some('*') && self.chars.get(self.i + 1) == Some(&'/')) {
                        self.bump();
                    }
                    self.bump();
                    self.bump();
                }
                _ => return,
            }
        }
    }

    fn value(&mut self) -> Result<Node, String> {
        let start = self.pos;
        let value = match self.peek() {
            Some('{') => self.object()?,
            Some('[') => self.array()?,
            Some('"') => Json::Str(self.string()?),
            Some(c) if c == '-' || c.is_ascii_digit() => {
                let mut n = String::new();
                while let Some(c) = self.peek().filter(|c| c.is_ascii_alphanumeric() || "+-.".contains(*c)) {
                    n.push(c);
                    self.bump();
                }
                Json::Number(n)
            }
            Some(c) if c.is_ascii_alphabetic() => {
                let mut w = String::new();
                while let Some(c) = self.peek().filter(|c| c.is_ascii_alphabetic()) {
                    w.push(c);
                    self.bump();
                }
                match w.as_str() {
                    "true" => Json::Bool(true),
                    "false" => Json::Bool(false),
                    "null" => Json::Null,
                    _ => return Err(self.error(&format!("`{w}` is not a value"))),
                }
            }
            Some(c) => return Err(self.error(&format!("`{c}` does not start a value"))),
            None => return Err(self.error("a value was expected")),
        };
        Ok(Node { value, start, end: self.pos })
    }

    fn string(&mut self) -> Result<String, String> {
        self.bump();
        let mut s = String::new();
        loop {
            match self.bump() {
                None | Some('\n') => return Err(self.error("unterminated string")),
                Some('"') => return Ok(s),
                Some('\\') => match self.bump() {
                    Some('n') => s.push('\n'),
                    Some('t') => s.push('\t'),
                    Some('r') => s.push('\r'),
                    Some('b') => s.push('\u{8}'),
                    Some('f') => s.push('\u{c}'),
                    Some('u') => {
                        let hex: String = (0..4).filter_map(|_| self.bump()).collect();
                        s.push(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32).unwrap_or('\u{fffd}'));
                    }
                    Some(c) => s.push(c),
                    None => return Err(self.error("unterminated string")),
                },
                Some(c) => s.push(c),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.bump();
        let mut items = Vec::new();
        loop {
            self.skip();
            if self.peek() == Some(']') {
                self.bump();
                return Ok(Json::Array(items));
            }
            items.push(self.value()?);
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some(']') => return Ok(Json::Array(items)),
                _ => return Err(self.error("`,` or `]` was expected")),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.bump();
        let mut members = Vec::new();
        loop {
            self.skip();
            match self.peek() {
                Some('}') => {
                    self.bump();
                    return Ok(Json::Object(members));
                }
                Some('"') => {}
                _ => return Err(self.error("a key was expected")),
            }
            let key_start = self.pos;
            let key = self.string()?;
            let key_end = self.pos;
            self.skip();
            if self.bump() != Some(':') {
                return Err(self.error("`:` was expected"));
            }
            self.skip();
            let value = self.value()?;
            members.push(Member { key, key_start, key_end, value });
            self.skip();
            match self.bump() {
                Some(',') => {}
                Some('}') => return Ok(Json::Object(members)),
                _ => return Err(self.error("`,` or `}` was expected")),
            }
        }
    }
}

/// LSP `SymbolKind` of a value.
fn kind(value: &Json) -> u64 {
    match value {
        Json::Object(_) => 19,
        Json::Array(_) => 18,
        Json::Str(_) => 15,
        Json::Number(_) => 16,
        Json::Bool(_) => 17,
        Json::Null => 21,
    }
}

/// A document's keys as `DocumentSymbol`s: each member is named by its key
/// and each array element by its index, with a string value as `detail`.
pub fn symbols(root: &Node) -> Value {
    fn children(node: &Node) -> Vec<Value> {
        match &node.value {
            Json::Object(members) => members.iter().map(|m| symbol(&m.key, m.key_start, m.key_end, &m.value)).collect(),
            Json::Array(items) => items.iter().enumerate().map(|(i, n)| symbol(&i.to_string(), n.start, n.end, n)).collect(),
            _ => Vec::new(),
        }
    }
    fn symbol(name: &str, start: Pos, name_end: Pos, value: &Node) -> Value {
        let mut s = json!({
            "name": name,
            "kind": kind(&value.value),
            "range": range(start, value.end),
            "selectionRange": range(start, name_end),
        });
        if let Some(v) = value.as_str() {
            s["detail"] = json!(v);
        }
        let c = children(value);
        if !c.is_empty() {
            s["children"] = Value::Array(c);
        }
        s
    }
    Value::Array(children(root))
}

/// The files a document names: `$schema`, `extends` (a string or a list)
/// and each `references[].path`, as paths relative to the document's
/// directory, with where each is written.
pub fn named(root: &Node) -> Vec<(&str, &Node)> {
    let mut out = Vec::new();
    if let Some(s) = root.get("$schema").filter(|n| n.as_str().is_some()) {
        out.push((s.as_str().unwrap(), s));
    }
    match root.get("extends").map(|n| &n.value) {
        Some(Json::Str(s)) => out.push((s.as_str(), root.get("extends").unwrap())),
        Some(Json::Array(items)) => out.extend(items.iter().filter_map(|n| Some((n.as_str()?, n)))),
        _ => {}
    }
    if let Some(Json::Array(refs)) = root.get("references").map(|n| &n.value) {
        out.extend(refs.iter().filter_map(|r| r.get("path")).filter_map(|n| Some((n.as_str()?, n))));
    }
    out
}

/// The file a document in `dir` names as `target`, when it is a file under
/// `workspace`: a path relative to the document (a URL or a package name is
/// not), where a directory means its `tsconfig.json` and `.json` may be
/// left off.
pub fn target(workspace: &Path, dir: &Path, target: &str) -> Option<std::path::PathBuf> {
    if !(target.starts_with("./") || target.starts_with("../") || target == "." || target == "..") {
        return None;
    }
    let base = dir.join(target);
    let found = if base.is_dir() {
        base.join("tsconfig.json")
    } else if base.is_file() {
        base
    } else {
        let mut with = base.into_os_string();
        with.push(".json");
        with.into()
    };
    let found = found.canonicalize().ok().filter(|p| p.is_file())?;
    found.starts_with(workspace.canonicalize().ok()?).then_some(found)
}

/// A document's links, as `DocumentLink`s.
pub fn links(root: &Node, workspace: &Path, dir: &Path) -> Value {
    Value::Array(named(root).into_iter().filter_map(|(t, n)| Some(json!({ "range": range(n.start, n.end), "target": uri(&target(workspace, dir, t)?) }))).collect())
}

/// A document, as the server described it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Doc {
    pub last: u32,
    /// Its top-level `DocumentSymbol`s.
    pub symbols: Vec<Value>,
    /// The documents it links to, each with the lines of its link.
    pub links: Vec<(String, Lines)>,
}

/// What the server reported about a tree's JSON documents.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Findings {
    pub docs: BTreeMap<String, Doc>,
}

/// npm's dependency sections of a `package.json`.
const DEPENDENCIES: [&str; 4] = ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"];

/// A version's numbers up to the first wildcard (`x`, `*`) or missing
/// part, without a prerelease or build suffix: `[Some(1), Some(2), None]`
/// for `1.2.x`.
fn numbers(version: &str) -> Option<[Option<u64>; 3]> {
    let core = version.trim().trim_start_matches(['v', '=']).split(['-', '+']).next()?;
    let mut out = [None; 3];
    for (i, part) in core.split('.').enumerate() {
        if i > 2 {
            return None;
        }
        if matches!(part, "x" | "X" | "*") {
            break;
        }
        out[i] = Some(part.parse().ok()?);
    }
    out[0].is_some().then_some(out)
}

/// The line of releases one caret range takes: `2` for 2.10.1 (any 2.x),
/// `0.15` for 0.15.0, `0.0.3` for 0.0.3.
fn line_of(n: [Option<u64>; 3]) -> Option<String> {
    match n {
        [Some(0), Some(0), Some(patch)] => Some(format!("0.0.{patch}")),
        [Some(0), Some(0) | None, _] => None,
        [Some(0), Some(minor), _] => Some(format!("0.{minor}")),
        [Some(major), _, _] => Some(major.to_string()),
        _ => None,
    }
}

/// The release line a published version is on.
pub fn release_line(version: &str) -> Option<String> {
    numbers(version).filter(|n| n.iter().all(Option::is_some)).and_then(line_of)
}

/// The release lines a dependency's range accepts, where it accepts whole
/// lines: `^1.2.0`, `1.x` and `1.4.2` take `1`; `^0.15.0`, `~0.15.2` and
/// `0.15.x` take `0.15`. A comparison (`>=1`), a tilde of a major
/// release, a tag or a protocol (`workspace:*`, `file:`) takes none.
pub fn accepted_lines(range: &str) -> Vec<String> {
    let mut out = Vec::new();
    for alt in range.split("||").map(str::trim) {
        let line = match (alt.strip_prefix('^'), alt.strip_prefix('~')) {
            (Some(v), _) => numbers(v).and_then(line_of),
            (_, Some(v)) => numbers(v).filter(|n| matches!(n, [Some(0), Some(m), _] if *m > 0)).and_then(line_of),
            _ if alt.starts_with(|c: char| c.is_ascii_digit() || c == 'v' || c == '=') => numbers(alt).and_then(line_of),
            _ => None,
        };
        if let Some(l) = line.filter(|l| !out.contains(l)) {
            out.push(l);
        }
    }
    out
}

fn lines_of(s: &Value) -> Option<Lines> {
    Some(Lines::new(s.pointer("/range/start/line")?.as_u64()? as u32, s.pointer("/range/end/line")?.as_u64()? as u32))
}

impl Findings {
    pub fn claims(&self, names: &Names) -> Claims {
        self.claims_of(names, &|_| true, true, true)
    }

    /// A segment's first pass ([`crate::segment`]): the documents it owns
    /// and the packages they provide and require.
    pub fn declared(&self, names: &Names, owned: &std::collections::BTreeSet<String>) -> Claims {
        self.claims_of(names, &|p| owned.contains(p), true, false)
    }

    /// A segment's second pass: the links of the documents it owns.
    pub fn linked(&self, names: &Names, owned: &std::collections::BTreeSet<String>) -> Claims {
        self.claims_of(names, &|p| owned.contains(p), false, true)
    }

    fn claims_of(&self, names: &Names, keep: &dyn Fn(&str) -> bool, documents: bool, links: bool) -> Claims {
        let mut c = Claims::default();
        let docs = || self.docs.iter().filter(|(p, _)| keep(p));
        if !documents {
            for (path, doc) in docs() {
                for (to, lines) in &doc.links {
                    c.add(format!("{} LINKS-TO {}", names.document(path), names.document(to)), Some(Span::new(path, *lines)));
                }
            }
            return c;
        }
        for (path, doc) in docs() {
            c.add(format!("{} IS Document", names.document(path)), Some(Span::new(path, Lines::new(0, doc.last))));
        }
        for (path, doc) in docs().filter(|(p, _)| *p == "package.json" || p.ends_with("/package.json")) {
            let d = names.document(path);
            let top = |key: &str| doc.symbols.iter().find(|s| s["name"] == key);
            if let Some(s) = top("name") {
                if let Some(name) = s["detail"].as_str().filter(|n| !n.is_empty()) {
                    let span = lines_of(s).map(|l| Span::new(path, l));
                    let pkg = format!("pkg:npm/{}", package_part(name));
                    c.add(format!("{pkg} IS Package"), span.clone());
                    c.add(format!("{d} PROVIDES {pkg}"), span);
                    let version = top("version");
                    if let Some(line) = version.and_then(|v| v["detail"].as_str()).and_then(release_line) {
                        let span = version.and_then(lines_of).map(|l| Span::new(path, l));
                        let release = format!("{pkg}@{}", package_part(&line));
                        c.add(format!("{release} IS Release"), span.clone());
                        c.add(format!("{release} RELEASE-OF {pkg}"), span.clone());
                        c.add(format!("{d} RELEASES {release}"), span);
                    }
                }
            }
            for section in DEPENDENCIES.iter().filter_map(|k| top(k)) {
                for dep in section["children"].as_array().into_iter().flatten() {
                    let Some(name) = dep["name"].as_str() else { continue };
                    let span = lines_of(dep).map(|l| Span::new(path, l));
                    let pkg = format!("pkg:npm/{}", package_part(name));
                    c.add(format!("{pkg} IS Package"), span.clone());
                    c.add(format!("{d} REQUIRES {pkg}"), span.clone());
                    for line in accepted_lines(dep["detail"].as_str().unwrap_or("")) {
                        let release = format!("{pkg}@{}", package_part(&line));
                        c.add(format!("{release} IS Release"), span.clone());
                        c.add(format!("{release} RELEASE-OF {pkg}"), span.clone());
                        c.add(format!("{d} TAKES {release}"), span.clone());
                    }
                }
            }
        }
        for (path, doc) in docs().filter(|_| links) {
            for (to, lines) in &doc.links {
                c.add(format!("{} LINKS-TO {}", names.document(path), names.document(to)), Some(Span::new(path, *lines)));
            }
        }
        c
    }
}

/// Runs the JSON server over the tree at `root`, reading `files`.
pub fn analyse(root: &Path, files: &[String], server: &[String]) -> Result<Findings, String> {
    let mut client = Client::start(server, root, REQUEST_TIMEOUT)?;
    let root_uri = uri(root);
    client.request(
        "initialize",
        Some(json!({ "processId": std::process::id(), "rootUri": root_uri, "workspaceFolders": [{ "uri": root_uri, "name": "tree" }], "capabilities": {} })),
    )?;
    client.notify("initialized", Some(json!({})))?;
    let mut findings = Findings::default();
    for f in files {
        let text = std::fs::read_to_string(root.join(f)).map_err(|e| format!("{f}: {e}"))?;
        let language = if f.ends_with(".jsonc") { "jsonc" } else { "json" };
        client.notify("textDocument/didOpen", Some(json!({ "textDocument": { "uri": uri(&root.join(f)), "languageId": language, "version": 1, "text": text } })))?;
        findings.docs.insert(f.clone(), Doc { last: text.lines().count().saturating_sub(1) as u32, ..Doc::default() });
    }
    let docs: Vec<Option<Value>> = files.iter().map(|f| Some(json!({ "textDocument": { "uri": uri(&root.join(f)) } }))).collect();
    for (f, listed) in files.iter().zip(client.requests("textDocument/documentSymbol", docs.clone())?) {
        findings.docs.get_mut(f).unwrap().symbols = listed.as_array().cloned().unwrap_or_default();
    }
    for (f, links) in files.iter().zip(client.requests("textDocument/documentLink", docs)?) {
        let doc = findings.docs.get_mut(f).unwrap();
        for link in links.as_array().into_iter().flatten() {
            let (Some(to), Some(lines)) = (link["target"].as_str().and_then(|t| path_of(t, root, files)), lines_of(link)) else { continue };
            doc.links.push((to, lines));
        }
    }
    client.shutdown();
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TSCONFIG: &str = r#"{
  // the shared options
  "$schema": "https://json.schemastore.org/tsconfig",
  "extends": "./tsconfig.base",
  "compilerOptions": { "strict": true, "paths": { "@x/*": ["src/*"], }, },
  "references": [{ "path": "./packages/core" }, { "path": "../outside" }],
  /* trailing commas are fine */
}
"#;

    #[test]
    fn jsonc_parses_with_spans() {
        let root = parse(TSCONFIG).unwrap();
        let extends = root.get("extends").unwrap();
        assert_eq!(extends.as_str(), Some("./tsconfig.base"));
        assert_eq!((extends.start, extends.end), (Pos { line: 3, col: 13 }, Pos { line: 3, col: 30 }));
        assert_eq!(root.to_value()["compilerOptions"]["paths"]["@x/*"], json!(["src/*"]));
        assert_eq!(root.to_value()["compilerOptions"]["strict"], json!(true));
        assert!(parse("{ \"a\": 1 } x").is_err());
        assert!(parse("{ \"a\" 1 }").unwrap_err().contains("line 1"));
        assert_eq!(parse("[1, -2.5e3, null, \"\\u00e9\"]").unwrap().to_value(), json!([1, -2500.0, null, "é"]));
    }

    #[test]
    fn symbols_are_the_key_tree() {
        let root = parse("{\n  \"name\": \"@acme/web\",\n  \"dependencies\": {\n    \"@acme/core\": \"1.0.0\"\n  }\n}").unwrap();
        let s = symbols(&root);
        assert_eq!(s[0]["name"], "name");
        assert_eq!(s[0]["detail"], "@acme/web");
        assert_eq!(s[0]["kind"], 15);
        assert_eq!(s[0]["selectionRange"], range(Pos { line: 1, col: 2 }, Pos { line: 1, col: 8 }));
        assert_eq!(s[1]["range"], range(Pos { line: 2, col: 2 }, Pos { line: 4, col: 3 }));
        assert_eq!(s[1]["children"][0]["name"], "@acme/core");
        assert_eq!(s[1]["children"][0]["detail"], "1.0.0");
    }

    #[test]
    fn links_name_files_of_the_workspace() {
        let ws = crate::Scratch::new().unwrap();
        let w = &ws.0;
        std::fs::create_dir_all(w.join("repo/packages/core")).unwrap();
        std::fs::write(w.join("repo/tsconfig.base.json"), "{}").unwrap();
        std::fs::write(w.join("repo/packages/core/tsconfig.json"), "{}").unwrap();
        std::fs::write(w.join("outside.json"), "{}").unwrap();
        let root = parse(TSCONFIG).unwrap();
        assert_eq!(named(&root).into_iter().map(|(t, _)| t).collect::<Vec<_>>(), ["https://json.schemastore.org/tsconfig", "./tsconfig.base", "./packages/core", "../outside"]);
        let repo = w.join("repo").canonicalize().unwrap();
        let got = links(&root, &repo, &repo);
        let targets: Vec<&str> = got.as_array().unwrap().iter().map(|l| l["target"].as_str().unwrap()).collect();
        assert_eq!(targets, [uri(&repo.join("tsconfig.base.json")), uri(&repo.join("packages/core/tsconfig.json"))], "a URL and a file outside the workspace are not links");
        assert_eq!(got[0]["range"], range(Pos { line: 3, col: 13 }, Pos { line: 3, col: 30 }));
    }

    #[test]
    fn versions_are_on_release_lines_and_ranges_accept_them() {
        assert_eq!(release_line("2.10.1").as_deref(), Some("2"));
        assert_eq!(release_line("0.15.0").as_deref(), Some("0.15"));
        assert_eq!(release_line("0.0.3").as_deref(), Some("0.0.3"));
        assert_eq!(release_line("1.0.0-beta.2").as_deref(), Some("1"));
        assert_eq!(release_line("1.x"), None);
        let accepts = |r: &str| accepted_lines(r);
        assert_eq!(accepts("^2.4.0"), ["2"]);
        assert_eq!(accepts("^0.14.2"), ["0.14"]);
        assert_eq!(accepts("^0.0.3"), ["0.0.3"]);
        assert_eq!(accepts("~0.9.1"), ["0.9"]);
        assert_eq!(accepts("0.9.x"), ["0.9"]);
        assert_eq!(accepts("1.x || ^2.0.0 || ^2.1.0"), ["1", "2"]);
        assert_eq!(accepts("1.4.2"), ["1"]);
        assert_eq!(accepts("v0.3.1"), ["0.3"]);
        for none in ["~1.2.3", ">=1.0.0", "*", "latest", "workspace:*", "file:../x", "git+https://x", "^0", "^0.0", "0.x", ""] {
            assert!(accepts(none).is_empty(), "{none}");
        }
    }

    #[test]
    fn package_manifests_become_packages() {
        let sym = |text: &str| symbols(&parse(text).unwrap()).as_array().unwrap().clone();
        let web = "{\n  \"name\": \"@acme/web\",\n  \"dependencies\": {\n    \"@acme/core\": \"1.0.0\"\n  },\n  \"devDependencies\": { \"left pad\": \"workspace:*\" }\n}\n";
        let f = Findings {
            docs: [
                ("packages/web/package.json".to_string(), Doc { last: 6, symbols: sym(web), links: vec![] }),
                ("tsconfig.json".to_string(), Doc { last: 2, symbols: vec![], links: vec![("tsconfig.base.json".to_string(), Lines::one(1))] }),
                ("tsconfig.base.json".to_string(), Doc { last: 0, symbols: vec![], links: vec![] }),
            ]
            .into(),
        };
        let revs: crate::Revs = f.docs.keys().map(|p| (p.clone(), (format!("doc:t/{p}"), "f1".to_string()))).collect();
        assert_eq!(
            f.claims(&Names::new("t", crate::Language::Json)).render(&revs),
            "doc:t/packages/web/package.json IS Document @src:doc:t/packages/web/package.json@f1#L1-L7
doc:t/tsconfig.base.json IS Document @src:doc:t/tsconfig.base.json@f1#L1-L1
doc:t/tsconfig.json IS Document @src:doc:t/tsconfig.json@f1#L1-L3
pkg:npm/@acme/web IS Package @src:doc:t/packages/web/package.json@f1#L2-L2
doc:t/packages/web/package.json PROVIDES pkg:npm/@acme/web @src:doc:t/packages/web/package.json@f1#L2-L2
pkg:npm/@acme/core IS Package @src:doc:t/packages/web/package.json@f1#L4-L4
doc:t/packages/web/package.json REQUIRES pkg:npm/@acme/core @src:doc:t/packages/web/package.json@f1#L4-L4
pkg:npm/@acme/core@1 IS Release @src:doc:t/packages/web/package.json@f1#L4-L4
pkg:npm/@acme/core@1 RELEASE-OF pkg:npm/@acme/core @src:doc:t/packages/web/package.json@f1#L4-L4
doc:t/packages/web/package.json TAKES pkg:npm/@acme/core@1 @src:doc:t/packages/web/package.json@f1#L4-L4
pkg:npm/left_pad IS Package @src:doc:t/packages/web/package.json@f1#L6-L6
doc:t/packages/web/package.json REQUIRES pkg:npm/left_pad @src:doc:t/packages/web/package.json@f1#L6-L6
doc:t/tsconfig.json LINKS-TO doc:t/tsconfig.base.json @src:doc:t/tsconfig.json@f1#L2-L2"
        );
    }
}
