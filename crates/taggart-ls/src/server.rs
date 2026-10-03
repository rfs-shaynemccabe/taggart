//! The server: open documents, the workspace's dialect index, and the LSP
//! requests answered from them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossbeam_channel::RecvTimeoutError;

use anyhow::Result;
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidChangeWatchedFiles, DidCloseTextDocument, DidOpenTextDocument, Notification as _,
    PublishDiagnostics,
};
use lsp_types::request::{
    CodeActionRequest, Completion, DocumentSymbolRequest, FoldingRangeRequest, GotoDefinition, HoverRequest,
    InlayHintRequest, Request as _, SemanticTokensFullRequest,
};
use lsp_types::*;
use serde::{Deserialize, Serialize};
use taggart_model::Modality;
use taggart_syntax::session;
use taggart_syntax::suite::{self, Body};

use crate::analysis::{self, Analysis, Kind, Severity, SymKind, Target, TOKEN_MODIFIERS, TOKEN_TYPES};
use crate::dialect::{Decl, Dialect, Site};
use crate::line_index::LineIndex;
use crate::live::{Live, STORE_URI};
use taggart_wire::Status;

/// The URI the kernel is served at when no workspace holds `kernel@1.tg`.
pub const KERNEL_URI: &str = "taggart:/kernel@1.tg";

/// A custom request: the text of a `taggart:` document.
pub const VIRTUAL_DOCUMENT: &str = "taggart/virtualDocument";

/// A custom request: where the dialect comes from.
pub const STATUS: &str = "taggart/status";

#[derive(Debug, Deserialize, Serialize)]
pub struct VirtualDocumentParams {
    pub uri: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SourceStatus {
    /// `workspace`, or `store` when the dialect comes from a live store.
    pub source: String,
    pub detail: String,
}

struct Doc {
    kind: Kind,
    index: LineIndex,
    analysis: Analysis,
    scope: Dialect,
}

pub struct Server {
    roots: Vec<PathBuf>,
    kernel_uri: Url,
    kernel_text: Option<String>,
    /// Declarations by `.tg` file, from disk or from the open document.
    files: BTreeMap<Url, Dialect>,
    /// Declarations of files sessions install from outside the workspace.
    installed: BTreeMap<PathBuf, Dialect>,
    docs: BTreeMap<Url, Doc>,
    global: Dialect,
    dirty: bool,
    live: Live,
}

impl Server {
    pub fn new(params: &InitializeParams) -> Server {
        let mut roots: Vec<PathBuf> = params
            .workspace_folders
            .iter()
            .flatten()
            .filter_map(|f| f.uri.to_file_path().ok())
            .collect();
        #[allow(deprecated)]
        if roots.is_empty() {
            if let Some(p) = params.root_uri.as_ref().and_then(|u| u.to_file_path().ok()) {
                roots.push(p);
            }
        }
        let option = |name: &str| params.initialization_options.as_ref().and_then(|o| o.get(name)).cloned();
        let store = option("store").and_then(|s| s.as_str().map(PathBuf::from)).filter(|s| !s.as_os_str().is_empty());
        let live = match option("offline").and_then(|v| v.as_bool()) {
            Some(true) => Live::offline(),
            _ => Live::new(store.as_deref(), &roots),
        };
        let mut server = Server {
            roots,
            kernel_uri: Url::parse(KERNEL_URI).expect("a valid URI"),
            kernel_text: None,
            files: BTreeMap::new(),
            installed: BTreeMap::new(),
            docs: BTreeMap::new(),
            global: Dialect::default(),
            dirty: true,
            live,
        };
        server.index_workspace();
        server
    }

    fn index_workspace(&mut self) {
        let mut found = Vec::new();
        for root in self.roots.clone() {
            walk(&root, &mut found);
        }
        for path in found {
            let Ok(uri) = Url::from_file_path(&path) else { continue };
            if path.ends_with("taggart-kernel/kernel@1.tg") {
                self.kernel_uri = uri.clone();
            }
            if let Ok(text) = std::fs::read_to_string(&path) {
                self.files.insert(uri.clone(), analysis::declarations(Kind::Claims, &uri, &text));
            }
        }
        if self.kernel_uri.scheme() == "taggart" {
            let text = taggart_kernel::kernel_text().to_string();
            self.files.insert(self.kernel_uri.clone(), analysis::declarations(Kind::Claims, &self.kernel_uri, &text));
            self.kernel_text = Some(text);
        }
        self.dirty = true;
    }

    fn global(&mut self) -> &Dialect {
        if self.dirty {
            let mut g = Dialect::default();
            if let Some(d) = self.live.dialect() {
                g.absorb(d);
            }
            // Other files first, the kernel last, so a dialect's own words come first.
            for (uri, d) in &self.files {
                if *uri != self.kernel_uri {
                    g.absorb(d);
                }
            }
            if let Some(k) = self.files.get(&self.kernel_uri) {
                g.absorb(k);
            }
            self.global = g;
            self.dirty = false;
        }
        &self.global
    }

