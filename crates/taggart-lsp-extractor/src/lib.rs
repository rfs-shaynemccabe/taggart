//! `extractor:lsp` and its siblings: read a source tree through a language
//! server.
//!
//! A revision's content is the tree as a ustar archive (the canonical pack,
//! as `:snapshot` records it). The extractor unpacks it into a scratch
//! directory, never into the taggart workspace, starts the language server
//! there, has it read every file of its [`Language`] (JavaScript and
//! TypeScript in programs: [`program`]), and asks the server what the files
//! declare and use ([`code`], and [`json`] for JSON documents). Terraform
//! starts no server: [`terraform`] parses its files.
//!
//! Every node is named within its tree, so two trees recorded as different
//! nodes never share names: a file `src/billing/ledger.ts` of `app:shop` is
//! `mod:app:shop/src/billing/ledger.ts`, and its declarations are
//! `class:app:shop/src/billing/ledger.ts#Ledger` and the like ([`Names`]).
//! Each module and document is `PART-OF` its tree, which `IS Repository`,
//! so a norm or an owner of the tree, or of a scope the tree is part of,
//! reaches its files ([`Claims::place_in`]).
//!
//! Each file is also written as a revision of its node, named by its
//! content, which recipes that read a module's `content` summarize, and
//! each claim cites the lines it rests on in that revision, as
//! `@src:<file node>@<file rev>#L<first>-L<last>`.
//!
//! The same tree and the same server give the same claims, in the same
//! order.

pub mod amd;
pub mod code;
pub mod csharp;
pub mod glob;
pub mod json;
pub mod karma;
pub mod language;
pub mod lsp;
pub mod packages;
pub mod program;
pub mod rpc;
pub mod rust;
pub mod sdf;
pub mod segment;
pub mod terraform;
pub mod typescript;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};
use taggart_source_sdk::{Output, Produced, RevPoint, Revision};

pub use language::Language;

/// How long the server may take over one request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Where the extractor writes what it adds to the scratch tree: project
/// files the server loads. Never read as part of the tree.
pub const SCRATCH_DIR: &str = ".taggart";

/// Runs over one revision: its content must be a ustar archive of the tree.
/// Reports the claims, and each file it read as a revision of its node.
pub fn extract(input: &Revision, language: Language, server: &[String]) -> Result<Output, String> {
    if input.content.get(257..262) != Some(b"ustar".as_slice()) {
        return Err(format!(
            "{}@{} is not a source tree: {} reads a ustar archive (record one with :snapshot)",
            input.node,
            input.rev,
            language.extractor()
        ));
    }
    let scratch = Scratch::new()?;
    unpack(&input.content, &scratch.0)?;
    let names = Names::new(&input.node, language);
    let files = source_files(&scratch.0, language)?;
    if files.is_empty() {
        return Ok(Output::default());
    }
    let (mut revisions, mut revs) = file_revisions(&scratch.0, &files, &names, input)?;
    let mut claims = match language {
        Language::Json => json::analyse(&scratch.0, &files, server)?.claims(&names),
        Language::Terraform => terraform::analyse(&scratch.0, &files)?.claims(&names),
        _ => {
            let findings = code::analyse(&scratch.0, &files, language, server)?;
            let records: Vec<String> = findings.records.iter().map(|r| r.path.clone()).collect();
            let (more, more_revs) = revisions_of(&scratch.0, &records, |p| names.document(p), input)?;
            revisions.extend(more);
            revs.extend(more_revs);
            findings.claims(&names)
        }
    };
    claims.place_in(names.tree());
    Ok(Output { claims: claims.render(&revs), revisions })
}

