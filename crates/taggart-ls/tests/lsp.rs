//! The server end to end, over an in-memory connection.

use std::thread::JoinHandle;
use std::time::Duration;

use lsp_server::{Connection, Message, Notification, Request, RequestId};
use lsp_types::notification::{
    DidOpenTextDocument, Exit, Initialized, Notification as _, PublishDiagnostics,
};
use lsp_types::request::{
    CodeActionRequest, Completion, GotoDefinition, HoverRequest, Initialize, InlayHintRequest,
    SemanticTokensFullRequest, Shutdown,
};
use lsp_types::*;
use taggart_ls::analysis::{TOKEN_MODIFIERS, TOKEN_TYPES};
use taggart_ls::server::{SourceStatus, VirtualDocumentParams, KERNEL_URI, STATUS, VIRTUAL_DOCUMENT};

const DIALECT: &str = include_str!("../../taggart-testkit/fixtures/dialect-code.tg");

struct Client {
    conn: Connection,
    server: Option<JoinHandle<()>>,
    next: i32,
    root: tempfile::TempDir,
}

impl Client {
    fn start() -> Client {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("dialect.tg"), DIALECT).unwrap();
        let (server, conn) = Connection::memory();
        let handle = std::thread::spawn(move || taggart_ls::serve(server).unwrap());
        let mut client = Client { conn, server: Some(handle), next: 0, root };
        let folder = WorkspaceFolder { uri: Url::from_file_path(client.root.path()).unwrap(), name: "t".into() };
        #[allow(deprecated)]
        let init = InitializeParams {
            workspace_folders: Some(vec![folder]),
            initialization_options: Some(serde_json::json!({ "offline": true })),
            ..InitializeParams::default()
        };
        let _: InitializeResult = client.request::<Initialize>(init);
        client.notify::<Initialized>(InitializedParams {});
        // The reply to `initialize` precedes indexing; a round trip waits it out,
        // so a test's later writes to the workspace never race the walk.
        let _: SourceStatus = client.custom(STATUS, ());
        client
    }

    fn uri(&self, name: &str) -> Url {
        Url::from_file_path(self.root.path().join(name)).unwrap()
    }

    fn notify<N: lsp_types::notification::Notification>(&self, params: N::Params) {
        self.conn.sender.send(Message::Notification(Notification::new(N::METHOD.into(), params))).unwrap();
    }

    fn request<R: lsp_types::request::Request>(&mut self, params: R::Params) -> R::Result {
        self.next += 1;
        let id = RequestId::from(self.next);
        self.conn.sender.send(Message::Request(Request::new(id.clone(), R::METHOD.into(), params))).unwrap();
        self.response(id)
    }

    fn custom<P: serde::Serialize, T: serde::de::DeserializeOwned>(&mut self, method: &str, params: P) -> T {
        self.next += 1;
        let id = RequestId::from(self.next);
        self.conn.sender.send(Message::Request(Request::new(id.clone(), method.into(), params))).unwrap();
        self.response(id)
    }

    fn response<T: serde::de::DeserializeOwned>(&self, id: RequestId) -> T {
        loop {
            match self.conn.receiver.recv_timeout(Duration::from_secs(20)).unwrap() {
                Message::Response(r) if r.id == id => {
                    assert!(r.error.is_none(), "{:?}", r.error);
                    return serde_json::from_value(r.result.unwrap_or_default()).unwrap();
                }
                _ => {}
            }
        }
    }

    /// Opens a document and returns the diagnostics published for it.
    fn open(&mut self, name: &str, text: &str) -> Vec<Diagnostic> {
        let uri = self.uri(name);
        let item = TextDocumentItem { uri: uri.clone(), language_id: String::new(), version: 1, text: text.into() };
        self.notify::<DidOpenTextDocument>(DidOpenTextDocumentParams { text_document: item });
        loop {
            match self.conn.receiver.recv_timeout(Duration::from_secs(20)).unwrap() {
                Message::Notification(n) if n.method == PublishDiagnostics::METHOD => {
                    let p: PublishDiagnosticsParams = serde_json::from_value(n.params).unwrap();
                    if p.uri == uri {
                        return p.diagnostics;
                    }
                }
                _ => {}
            }
        }
    }

    fn at(&self, name: &str, line: u32, character: u32) -> TextDocumentPositionParams {
        TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: self.uri(name) },
            position: Position { line, character },
        }
    }

    fn hover(&mut self, name: &str, line: u32, character: u32) -> String {
        let p = HoverParams { text_document_position_params: self.at(name, line, character), work_done_progress_params: Default::default() };
        match self.request::<HoverRequest>(p).map(|h| h.contents) {
            Some(HoverContents::Markup(m)) => m.value,
            other => panic!("no hover: {other:?}"),
        }
    }

    fn definition(&mut self, name: &str, line: u32, character: u32) -> Vec<Location> {
        let p = GotoDefinitionParams {
            text_document_position_params: self.at(name, line, character),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        match self.request::<GotoDefinition>(p) {
            Some(GotoDefinitionResponse::Array(v)) => v,
            other => panic!("no definition: {other:?}"),
        }
    }

    fn complete(&mut self, name: &str, line: u32, character: u32) -> Vec<String> {
        let p = CompletionParams {
            text_document_position: self.at(name, line, character),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        };
        match self.request::<Completion>(p) {
            Some(CompletionResponse::Array(v)) => v.into_iter().map(|i| i.label).collect(),
            other => panic!("no completion: {other:?}"),
        }
    }

    /// Decoded tokens: line, column, length, type name, modifier names.
    fn tokens(&mut self, name: &str) -> Vec<(u32, u32, u32, &'static str, Vec<&'static str>)> {
        let p = SemanticTokensParams {
            text_document: TextDocumentIdentifier { uri: self.uri(name) },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let Some(SemanticTokensResult::Tokens(t)) = self.request::<SemanticTokensFullRequest>(p) else { panic!("no tokens") };
        let (mut line, mut col) = (0, 0);
        t.data
            .iter()
            .map(|t| {
                if t.delta_line > 0 {
                    col = 0;
                }
                line += t.delta_line;
                col += t.delta_start;
                let mods = (0..TOKEN_MODIFIERS.len()).filter(|i| t.token_modifiers_bitset & (1 << i) != 0).map(|i| TOKEN_MODIFIERS[i]).collect();
                (line, col, t.length, TOKEN_TYPES[t.token_type as usize], mods)
            })
            .collect()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _: () = self.request::<Shutdown>(());
        self.notify::<Exit>(());
        if let Some(h) = self.server.take() {
            h.join().unwrap();
        }
    }
}

const CLAIMS: &str = "\
cap:y MUST IS Capability

mod:a MUST IS Module
  REQUIRES cap:y
  NEEDS cap:y
mod:a REQUIRES cap:y

mod:a REQIRES cap:y
cap:y REQUIRES cap:y
mod:a IS Widget
";

fn codes(diags: &[Diagnostic]) -> Vec<(u32, String)> {
    let code = |d: &Diagnostic| match &d.code {
        Some(NumberOrString::String(s)) => s.clone(),
        _ => String::new(),
    };
    diags.iter().map(|d| (d.range.start.line, code(d))).collect()
}

#[test]
fn diagnostics_follow_the_dialect() {
    let mut c = Client::start();
    let diags = c.open("a.tg", CLAIMS);
    let want = [
        (5, "bare-after-normative".to_string()),
        (7, "unknown-verb".to_string()),
        (8, "domain".to_string()),
        (9, "unknown-type".to_string()),
    ];
    assert_eq!(codes(&diags), want, "{diags:#?}");

    // The unknown verb offers the nearest one as a quick fix.
    let unknown = diags.iter().find(|d| d.range.start.line == 7).unwrap().clone();
    let p = CodeActionParams {
        text_document: TextDocumentIdentifier { uri: c.uri("a.tg") },
        range: unknown.range,
        context: CodeActionContext { diagnostics: vec![unknown], only: None, trigger_kind: None },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    };
    let actions = c.request::<CodeActionRequest>(p).unwrap();
    let Some(CodeActionOrCommand::CodeAction(fix)) = actions.first() else { panic!("no quick fix") };
    let edits = &fix.edit.as_ref().unwrap().changes.as_ref().unwrap()[&c.uri("a.tg")];
    assert_eq!(edits[0].new_text, "REQUIRES");
}

#[test]
fn a_parse_error_is_reported_where_it_is() {
    let mut c = Client::start();
    let diags = c.open("bad.tg", "mod:a MUST IS Module\nmod:b MUST\nmod:c IS Module\n");
    assert_eq!(codes(&diags), [(1, "syntax".to_string())], "{diags:#?}");
}

#[test]
fn hover_explains_the_relation_and_the_claim() {
    let mut c = Client::start();
    c.open("a.tg", CLAIMS);
    let requires = c.hover("a.tg", 3, 4);
    assert!(requires.contains("Module or document S needs capability or package O"), "{requires}");
    assert!(requires.contains("Module | Document → Capability | Package"), "{requires}");
    assert!(requires.contains("dialect.tg:21"), "{requires}");
    assert!(requires.contains("**MUST** (normative, inherited"), "{requires}");
    assert!(c.hover("a.tg", 4, 3).contains("alias of **REQUIRES**"));
    assert!(c.hover("a.tg", 2, 7).contains("normative modality"));
    assert!(c.hover("a.tg", 2, 16).contains("**Module**: type"));
}

#[test]
fn definitions_lead_to_declarations() {
    let mut c = Client::start();
    c.open("a.tg", CLAIMS);
    let needs = c.definition("a.tg", 4, 3);
    let lines: Vec<(bool, u32)> = needs.iter().map(|l| (l.uri == c.uri("dialect.tg"), l.range.start.line)).collect();
    assert_eq!(lines, [(true, 20), (true, 36)]);

    // `IS` is the kernel's, served as a virtual document here.
    let is = c.definition("a.tg", 2, 11);
    assert_eq!(is[0].uri.as_str(), KERNEL_URI);
    let text: Option<String> = c.custom(VIRTUAL_DOCUMENT, VirtualDocumentParams { uri: KERNEL_URI.into() });
    let text = text.unwrap();
    let line = text.lines().nth(is[0].range.start.line as usize).unwrap();
    assert!(line.starts_with("IS "), "{line}");
}

#[test]
fn completion_offers_what_fits() {
    let mut c = Client::start();
    c.open("b.tg", "mod:a MUST IS Module\ncap:y MUST IS Capability\nmod:a MUST \ncap:y MUST \nmod:a REQUIRES \n");
    let module = c.complete("b.tg", 2, 11);
    assert!(module.contains(&"REQUIRES".to_string()) && module.contains(&"DEPENDS-ON".to_string()), "{module:?}");
    assert!(!module.contains(&"MUST".to_string()), "a modality is already written: {module:?}");
    let capability = c.complete("b.tg", 3, 11);
    assert!(!capability.contains(&"REQUIRES".to_string()), "{capability:?}");
    assert!(capability.contains(&"IMPLEMENTS".to_string()), "{capability:?}");
    let objects = c.complete("b.tg", 4, 15);
    assert!(objects.contains(&"cap:y".to_string()) && !objects.contains(&"mod:a".to_string()), "{objects:?}");
}

#[test]
fn completion_knows_commands_steps_and_labels() {
    let mut c = Client::start();
    c.open("s.tgr", ":f\n");
    assert!(c.complete("s.tgr", 0, 2).contains(&":find".to_string()));
    c.open("x.suite", "suite law/x\n\ncase one\n  said user:a\n    $orig: mod:a MUST IS Module\n  wr\n  write e derived because:$\n");
    assert!(c.complete("x.suite", 5, 4).contains(&"write".to_string()));
    let labels = c.complete("x.suite", 6, 27);
    assert!(labels.contains(&"$orig".to_string()), "{labels:?}");
}

#[test]
fn tokens_carry_the_claim_class() {
    let mut c = Client::start();
    c.open("a.tg", CLAIMS);
    let tokens = c.tokens("a.tg");
    let at = |line, col| tokens.iter().find(|t| t.0 == line && t.1 == col).unwrap_or_else(|| panic!("no token at {line}:{col}: {tokens:?}"));
    assert_eq!((at(2, 6).3, at(2, 6).4.clone()), ("modality", vec!["normative"]));
    assert_eq!((at(3, 2).3, at(3, 2).4.clone()), ("verb", vec!["normative", "inherited"]));
    assert_eq!((at(5, 6).3, at(5, 6).4.clone()), ("verb", vec!["observed"]));

    let p = InlayHintParams {
        text_document: TextDocumentIdentifier { uri: c.uri("a.tg") },
        range: Range::new(Position::new(0, 0), Position::new(20, 0)),
        work_done_progress_params: Default::default(),
    };
    let hints: Vec<(u32, String)> = c
        .request::<InlayHintRequest>(p)
        .unwrap()
        .into_iter()
        .map(|h| match h.label {
            InlayHintLabel::String(s) => (h.position.line, s),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(hints, [(3, "MUST".to_string()), (4, "MUST".to_string())]);
}

#[test]
fn sessions_check_their_commands_and_follow_installs() {
    let mut c = Client::start();
    std::fs::create_dir(c.root.path().join("more")).unwrap();
    std::fs::write(c.root.path().join("more/extra.tg"), "GUARDS MUST IS Relation\n  DOMAIN Module\n").unwrap();
    let session = ":install dialect/more more/extra.tg\n:bogus\nmod:a MUST IS Module\nmod:a GUARDS mod:a\n";
    let diags = c.open("s.tgr", session);
    assert_eq!(codes(&diags), [(1, "command".to_string())], "{diags:#?}");
    let def = c.definition("s.tgr", 0, 25);
    assert_eq!(def[0].uri, c.uri("more/extra.tg"));
    assert!(c.hover("s.tgr", 3, 7).contains("GUARDS"));
}

#[test]
fn suites_check_their_steps_and_leave_fixtures_alone() {
    let mut c = Client::start();
    let suite = "\
suite law/x
  given
    mod:a MUST IS Module

case one
  write engine:x derived
    mod:a WHATEVER cap:q
  frobnicate
  expect pass
";
    let diags = c.open("x.suite", suite);
    assert_eq!(codes(&diags), [(7, "step".to_string())], "{diags:#?}");
    let tokens = c.tokens("x.suite");
    assert!(tokens.iter().any(|t| t.0 == 5 && t.1 == 2 && t.3 == "step"), "{tokens:?}");
    assert!(tokens.iter().any(|t| t.0 == 2 && t.1 == 10 && t.3 == "modality"), "{tokens:?}");
}

#[test]
fn the_status_names_the_offline_index() {
    let mut c = Client::start();
    let status: SourceStatus = c.custom(STATUS, ());
    assert_eq!(status.source, "workspace");
}