    // ------------------------------------------------------------ documents

    fn open(&mut self, uri: Url, kind: Kind, text: String) {
        if kind == Kind::Claims {
            self.files.insert(uri.clone(), analysis::declarations(kind, &uri, &text));
            self.dirty = true;
        }
        let dir = uri.to_file_path().ok().and_then(|p| p.parent().map(Path::to_path_buf));
        if kind == Kind::Session {
            for path in analysis::installs(&text, dir.as_deref()) {
                self.load_install(&path);
            }
        }
        let own = analysis::declarations(kind, &uri, &text);
        let vocabulary = own.declares_vocabulary();
        let mut scope = own;
        if kind == Kind::Session {
            for path in analysis::installs(&text, dir.as_deref()) {
                if let Some(d) = self.installed.get(&path) {
                    scope.absorb(d);
                }
            }
        }
        scope.absorb(self.global());
        let index = LineIndex::new(&text);
        let mut analysis = analysis::analyze(kind, &text, dir.as_deref(), &scope);
        // A dialect is installed, not written, so only other claims are checked.
        if kind == Kind::Session || (kind == Kind::Claims && !vocabulary) {
            self.check(kind, &index, &mut analysis);
        }
        self.docs.insert(uri, Doc { kind, index, analysis, scope });
    }

    /// What the store's laws would make of the document's claims, written
    /// now: as the store's owner, or in a session as whoever `:as` names.
    fn check(&mut self, kind: Kind, index: &LineIndex, analysis: &mut Analysis) {
        if analysis.diagnostics.iter().any(|d| d.severity == Severity::Error) {
            return;
        }
        let Some(owner) = self.live.owner().map(str::to_string) else { return };
        let text = index.text();
        // Each piece of claim text, whom it is written as, and its 1-based lines.
        let pieces: Vec<(String, String, Vec<usize>)> = match kind {
            Kind::Session => {
                let mut whom = owner;
                let mut pieces = Vec::new();
                for b in session::scan(text).0 {
                    if b.is_command() {
                        let mut words = b.head.split_whitespace();
                        if let (Some(":as"), Some(p)) = (words.next(), words.next()) {
                            whom = p.to_string();
                        }
                    } else {
                        pieces.push((b.text(), whom.clone(), b.lines.clone()));
                    }
                }
                pieces
            }
            _ => vec![(text.to_string(), owner, (1..=index.line_count() as usize).collect())],
        };
        for (piece, whom, lines) in pieces {
            let Some(checked) = self.live.check(&piece, Some(&whom)) else { return };
            for c in checked {
                let Some(&line) = lines.get(c.span.line as usize - 1) else { continue };
                let line = line as u32 - 1;
                let end = index.line_end(line);
                let start = (index.line_start(line) + c.span.col.saturating_sub(1)).min(end);
                let o = &c.outcome;
                let why = if o.why.is_empty() { String::new() } else { format!(": {}", o.why.join("; ")) };
                let law = o.law.clone().unwrap_or_default();
                let (severity, code, message) = match o.status {
                    Status::Committed => continue,
                    Status::CommittedWithChanges => {
                        (Severity::Information, "changes", format!("written as {whom}, this would commit {}", o.changes.join("; ")))
                    }
                    Status::Refused => (Severity::Warning, "refused", format!("written as {whom}, {law} would refuse this{why}")),
                    Status::Held => {
                        let queue = o.queue.clone().unwrap_or_default();
                        (Severity::Warning, "held", format!("written as {whom}, {law} would hold this in {queue}{why}"))
                    }
                    Status::Blocked => (Severity::Warning, "blocked", format!("this would wait on {law}, which could not be resolved")),
                };
                analysis.diagnostics.push(analysis::Diag { start, end, severity, message, code, fix: None, deprecated: false });
            }
        }
    }

    fn load_install(&mut self, path: &Path) {
        let Ok(uri) = Url::from_file_path(path) else { return };
        if self.files.contains_key(&uri) || self.installed.contains_key(path) {
            return;
        }
        if let Ok(text) = std::fs::read_to_string(path) {
            self.installed.insert(path.to_path_buf(), analysis::declarations(Kind::Claims, &uri, &text));
        }
    }

    /// Re-analyses every open document, after the dialect changed.
    fn reanalyze(&mut self) -> Vec<Url> {
        let uris: Vec<Url> = self.docs.keys().cloned().collect();
        for uri in &uris {
            let doc = &self.docs[uri];
            let (kind, text) = (doc.kind, doc.index.text().to_string());
            self.open(uri.clone(), kind, text);
        }
        uris
    }