/// A segment's first pass ([`segment`]): its content is the segment's
/// archive. Reports what the files it owns are and declare, and each of
/// them (and each record it owns) as a revision of its node, named within
/// the tree its manifest names.
pub fn declare(input: &Revision, server: &[String]) -> Result<Output, String> {
    if input.content.get(257..262) != Some(b"ustar".as_slice()) {
        return Err(format!("{}@{} is not a segment: the first pass reads the archive extractor:segment records", input.node, input.rev));
    }
    let scratch = Scratch::new()?;
    unpack(&input.content, &scratch.0)?;
    let manifest = std::fs::read(scratch.0.join(segment::MANIFEST)).map_err(|e| format!("{}@{} holds no {}: {e}", input.node, input.rev, segment::MANIFEST))?;
    let manifest: segment::Manifest = serde_json::from_slice(&manifest).map_err(|e| format!("{}: {e}", segment::MANIFEST))?;
    let language = manifest.language()?;
    let owned = manifest.owned();
    let names = Names::new(&manifest.tree, language);
    let files: Vec<String> = source_files(&scratch.0, language)?.into_iter().filter(|f| owned.contains(f)).collect();
    let (mut revisions, mut revs) = file_revisions(&scratch.0, &files, &names, input)?;
    let mut claims = match language {
        _ if owned.is_empty() => Claims::default(),
        Language::Json if files.is_empty() => Claims::default(),
        Language::Json => json::analyse(&scratch.0, &files, server)?.declared(&names, &owned),
        Language::Terraform => terraform::analyse(&scratch.0, &files)?.declared(&names, &owned),
        _ => {
            let findings = match files.is_empty() {
                true => code::Findings { records: sdf::Project::read(&scratch.0)?.records, ..code::Findings::default() },
                false => code::analyse(&scratch.0, &files, language, server)?,
            };
            let records: Vec<String> = findings.records.iter().map(|r| r.path.clone()).filter(|p| owned.contains(p)).collect();
            let (more, more_revs) = revisions_of(&scratch.0, &records, |p| names.document(p), input)?;
            revisions.extend(more);
            revs.extend(more_revs);
            findings.declared(&names, &owned)
        }
    };
    claims.place_in(names.tree());
    Ok(Output { claims: claims.render(&revs), revisions })
}

/// A segment's second pass: its content is the segment's [`segment::Manifest`],
/// and its context the tree the manifest was cut from. Reads the files the
/// manifest lists from the tree, and reports what the files it owns use and
/// implement. It writes no revisions: the first pass wrote them.
pub fn link(input: &Revision, server: &[String]) -> Result<Output, String> {
    let manifest: segment::Manifest =
        serde_json::from_slice(&input.content).map_err(|e| format!("{}@{} is not a segment's manifest: {e}", input.node, input.rev))?;
    let language = manifest.language()?;
    let owned = manifest.owned();
    if owned.is_empty() {
        return Ok(Output::default());
    }
    let tree = input.context.iter().find(|t| t.node == manifest.tree).ok_or_else(|| {
        format!("{}@{} reads the tree {}, which it was not given: the extractor must have `HAS context: inputs`", input.node, input.rev, manifest.tree)
    })?;
    if tree.content.get(257..262) != Some(b"ustar".as_slice()) {
        return Err(format!("{}@{} is not a source tree", tree.node, tree.rev));
    }
    let scratch = Scratch::new()?;
    unpack_only(&tree.content, &scratch.0, |p| manifest.files.contains_key(p))?;
    for (p, want) in &manifest.files {
        let got = std::fs::read(scratch.0.join(p)).map(|b| segment::hash12(&b)).map_err(|e| format!("{}@{} has no {p} the manifest lists: {e}", tree.node, tree.rev))?;
        if got != *want {
            return Err(format!("{p} in {}@{} is not the file {}@{} was cut with", tree.node, tree.rev, input.node, input.rev));
        }
    }
    let names = Names::new(&manifest.tree, language);
    let files = source_files(&scratch.0, language)?;
    let (_, mut revs) = file_revisions(&scratch.0, &files, &names, input)?;
    let claims = match language {
        Language::Json => json::analyse(&scratch.0, &files, server)?.linked(&names, &owned),
        Language::Terraform => terraform::analyse(&scratch.0, &files)?.linked(&names, &owned),
        _ => {
            let findings = code::analyse(&scratch.0, &files, language, server)?;
            let records: Vec<String> = findings.records.iter().map(|r| r.path.clone()).collect();
            revs.extend(revisions_of(&scratch.0, &records, |p| names.document(p), input)?.1);
            findings.linked(&names, &owned)
        }
    };
    Ok(Output { claims: claims.render(&revs), revisions: Vec::new() })
}

/// A path or name as part of a node name: characters a name may not hold
/// become `_`.
pub fn id_part(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || "_-/.~".contains(c) { c } else { '_' }).collect()
}

/// A tree's node name as the first part of the names inside it. It keeps
/// single colons between name characters (`app:shop`), which a name may
/// hold, and turns the rest of what [`id_part`] would into `_`.
pub fn tree_part(node: &str) -> String {
    let chars: Vec<char> = node.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let colon = c == ':' && i > 0 && i + 1 < chars.len() && chars[i - 1] != ':' && chars[i + 1] != ':';
        out.push(if colon || c.is_ascii_alphanumeric() || "_-/.~".contains(c) { c } else { '_' });
    }
    out
}

