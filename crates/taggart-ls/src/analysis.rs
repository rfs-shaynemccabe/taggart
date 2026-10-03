//! What the server knows about one document: its diagnostics, semantic
//! tokens, the names it mentions, its outline, folds and inlay hints, all
//! by byte offsets into its text.
//!
//! Claim text is analysed the same way wherever it appears: a whole `.tg`
//! file, a block of a `.tgr` session, or the body of a `.suite` step. Each
//! is a [`Region`], text assembled from lines of the file, with a map back.

use std::path::{Path, PathBuf};

use lsp_types::Url;
use taggart_model::{Class, Modality, Term};
use taggart_syntax::ast::{Block, PredBody};
use taggart_syntax::editor::{self, Parsed, Role, TokenKind};
use taggart_syntax::session;
use taggart_syntax::suite::{self, Body};

use crate::dialect::Dialect;
use crate::line_index::LineIndex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `.tg`: claim text, dialects, kernels.
    Claims,
    /// `.tgr`: REPL sessions.
    Session,
    /// `.suite`: law conformance suites.
    Suite,
}

impl Kind {
    pub fn of_path(path: &str) -> Option<Kind> {
        match Path::new(path).extension()?.to_str()? {
            "tg" => Some(Kind::Claims),
            "tgr" => Some(Kind::Session),
            "suite" => Some(Kind::Suite),
            _ => None,
        }
    }