    fn publish(&self, uri: &Url) -> Option<Notification> {
        let doc = self.docs.get(uri)?;
        let diagnostics = doc
            .analysis
            .diagnostics
            .iter()
            .map(|d| Diagnostic {
                range: doc.index.range(d.start, d.end),
                severity: Some(match d.severity {
                    Severity::Error => DiagnosticSeverity::ERROR,
                    Severity::Warning => DiagnosticSeverity::WARNING,
                    Severity::Information => DiagnosticSeverity::INFORMATION,
                    Severity::Hint => DiagnosticSeverity::HINT,
                }),
                code: Some(NumberOrString::String(d.code.to_string())),
                source: Some("taggart".into()),
                message: d.message.clone(),
                tags: d.deprecated.then(|| vec![DiagnosticTag::DEPRECATED]),
                data: d.fix.as_ref().map(|f| serde_json::json!({ "fix": f })),
                ..Diagnostic::default()
            })
            .collect();
        let params = PublishDiagnosticsParams { uri: uri.clone(), diagnostics, version: None };
        Some(Notification::new(PublishDiagnostics::METHOD.into(), params))
    }

    /// The analysis of an open document, for tests.
    pub fn analysis(&self, uri: &Url) -> Option<&Analysis> {
        self.docs.get(uri).map(|d| &d.analysis)
    }

    // ------------------------------------------------------------ dispatch

