//! A repository's tree, cut into segments for phased extraction.
//!
//! One commit of a large repository is too much for one extractor run, so
//! `extractor:segment` (`taggart-lsp --phase segment`, which starts no
//! server) cuts the tree, a `repo:<name>` revision, into segments of at most
//! [`CAP`] files of one language each ([`segments`]), and records two
//! revisions for each, both reading the tree's:
//!
//! - `seg:<tree>/<language>/<dir>`, a ustar archive of the files the segment
//!   owns, the configs that say how they are read, and [`MANIFEST`] naming
//!   the tree and the owned files. The first pass (`--phase decl`) reads it
//!   and reports what the owned files are and declare, and what they export
//!   as the language marks it: what rests on no other file
//!   ([`crate::code::Findings::declared`]).
//! - `link:<tree>/<language>/<dir>`, a [`Manifest`] of the files the second
//!   pass reads: the owned files, every file they depend on, transitively,
//!   as far as a static reading of their text can tell, and the configs,
//!   each with its hash. The second pass (`--phase link`) reads those files
//!   from the tree (the revision's input, its context) and reports what the
//!   owned files use and implement, and what is offered because they use it
//!   ([`crate::code::Findings::linked`]).
//!
//! A segment is a directory of a program's files ([`crate::program`]), of a
//! Rust crate's, of JSON documents, or of Terraform files, split further while it holds more
//! than the cap, and named by the directory, with `~<program>` when two
//! programs have files there. Each revision is named by its content (`s` or
//! `l` and 12 hex of its sha256), so a segment none of whose files changed
//! keeps its revisions and is not read again, and the union of every
//! segment's claims is what the single-pass extractor reports of the tree.
//!
//! What a file depends on, for TypeScript and JavaScript: what it imports,
//! re-exports or requires (relative, through a config's `paths` and
//! `baseUrl`, or a package of the tree by its `package.json` name), its
//! `/// <reference path>`s, the AMD modules it names ([`crate::amd`]), what
//! it calls through a dispatching RESTlet ([`crate::rpc`]) and the RESTlet,
//! the libraries an SDF record loads beside it, and every file of a page
//! it is in, or every script of another program whose scripts share their
//! globals. A specifier a config maps that names no file of the tree stands
//! for every file of the program. For Rust, its crate and the crates it
//! depends on by path; for JSON, the documents it links to; for Terraform,
//! every file of its directory (its module) and of the directories the
//! module's calls take modules from ([`crate::terraform::module_dirs`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use serde_json::Value;
use taggart_source_sdk::{Output, Produced, RevPoint, Revision};

use crate::amd::{self, Tok};
use crate::{all_files, id_part, json, join, karma, parent, program, rpc, rust, sdf, terraform, tree_part, unpack, Language, Scratch};

/// The most files a segment owns.
pub const CAP: usize = 400;

/// Where a segment's archive names its tree and the files it owns.
pub const MANIFEST: &str = ".taggart/segment.json";

/// The languages read in segments.
pub const LANGUAGES: [Language; 4] = [Language::TypeScript, Language::Json, Language::Rust, Language::Terraform];

/// A segment, as its revisions describe it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// The tree's node, which names the nodes inside it.
    pub tree: String,
    /// `ts`, `json`, `rust` or `terraform`.
    pub language: String,
    /// The program its files are read in, for TypeScript and JavaScript.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub program: String,
    /// The files it owns, sorted.
    pub owns: Vec<String>,
    /// The second pass's: each file it reads, with 12 hex of its sha256.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, String>,
}

impl Manifest {
    pub fn language(&self) -> Result<Language, String> {
        Language::from_flag(&self.language).filter(|l| LANGUAGES.contains(l)).ok_or_else(|| format!("a segment's language is ts, json, rust or terraform, not {:?}", self.language))
    }

    pub fn owned(&self) -> BTreeSet<String> {
        self.owns.iter().cloned().collect()
    }
}

/// One segment of a tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub language: Language,
    pub program: String,
    /// What tells it from the language's other segments: the directory its
    /// files are under, and more where that is not enough.
    pub label: String,
    pub owns: BTreeSet<String>,
    /// What the first pass reads besides: the configs that say how the
    /// owned files are read.
    pub configs: BTreeSet<String>,
    /// What the second pass reads: the owned files, what they depend on,
    /// and the configs.
    pub reads: BTreeSet<String>,
}

impl Segment {
    /// The part of its nodes' names after `seg:` and `link:`.
    pub fn name(&self, tree: &str) -> String {
        format!("{}/{}/{}", tree_part(tree), self.language.flag(), id_part(&self.label))
    }
}