    pub fn of_language(id: &str) -> Option<Kind> {
        match id {
            "taggart" => Some(Kind::Claims),
            "taggart-session" => Some(Kind::Session),
            "taggart-suite" => Some(Kind::Suite),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------- output

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Information,
    Hint,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag {
    pub start: u32,
    pub end: u32,
    pub severity: Severity,
    pub message: String,
    pub code: &'static str,
    /// A replacement for `start..end` that fixes it.
    pub fix: Option<String>,
    /// Shown struck through, for deprecated names.
    pub deprecated: bool,
}

/// Semantic token types, in legend order.
pub const TOKEN_TYPES: &[&str] = &[
    "comment", "string", "number", "keyword", "operator", "function", "variable", "parameter", "property", "namespace",
    "type", "verb", "modality", "node", "label", "tag", "command", "step",
];

/// Semantic token modifiers, in legend order (bit `i` is modifier `i`).
pub const TOKEN_MODIFIERS: &[&str] = &["declaration", "observed", "empirical", "normative", "inherited", "deprecated"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tok {
    Comment,
    String,
    Number,
    Keyword,
    Operator,
    Function,
    Variable,
    Parameter,
    Property,
    Namespace,
    Type,
    Verb,
    Modality,
    Node,
    Label,
    Tag,
    Command,
    Step,
}

pub const DECLARATION: u32 = 1;
pub const INHERITED: u32 = 1 << 4;
pub const DEPRECATED: u32 = 1 << 5;

pub fn class_bit(class: Class) -> u32 {
    match class {
        Class::Observed => 1 << 1,
        Class::Empirical => 1 << 2,
        Class::Normative => 1 << 3,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemTok {
    pub start: u32,
    pub end: u32,
    pub ty: Tok,
    pub mods: u32,
}

/// What a stretch of text names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A verb, or a relation named as a node, with the modality its claim
    /// is in, if it is the claim's verb.
    Relation { name: String, modality: Option<(Modality, bool)> },
    Attribute(String),
    Node(String),
    Modality(Modality),
    LabelUse(String),
    LabelDecl(String),
    Command(String),
    Step(String),
    Path(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ref {
    pub start: u32,
    pub end: u32,
    pub target: Target,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymKind {
    Relation,
    Type,
    Kernel,
    Node,
    Claim,
    Suite,
    Case,
    Step,
    Section,
    Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sym {
    pub name: String,
    pub detail: Option<String>,
    pub kind: SymKind,
    pub start: u32,
    pub end: u32,
    pub sel_start: u32,
    pub sel_end: u32,
    pub children: Vec<Sym>,
}

/// A label a claim declares: where, and the claim's header line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelSite {
    pub name: String,
    pub start: u32,
    pub end: u32,
    pub line: String,
}

#[derive(Clone, Debug, Default)]
pub struct Analysis {
    pub diagnostics: Vec<Diag>,
    pub tokens: Vec<SemTok>,
    pub refs: Vec<Ref>,
    pub symbols: Vec<Sym>,
    /// 0-based first and last lines.
    pub folds: Vec<(u32, u32)>,
    /// An inlay hint before byte `.0`.
    pub hints: Vec<(u32, String)>,
    pub labels: Vec<LabelSite>,
    /// Files a session installs, resolved against its directory.
    pub installs: Vec<PathBuf>,
}

impl Analysis {
    /// The innermost reference at byte `offset`.
    pub fn target_at(&self, offset: u32) -> Option<&Ref> {
        self.refs.iter().filter(|r| r.start <= offset && offset <= r.end).min_by_key(|r| r.end - r.start)
    }

    pub fn label(&self, name: &str) -> Option<&LabelSite> {
        self.labels.iter().find(|l| l.name == name)
    }
}

// ---------------------------------------------------------------- regions

/// Claim text assembled from lines of a file, and where each line came from.
#[derive(Clone, Debug)]
pub struct Region {
    pub text: String,
    /// `(offset in text, offset in file)` of each line start.
    map: Vec<(u32, u32)>,
}

impl Region {
    /// A stretch of the file as it is.
    pub fn span(src: &str, start: u32, end: u32) -> Region {
        Region { text: src[start as usize..end as usize].to_string(), map: vec![(0, start)] }
    }

    /// Lines of the file, each from a byte offset to its line end.
    pub fn lines(index: &LineIndex, starts: &[u32]) -> Region {
        let mut text = String::new();
        let mut map = Vec::new();
        for (i, &start) in starts.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            let end = index.line_end(index.line_of(start)).max(start);
            map.push((text.len() as u32, start));
            text.push_str(&index.text()[start as usize..end as usize]);
        }
        Region { text, map }
    }

    pub fn at(&self, offset: u32) -> u32 {
        let i = self.map.partition_point(|&(r, _)| r <= offset).max(1) - 1;
        let (r, f) = self.map[i];
        f + (offset - r)
    }
}

/// How a region's claim text is judged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mode {
    /// Report syntax errors.
    syntax: bool,
    /// Check verbs, modalities, domains and ranges against the dialect.
    dialect: bool,
    /// Outline its blocks.
    outline: bool,
}

const STRICT: Mode = Mode { syntax: true, dialect: true, outline: true };
const FIXTURE: Mode = Mode { syntax: true, dialect: false, outline: false };
const LENIENT: Mode = Mode { syntax: false, dialect: false, outline: false };

// ---------------------------------------------------------------- entry

/// First pass: what a document declares, so the second pass can see it.
pub fn declarations(kind: Kind, uri: &Url, text: &str) -> Dialect {
    let index = LineIndex::new(text);
    let mut out = Dialect::default();
    for region in claim_regions(kind, &index) {
        let parsed = editor::parse(&region.text);
        out.absorb(&Dialect::read(uri, &index, &parsed, &|o| region.at(o)));
    }
    out
}

/// The files a session's `:install` lines name, relative to `dir`.
pub fn installs(text: &str, dir: Option<&Path>) -> Vec<PathBuf> {
    let (blocks, _) = session::scan(text);
    blocks
        .iter()
        .filter_map(|b| match session::parse(b) {
            Ok(session::Command::Install { file, .. }) => Some(resolve(dir, &file)),
            _ => None,
        })
        .collect()
}

fn resolve(dir: Option<&Path>, file: &str) -> PathBuf {
    match dir {
        Some(d) if Path::new(file).is_relative() => d.join(file),
        _ => PathBuf::from(file),
    }
}

/// Every stretch of claim text a document holds, for [`declarations`].
fn claim_regions(kind: Kind, index: &LineIndex) -> Vec<Region> {
    let src = index.text();
    match kind {
        Kind::Claims => vec![Region::span(src, 0, src.len() as u32)],
        Kind::Session => {
            let (blocks, _) = session::scan(src);
            blocks.iter().filter(|b| !b.is_command()).map(|b| block_region(index, b, 0)).collect()
        }
        Kind::Suite => match suite::parse(src) {
            Ok(s) => s
                .steps
                .iter()
                .chain(s.cases.iter().flat_map(|c| c.steps.iter()))
                .filter(|st| suite::step_body(&st.keyword) == Some(Body::Claims) && !st.body_lines.is_empty())
                .map(|st| Region::lines(index, &st.body_lines))
                .collect(),
            Err(_) => Vec::new(),
        },
    }
}

/// A session block's lines as a region, each with `margin` bytes of indent removed.
fn block_region(index: &LineIndex, block: &session::Block, margin: usize) -> Region {
    let lines: Vec<u32> = block
        .lines
        .iter()
        .map(|&n| {
            let start = index.line_start(n as u32 - 1);
            let end = index.line_end(n as u32 - 1);
            (start + margin as u32).min(end)
        })
        .collect();
    Region::lines(index, &lines)
}

/// Analyses a document against the dialect in scope, which already holds
/// what the document declares.
pub fn analyze(kind: Kind, text: &str, dir: Option<&Path>, dialect: &Dialect) -> Analysis {
    let index = LineIndex::new(text);
    let mut a = Analyzer { index: &index, dialect, out: Analysis::default(), label_uses: Vec::new() };
    match kind {
        Kind::Claims => {
            let region = Region::span(text, 0, text.len() as u32);
            let symbols = a.claims(&region, STRICT);
            a.out.symbols = symbols;
        }
        Kind::Session => a.session(dir),
        Kind::Suite => a.suite(),
    }
    a.resolve_labels();
    let mut out = a.out;
    out.tokens.sort();
    out.tokens.dedup_by(|b, a| b.start < a.end);
    out.diagnostics.sort_by_key(|d| (d.start, d.end));
    out
}

struct Analyzer<'a> {
    index: &'a LineIndex,
    dialect: &'a Dialect,
    out: Analysis,
    /// `(start, end, name, report if unresolved)`.
    label_uses: Vec<(u32, u32, String, bool)>,
}

impl Analyzer<'_> {
    fn src(&self) -> &str {
        self.index.text()
    }

    fn diag(&mut self, start: u32, end: u32, severity: Severity, code: &'static str, message: impl Into<String>) {
        self.out.diagnostics.push(Diag { start, end, severity, message: message.into(), code, fix: None, deprecated: false });
    }

    fn tok(&mut self, start: u32, end: u32, ty: Tok, mods: u32) {
        if end > start {
            self.out.tokens.push(SemTok { start, end, ty, mods });
        }
    }

    fn reference(&mut self, start: u32, end: u32, target: Target) {
        self.out.refs.push(Ref { start, end, target });
    }

    /// A node name: its scheme (`mod` of `mod:a`) as a namespace, the rest as a node or type.
    fn node_tok(&mut self, start: u32, end: u32, text: &str, mods: u32) {
        let ty = if self.dialect.is_type(text) {
            Tok::Type
        } else if self.dialect.relation(text).is_some() {
            Tok::Verb
        } else {
            Tok::Node
        };
        match scheme(text) {
            Some(n) if ty == Tok::Node => {
                self.tok(start, start + n as u32, Tok::Namespace, 0);
                self.tok(start + n as u32 + 1, end, Tok::Node, mods);
            }
            _ => self.tok(start, end, ty, mods),
        }
    }

    // ------------------------------------------------------------ claim text

    /// Analyses a region of claim text; returns its outline.
    fn claims(&mut self, region: &Region, mode: Mode) -> Vec<Sym> {
        let parsed = editor::parse(&region.text);
        let rt = &region.text;
        let at = |o: u32| region.at(o);
        if mode.syntax {
            for e in &parsed.errors {
                let (start, end) = (at(e.span.start), at(e.span.end.max(e.span.start)));
                let end = if end == start { self.next_char(start) } else { end };
                self.diag(start, end, Severity::Error, "syntax", e.message.clone());
            }
        }

        // The literal of each `HAS rule:`, lexed as rule text instead.
        let mut rule_literals = Vec::new();
        for t in &parsed.terms {
            if let (Role::Object(_), Some(PredBody::Has { attr, .. })) = (t.role, body_of(&parsed, t.block, t.entry)) {
                let text = &rt[t.start as usize..t.end as usize];
                if attr == "rule" && text.len() >= 2 && text.starts_with('`') && text.ends_with('`') {
                    rule_literals.push((t.start, t.end));
                }
            }
        }
        for &(start, end) in &rule_literals {
            let inner = &rt[start as usize + 1..end as usize - 1];
            let (tokens, error) = editor::lex_rule(inner);
            for tk in tokens {
                let (s, e) = (at(start + 1 + tk.start), at(start + 1 + tk.end));
                self.rule_tok(tk.kind, s, e);
            }
            if let (Some(err), true) = (error, mode.syntax) {
                let s = at(start + 1 + err.span.start);
                let e = at(start + 1 + err.span.end.max(err.span.start + 1)).max(s + 1);
                self.diag(s, e, Severity::Error, "rule", format!("rule text: {}", err.message));
            }
        }

        // Modality in effect for each predicate: (block, entry) -> (modality, inherited).
        let modality_of = |block: usize, entry: Option<usize>| -> (Modality, bool) {
            let b = &parsed.document.blocks[block];
            let header = b.header.predicate.modality.unwrap_or(Modality::Observed);
            match entry {
                None => (header, false),
                Some(i) => match b.entries[i].modality {
                    Some(m) => (m, false),
                    None => (header, header != Modality::Observed),
                },
            }
        };

        // Tokens, with what the term spans say about them.
        for tk in &parsed.tokens {
            let (s, e) = (at(tk.start), at(tk.end));
            if rule_literals.iter().any(|&(a, b)| tk.start >= a && tk.end <= b) {
                continue;
            }
            let text = &rt[tk.start as usize..tk.end as usize];
            let term = parsed.terms.iter().find(|t| t.start == tk.start && t.end == tk.end);
            match tk.kind {
                TokenKind::Verb => {
                    let modality = term.filter(|t| t.role == Role::Relation).map(|t| modality_of(t.block, t.entry));
                    let (class, inherited) = match modality {
                        Some((m, inh)) => (class_bit(m.class()), if inh { INHERITED } else { 0 }),
                        None => (0, 0),
                    };
                    let deprecated = self.deprecated(text);
                    self.tok(s, e, Tok::Verb, class | inherited | if deprecated { DEPRECATED } else { 0 });
                    self.reference(s, e, Target::Relation { name: text.to_string(), modality });
                }
                TokenKind::Modality => {
                    let m = Modality::from_keyword(text).unwrap_or(Modality::Observed);
                    self.tok(s, e, Tok::Modality, class_bit(m.class()));
                    self.reference(s, e, Target::Modality(m));
                }
                TokenKind::Name => {
                    let declares = term.is_some_and(|t| t.role == Role::Subject && self.declares(&parsed, t.block, text));
                    self.node_tok(s, e, text, if declares { DECLARATION } else { 0 });
                    let target = if self.dialect.relation(text).is_some() && !self.dialect.is_type(text) {
                        Target::Relation { name: text.to_string(), modality: None }
                    } else {
                        Target::Node(text.to_string())
                    };
                    self.reference(s, e, target);
                }
                TokenKind::Attribute => {
                    let deprecated = self.deprecated(text);
                    self.tok(s, e, Tok::Property, if deprecated { DEPRECATED } else { 0 });
                    self.reference(s, e, Target::Attribute(text.to_string()));
                }
                TokenKind::LabelDecl => {
                    self.tok(s, e, Tok::Label, DECLARATION);
                    let name = text[1..].to_string();
                    self.reference(s, e, Target::LabelDecl(name.clone()));
                    let line = self.line_text(s);
                    self.out.labels.push(LabelSite { name, start: s, end: e, line });
                }
                TokenKind::Label => {
                    self.tok(s, e, Tok::Label, 0);
                    let name = text[1..].to_string();
                    self.reference(s, e, Target::LabelUse(name.clone()));
                    self.label_uses.push((s, e, name, mode.dialect));
                }
                other => self.plain_tok(other, s, e),
            }
        }

        if mode.dialect {
            self.check(&parsed, region, &modality_of);
        }

        // Inlay hints: the modality an indented line inherits.
        for (bi, b) in parsed.document.blocks.iter().enumerate() {
            let Some(header) = b.header.predicate.modality.filter(|m| *m != Modality::Observed) else { continue };
            for (ei, entry) in b.entries.iter().enumerate() {
                if entry.modality.is_some() {
                    continue;
                }
                let anchor = if entry.negated {
                    parsed.terms.iter().find(|t| t.block == bi && t.entry == Some(ei) && t.role == Role::Relation).map(|t| {
                        if matches!(entry.body, PredBody::Has { .. }) {
                            rt[..t.start as usize].rfind("HAS").map_or(t.start, |i| i as u32)
                        } else {
                            t.start
                        }
                    })
                } else {
                    Some(entry.span.start)
                };
                if let (Some(anchor), Some(k)) = (anchor, header.keyword()) {
                    self.out.hints.push((at(anchor), k.to_string()));
                }
            }
            if !b.entries.is_empty() {
                let (first, last) = (self.index.line_of(at(b.span.start)), self.index.line_of(at(b.span.end.max(1) - 1)));
                if last > first {
                    self.out.folds.push((first, last));
                }
            }
        }

        if !mode.outline {
            return Vec::new();
        }
        parsed.document.blocks.iter().enumerate().map(|(bi, b)| self.block_symbol(&parsed, region, bi, b)).collect()
    }

    fn rule_tok(&mut self, kind: TokenKind, s: u32, e: u32) {
        let text = self.src()[s as usize..e as usize].to_string();
        match kind {
            TokenKind::Verb => {
                self.tok(s, e, Tok::Verb, if self.deprecated(&text) { DEPRECATED } else { 0 });
                self.reference(s, e, Target::Relation { name: text, modality: None });
            }
            TokenKind::Modality => {
                let m = Modality::from_keyword(&text).unwrap_or(Modality::Observed);
                self.tok(s, e, Tok::Modality, class_bit(m.class()));
                self.reference(s, e, Target::Modality(m));
            }
            TokenKind::Name => {
                self.node_tok(s, e, &text, 0);
                self.reference(s, e, Target::Node(text));
            }
            other => self.plain_tok(other, s, e),
        }
    }

    fn plain_tok(&mut self, kind: TokenKind, s: u32, e: u32) {
        let ty = match kind {
            TokenKind::Comment => Tok::Comment,
            TokenKind::Negation | TokenKind::Keyword => Tok::Keyword,
            TokenKind::Tag => Tok::Tag,
            TokenKind::Context => Tok::Parameter,
            TokenKind::Confidence | TokenKind::Number => Tok::Number,
            TokenKind::String => Tok::String,
            TokenKind::Var => Tok::Variable,
            TokenKind::Operator => Tok::Operator,
            TokenKind::Function => Tok::Function,
            TokenKind::Attribute => Tok::Property,
            TokenKind::Label | TokenKind::LabelDecl => Tok::Label,
            TokenKind::Verb => Tok::Verb,
            TokenKind::Modality => Tok::Modality,
            TokenKind::Name => Tok::Node,
            TokenKind::Punctuation => return,
        };
        self.tok(s, e, ty, 0);
    }

    fn deprecated(&self, name: &str) -> bool {
        self.dialect.get(name).is_some_and(|d| !d.deprecated_by.is_empty() || d.renamed_to.is_some())
    }

    /// Whether block `block` of `parsed` says what `name` is (`name IS ...`, `name ALIAS ...`).
    fn declares(&self, parsed: &Parsed, block: usize, name: &str) -> bool {
        let b = &parsed.document.blocks[block];
        let relation = |p: &taggart_syntax::ast::Predicate| match &p.body {
            PredBody::Verb { verb, .. } => verb == "IS" || verb == "ALIAS",
            PredBody::Has { .. } => false,
        };
        !name.is_empty() && relation(&b.header.predicate)
    }

    fn line_text(&self, offset: u32) -> String {
        let line = self.index.line_of(offset);
        self.src()[self.index.line_start(line) as usize..self.index.line_end(line) as usize].trim().to_string()
    }

    fn next_char(&self, offset: u32) -> u32 {
        let src = self.src();
        match src[offset as usize..].chars().next() {
            Some('\n') | None => offset,
            Some(c) => offset + c.len_utf8() as u32,
        }
    }

    /// The dialect checks: unknown verbs, modalities a relation does not
    /// admit, subjects and objects outside its domain and range, types
    /// nothing declares, and a bare line that follows a normative block.
    fn check(&mut self, parsed: &Parsed, region: &Region, modality_of: &dyn Fn(usize, Option<usize>) -> (Modality, bool)) {
        let rt = &region.text;
        let at = |o: u32| region.at(o);
        for t in &parsed.terms {
            if t.role != Role::Relation {
                continue;
            }
            let name = &rt[t.start as usize..t.end as usize];
            let (s, e) = (at(t.start), at(t.end));
            let has = matches!(body_of(parsed, t.block, t.entry), Some(PredBody::Has { .. }));
            let Some(decl) = self.dialect.relation(name).cloned() else {
                if has {
                    continue;
                }
                let fix = self.dialect.nearest_relation(name).map(str::to_string);
                let message = match &fix {
                    Some(f) => format!("`{name}` is not a relation in scope; did you mean `{f}`?"),
                    None => format!("`{name}` is not a relation in scope"),
                };
                self.out.diagnostics.push(Diag { start: s, end: e, severity: Severity::Warning, message, code: "unknown-verb", fix, deprecated: false });
                continue;
            };
            if let Some(d) = self.dialect.get(name) {
                if let Some(to) = &d.renamed_to {
                    let message = format!("`{name}` is renamed to `{to}`");
                    self.out.diagnostics.push(Diag { start: s, end: e, severity: Severity::Hint, message, code: "renamed", fix: Some(to.clone()), deprecated: true });
                } else if let Some(by) = d.deprecated_by.first() {
                    let message = format!("`{name}` is deprecated by {by}");
                    self.out.diagnostics.push(Diag { start: s, end: e, severity: Severity::Hint, message, code: "deprecated", fix: None, deprecated: true });
                }
            }
            let (modality, _) = modality_of(t.block, t.entry);
            if !decl.admits.is_empty() && !decl.admits.iter().any(|a| a == modality.name()) {
                let message = format!("{} does not admit {}; it admits {}", decl.name, modality.name(), decl.admits.join(", "));
                self.diag(s, e, Severity::Warning, "modality", message);
            }
            let block = &parsed.document.blocks[t.block];
            if let Some(subject) = block.header.subject.as_node() {
                let types = self.dialect.types_of(subject);
                if !self.dialect.fits(&types, &decl.domain) {
                    let st = parsed.terms.iter().find(|x| x.block == t.block && x.entry.is_none() && x.role == Role::Subject);
                    let (ss, se) = st.map_or((s, e), |x| (at(x.start), at(x.end)));
                    let message = format!("{} takes subjects of type {}; {subject} is {}", decl.name, decl.domain.join(" or "), shown(self.dialect, subject));
                    self.diag(ss, se, Severity::Warning, "domain", message);
                }
            }
            let objects: Vec<&Term> = match body_of(parsed, t.block, t.entry) {
                Some(PredBody::Verb { objects, .. }) => objects.iter().collect(),
                _ => Vec::new(),
            };
            for (i, object) in objects.iter().enumerate() {
                let Some(node) = object.as_node() else { continue };
                let ot = parsed.terms.iter().find(|x| x.block == t.block && x.entry == t.entry && x.role == Role::Object(i));
                let Some(ot) = ot else { continue };
                let (os, oe) = (at(ot.start), at(ot.end));
                if decl.name == "IS" {
                    if !self.dialect.is_type(node) {
                        self.diag(os, oe, Severity::Warning, "unknown-type", format!("`{node}` is not a type in scope"));
                    }
                    continue;
                }
                let types = self.dialect.types_of(node);
                if !self.dialect.fits(&types, &decl.range) {
                    let message = format!("{} takes objects of type {}; {node} is {}", decl.name, decl.range.join(" or "), shown(self.dialect, node));
                    self.diag(os, oe, Severity::Warning, "range", message);
                }
            }
        }

        // A bare line straight after a normative block about the same subject
        // reads as observed; it was probably meant to be indented.
        let blocks = &parsed.document.blocks;
        for i in 1..blocks.len() {
            let (prev, cur) = (&blocks[i - 1], &blocks[i]);
            let normative = prev.header.predicate.modality.is_some_and(|m| m.class() == Class::Normative);
            let bare = cur.header.predicate.modality.is_none();
            let adjacent = self.index.line_of(at(cur.span.start)) == self.index.line_of(at(prev.span.end.max(1) - 1)) + 1;
            if normative && bare && adjacent && prev.header.subject == cur.header.subject {
                let m = prev.header.predicate.modality.and_then(Modality::keyword).unwrap_or("MUST");
                let (s, e) = (at(cur.span.start), at(cur.header.predicate.span.end));
                let message = format!("this bare line is observed, not {m}: indent it to inherit {m}, or give it a modality");
                self.diag(s, e, Severity::Warning, "bare-after-normative", message);
            }
        }
    }

    fn block_symbol(&self, parsed: &Parsed, region: &Region, bi: usize, b: &Block) -> Sym {
        let at = |o: u32| region.at(o);
        let rt = &region.text;
        let subject = parsed.terms.iter().find(|t| t.block == bi && t.entry.is_none() && t.role == Role::Subject);
        let (sel_start, sel_end) = subject.map_or((b.span.start, b.span.end), |t| (t.start, t.end));
        let name = rt[sel_start as usize..sel_end as usize].to_string();
        let detail = rt[b.header.predicate.span.start as usize..b.header.predicate.span.end as usize].trim().to_string();
        let kind = match &b.header.predicate.body {
            PredBody::Verb { verb, objects } if verb == "IS" => match objects.first().and_then(Term::as_node) {
                Some("Relation" | "Attribute") => SymKind::Relation,
                Some("Type") => SymKind::Type,
                Some("Dialect" | "Kernel" | "RootKernel") => SymKind::Kernel,
                _ => SymKind::Node,
            },
            PredBody::Verb { verb, .. } if verb == "ALIAS" => SymKind::Relation,
            _ => SymKind::Claim,
        };
        let children = b
            .entries
            .iter()
            .map(|p| {
                let text = rt[p.span.start as usize..p.span.end as usize].trim().to_string();
                Sym {
                    name: text,
                    detail: None,
                    kind: SymKind::Claim,
                    start: at(p.span.start),
                    end: at(p.span.end),
                    sel_start: at(p.span.start),
                    sel_end: at(p.span.end),
                    children: Vec::new(),
                }
            })
            .collect();
        Sym {
            name,
            detail: Some(detail),
            kind,
            start: at(b.span.start),
            end: at(b.span.end),
            sel_start: at(sel_start),
            sel_end: at(sel_end),
            children,
        }
    }

    fn resolve_labels(&mut self) {
        let uses = std::mem::take(&mut self.label_uses);
        for (s, e, name, report) in uses {
            if report && self.out.label(&name).is_none() && !name.starts_with("sha256:") {
                self.diag(s, e, Severity::Warning, "label", format!("no claim here is labelled `${name}`"));
            }
        }
    }

    // ------------------------------------------------------------ sessions

    fn session(&mut self, dir: Option<&Path>) {
        let index = self.index;
        let (blocks, errors) = session::scan(index.text());
        for e in errors {
            let line = e.line as u32 - 1;
            self.diag(index.line_start(line), index.line_end(line), Severity::Error, "session", e.message);
        }
        self.session_comments();
        let mut sections: Vec<Sym> = Vec::new();
        let mut current: Option<Sym> = None;
        for b in &blocks {
            // A comment paragraph above a block starts a section.
            if let Some(title) = self.comment_above(b.line) {
                if let Some(s) = current.take() {
                    sections.push(s);
                }
                let (start, text) = title;
                current = Some(Sym {
                    name: text,
                    detail: None,
                    kind: SymKind::Section,
                    start,
                    end: start,
                    sel_start: start,
                    sel_end: self.index.line_end(self.index.line_of(start)),
                    children: Vec::new(),
                });
            }
            let sym = if b.is_command() { self.command(b, dir) } else { self.claim_block(b) };
            let last_line = *b.lines.last().unwrap_or(&b.line);
            if let Some(sym) = sym {
                match current.as_mut() {
                    Some(sec) => {
                        sec.end = sym.end;
                        sec.children.push(sym);
                    }
                    None => sections.push(sym),
                }
            }
            if b.lines.len() > 1 {
                self.out.folds.push((b.line as u32 - 1, last_line as u32 - 1));
            }
        }
        if let Some(s) = current {
            sections.push(s);
        }
        for s in &sections {
            if s.kind == SymKind::Section && !s.children.is_empty() {
                let (a, b) = (self.index.line_of(s.start), self.index.line_of(s.end.max(1) - 1));
                if b > a {
                    self.out.folds.push((a, b));
                }
            }
        }
        self.out.symbols = sections;
    }

    /// Comment tokens for the unindented `;` lines the session splitter skips.
    fn session_comments(&mut self) {
        let index = self.index;
        for line in 0..index.line_count() {
            let (s, e) = (index.line_start(line), index.line_end(line));
            let text = &index.text()[s as usize..e as usize];
            if text.starts_with(';') {
                self.tok(s, e, Tok::Comment, 0);
            }
        }
    }

    /// The first line of the comment paragraph right above 1-based line `line`.
    fn comment_above(&self, line: usize) -> Option<(u32, String)> {
        let index = self.index;
        let mut n = line as u32 - 1;
        let mut first = None;
        while n > 0 {
            let l = n - 1;
            let text = &index.text()[index.line_start(l) as usize..index.line_end(l) as usize];
            if !text.starts_with(';') {
                break;
            }
            first = Some((index.line_start(l), text.trim_start_matches(';').trim().to_string()));
            n -= 1;
        }
        first.filter(|(_, t)| !t.is_empty())
    }

    fn claim_block(&mut self, b: &session::Block) -> Option<Sym> {
        let region = block_region(self.index, b, 0);
        let mut syms = self.claims(&region, STRICT);
        if syms.len() == 1 {
            return syms.pop();
        }
        let start = region.at(0);
        let end = region.at(region.text.len() as u32);
        Some(Sym {
            name: region.text.lines().next().unwrap_or_default().trim().to_string(),
            detail: None,
            kind: SymKind::Claim,
            start,
            end,
            sel_start: start,
            sel_end: start,
            children: syms,
        })
    }

    fn command(&mut self, b: &session::Block, dir: Option<&Path>) -> Option<Sym> {
        let index = self.index;
        let line = b.line as u32 - 1;
        let (ls, le) = (index.line_start(line), index.line_end(line));
        let head = index.text()[ls as usize..le as usize].to_string();
        let lead = head.len() - head.trim_start().len();
        let (hs, he) = (ls + lead as u32, le);
        let name_len = head.trim_start().find(char::is_whitespace).unwrap_or(head.trim_start().len());
        let name = head.trim_start()[..name_len].to_string();
        self.tok(hs, hs + name_len as u32, Tok::Command, 0);
        self.reference(hs, hs + name_len as u32, Target::Command(name.clone()));

        let parsed = session::parse(b);
        if let Err(e) = &parsed {
            self.diag(hs, he, Severity::Error, "command", e.clone());
        }

        // Arguments, by what each command takes.
        let args = words_at(&head, ls);
        let args: Vec<(u32, u32, String)> = args.into_iter().skip(1).collect();
        use session::Command as C;
        let shape: &[Arg] = match &parsed {
            Ok(C::Find { .. }) => &[Arg::Node, Arg::Verb, Arg::Node],
            Ok(C::Get { .. }) => &[Arg::Node, Arg::Modality, Arg::Verb, Arg::Node],
            Ok(C::About(_) | C::As(_) | C::Genesis(_) | C::Extractor(_) | C::Fresh(_) | C::Detach(_) | C::Deliveries(_)) => &[Arg::Node],
            Ok(C::Install { .. }) => &[Arg::Word, Arg::Path],
            Ok(C::Source(_) | C::Transcript(_)) => &[Arg::Path],
            Ok(C::Extract { .. } | C::Emit { .. }) => &[Arg::Node, Arg::Node],
            Ok(C::Commit { .. } | C::Observe { .. } | C::Refresh { .. }) => &[Arg::Node, Arg::Word],
            Ok(C::Snapshot { .. }) => &[Arg::Node, Arg::Path],
            Ok(C::Settle { .. }) => &[Arg::Node, Arg::Node],
            Ok(C::Log(_) | C::Tick(_)) => &[Arg::Number],
            Ok(C::Why(_) | C::Retract(_)) => &[Arg::Claim],
            Ok(C::Query(_)) => &[Arg::Pattern],
            Ok(C::Attach { .. }) => &[Arg::Node, Arg::Word, Arg::Template],
            _ => &[],
        };
        match shape {
            [Arg::Claim] | [Arg::Pattern] if !args.is_empty() => {
                let start = args[0].0;
                if shape == [Arg::Pattern] {
                    let mut lines = vec![start];
                    lines.extend(b.lines.iter().skip(1).map(|&n| {
                        let l = n as u32 - 1;
                        let s = index.line_start(l);
                        let text = &index.text()[s as usize..index.line_end(l) as usize];
                        s + (text.len() - text.trim_start().len()) as u32
                    }));
                    let region = Region::lines(index, &lines);
                    let (tokens, error) = editor::lex_pattern(&region.text);
                    for tk in tokens {
                        let (s, e) = (region.at(tk.start), region.at(tk.end));
                        self.rule_tok(tk.kind, s, e);
                    }
                    if let Some(err) = error {
                        let s = region.at(err.span.start);
                        let e = region.at(err.span.end.max(err.span.start + 1)).max(s + 1);
                        self.diag(s, e, Severity::Error, "pattern", format!("pattern: {}", err.message));
                    }
                } else if args.len() == 1 && (args[0].2.starts_with('%') || args[0].2.starts_with('$')) {
                    let (s, e, w) = &args[0];
                    if w.starts_with('%') {
                        self.tok(*s, *e, Tok::Variable, 0);
                    } else {
                        self.tok(*s, *e, Tok::Label, 0);
                        self.reference(*s, *e, Target::LabelUse(w[1..].to_string()));
                    }
                } else {
                    self.claims(&Region::span(index.text(), start, he), LENIENT);
                }
            }
            _ => {
                for (i, (s, e, w)) in args.iter().enumerate() {
                    match shape.get(i).copied().unwrap_or(Arg::Word) {
                        Arg::Node => {
                            self.node_tok(*s, *e, w, 0);
                            self.reference(*s, *e, Target::Node(w.clone()));
                        }
                        Arg::Verb => {
                            self.tok(*s, *e, Tok::Verb, 0);
                            self.reference(*s, *e, Target::Relation { name: w.clone(), modality: None });
                        }
                        Arg::Modality => {
                            if let Some(m) = Modality::from_name(w).or_else(|| Modality::from_keyword(w)) {
                                self.tok(*s, *e, Tok::Modality, class_bit(m.class()));
                                self.reference(*s, *e, Target::Modality(m));
                            }
                        }
                        Arg::Path => {
                            self.tok(*s, *e, Tok::String, 0);
                            self.reference(*s, *e, Target::Path(resolve(dir, w)));
                        }
                        Arg::Number => self.tok(*s, *e, Tok::Number, 0),
                        Arg::Template => {
                            if let Some(i) = head.find("=>") {
                                let from = ls + i as u32;
                                self.tok(from, from + 2, Tok::Operator, 0);
                                self.claims(&Region::span(index.text(), from + 2, he), LENIENT);
                            }
                            break;
                        }
                        Arg::Word | Arg::Claim | Arg::Pattern => {
                            if w.starts_with('%') {
                                self.tok(*s, *e, Tok::Variable, 0);
                            }
                        }
                    }
                }
            }
        }
        if let Ok(C::Install { file, .. }) = &parsed {
            self.out.installs.push(resolve(dir, file));
        }

        // Content blocks: claim text for :commit and :observe, opaque for :refresh.
        if b.body.iter().any(|l| !l.trim().is_empty()) {
            if let Ok(C::Commit { .. } | C::Observe { .. }) = &parsed {
                let margin = if b.braced {
                    0
                } else {
                    b.body.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0)
                };
                let body = session::Block { line: b.line, head: String::new(), body: Vec::new(), lines: b.lines[1..].to_vec(), braced: b.braced };
                let region = block_region(index, &body, margin);
                self.claims(&region, LENIENT);
            }
        }
        let end = b.lines.last().map_or(he, |&n| index.line_end(n as u32 - 1));
        Some(Sym {
            name: head.trim().to_string(),
            detail: None,
            kind: SymKind::Command,
            start: hs,
            end,
            sel_start: hs,
            sel_end: hs + name_len as u32,
            children: Vec::new(),
        })
    }

    // ------------------------------------------------------------ suites

    fn suite(&mut self) {
        let index = self.index;
        let src = index.text().to_string();
        for line in 0..index.line_count() {
            let (s, e) = (index.line_start(line), index.line_end(line));
            if src[s as usize..e as usize].trim_start().starts_with(';') {
                self.tok(s, e, Tok::Comment, 0);
            }
        }
        let parsed = match suite::parse(&src) {
            Ok(s) => s,
            Err(e) => {
                let start = e.span.start;
                let end = self.next_char(start).max(start);
                self.diag(start, end, Severity::Error, "syntax", e.message);
                self.suite_lines();
                return;
            }
        };
        let header = index.line_start(parsed.law_span.line - 1);
        self.tok(header, header + 5, Tok::Keyword, 0);
        self.tok(parsed.law_span.start, parsed.law_span.end, Tok::Namespace, 0);
        let mut root = Sym {
            name: format!("suite {}", parsed.law),
            detail: None,
            kind: SymKind::Suite,
            start: header,
            end: src.len() as u32,
            sel_start: parsed.law_span.start,
            sel_end: parsed.law_span.end,
            children: Vec::new(),
        };
        for step in &parsed.steps {
            let sym = self.step(step, None);
            root.children.push(sym);
        }
        for case in &parsed.cases {
            let case_start = index.line_start(case.span.line - 1);
            self.tok(case_start, case_start + 4, Tok::Keyword, 0);
            let part = case.step("parse").map(|p| p.arg(0).unwrap_or("claim").to_string());
            let steps: Vec<Sym> = case.steps.iter().map(|st| self.step(st, part.as_deref())).collect();
            let (a, b) = (case.span.line - 1, index.line_of(case.span.end.max(1) - 1));
            if b > a {
                self.out.folds.push((a, b));
            }
            root.children.push(Sym {
                name: case.title.clone(),
                detail: None,
                kind: SymKind::Case,
                start: case_start,
                end: case.span.end,
                sel_start: case.title_span.start,
                sel_end: case.title_span.end,
                children: steps,
            });
        }
        self.out.symbols = vec![root];
    }

    /// A step; `part` is what the case's `parse` step parses, if it has one,
    /// which its `expect` bodies are written in too.
    fn step(&mut self, step: &suite::Step, part: Option<&str>) -> Sym {
        let ks = step.keyword_span;
        let body = suite::step_body(&step.keyword);
        match body {
            Some(_) => self.tok(ks.start, ks.end, Tok::Step, 0),
            None => self.diag(
                ks.start,
                ks.end,
                Severity::Error,
                "step",
                format!("`{}` is not a step the conformance runner reads", step.keyword),
            ),
        }
        self.reference(ks.start, ks.end, Target::Step(step.keyword.clone()));
        for (arg, span) in step.args.iter().zip(&step.arg_spans) {
            let raw = &self.src()[span.start as usize..span.end as usize];
            if raw.starts_with('`') {
                self.tok(span.start, span.end, Tok::String, 0);
                continue;
            }
            let (value, vstart) = match arg.split_once(':') {
                Some((k, v)) if is_flag(k, v) => {
                    self.tok(span.start, span.start + k.len() as u32, Tok::Parameter, 0);
                    (v, span.start + k.len() as u32 + 1)
                }
                _ => (arg.as_str(), span.start),
            };
            let mut at = vstart;
            for piece in value.split(',') {
                let (s, e) = (at, at + piece.len() as u32);
                if let Some(label) = piece.strip_prefix('$') {
                    self.tok(s, e, Tok::Label, 0);
                    self.reference(s, e, Target::LabelUse(label.to_string()));
                } else if let Some(m) = Modality::from_keyword(piece) {
                    self.tok(s, e, Tok::Modality, class_bit(m.class()));
                    self.reference(s, e, Target::Modality(m));
                } else if piece.bytes().next().is_some_and(|b| b.is_ascii_uppercase()) && piece.bytes().all(|b| b.is_ascii_uppercase() || b == b'-' || b.is_ascii_digit()) {
                    self.tok(s, e, Tok::Verb, 0);
                    self.reference(s, e, Target::Relation { name: piece.to_string(), modality: None });
                } else if piece.contains(':') || piece.contains('@') {
                    self.node_tok(s, e, piece, 0);
                    self.reference(s, e, Target::Node(piece.to_string()));
                }
                at = e + 1;
            }
        }
        if !step.body_lines.is_empty() {
            let region = Region::lines(self.index, &step.body_lines);
            let language = match (body, step.keyword.as_str()) {
                (Some(Body::Parsed), _) => step.arg(0).unwrap_or("claim").to_string(),
                (_, "expect") if part.is_some() => part.unwrap().to_string(),
                (Some(Body::Claims), _) => String::new(),
                _ => "content".to_string(),
            };
            match language.as_str() {
                "" => {
                    self.claims(&region, FIXTURE);
                }
                "claim" => {
                    self.claims(&region, LENIENT);
                }
                "rule" => {
                    let (tokens, _) = editor::lex_rule(&region.text);
                    for tk in tokens {
                        let (s, e) = (region.at(tk.start), region.at(tk.end));
                        self.rule_tok(tk.kind, s, e);
                    }
                }
                _ => {}
            }
            let (a, b) = (step.span.line - 1, self.index.line_of(step.span.end.max(1) - 1));
            if b > a {
                self.out.folds.push((a, b));
            }
        }
        let line_end = self.index.line_end(step.span.line - 1);
        Sym {
            name: self.src()[ks.start as usize..line_end as usize].trim().to_string(),
            detail: None,
            kind: SymKind::Step,
            start: ks.start,
            end: step.span.end,
            sel_start: ks.start,
            sel_end: ks.end,
            children: Vec::new(),
        }
    }

    /// Tokens for a suite that does not parse, line by line.
    fn suite_lines(&mut self) {
        let index = self.index;
        for line in 0..index.line_count() {
            let (s, e) = (index.line_start(line), index.line_end(line));
            let text = index.text()[s as usize..e as usize].to_string();
            if let Some(rest) = text.strip_prefix("suite ") {
                self.tok(s, s + 5, Tok::Keyword, 0);
                let law = rest.trim();
                let ls = s + 6 + (rest.len() - rest.trim_start().len()) as u32;
                self.tok(ls, ls + law.len() as u32, Tok::Namespace, 0);
            } else if text.starts_with("case ") {
                self.tok(s, s + 4, Tok::Keyword, 0);
            } else if text.starts_with("    ") {
                self.claims(&Region::span(index.text(), s + 4, e), LENIENT);
            } else if let Some(rest) = text.strip_prefix("  ") {
                let kw: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
                if suite::step_body(&kw).is_some() {
                    self.tok(s + 2, s + 2 + kw.len() as u32, Tok::Step, 0);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arg {
    Node,
    Verb,
    Modality,
    Path,
    Number,
    Word,
    /// A claim reference: `%N`, `$label`, an id prefix or claim text.
    Claim,
    /// Rule body text.
    Pattern,
    /// `=> TEMPLATE`: claim text to the end of the line.
    Template,
}

/// Words of a line with their byte ranges, `offset` being where the line starts.
fn words_at(line: &str, offset: u32) -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut quote: Option<char> = None;
    for (i, c) in line.char_indices() {
        match (quote, start) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, _) if c == '"' || c == '`' => {
                quote = Some(c);
                start.get_or_insert(i);
            }
            (None, Some(s)) if c.is_whitespace() => {
                out.push((offset + s as u32, offset + i as u32, line[s..i].to_string()));
                start = None;
            }
            (None, None) if !c.is_whitespace() => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((offset + s as u32, offset + line.len() as u32, line[s..].to_string()));
    }
    out
}

fn is_flag(key: &str, value: &str) -> bool {
    suite::FLAGS.contains(&key) && !value.is_empty()
}

/// The body of the predicate at `(block, entry)`.
fn body_of(parsed: &Parsed, block: usize, entry: Option<usize>) -> Option<&PredBody> {
    let b = parsed.document.blocks.get(block)?;
    Some(match entry {
        None => &b.header.predicate.body,
        Some(i) => &b.entries.get(i)?.body,
    })
}

/// The `mod` of `mod:a`, as a byte length, when the name has a scheme.
fn scheme(name: &str) -> Option<usize> {
    let i = name.find(':')?;
    let prefix = &name[..i];
    (i > 0 && i + 1 < name.len() && prefix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')).then_some(i)
}

fn shown(dialect: &Dialect, node: &str) -> String {
    match dialect.get(node) {
        Some(d) if !d.kinds.is_empty() => {
            let kinds: Vec<&str> = d.kinds.iter().map(String::as_str).collect();
            format!("a {}", kinds.join(" and a "))
        }
        _ => "of no known type".to_string(),
    }
}