    pub fn notification(&mut self, n: Notification) -> Vec<Notification> {
        let mut changed = Vec::new();
        let mut dialect_changed = false;
        match n.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(n.params) else { return vec![] };
                let doc = p.text_document;
                let kind = Kind::of_language(&doc.language_id).or_else(|| Kind::of_path(doc.uri.path()));
                if let Some(kind) = kind {
                    dialect_changed = kind == Kind::Claims;
                    self.open(doc.uri.clone(), kind, doc.text);
                    changed.push(doc.uri);
                }
            }
            DidChangeTextDocument::METHOD => {
                let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(n.params) else { return vec![] };
                let uri = p.text_document.uri;
                let Some(kind) = self.docs.get(&uri).map(|d| d.kind) else { return vec![] };
                if let Some(change) = p.content_changes.into_iter().last() {
                    dialect_changed = kind == Kind::Claims;
                    self.open(uri.clone(), kind, change.text);
                    changed.push(uri);
                }
            }
            DidCloseTextDocument::METHOD => {
                let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(n.params) else { return vec![] };
                let uri = p.text_document.uri;
                if let Some(doc) = self.docs.remove(&uri) {
                    if doc.kind == Kind::Claims {
                        self.reload(&uri);
                        dialect_changed = true;
                    }
                }
                let clear = PublishDiagnosticsParams { uri, diagnostics: Vec::new(), version: None };
                let mut out = vec![Notification::new(PublishDiagnostics::METHOD.into(), clear)];
                if dialect_changed {
                    out.extend(self.reanalyze().iter().filter_map(|u| self.publish(u)));
                }
                return out;
            }
            DidChangeWatchedFiles::METHOD => {
                let Ok(p) = serde_json::from_value::<DidChangeWatchedFilesParams>(n.params) else { return vec![] };
                for change in p.changes {
                    if self.docs.contains_key(&change.uri) || Kind::of_path(change.uri.path()) != Some(Kind::Claims) {
                        continue;
                    }
                    self.reload(&change.uri);
                    dialect_changed = true;
                }
            }
            _ => {}
        }
        if dialect_changed {
            self.dirty = true;
            changed = self.reanalyze();
        }
        changed.iter().filter_map(|u| self.publish(u)).collect()
    }

    /// Follows the store: when its dialect has changed, or its daemon came
    /// or went, every open document is analysed again.
    pub fn tick(&mut self) -> Vec<Notification> {
        if !self.live.refresh() {
            return Vec::new();
        }
        self.dirty = true;
        self.reanalyze().iter().filter_map(|u| self.publish(u)).collect()
    }

    fn reload(&mut self, uri: &Url) {
        match uri.to_file_path().ok().and_then(|p| std::fs::read_to_string(p).ok()) {
            Some(text) => {
                self.files.insert(uri.clone(), analysis::declarations(Kind::Claims, uri, &text));
            }
            None => {
                self.files.remove(uri);
            }
        }
        self.dirty = true;
    }

    pub fn request(&mut self, req: Request) -> Response {
        let id = req.id.clone();
        let result = match req.method.as_str() {
            HoverRequest::METHOD => self.params(req, |s, p: HoverParams| s.hover(p)),
            GotoDefinition::METHOD => self.params(req, |s, p: GotoDefinitionParams| s.definition(p)),
            Completion::METHOD => self.params(req, |s, p: CompletionParams| s.completion(p)),
            SemanticTokensFullRequest::METHOD => self.params(req, |s, p: SemanticTokensParams| s.semantic_tokens(p)),
            DocumentSymbolRequest::METHOD => self.params(req, |s, p: DocumentSymbolParams| s.symbols(p)),
            FoldingRangeRequest::METHOD => self.params(req, |s, p: FoldingRangeParams| s.folding(p)),
            InlayHintRequest::METHOD => self.params(req, |s, p: InlayHintParams| s.inlay_hints(p)),
            CodeActionRequest::METHOD => self.params(req, |s, p: CodeActionParams| s.code_actions(p)),
            VIRTUAL_DOCUMENT => self.params(req, |s, p: VirtualDocumentParams| s.virtual_document(p)),
            STATUS => Ok(serde_json::to_value(self.status()).expect("status serializes")),
            _ => return Response::new_err(id, ErrorCode::MethodNotFound as i32, format!("unhandled {}", req.method)),
        };
        match result {
            Ok(v) => Response::new_ok(id, v),
            Err(e) => Response::new_err(id, ErrorCode::InvalidParams as i32, e),
        }
    }

    fn params<P: serde::de::DeserializeOwned, R: Serialize>(
        &mut self,
        req: Request,
        f: impl FnOnce(&mut Self, P) -> R,
    ) -> Result<serde_json::Value, String> {
        let p: P = serde_json::from_value(req.params).map_err(|e| e.to_string())?;
        Ok(serde_json::to_value(f(self, p)).expect("a response serializes"))
    }

    pub fn status(&self) -> SourceStatus {
        let source = if self.live.dialect().is_some() { "store" } else { "workspace" };
        SourceStatus { source: source.into(), detail: self.live.describe() }
    }

    // ------------------------------------------------------------ requests

    fn at(&self, uri: &Url, position: Position) -> Option<(&Doc, u32)> {
        let doc = self.docs.get(uri)?;
        Some((doc, doc.index.offset(position)))
    }

    fn hover(&self, p: HoverParams) -> Option<Hover> {
        let (doc, offset) = self.at(&p.text_document_position_params.text_document.uri, p.text_document_position_params.position)?;
        let r = doc.analysis.target_at(offset)?;
        let d = &doc.scope;
        let text = match &r.target {
            Target::Relation { name, modality } => {
                let mut s = match d.relation(name) {
                    Some(decl) => relation_hover(name, decl, self),
                    None => format!("`{name}`: not a relation in scope"),
                };
                if let Some((m, inherited)) = modality {
                    let how = if *inherited { ", inherited from the block's header" } else { "" };
                    s.push_str(&format!("\n\nThis claim: **{}** ({}{how})", modality_word(*m), m.class().name()));
                }
                s
            }
            Target::Attribute(name) => match d.get(name) {
                Some(decl) => attribute_hover(decl, self),
                None => format!("`{name}`: an attribute nothing in scope declares"),
            },
            Target::Node(name) => node_hover(name, d.get(name)?, d, self),
            Target::Modality(m) => modality_hover(*m),
            Target::LabelUse(name) | Target::LabelDecl(name) => match doc.analysis.label(name) {
                Some(site) => format!("`${name}` labels\n```taggart\n{}\n```", site.line),
                None => format!("`${name}`: no claim here is labelled so"),
            },
            Target::Command(name) => {
                let (usage, help) = session::help(name)?;
                format!("`{usage}`\n\n{help}")
            }
            Target::Step(keyword) => {
                let body = match suite::step_body(keyword)? {
                    Body::None => "takes no body",
                    Body::Claims => "its body is claim text",
                    Body::Parsed => "its body is the text the parse hook reads (claim text, or the part its first argument names)",
                    Body::Content => "its body is opaque content",
                };
                format!("`{keyword}`: a conformance step; {body}")
            }
            Target::Path(path) => {
                let state = if path.exists() { "" } else { " (not found)" };
                format!("`{}`{state}", path.display())
            }
        };
        Some(Hover {
            contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value: text }),
            range: Some(doc.index.range(r.start, r.end)),
        })
    }

    pub fn site_link(&self, site: &Site) -> String {
        let name = if site.uri == self.kernel_uri {
            "kernel@1.tg".to_string()
        } else if site.uri.as_str() == STORE_URI {
            "the store".to_string()
        } else {
            site.uri.to_file_path().ok().map_or_else(|| site.uri.to_string(), |p| self.relative(&p))
        };
        format!("{name}:{}", site.range.start.line + 1)
    }

    fn relative(&self, path: &Path) -> String {
        for root in &self.roots {
            if let Ok(rel) = path.strip_prefix(root) {
                return rel.display().to_string();
            }
        }
        path.display().to_string()
    }

    fn definition(&self, p: GotoDefinitionParams) -> Option<GotoDefinitionResponse> {
        let uri = &p.text_document_position_params.text_document.uri;
        let (doc, offset) = self.at(uri, p.text_document_position_params.position)?;
        let r = doc.analysis.target_at(offset)?;
        let d = &doc.scope;
        let site = |s: &Site| Location { uri: s.uri.clone(), range: s.range };
        let mut out = Vec::new();
        match &r.target {
            Target::Relation { name, .. } => {
                if let Some(s) = d.relation(name).and_then(|decl| decl.site.as_ref()) {
                    out.push(site(s));
                }
                if let Some(s) = d.get(name).filter(|decl| decl.alias_of.is_some()).and_then(|decl| decl.site.as_ref()) {
                    out.push(site(s));
                }
            }
            Target::Attribute(name) | Target::Node(name) => out.extend(d.get(name).and_then(|x| x.site.as_ref()).map(site)),
            Target::LabelUse(name) | Target::LabelDecl(name) => {
                let l = doc.analysis.label(name)?;
                out.push(Location { uri: uri.clone(), range: doc.index.range(l.start, l.end) });
            }
            Target::Path(path) => {
                let target = Url::from_file_path(path).ok().filter(|_| path.exists())?;
                out.push(Location { uri: target, range: Range::default() });
            }
            Target::Modality(_) | Target::Command(_) | Target::Step(_) => {}
        }
        out.dedup();
        (!out.is_empty()).then_some(GotoDefinitionResponse::Array(out))
    }

    fn virtual_document(&self, p: VirtualDocumentParams) -> Option<String> {
        let uri = p.uri.replace("%40", "@");
        if uri == STORE_URI {
            return self.live.text().map(str::to_string);
        }
        (uri == self.kernel_uri.as_str()).then(|| self.kernel_text.clone()).flatten()
    }

    fn semantic_tokens(&self, p: SemanticTokensParams) -> Option<SemanticTokensResult> {
        let doc = self.docs.get(&p.text_document.uri)?;
        let idx = &doc.index;
        let mut data = Vec::new();
        let (mut prev_line, mut prev_col) = (0u32, 0u32);
        for t in &doc.analysis.tokens {
            // A token may span lines (a multi-line literal); LSP tokens do not.
            let (first, last) = (idx.line_of(t.start), idx.line_of(t.end.max(t.start + 1) - 1));
            for line in first..=last {
                let s = if line == first { t.start } else { idx.line_start(line) };
                let e = if line == last { t.end } else { idx.line_end(line) };
                if e <= s {
                    continue;
                }
                let col = idx.position(s).character;
                let delta_line = line - prev_line;
                let delta_start = if delta_line == 0 { col - prev_col } else { col };
                data.push(SemanticToken {
                    delta_line,
                    delta_start,
                    length: idx.utf16_len(s, e),
                    token_type: t.ty as u32,
                    token_modifiers_bitset: t.mods,
                });
                (prev_line, prev_col) = (line, col);
            }
        }
        Some(SemanticTokensResult::Tokens(SemanticTokens { result_id: None, data }))
    }

    fn symbols(&self, p: DocumentSymbolParams) -> Option<DocumentSymbolResponse> {
        let doc = self.docs.get(&p.text_document.uri)?;
        #[allow(deprecated)]
        fn convert(idx: &LineIndex, s: &analysis::Sym) -> DocumentSymbol {
            let range = idx.range(s.start, s.end.max(s.sel_end));
            let sel = idx.range(s.sel_start.max(s.start), s.sel_end.max(s.sel_start));
            DocumentSymbol {
                name: if s.name.is_empty() { "?".into() } else { s.name.clone() },
                detail: s.detail.clone(),
                kind: match s.kind {
                    SymKind::Relation => SymbolKind::FUNCTION,
                    SymKind::Type => SymbolKind::CLASS,
                    SymKind::Kernel => SymbolKind::MODULE,
                    SymKind::Node => SymbolKind::OBJECT,
                    SymKind::Claim => SymbolKind::FIELD,
                    SymKind::Suite => SymbolKind::MODULE,
                    SymKind::Case => SymbolKind::METHOD,
                    SymKind::Step => SymbolKind::EVENT,
                    SymKind::Section => SymbolKind::NAMESPACE,
                    SymKind::Command => SymbolKind::EVENT,
                },
                tags: None,
                deprecated: None,
                range,
                selection_range: sel,
                children: Some(s.children.iter().map(|c| convert(idx, c)).collect()),
            }
        }
        Some(DocumentSymbolResponse::Nested(doc.analysis.symbols.iter().map(|s| convert(&doc.index, s)).collect()))
    }

    fn folding(&self, p: FoldingRangeParams) -> Option<Vec<FoldingRange>> {
        let doc = self.docs.get(&p.text_document.uri)?;
        let mut folds = doc.analysis.folds.clone();
        folds.sort();
        folds.dedup();
        Some(
            folds
                .into_iter()
                .map(|(a, b)| FoldingRange { start_line: a, end_line: b, ..FoldingRange::default() })
                .collect(),
        )
    }

    fn inlay_hints(&self, p: InlayHintParams) -> Option<Vec<InlayHint>> {
        let doc = self.docs.get(&p.text_document.uri)?;
        let (from, to) = (doc.index.offset(p.range.start), doc.index.offset(p.range.end));
        Some(
            doc.analysis
                .hints
                .iter()
                .filter(|(o, _)| *o >= from && *o <= to)
                .map(|(o, label)| InlayHint {
                    position: doc.index.position(*o),
                    label: InlayHintLabel::String(label.clone()),
                    kind: None,
                    text_edits: None,
                    tooltip: Some(InlayHintTooltip::String("inherited from the block's header".into())),
                    padding_left: None,
                    padding_right: Some(true),
                    data: None,
                })
                .collect(),
        )
    }

    fn code_actions(&self, p: CodeActionParams) -> Option<CodeActionResponse> {
        let mut out = Vec::new();
        for d in &p.context.diagnostics {
            let Some(fix) = d.data.as_ref().and_then(|v| v.get("fix")).and_then(|f| f.as_str()) else { continue };
            let edit = TextEdit { range: d.range, new_text: fix.to_string() };
            let changes = std::collections::HashMap::from([(p.text_document.uri.clone(), vec![edit])]);
            out.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Change to `{fix}`"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![d.clone()]),
                edit: Some(WorkspaceEdit { changes: Some(changes), ..WorkspaceEdit::default() }),
                is_preferred: Some(true),
                ..CodeAction::default()
            }));
        }
        Some(out)
    }

    // ------------------------------------------------------------ completion

    fn completion(&self, p: CompletionParams) -> Option<CompletionResponse> {
        let uri = &p.text_document_position.text_document.uri;
        let (doc, offset) = self.at(uri, p.text_document_position.position)?;
        let idx = &doc.index;
        let line = idx.line_of(offset);
        let line_start = idx.line_start(line);
        let prefix = &idx.text()[line_start as usize..offset as usize];
        let word_start = prefix.rfind(char::is_whitespace).map_or(0, |i| i + 1);
        let word = &prefix[word_start..];
        let replace = idx.range(line_start + word_start as u32, offset);
        let item = |label: &str, kind: CompletionItemKind, detail: Option<String>, docs: Option<String>| CompletionItem {
            label: label.to_string(),
            kind: Some(kind),
            detail,
            documentation: docs.map(|d| Documentation::MarkupContent(MarkupContent { kind: MarkupKind::Markdown, value: d })),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit { range: replace, new_text: label.to_string() })),
            ..CompletionItem::default()
        };
        let mut items = Vec::new();

        if doc.kind == Kind::Session && prefix.starts_with(':') && word_start == 0 {
            for name in session::command_names().chain([":q"]) {
                let (usage, help) = session::help(name).unwrap_or((name, ""));
                items.push(item(name, CompletionItemKind::KEYWORD, Some(usage.to_string()), Some(help.to_string())));
            }
            return Some(CompletionResponse::Array(items));
        }
        if doc.kind == Kind::Suite && prefix.len() >= 2 && prefix[..2] == *"  " && prefix[2..].bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
            for (k, _) in suite::STEP_KEYWORDS {
                items.push(item(k, CompletionItemKind::KEYWORD, Some("step".into()), None));
            }
            return Some(CompletionResponse::Array(items));
        }
        // A label starts a word, or follows `:` or `,` as in `because:link,$orig`.
        let dollar = word.rfind('$').filter(|&i| i == 0 || word[..i].ends_with([':', ',']));
        if let Some(i) = dollar {
            let range = idx.range(line_start + (word_start + i) as u32, offset);
            for l in &doc.analysis.labels {
                let label = format!("${}", l.name);
                let mut it = item(&label, CompletionItemKind::REFERENCE, Some(l.line.clone()), None);
                it.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range, new_text: label }));
                items.push(it);
            }
            return Some(CompletionResponse::Array(items));
        }

        // Claim text: where in the predicate the cursor is.
        let (margin, subject) = match self.claim_context(doc, line) {
            Some(c) => c,
            None => return Some(CompletionResponse::Array(items)),
        };
        let body = prefix.get(margin..).unwrap_or("");
        let indented = body.starts_with([' ', '\t']);
        let mut words: Vec<&str> = body[..body.len() - word.len()].split_whitespace().collect();
        if !indented {
            if words.first().is_some_and(|w| w.starts_with('$') && w.ends_with(':')) {
                words.remove(0);
            }
            if words.is_empty() {
                return Some(CompletionResponse::Array(items));
            }
            words.remove(0);
        }
        let d = &doc.scope;
        let is_modal = |w: &&str| *w == "NOT" || Modality::from_keyword(w).is_some();
        if words.iter().all(is_modal) {
            let subject_types = subject.as_deref().map(|s| d.types_of(s)).unwrap_or_default();
            if !words.iter().any(|w| Modality::from_keyword(w).is_some()) {
                for m in ["MUST", "SHOULD", "MAY", "SHOULD-NOT", "MUST-NOT", "LIKELY"] {
                    let class = Modality::from_keyword(m).map_or("", |m| m.class().name());
                    items.push(item(m, CompletionItemKind::KEYWORD, Some(format!("{class} modality")), None));
                }
            }
            items.push(item("HAS", CompletionItemKind::KEYWORD, Some("an attribute".into()), None));
            let mut verbs: Vec<&Decl> = d.relations().filter(|r| !r.is_attribute()).collect();
            let fitting: Vec<&Decl> = verbs
                .iter()
                .copied()
                .filter(|r| d.relation(&r.name).is_some_and(|x| d.fits(&subject_types, &x.domain)))
                .collect();
            if !fitting.is_empty() {
                verbs = fitting;
            }
            for v in verbs {
                let r = d.relation(&v.name).unwrap_or(v);
                let detail = relation_detail(r);
                items.push(item(&v.name, CompletionItemKind::FUNCTION, Some(detail), r.gloss.clone()));
            }
        } else if words.last() == Some(&"HAS") {
            for a in d.relations().filter(|r| r.is_attribute()) {
                items.push(item(&format!("{}:", a.name), CompletionItemKind::PROPERTY, Some("attribute".into()), a.gloss.clone()));
            }
        } else if let Some(verb) = words.iter().rev().find(|w| d.relation(w).is_some() && !is_modal(w)) {
            let r = d.relation(verb)?;
            if r.name == "IS" {
                for t in d.names().filter(|n| d.is_type(n)) {
                    let decl = d.get(t);
                    items.push(item(t, CompletionItemKind::CLASS, Some("type".into()), decl.and_then(|x| x.gloss.clone())));
                }
            } else {
                for n in d.names() {
                    let Some(decl) = d.get(n) else { continue };
                    if decl.is_type() || decl.is_relation() || decl.kinds.is_empty() {
                        continue;
                    }
                    if !r.range.is_empty() && !d.fits(&d.types_of(n), &r.range) {
                        continue;
                    }
                    let kinds: Vec<&str> = decl.kinds.iter().map(String::as_str).collect();
                    items.push(item(n, CompletionItemKind::VALUE, Some(kinds.join(", ")), None));
                }
            }
        }
        Some(CompletionResponse::Array(items))
    }

    /// For a line of claim text: the indent the claim text starts at, and
    /// the subject of the block the line belongs to.
    fn claim_context(&self, doc: &Doc, line: u32) -> Option<(usize, Option<String>)> {
        let idx = &doc.index;
        let text_of = |l: u32| &idx.text()[idx.line_start(l) as usize..idx.line_end(l) as usize];
        let margin = match doc.kind {
            Kind::Claims => 0,
            Kind::Session if text_of(line).starts_with(':') => return None,
            Kind::Session => 0,
            Kind::Suite if text_of(line).starts_with("    ") => 4,
            Kind::Suite => return None,
        };
        let mut l = line;
        loop {
            let t = text_of(l);
            let body = t.get(margin..).unwrap_or("");
            if !body.is_empty() && !body.starts_with([' ', '\t', ';']) {
                let mut words = body.split_whitespace();
                let mut first = words.next()?;
                if first.starts_with('$') && first.ends_with(':') {
                    first = words.next()?;
                }
                return Some((margin, Some(first.to_string())));
            }
            if l == 0 || (margin > 0 && !t.starts_with("    ")) {
                return Some((margin, None));
            }
            l -= 1;
        }
    }
}