/// 12 hex of the sha256 of `bytes`.
pub fn hash12(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// `extractor:segment`: cuts the tree `input` (a ustar archive) into
/// segments of at most `cap` files, and reports each one's `seg:` and
/// `link:` revisions, both reading `input`, and that each `IS Segment`.
pub fn segment(input: &Revision, cap: usize) -> Result<Output, String> {
    if input.content.get(257..262) != Some(b"ustar".as_slice()) {
        return Err(format!("{}@{} is not a source tree: extractor:segment reads a ustar archive", input.node, input.rev));
    }
    if input.node.contains('/') {
        return Err(format!("{}: a repository's node holds no `/`, so its segments' names say where their language is", input.node));
    }
    let scratch = Scratch::new()?;
    unpack(&input.content, &scratch.0)?;
    let root = &scratch.0;
    let read = |p: &str| std::fs::read(root.join(p)).map_err(|e| format!("{p}: {e}"));
    let from = vec![RevPoint { node: input.node.clone(), rev: input.rev.clone() }];
    let mut hashes: BTreeMap<String, String> = BTreeMap::new();
    let mut claims = Vec::new();
    let mut revisions = Vec::new();
    for s in segments(root, cap)? {
        let name = s.name(&input.node);
        let manifest = Manifest { tree: input.node.clone(), language: s.language.flag().into(), program: s.program.clone(), owns: s.owns.iter().cloned().collect(), files: BTreeMap::new() };
        let mut entries = Vec::new();
        for p in s.owns.iter().chain(&s.configs) {
            entries.push((p.clone(), read(p)?));
        }
        entries.push((MANIFEST.to_string(), serde_json::to_vec(&manifest).map_err(|e| e.to_string())?));
        let pack = ustar(&entries)?;
        let mut files = BTreeMap::new();
        for p in &s.reads {
            if !hashes.contains_key(p) {
                hashes.insert(p.clone(), hash12(&read(p)?));
            }
            files.insert(p.clone(), hashes[p].clone());
        }
        let link = serde_json::to_vec(&Manifest { files, ..manifest }).map_err(|e| e.to_string())?;
        for (node, rev, content) in [(format!("seg:{name}"), format!("s{}", hash12(&pack)), pack), (format!("link:{name}"), format!("l{}", hash12(&link)), link)] {
            claims.push(format!("{node} IS Segment"));
            revisions.push(Produced { node, rev, parents: Vec::new(), content, inputs: from.clone() });
        }
    }
    Ok(Output { claims: claims.join("\n"), revisions })
}

/// The revision that empties a segment the tree no longer has: for a
/// `seg:` node an archive of a manifest that owns nothing, for a `link:`
/// node the manifest itself. A pass over it reports nothing, so its run
/// retracts what the segment reported. `None` for a node that is neither.
pub fn tombstone(node: &str, tree: &str) -> Option<(String, Vec<u8>)> {
    let (kind, rest) = node.split_once(':')?;
    let language = rest.strip_prefix(&format!("{}/", tree_part(tree)))?.split('/').next()?;
    let manifest = serde_json::to_vec(&Manifest { tree: tree.into(), language: language.into(), ..Manifest::default() }).ok()?;
    match kind {
        "seg" => {
            let pack = ustar(&[(MANIFEST.to_string(), manifest)]).ok()?;
            Some((format!("s{}", hash12(&pack)), pack))
        }
        "link" => Some((format!("l{}", hash12(&manifest)), manifest)),
        _ => None,
    }
}

/// Whether `node` is a `seg:` or `link:` node of `tree`.
pub fn of_tree(node: &str, tree: &str) -> bool {
    let inner = format!("{}/", tree_part(tree));
    node.strip_prefix("seg:").or_else(|| node.strip_prefix("link:")).is_some_and(|rest| rest.starts_with(&inner))
}

/// The extractor that reads a `seg:` or `link:` node of `tree`: its
/// language's decl pass for a `seg:` node, its link pass for a `link:` one.
pub fn extractor(node: &str, tree: &str) -> Option<String> {
    let (kind, rest) = node.split_once(':')?;
    let flag = rest.strip_prefix(&format!("{}/", tree_part(tree)))?.split('/').next()?;
    let language = LANGUAGES.into_iter().find(|l| l.flag() == flag)?;
    let phase = match kind {
        "seg" => "decl",
        "link" => "link",
        _ => return None,
    };
    Some(match language {
        Language::TypeScript => format!("extractor:lsp-{phase}"),
        other => format!("extractor:lsp-{}-{phase}", other.flag()),
    })
}

/// A ustar archive of `entries` (path and content), sorted by path, each a
/// regular file with mode 0644, owner 0 and time 0: the same entries give
/// the same bytes.
pub fn ustar(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let mut sorted: Vec<&(String, Vec<u8>)> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut b = tar::Builder::new(Vec::new());
    for (path, bytes) in sorted {
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(tar::EntryType::Regular);
        h.set_size(bytes.len() as u64);
        h.set_mode(0o644);
        h.set_mtime(0);
        h.set_uid(0);
        h.set_gid(0);
        b.append_data(&mut h, path, bytes.as_slice()).map_err(|e| format!("{path}: {e}"))?;
    }
    b.into_inner().map_err(|e| e.to_string())
}

/// The segments of the tree at `root`, each owning at most `cap` files:
/// TypeScript and JavaScript's (with an SDF project's records), JSON's,
/// Rust's, then Terraform's.
pub fn segments(root: &Path, cap: usize) -> Result<Vec<Segment>, String> {
    let all = all_files(root)?;
    let mut out = typescript(root, &all, cap)?;
    out.extend(json_segments(root, &all, cap)?);
    out.extend(rust_segments(root, &all, cap)?);
    out.extend(terraform_segments(root, &all, cap)?);
    let exists: BTreeSet<&str> = all.iter().map(String::as_str).collect();
    for s in &mut out {
        s.reads.retain(|p| exists.contains(p.as_str()));
        s.configs.retain(|p| exists.contains(p.as_str()));
    }
    Ok(out)
}

/// The directory every one of `files` is under.
fn common_dir<'a>(files: impl IntoIterator<Item = &'a String>) -> String {
    let mut common: Option<Vec<&str>> = None;
    for f in files {
        let dirs: Vec<&str> = parent(f).split('/').filter(|p| !p.is_empty()).collect();
        common = Some(match common {
            None => dirs,
            Some(c) => c.iter().zip(&dirs).take_while(|(a, b)| a == b).map(|(a, _)| *a).collect(),
        });
    }
    common.unwrap_or_default().join("/")
}