/// A package or external module id as part of a node name: like
/// [`id_part`], and it keeps `@`, which npm scopes start with.
pub fn package_part(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || "_-/.~@".contains(c) { c } else { '_' }).collect()
}

/// A source file the code extractors read (any of them): what
/// `extractor:cluster` embeds, under the same module name.
pub fn module_of(path: &str) -> Option<&str> {
    [Language::TypeScript, Language::Rust, Language::CSharp, Language::Terraform].into_iter().any(|l| l.reads(path)).then_some(path)
}

/// The names of the nodes in one tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    tree: String,
    file: &'static str,
}

impl Names {
    /// Names inside the tree recorded as `node`. A code language's files
    /// are modules (`mod:`), JSON's documents (`doc:`).
    pub fn new(node: &str, language: Language) -> Names {
        Names { tree: tree_part(node), file: language.file_prefix() }
    }

    /// The tree's node, as the names inside it start.
    pub fn tree(&self) -> &str {
        &self.tree
    }

    /// `mod:<tree>/<path>`.
    pub fn module(&self, path: &str) -> String {
        format!("mod:{}/{}", self.tree, id_part(path))
    }

    /// `doc:<tree>/<path>`.
    pub fn document(&self, path: &str) -> String {
        format!("doc:{}/{}", self.tree, id_part(path))
    }

    /// `<prefix>:<tree>/<path>`: something the tree holds at `path` that is
    /// no file, such as a Terraform module's directory.
    pub fn scope(&self, prefix: &str, path: &str) -> String {
        format!("{prefix}:{}/{}", self.tree, id_part(path))
    }

    /// The node a file is a revision of.
    pub fn file(&self, path: &str) -> String {
        format!("{}:{}/{}", self.file, self.tree, id_part(path))
    }

    /// `<prefix>:<tree>/<path>#<name>`: a declaration in a file.
    pub fn decl(&self, prefix: &str, path: &str, name: &str) -> String {
        format!("{prefix}:{}/{}#{}", self.tree, id_part(path), id_part(name))
    }

    /// `cluster:<tree>/<path>`: the cluster a file is the medoid of.
    pub fn cluster(&self, path: &str) -> String {
        format!("cluster:{}/{}", self.tree, id_part(path))
    }
}

/// Lines of a file, 0-based and inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lines {
    pub first: u32,
    pub last: u32,
}

impl Lines {
    pub fn new(first: u32, last: u32) -> Lines {
        Lines { first, last: last.max(first) }
    }

    pub fn one(line: u32) -> Lines {
        Lines { first: line, last: line }
    }
}

/// Where a claim's evidence is: lines of a file of the tree.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Span {
    pub file: String,
    pub lines: Lines,
}

impl Span {
    pub fn new(file: &str, lines: Lines) -> Span {
        Span { file: file.to_string(), lines }
    }
}

/// Each file's node and revision, as [`file_revisions`] writes them.
pub type Revs = BTreeMap<String, (String, String)>;

/// Claims in the order they were first added, one per claim text, each
/// with the earliest span that supports it and the contexts of its file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Claims {
    order: Vec<String>,
    spans: BTreeMap<String, Option<Span>>,
    contexts: BTreeMap<String, Vec<String>>,
}

impl Claims {
    pub fn add(&mut self, claim: String, span: Option<Span>) {
        match self.spans.get_mut(&claim) {
            None => {
                self.order.push(claim.clone());
                self.spans.insert(claim, span);
            }
            Some(had) => {
                if let Some(s) = span {
                    if had.as_ref().is_none_or(|h| s < *h) {
                        *had = Some(s);
                    }
                }
            }
        }
    }