// ---------------------------------------------------------------- hovers

fn modality_word(m: Modality) -> &'static str {
    m.keyword().unwrap_or("observed")
}

fn relation_detail(r: &Decl) -> String {
    let side = |v: &[String]| if v.is_empty() { "Thing".to_string() } else { v.join(" | ") };
    format!("{} → {}", side(&r.domain), side(&r.range))
}

fn relation_hover(name: &str, r: &Decl, server: &Server) -> String {
    let mut s = format!("**{}**: relation", r.name);
    if name != r.name {
        s = format!("**{name}**: alias of **{}**", r.name);
    }
    if let Some(g) = &r.gloss {
        s.push_str(&format!("\n\n{g}"));
    }
    let mut rows = Vec::new();
    if !r.domain.is_empty() || !r.range.is_empty() {
        rows.push(format!("Domain → range: {}", relation_detail(r)));
    }
    if !r.admits.is_empty() {
        rows.push(format!("Admits: {}", r.admits.join(", ")));
    }
    if !r.asserted_by.is_empty() {
        let who: Vec<String> = r
            .asserted_by
            .iter()
            .map(|(w, m)| match m {
                Some(m) => format!("{w} ({m})"),
                None => w.clone(),
            })
            .collect();
        rows.push(format!("Asserted by: {}", who.join(", ")));
    }
    if let Some(i) = &r.inverse {
        rows.push(format!("Inverse: {i}"));
    }
    if let Some(to) = &r.renamed_to {
        rows.push(format!("Renamed to: {to}"));
    }
    if !r.deprecated_by.is_empty() {
        rows.push(format!("Deprecated by: {}", r.deprecated_by.join(", ")));
    }
    if let Some(site) = &r.site {
        rows.push(format!("Declared in {}", server.site_link(site)));
    }
    if !rows.is_empty() {
        s.push_str("\n\n");
        s.push_str(&rows.join("  \n"));
    }
    s
}