fn label(dir: &str) -> String {
    if dir.is_empty() { ".".into() } else { dir.to_string() }
}

/// Cuts `files`, all under `dir`, into groups of at most `cap`, each with
/// its label: a directory that holds no more is one group; a larger one is
/// cut into its own files and its subdirectories, which are cut in turn
/// when they hold more and otherwise packed, in order, into groups that
/// hold no more, each named by its first.
fn split(dir: &str, files: Vec<String>, cap: usize, out: &mut Vec<(String, BTreeSet<String>)>) {
    let cap = cap.max(1);
    if files.len() <= cap {
        out.push((label(dir), files.into_iter().collect()));
        return;
    }
    let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    let mut direct = Vec::new();
    let mut subs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in files {
        match f[prefix.len()..].split_once('/') {
            Some((d, _)) => subs.entry(format!("{prefix}{d}")).or_default().push(f),
            None => direct.push(f),
        }
    }
    let mut items: Vec<(String, Vec<String>)> = Vec::new();
    for (i, chunk) in direct.chunks(cap).enumerate() {
        let name = if i == 0 { label(dir) } else { format!("{}~{}", label(dir), chunk[0].rsplit('/').next().unwrap_or("")) };
        items.push((name, chunk.to_vec()));
    }
    let mut bin: Option<(String, Vec<String>)> = None;
    let flush = |bin: &mut Option<(String, Vec<String>)>, out: &mut Vec<(String, BTreeSet<String>)>| {
        if let Some((l, fs)) = bin.take() {
            out.push((l, fs.into_iter().collect()));
        }
    };
    let pack = |(name, fs): (String, Vec<String>), bin: &mut Option<(String, Vec<String>)>, out: &mut Vec<(String, BTreeSet<String>)>| {
        if bin.as_ref().is_some_and(|(_, b)| b.len() + fs.len() > cap) {
            flush(bin, out);
        }
        match bin {
            Some((_, b)) => b.extend(fs),
            None => *bin = Some((name, fs)),
        }
    };
    for item in items {
        pack(item, &mut bin, out);
    }
    for (sub, fs) in subs {
        if fs.len() > cap {
            split(&sub, fs, cap, out);
        } else {
            pack((sub, fs), &mut bin, out);
        }
    }
    flush(&mut bin, out);
}

/// Groups as segments of `language`, each label told from the others by
/// its program where two share one.
fn name_groups(language: Language, groups: Vec<(String, String, BTreeSet<String>)>) -> Vec<Segment> {
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, l, _) in &groups {
        *count.entry(l.as_str()).or_default() += 1;
    }
    let dup: BTreeSet<String> = count.into_iter().filter(|(_, n)| *n > 1).map(|(l, _)| l.to_string()).collect();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    groups
        .into_iter()
        .map(|(program, l, owns)| {
            let mut label = if dup.contains(&l) { format!("{l}~{}", program.trim_end_matches('/')) } else { l };
            let n = seen.entry(label.clone()).or_default();
            *n += 1;
            if *n > 1 {
                label = format!("{label}~{n}");
            }
            Segment { language, program, label, owns, configs: BTreeSet::new(), reads: BTreeSet::new() }
        })
        .collect()
}