    /// Adds a context, such as `@project:...`, to every claim whose span is
    /// in `file`.
    pub fn file_context(&mut self, file: &str, context: String) {
        self.contexts.entry(file.to_string()).or_default().push(context);
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// `<tree> IS Repository`, and `<node> PART-OF <tree>` for each module
    /// and document these claims introduce that is not already part of
    /// something (a Terraform file is part of its module), citing the file.
    pub fn place_in(&mut self, tree: &str) {
        let placed: std::collections::BTreeSet<&str> =
            self.order.iter().filter_map(|c| c.split_once(" PART-OF ").map(|(s, _)| s)).collect();
        let parts: Vec<(String, Option<Span>)> = self
            .order
            .iter()
            .filter_map(|c| match c.split_once(" IS ") {
                Some((node, "Module" | "Document")) if !placed.contains(node) => Some((node.to_string(), self.spans[c].clone())),
                _ => None,
            })
            .collect();
        if parts.is_empty() {
            return;
        }
        self.add(format!("{tree} IS Repository"), None);
        for (node, span) in parts {
            self.add(format!("{node} PART-OF {tree}"), span);
        }
    }

    /// The claims as text, one per line, each followed by its `@src:` span
    /// and its file's contexts.
    pub fn render(&self, revs: &Revs) -> String {
        let mut lines = Vec::new();
        for claim in &self.order {
            let mut line = claim.clone();
            if let Some(span) = &self.spans[claim] {
                if let Some((node, rev)) = revs.get(&span.file) {
                    line.push_str(&format!(" @src:{node}@{rev}#L{}-L{}", span.lines.first + 1, span.lines.last + 1));
                }
                for c in self.contexts.get(&span.file).into_iter().flatten() {
                    line.push(' ');
                    line.push_str(c);
                }
            }
            lines.push(line);
        }
        lines.join("\n")
    }
}

/// Each of `files` under `root` as a revision of its node, named by its
/// content (`f` and 12 hex of its sha256), so an unchanged file keeps its
/// revision. Each reads the tree revision it came from.
pub fn file_revisions(root: &Path, files: &[String], names: &Names, tree: &Revision) -> Result<(Vec<Produced>, Revs), String> {
    revisions_of(root, files, |p| names.file(p), tree)
}

/// Like [`file_revisions`], each file a revision of the node `node` names.
fn revisions_of(root: &Path, files: &[String], node: impl Fn(&str) -> String, tree: &Revision) -> Result<(Vec<Produced>, Revs), String> {
    let mut out = Vec::new();
    let mut revs = Revs::new();
    for path in files {
        let content = std::fs::read(root.join(path)).map_err(|e| format!("{path}: {e}"))?;
        let rev = format!("f{}", Sha256::digest(&content).iter().take(6).map(|b| format!("{b:02x}")).collect::<String>());
        let node = node(path);
        revs.insert(path.clone(), (node.clone(), rev.clone()));
        out.push(Produced { node, rev, parents: Vec::new(), content, inputs: vec![RevPoint { node: tree.node.clone(), rev: tree.rev.clone() }] });
    }
    Ok((out, revs))
}

/// A scratch directory under the system's temporary directory, removed on
/// drop.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Result<Scratch, String> {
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
    unpack_only(archive, into, |_| true)
}