fn attribute_hover(a: &Decl, server: &Server) -> String {
    let mut s = format!("**{}**: attribute", a.name);
    if let Some(g) = &a.gloss {
        s.push_str(&format!("\n\n{g}"));
    }
    if !a.range.is_empty() {
        s.push_str(&format!("\n\nValues: {}", a.range.join(" | ")));
    }
    if let Some(site) = &a.site {
        s.push_str(&format!("\n\nDeclared in {}", server.site_link(site)));
    }
    s
}

fn node_hover(name: &str, decl: &Decl, d: &Dialect, server: &Server) -> String {
    let mut s = if decl.is_type() {
        let mut up: Vec<String> = d.supertypes(name).into_iter().filter(|t| t != name).collect();
        up.sort();
        let extends = if up.is_empty() { String::new() } else { format!(", extends {}", up.join(", ")) };
        format!("**{name}**: type{extends}")
    } else {
        let kinds: Vec<&str> = decl.kinds.iter().map(String::as_str).collect();
        if kinds.is_empty() {
            format!("**{name}**")
        } else {
            format!("**{name}**: {}", kinds.join(", "))
        }
    };
    if let Some(g) = &decl.gloss {
        s.push_str(&format!("\n\n{g}"));
    }
    if let Some(site) = &decl.site {
        s.push_str(&format!("\n\nDeclared in {}", server.site_link(site)));
    }
    s
}