fn texts_of(root: &Path, files: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut texts = BTreeMap::new();
    for f in files {
        let bytes = std::fs::read(root.join(f)).map_err(|e| format!("{f}: {e}"))?;
        texts.insert(f.clone(), String::from_utf8(bytes).unwrap_or_else(|e| e.into_bytes().iter().map(|&b| b as char).collect()));
    }
    Ok(texts)
}

/// Each file and every file it depends on, transitively.
fn closure(start: &BTreeSet<String>, reads: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    let mut seen = start.clone();
    let mut todo: Vec<String> = start.iter().cloned().collect();
    while let Some(f) = todo.pop() {
        for g in reads.get(&f).into_iter().flatten() {
            if seen.insert(g.clone()) {
                todo.push(g.clone());
            }
        }
    }
    seen
}

/// A TypeScript or JavaScript config, and the configs it extends that are
/// files of the tree, nearest first.
fn config_chain(root: &Path, config: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let mut next = vec![config.to_string()];
    while let Some(c) = next.pop() {
        if out.len() >= 8 || out.iter().any(|(p, _)| *p == c) {
            continue;
        }
        let Some(value) = std::fs::read_to_string(root.join(&c)).ok().and_then(|t| json::parse(&t).ok()).map(|n| n.to_value()) else { continue };
        let extends: Vec<String> = match value.get("extends") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
            _ => Vec::new(),
        };
        for e in extends.iter().rev().filter(|e| e.starts_with('.')) {
            if let Some(mut base) = join(parent(&c), e) {
                if !base.ends_with(".json") {
                    base.push_str(".json");
                }
                if root.join(&base).is_file() {
                    next.push(base);
                }
            }
        }
        out.push((c, value));
    }
    out
}

/// How a config maps bare specifiers: its `baseUrl`, and its `paths` with
/// the directory they are relative to.
#[derive(Default)]
struct Options {
    base: Option<String>,
    paths: Vec<(String, Vec<String>)>,
    paths_dir: String,
}

fn options(chain: &[(String, Value)]) -> Options {
    let mut o = Options::default();
    let mut paths_from: Option<String> = None;
    for (config, value) in chain {
        let dir = parent(config);
        if o.base.is_none() {
            o.base = value.pointer("/compilerOptions/baseUrl").and_then(Value::as_str).and_then(|b| join(dir, b));
        }
        if paths_from.is_none() {
            if let Some(paths) = value.pointer("/compilerOptions/paths").and_then(Value::as_object) {
                o.paths = paths.iter().map(|(k, v)| (k.clone(), v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect())).collect();
                paths_from = Some(dir.to_string());
            }
        }
    }
    o.paths_dir = o.base.clone().or(paths_from).unwrap_or_default();
    o
}

/// What a specifier names.
pub(crate) enum Resolved {
    Files(Vec<String>),
    /// Nothing of the tree: a package outside it, an asset.
    Outside,
    /// A config maps it, and to no file of the tree.
    Unknown,
}

/// Resolves module specifiers against the files of a tree.
pub(crate) struct Specifiers<'a> {
    root: &'a Path,
    all: BTreeSet<&'a str>,
    configs: Vec<&'a String>,
    options: BTreeMap<String, Options>,
    /// Each package of the tree: its `package.json` name and directory.
    pub(crate) packages: Vec<(String, String)>,
}

const SOURCE_EXTENSIONS: [&str; 11] = ["", ".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts", ".json"];
const INDEXES: [&str; 6] = ["index.ts", "index.tsx", "index.d.ts", "index.js", "index.jsx", "index.mjs"];

