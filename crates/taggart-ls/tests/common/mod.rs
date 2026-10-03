//! A server over the repository, driven without a connection.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use lsp_server::Notification;
use lsp_types::notification::{DidOpenTextDocument, Notification as _};
use lsp_types::{DidOpenTextDocumentParams, InitializeParams, TextDocumentItem, Url, WorkspaceFolder};
use taggart_ls::server::Server;

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

#[allow(deprecated)]
pub fn server() -> Server {
    let root = Url::from_file_path(repo()).unwrap();
    Server::new(&InitializeParams {
        workspace_folders: Some(vec![WorkspaceFolder { uri: root, name: "taggart".into() }]),
        initialization_options: Some(serde_json::json!({ "offline": true })),
        ..InitializeParams::default()
    })
}

pub fn open(server: &mut Server, path: &Path) -> Url {
    let uri = Url::from_file_path(path).unwrap();
    let params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: String::new(),
            version: 1,
            text: std::fs::read_to_string(path).unwrap(),
        },
    };
    server.notification(Notification::new(DidOpenTextDocument::METHOD.into(), params));
    uri
}