fn modality_hover(m: Modality) -> String {
    let what = match m.class() {
        taggart_model::Class::Observed => "an observation: what a source saw",
        taggart_model::Class::Empirical => "an empirical claim: what a source believes likely",
        taggart_model::Class::Normative => "a norm: what ought to hold, set by an authority",
    };
    format!("**{}**: {} modality, {what}", modality_word(m), m.class().name())
}

// ---------------------------------------------------------------- workspace

/// `.tg` files under `dir`, skipping build output and hidden directories.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !name.starts_with('.') && name != "target" && name != "node_modules" {
                walk(&path, out);
            }
        } else if name.ends_with(".tg") {
            out.push(path);
        }
    }
}

// ---------------------------------------------------------------- the loop

pub fn capabilities() -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![":".into(), "$".into(), " ".into()]),
            ..CompletionOptions::default()
        }),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(SemanticTokensOptions {
            legend: SemanticTokensLegend {
                token_types: TOKEN_TYPES.iter().map(|t| SemanticTokenType::new(t)).collect(),
                token_modifiers: TOKEN_MODIFIERS.iter().map(|m| SemanticTokenModifier::new(m)).collect(),
            },
            full: Some(SemanticTokensFullOptions::Bool(true)),
            range: None,
            ..SemanticTokensOptions::default()
        })),
        document_symbol_provider: Some(OneOf::Left(true)),
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
        ..ServerCapabilities::default()
    }
}

/// Serves the protocol over a connection until the client shuts it down.
pub fn serve(connection: Connection) -> Result<()> {
    let caps = serde_json::to_value(capabilities())?;
    let init = connection.initialize(caps)?;
    let params: InitializeParams = serde_json::from_value(init)?;
    let mut server = Server::new(&params);
    loop {
        match connection.receiver.recv_timeout(POLL) {
            Ok(Message::Request(req)) => {
                if connection.handle_shutdown(&req)? {
                    return Ok(());
                }
                let resp = server.request(req);
                connection.sender.send(Message::Response(resp))?;
            }
            Ok(Message::Notification(n)) => {
                for out in server.notification(n) {
                    connection.sender.send(Message::Notification(out))?;
                }
            }
            Ok(Message::Response(_)) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        for n in server.tick() {
            connection.sender.send(Message::Notification(n))?;
        }
    }
}

/// How often the store's dialect is looked at while the editor is idle.
const POLL: Duration = Duration::from_secs(2);