impl<'a> Specifiers<'a> {
    pub(crate) fn new(root: &'a Path, all: &'a [String]) -> Specifiers<'a> {
        let configs: Vec<&String> = all.iter().filter(|f| program::is_config(f)).collect();
        let options = configs.iter().map(|c| (c.to_string(), options(&config_chain(root, c)))).collect();
        let mut packages = Vec::new();
        for p in all.iter().filter(|f| *f == "package.json" || f.ends_with("/package.json")) {
            let name = std::fs::read_to_string(root.join(p)).ok().and_then(|t| json::parse(&t).ok()).and_then(|n| n.get("name").and_then(|n| n.as_str()).map(str::to_string));
            if let Some(name) = name.filter(|n| !n.is_empty()) {
                packages.push((name, parent(p).to_string()));
            }
        }
        Specifiers { root, all: all.iter().map(String::as_str).collect(), configs, options, packages }
    }

    /// The files of the tree a module path may be, with or without its
    /// extension, or as a directory's index.
    fn candidates(&self, base: &str) -> Vec<String> {
        let mut out: Vec<String> = SOURCE_EXTENSIONS.iter().map(|e| format!("{base}{e}")).collect();
        out.extend(INDEXES.iter().filter_map(|i| join(base, i)));
        for (js, ts) in [(".js", [".ts", ".tsx", ".d.ts"]), (".jsx", [".tsx", ".tsx", ".tsx"]), (".mjs", [".mts", ".d.mts", ".d.mts"]), (".cjs", [".cts", ".d.cts", ".d.cts"])] {
            if let Some(stem) = base.strip_suffix(js) {
                out.extend(ts.iter().map(|e| format!("{stem}{e}")));
            }
        }
        out.retain(|c| self.all.contains(c.as_str()));
        out.sort();
        out.dedup();
        out
    }

    fn under(&self, dir: &str) -> Vec<String> {
        let prefix = format!("{dir}/");
        self.all.iter().filter(|f| dir.is_empty() || f.starts_with(&prefix)).map(|f| f.to_string()).collect()
    }

    /// A package's entry points: what its `package.json` names, or its index.
    pub(crate) fn entry(&self, dir: &str) -> Vec<String> {
        let manifest = join(dir, "package.json").unwrap_or_default();
        let value = std::fs::read_to_string(self.root.join(&manifest)).ok().and_then(|t| json::parse(&t).ok()).map(|n| n.to_value()).unwrap_or(Value::Null);
        let mut out = Vec::new();
        for key in ["types", "typings", "module", "main", "source", "browser"] {
            if let Some(p) = value.get(key).and_then(Value::as_str).and_then(|p| join(dir, p)) {
                out.extend(self.candidates(&p));
            }
        }
        out.extend(self.candidates(dir));
        out.extend(join(dir, "src/index").map(|p| self.candidates(&p)).unwrap_or_default());
        out.sort();
        out.dedup();
        out
    }

    pub(crate) fn resolve(&self, from: &str, spec: &str) -> Resolved {
        if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
            return match join(parent(from), spec) {
                Some(base) => Resolved::Files(self.candidates(&base)),
                None => Resolved::Outside,
            };
        }
        if spec.is_empty() || spec.starts_with('/') || spec.contains("://") || spec.contains('!') {
            return Resolved::Outside;
        }
        let mut mapped = false;
        if let Some(o) = program::nearest_config(from, &self.configs).and_then(|c| self.options.get(c.as_str())) {
            for (pattern, substitutes) in &o.paths {
                let captured = match pattern.split_once('*') {
                    Some((pre, post)) => spec.strip_prefix(pre).and_then(|r| r.strip_suffix(post)),
                    None => (spec == pattern).then_some(""),
                };
                let Some(captured) = captured else { continue };
                mapped = true;
                let found: Vec<String> = substitutes.iter().filter_map(|s| join(&o.paths_dir, &s.replace('*', captured))).flat_map(|b| self.candidates(&b)).collect();
                if !found.is_empty() {
                    return Resolved::Files(found);
                }
            }
            if let Some(found) = o.base.as_deref().and_then(|b| join(b, spec)).map(|b| self.candidates(&b)).filter(|f| !f.is_empty()) {
                return Resolved::Files(found);
            }
        }
        for (name, dir) in &self.packages {
            let sub = if spec == name { Some("") } else { spec.strip_prefix(name.as_str()).and_then(|r| r.strip_prefix('/')) };
            let Some(sub) = sub else { continue };
            let mut found = if sub.is_empty() { self.entry(dir) } else { Vec::new() };
            if !sub.is_empty() {
                for base in [join(dir, sub), join(dir, &format!("src/{sub}"))].into_iter().flatten() {
                    found.extend(self.candidates(&base));
                }
            }
            return Resolved::Files(if found.is_empty() { self.under(dir) } else { found });
        }
        if mapped { Resolved::Unknown } else { Resolved::Outside }
    }
}

/// The module specifiers a file's text names: what it imports, re-exports,
/// requires or imports dynamically, and its `/// <reference path>`s.
fn specifiers(text: &str) -> Vec<String> {
    let toks = amd::tokens(text);
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let Tok::Str(s) = &t.tok else { continue };
        let back = |k: usize| i.checked_sub(k).map(|j| &toks[j].tok);
        let named = match (back(1), back(2)) {
            (Some(Tok::Ident(w)), _) => w == "from" || w == "import",
            (Some(Tok::Punct('(')), Some(Tok::Ident(w))) => w == "require" || w == "import",
            _ => false,
        };
        if named {
            out.push(s.clone());
        }
    }
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("///") else { continue };
        let Some(at) = rest.find("path=") else { continue };
        let rest = &rest[at + 5..];
        let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
        if let Some(end) = rest[1..].find(quote) {
            let p = &rest[1..1 + end];
            out.push(if p.starts_with('.') { p.to_string() } else { format!("./{p}") });
        }
    }
    out
}

