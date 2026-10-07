//! The server against a store's running daemon: the dialect comes from
//! the store and follows it, and claims are checked against its laws.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use lsp_server::Request as LspRequest;
use lsp_types::{InitializeParams, Url, WorkspaceFolder};
use taggart_daemon::{server, Options, Service};
use taggart_ls::server::{Server, SourceStatus, VirtualDocumentParams, STATUS, VIRTUAL_DOCUMENT};
use taggart_wire::{ClaimInput, Class, Client, Content, Hello, Reply, Request, Transport};

fn operator(socket: &Path) -> Client {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let hello = Hello { protocol: taggart_wire::PROTOCOL.into(), client: "live".into(), principal: "user:owner".into(), tier: Class::Operator };
        match Client::connect(socket, hello) {
            Ok(c) => return c,
            Err(e) if Instant::now() > deadline => panic!("the daemon never listened: {e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn ok(c: &mut Client, r: Request) -> Reply {
    c.call_finished(r).unwrap().into_result().unwrap_or_else(|e| panic!("{e}"))
}

fn install(c: &mut Client, label: &str, text: String) {
    ok(c, Request::Install { label: label.into(), text, stamp: true });
}

fn codes(server: &Server, uri: &Url) -> Vec<(u32, String, String)> {
    let a = server.analysis(uri).unwrap();
    let text = std::fs::read_to_string(uri.to_file_path().unwrap()).unwrap_or_default();
    let index = taggart_ls::line_index::LineIndex::new(&text);
    a.diagnostics.iter().map(|d| (index.position(d.start).line, d.code.to_string(), d.message.clone())).collect()
}

#[test]
fn the_dialect_and_the_checks_come_from_the_store() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("TAGGART_RUNTIME_DIR", dir.path().join("run"));
    let root = common::repo();
    taggart_lawbuild::built_for_tests().expect("building the laws and sources");

    let store = dir.path().join("store.db");
    let socket = server::socket(&store).unwrap();
    let daemon = {
        let (root, store, socket) = (root.clone(), store.clone(), socket.clone());
        std::thread::spawn(move || {
            let mut options = Options::new(root);
            options.prebuilt = true;
            options.store = Some(store);
            let mut service = Service::boot(options).expect("booting");
            server::serve(&mut service, &socket, None).unwrap();
        })
    };
    let mut op = operator(&socket);
    let read = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
    install(&mut op, "dialect/code", read("crates/taggart-testkit/fixtures/dialect-code.tg"));
    install(&mut op, "dialect/text", read("crates/taggart-cli/examples/sources/text.tg"));
    ok(&mut op, Request::Write { claims: vec![ClaimInput::Text("cap:y MUST IS Capability".into())], stamp: false, request_key: None });
    ok(&mut op, Request::RecordRevision { node: "mod:a".into(), rev: None, content: Content::Text("mod:a IS Module".into()), stamp: false });
    ok(&mut op, Request::Extract { extractor: "extractor:text".into(), node: "mod:a".into() });

    // A workspace with no dialect of its own: every word below is the store's.
    let workspace = dir.path().join("ws");
    std::fs::create_dir(&workspace).unwrap();
    let session = workspace.join("s.tgr");
    std::fs::write(&session, ":as agent:eve\nmod:a MUST REQUIRES cap:y\nmod:a LIKELY REQUIRES cap:y\nmod:a REQUIRES cap:y\n").unwrap();
    let mut server = Server::new(&InitializeParams {
        workspace_folders: Some(vec![WorkspaceFolder { uri: Url::from_file_path(&workspace).unwrap(), name: "ws".into() }]),
        initialization_options: Some(serde_json::json!({ "store": store })),
        ..InitializeParams::default()
    });
    let status: SourceStatus = serde_json::from_value(server.request(LspRequest::new(1.into(), STATUS.into(), ())).result.unwrap()).unwrap();
    assert_eq!(status.source, "store", "{status:?}");

    let uri = common::open(&mut server, &session);
    let found = codes(&server, &uri);
    let summary: Vec<(u32, &str)> = found.iter().map(|(l, c, _)| (*l, c.as_str())).collect();
    assert_eq!(summary, [(1, "changes"), (3, "refused")], "{found:#?}");
    assert!(found[0].2.contains("agent:eve") && found[0].2.contains("law/normative-write"), "{}", found[0].2);
    assert!(found[1].2.contains("law/admits"), "{}", found[1].2);

    // The store's dialect is a document of its own.
    let params = VirtualDocumentParams { uri: taggart_ls::live::STORE_URI.into() };
    let text = server.request(LspRequest::new(2.into(), VIRTUAL_DOCUMENT.into(), params)).result.unwrap();
    assert!(text.as_str().unwrap().contains("REQUIRES MUST IS Relation"));

    // A relation installed after the server connected is known once the head moves.
    let guards = workspace.join("g.tg");
    std::fs::write(&guards, "mod:a GUARDS mod:b\n").unwrap();
    let uri = common::open(&mut server, &guards);
    assert!(codes(&server, &uri).iter().any(|(_, c, _)| c == "unknown-verb"));
    install(&mut op, "dialect/extra", "GUARDS MUST IS Relation\n  HAS gloss: \"S protects O\"\n".into());
    std::thread::sleep(Duration::from_millis(2100));
    server.tick();
    assert!(!codes(&server, &uri).iter().any(|(_, c, _)| c == "unknown-verb"), "{:?}", codes(&server, &uri));

    // Without its daemon the server falls back to the workspace.
    ok(&mut op, Request::Shutdown);
    daemon.join().unwrap();
    std::thread::sleep(Duration::from_millis(2100));
    server.tick();
    let status: SourceStatus = serde_json::from_value(server.request(LspRequest::new(3.into(), STATUS.into(), ())).result.unwrap()).unwrap();
    assert_eq!(status.source, "workspace", "{status:?}");
}