/// Like [`unpack`], only the files whose `/`-separated paths `keep` accepts.
pub fn unpack_only(archive: &[u8], into: &Path, keep: impl Fn(&str) -> bool) -> Result<(), String> {
    let mut a = tar::Archive::new(archive);
    for entry in a.entries().map_err(|e| format!("reading the archive: {e}"))? {
        let mut entry = entry.map_err(|e| format!("reading the archive: {e}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        if !keep(path.to_string_lossy().replace('\\', "/").trim_start_matches("./")) {
            continue;
        }
        if !entry.unpack_in(into).map_err(|e| format!("{}: {e}", path.display()))? {
            return Err(format!("{} would unpack outside the tree", path.display()));
        }
    }
    Ok(())
}

/// Every file under `root`, as `/`-separated relative paths, sorted,
/// outside `.git`, `node_modules` and the extractor's own [`SCRATCH_DIR`].
pub fn all_files(root: &Path) -> Result<Vec<String>, String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
            let kind = entry.file_type()?;
            if kind.is_dir() && !matches!(name.as_str(), "node_modules" | ".git" | SCRATCH_DIR) {
                walk(&entry.path(), &path, out)?;
            } else if kind.is_file() {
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

/// The files under `root` that `language` reads, sorted.
pub fn source_files(root: &Path, language: Language) -> Result<Vec<String>, String> {
    Ok(all_files(root)?.into_iter().filter(|p| language.reads(p)).collect())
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

/// A URI's path, with its `%XX` escapes decoded.
pub fn decode(s: &str) -> String {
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

/// Joins a `/`-separated relative path onto a directory of the tree,
/// folding `.` and `..`. `None` when it climbs out of the tree.
pub fn join(dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

/// The directory of a tree-relative path, `""` at the root.
pub fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_qualified_by_their_tree() {
        let n = Names::new("app:shop", Language::TypeScript);
        assert_eq!(n.module("src/a b.ts"), "mod:app:shop/src/a_b.ts");
        assert_eq!(n.file("src/a.ts"), "mod:app:shop/src/a.ts");
        assert_eq!(n.decl("class", "src/a.ts", "A$"), "class:app:shop/src/a.ts#A_");
        assert_eq!(Names::new("app:shop", Language::Json).file("package.json"), "doc:app:shop/package.json");
        assert_eq!(tree_part("app::x:"), "app__x_");
        assert_eq!(tree_part("repo:org/name@main"), "repo:org/name_main");
        assert_eq!(package_part("@types/node"), "@types/node");
        assert_eq!(id_part("src/my file$.ts"), "src/my_file_.ts");
    }

    #[test]
    fn claims_keep_their_first_order_and_earliest_span() {
        let mut c = Claims::default();
        c.add("mod:t/b.ts IS Module".into(), Some(Span::new("b.ts", Lines::new(0, 9))));
        c.add("mod:t/a.ts REQUIRES cap:t/b.ts#B".into(), Some(Span::new("a.ts", Lines::one(7))));
        c.add("mod:t/a.ts REQUIRES cap:t/b.ts#B".into(), Some(Span::new("a.ts", Lines::one(2))));
        c.add("pkg:npm/x IS Package".into(), None);
        c.file_context("a.ts", "@project:catch-all".into());
        let revs: Revs = [("a.ts".into(), ("mod:t/a.ts".into(), "f1".into())), ("b.ts".into(), ("mod:t/b.ts".into(), "f2".into()))].into();
        assert_eq!(
            c.render(&revs),
            "mod:t/b.ts IS Module @src:mod:t/b.ts@f2#L1-L10\n\
             mod:t/a.ts REQUIRES cap:t/b.ts#B @src:mod:t/a.ts@f1#L3-L3 @project:catch-all\n\
             pkg:npm/x IS Package"
        );
    }

    #[test]
    fn modules_and_documents_are_placed_in_their_tree() {
        let mut c = Claims::default();
        c.add("mod:t/a.ts IS Module".into(), Some(Span::new("a.ts", Lines::new(0, 4))));
        c.add("doc:t/package.json IS Document".into(), Some(Span::new("package.json", Lines::new(0, 9))));
        c.add("mod:t/main.tf IS Module".into(), Some(Span::new("main.tf", Lines::new(0, 2))));
        c.add("mod:t/main.tf PART-OF tfmod:t/.".into(), Some(Span::new("main.tf", Lines::new(0, 2))));
        c.add("pkg:npm/x IS Package".into(), None);
        c.place_in("t");
        let revs: Revs = [("a.ts".into(), ("mod:t/a.ts".into(), "f1".into()))].into();
        let text = c.render(&revs);
        let placed: Vec<&str> = text.lines().skip(5).collect();
        assert_eq!(placed, ["t IS Repository", "mod:t/a.ts PART-OF t @src:mod:t/a.ts@f1#L1-L5", "doc:t/package.json PART-OF t"]);

        let mut none = Claims::default();
        none.add("pkg:npm/x IS Package".into(), None);
        none.place_in("t");
        assert_eq!(none.render(&Revs::new()), "pkg:npm/x IS Package", "a tree with no files is not reported");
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
    fn paths_join_inside_the_tree() {
        assert_eq!(join("src/a", "../b/c.js").as_deref(), Some("src/b/c.js"));
        assert_eq!(join("", "./x").as_deref(), Some("x"));
        assert_eq!(join("src", "../../x"), None);
        assert_eq!(parent("src/a/b.js"), "src/a");
        assert_eq!(parent("b.js"), "");
    }

    #[test]
    fn content_that_is_not_a_tree_is_refused() {
        let rev = Revision { node: "app:x".into(), rev: "r1".into(), content: b"mod:a IS Module".to_vec(), ..Revision::default() };
        assert!(extract(&rev, Language::TypeScript, &["true".into()]).unwrap_err().contains("not a source tree"));
    }

    #[test]
    fn an_archive_unpacks_its_files_and_only_inside() {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_ustar();
        h.set_size(3);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h.clone(), "src/a.ts", &b"x;\n"[..]).unwrap();
        b.append_data(&mut h.clone(), ".taggart/x.ts", &b"x;\n"[..]).unwrap();
        let bytes = b.into_inner().unwrap();
        let dir = Scratch::new().unwrap();
        unpack(&bytes, &dir.0).unwrap();
        assert_eq!(source_files(&dir.0, Language::TypeScript).unwrap(), vec!["src/a.ts".to_string()]);
    }
}