/// TypeScript and JavaScript's segments: each program's files, and an SDF
/// project's records.
fn typescript(root: &Path, all: &[String], cap: usize) -> Result<Vec<Segment>, String> {
    let files: Vec<String> = all.iter().filter(|f| Language::TypeScript.reads(f)).cloned().collect();
    let project = sdf::Project::read(root)?;
    if files.is_empty() && project.records.is_empty() {
        return Ok(Vec::new());
    }
    let texts = texts_of(root, &files)?;
    let (programs, pages) = program::programs(root, all, &files, &texts, &project)?;

    let mut groups = Vec::new();
    for p in &programs {
        let mut g = Vec::new();
        split(&common_dir(&p.owns), p.owns.iter().cloned().collect(), cap, &mut g);
        groups.extend(g.into_iter().map(|(l, owns)| (p.name.clone(), l, owns)));
    }
    let records: BTreeSet<String> = project.records.iter().map(|r| r.path.clone()).collect();
    if !records.is_empty() {
        let mut g = Vec::new();
        split(&common_dir(&records), records.iter().cloned().collect(), cap, &mut g);
        groups.extend(g.into_iter().map(|(l, owns)| ("records".to_string(), l, owns)));
    }
    let mut segments = name_groups(Language::TypeScript, groups);

    let specs = Specifiers::new(root, all);
    let mut reads: BTreeMap<String, BTreeSet<String>> = files.iter().map(|f| (f.clone(), BTreeSet::new())).collect();
    let owner: BTreeMap<&str, &program::Program> = programs.iter().flat_map(|p| p.owns.iter().map(move |f| (f.as_str(), p))).collect();
    for f in &files {
        for spec in specifiers(&texts[f]) {
            match specs.resolve(f, &spec) {
                Resolved::Files(found) => reads.get_mut(f).unwrap().extend(found),
                Resolved::Outside => {}
                Resolved::Unknown => reads.get_mut(f).unwrap().extend(owner.get(f.as_str()).into_iter().flat_map(|p| p.files.iter().cloned())),
            }
        }
    }
    let found = amd::scan(root, &files, &texts, &project.cabinet, &pages)?;
    for ((f, target), _) in &found.deps {
        if let amd::Target::Module(b) = target {
            reads.entry(f.clone()).or_default().insert(b.clone());
        }
    }
    let resolver = amd::Resolver::new(&project.cabinet, &files);
    for f in files.iter().filter(|f| f.ends_with(".js")) {
        if let Some(config) = amd::config_tag(&texts[f]).and_then(|tag| resolver.config_path(f, &tag)) {
            reads.get_mut(f).unwrap().insert(config);
        }
    }
    let dispatchers: Vec<String> = rpc::dispatchers(&project, &texts).into_iter().cloned().collect();
    let mut sdf_users: BTreeSet<String> = BTreeSet::new();
    for (f, _, targets) in rpc::targets(&project, &files, &texts) {
        sdf_users.insert(f.clone());
        let r = reads.get_mut(&f).unwrap();
        r.extend(targets);
        r.extend(dispatchers.iter().cloned());
    }
    for (user, _) in project.named(files.iter().filter(|f| f.ends_with(".js")).map(|f| (f, amd::tokens(&texts[f])))).keys() {
        sdf_users.insert(user.clone());
    }
    for p in &programs {
        let scripts: BTreeSet<String> = match p.page {
            true => p.files.clone(),
            false => p.files.iter().filter(|f| !program::is_module(&texts[*f]) && amd::parse(&texts[*f]).define.is_none()).cloned().collect(),
        };
        if scripts.is_empty() {
            continue;
        }
        for f in &p.owns {
            let beside = project.beside(f).filter(|_| !p.page);
            if beside.is_some() {
                sdf_users.insert(f.clone());
            }
            reads.get_mut(f).unwrap().extend(beside.cloned().unwrap_or_else(|| scripts.clone()));
        }
    }

    // What every second pass reads: how files are read and resolved.
    let mut support: BTreeSet<String> = BTreeSet::new();
    for c in all.iter().filter(|f| program::is_config(f)) {
        support.extend(config_chain(root, c).into_iter().map(|(p, _)| p));
    }
    support.extend(all.iter().filter(|f| *f == "package.json" || f.ends_with("/package.json")).cloned());
    support.extend(all.iter().filter(|f| [".d.ts", ".d.mts", ".d.cts"].iter().any(|e| f.ends_with(e)) && !f.split('/').any(|p| p == "node_modules")).cloned());
    support.extend(all.iter().filter(|f| sdf::is_config(f)).cloned());
    let cabinet = format!("{}/", project.cabinet);
    if !project.cabinet.is_empty() {
        support.extend(all.iter().find(|f| f.starts_with(&cabinet)).cloned());
    }
    for run in karma::runs(&files, &texts) {
        support.insert(run.settings);
    }
    support.extend(files.iter().filter(|f| f.rsplit('/').next().is_some_and(|n| n.starts_with("karma.conf."))).cloned());

    let configs: Vec<&String> = all.iter().filter(|f| program::is_config(f)).collect();
    for s in &mut segments {
        let mut start = s.owns.clone();
        let owns_records = s.program == "records";
        if owns_records {
            for r in project.records.iter().filter(|r| s.owns.contains(&r.path)) {
                start.extend(r.scripts.iter().map(|(f, _)| f.clone()).filter(|f| texts.contains_key(f)));
            }
        }
        let mut r = closure(&start, &reads);
        r.extend(support.iter().cloned());
        if owns_records || s.owns.iter().any(|f| sdf_users.contains(f)) {
            r.extend(records.iter().cloned());
        }
        s.reads = r;
        for f in &s.owns {
            if let Some(c) = program::nearest_config(f, &configs) {
                s.configs.extend(config_chain(root, c).into_iter().map(|(p, _)| p));
            }
        }
        if owns_records {
            s.configs.extend(all.iter().filter(|f| sdf::is_config(f)).cloned());
        }
        s.configs.retain(|c| !s.owns.contains(c));
    }
    Ok(segments)
}

/// JSON's segments: the documents of each directory.
fn json_segments(root: &Path, all: &[String], cap: usize) -> Result<Vec<Segment>, String> {
    let files: Vec<String> = all.iter().filter(|f| Language::Json.reads(f)).cloned().collect();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut groups = Vec::new();
    split(&common_dir(&files), files.clone(), cap, &mut groups);
    let mut segments = name_groups(Language::Json, groups.into_iter().map(|(l, owns)| (String::new(), l, owns)).collect());
    let known: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    let workspace = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    for s in &mut segments {
        s.reads = s.owns.clone();
        for f in &s.owns {
            let Some(doc) = std::fs::read_to_string(root.join(f)).ok().and_then(|t| json::parse(&t).ok()) else { continue };
            for (target, _) in json::named(&doc) {
                let Some(found) = json::target(root, &root.join(parent(f)), target) else { continue };
                let Ok(rel) = found.strip_prefix(&workspace) else { continue };
                let rel = rel.to_string_lossy().replace('\\', "/");
                if known.contains(rel.as_str()) {
                    s.reads.insert(rel);
                }
            }
        }
    }
    Ok(segments)
}

/// Rust's segments: each crate's files, and the files of no crate by
/// directory. A crate's files read every file of it and of the crates it
/// depends on by path.
fn rust_segments(root: &Path, all: &[String], cap: usize) -> Result<Vec<Segment>, String> {
    let files: Vec<String> = all.iter().filter(|f| Language::Rust.reads(f)).cloned().collect();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let roots = rust::roots(root, all)?;
    let dirs: BTreeSet<String> = roots.iter().map(|r| r.dir.clone()).collect();
    let crate_of = |f: &str| -> Option<String> { dirs.iter().filter(|d| d.is_empty() || f.starts_with(&format!("{d}/"))).max_by_key(|d| d.len()).cloned() };
    let mut by_crate: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
    for f in &files {
        by_crate.entry(crate_of(f)).or_default().push(f.clone());
    }
    let mut deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in &roots {
        deps.entry(r.dir.clone()).or_default().extend(r.deps.iter().map(|(_, d)| d.clone()));
    }
    let manifests: BTreeSet<String> = all.iter().filter(|f| (*f == "Cargo.toml" || f.ends_with("/Cargo.toml")) && !f.split('/').any(|p| p == "target")).cloned().collect();
    let mut groups = Vec::new();
    for (krate, fs) in &by_crate {
        let mut g = Vec::new();
        split(&common_dir(fs), fs.clone(), cap, &mut g);
        groups.extend(g.into_iter().map(|(l, owns)| (krate.clone().unwrap_or_default(), l, owns)));
    }
    let mut segments = name_groups(Language::Rust, groups);
    for s in &mut segments {
        let mut crates: BTreeSet<String> = s.owns.iter().filter_map(|f| crate_of(f)).collect();
        let mut todo: Vec<String> = crates.iter().cloned().collect();
        while let Some(c) = todo.pop() {
            for d in deps.get(&c).into_iter().flatten() {
                if crates.insert(d.clone()) {
                    todo.push(d.clone());
                }
            }
        }
        s.reads = files.iter().filter(|f| crate_of(f).is_some_and(|c| crates.contains(&c))).cloned().collect();
        s.reads.extend(s.owns.iter().cloned());
        s.reads.extend(manifests.iter().cloned());
        let ancestors: BTreeSet<String> = s.owns.iter().flat_map(|f| {
            let mut dirs = Vec::new();
            let mut d = parent(f);
            loop {
                dirs.push(d.to_string());
                if d.is_empty() {
                    break;
                }
                d = parent(d);
            }
            dirs
        }).collect();
        s.configs = manifests.iter().filter(|m| ancestors.contains(parent(m))).cloned().collect();
    }
    Ok(segments)
}

/// Terraform's segments: the files of each directory. A segment's second
/// pass reads every file of its files' directories, and of the directories
/// their calls take modules from.
fn terraform_segments(root: &Path, all: &[String], cap: usize) -> Result<Vec<Segment>, String> {
    let files: Vec<String> = all.iter().filter(|f| Language::Terraform.reads(f)).cloned().collect();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let texts = texts_of(root, &files)?;
    let calls = terraform::module_dirs(texts.iter().map(|(f, t)| (f, t.as_str())));
    let mut groups = Vec::new();
    split(&common_dir(&files), files.clone(), cap, &mut groups);
    let mut segments = name_groups(Language::Terraform, groups.into_iter().map(|(l, owns)| (String::new(), l, owns)).collect());
    for s in &mut segments {
        let mut dirs: BTreeSet<String> = s.owns.iter().map(|f| parent(f).to_string()).collect();
        dirs.extend(calls.iter().filter(|(from, _)| dirs.contains(from)).map(|(_, to)| to.clone()).collect::<Vec<_>>());
        s.reads = files.iter().filter(|f| dirs.contains(parent(f))).cloned().collect();
        s.reads.extend(s.owns.iter().cloned());
    }
    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(ps: &[&str]) -> Vec<String> {
        ps.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn a_large_directory_is_cut_into_its_files_and_subdirectories() {
        let files = paths(&["src/a.ts", "src/b.ts", "src/x/c.ts", "src/x/d.ts", "src/x/e.ts", "src/y/f.ts", "src/z/g.ts"]);
        let mut out = Vec::new();
        split("src", files.clone(), 3, &mut out);
        let got: Vec<(String, Vec<String>)> = out.into_iter().map(|(l, fs)| (l, fs.into_iter().collect())).collect();
        assert_eq!(
            got,
            [
                ("src".to_string(), paths(&["src/a.ts", "src/b.ts"])),
                ("src/x".to_string(), paths(&["src/x/c.ts", "src/x/d.ts", "src/x/e.ts"])),
                ("src/y".to_string(), paths(&["src/y/f.ts", "src/z/g.ts"])),
            ]
        );
        let mut whole = Vec::new();
        split("src", files.clone(), 400, &mut whole);
        assert_eq!(whole.len(), 1);
        let mut ones = Vec::new();
        split("", files.clone(), 1, &mut ones);
        assert_eq!(ones.len(), files.len(), "a cap of one gives each file its own segment");
        let labels: BTreeSet<&String> = ones.iter().map(|(l, _)| l).collect();
        assert_eq!(labels.len(), files.len(), "{ones:?}");
    }

    #[test]
    fn specifiers_are_what_a_file_imports_requires_and_references() {
        let src = r#"/// <reference path="types/globals.d.ts" />
import { a } from './a';
import './side-effect';
export * from "../b";
const c = require('./c');
const d = await import('./d');
import e = require('e');
const s = 'not/a/module';
"#;
        assert_eq!(specifiers(src), ["./a", "./side-effect", "../b", "./c", "./d", "e", "./types/globals.d.ts"]);
    }

    #[test]
    fn a_segment_node_names_the_pass_that_reads_it() {
        assert_eq!(extractor("seg:repo:shop/ts/src", "repo:shop").as_deref(), Some("extractor:lsp-decl"));
        assert_eq!(extractor("link:repo:shop/rust/crates~a", "repo:shop").as_deref(), Some("extractor:lsp-rust-link"));
        assert_eq!(extractor("seg:repo:shop/json/.", "repo:shop").as_deref(), Some("extractor:lsp-json-decl"));
        assert_eq!(extractor("link:repo:shop/terraform/infra", "repo:shop").as_deref(), Some("extractor:lsp-terraform-link"));
        assert_eq!(extractor("seg:repo:shop/csharp/src", "repo:shop"), None, "C# is read in one pass");
        assert_eq!(extractor("seg:repo:other/ts/src", "repo:shop"), None);
        assert!(of_tree("link:repo:shop/ts/src", "repo:shop"));
        assert!(!of_tree("seg:repo:shopping/ts/src", "repo:shop"));
        assert!(!of_tree("mod:repo:shop/src/a.ts", "repo:shop"));
    }

    #[test]
    fn a_pack_is_the_same_bytes_for_the_same_entries() {
        let a = ustar(&[("b.ts".into(), b"b".to_vec()), ("a.ts".into(), b"a".to_vec())]).unwrap();
        let b = ustar(&[("a.ts".into(), b"a".to_vec()), ("b.ts".into(), b"b".to_vec())]).unwrap();
        assert_eq!(a, b);
        assert_eq!(&a[257..262], b"ustar");
    }
}
