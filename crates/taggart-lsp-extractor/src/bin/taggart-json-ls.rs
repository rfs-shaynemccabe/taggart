//! `taggart-json-ls`: a language server for JSON and JSONC documents, over
//! stdin and stdout. It serves `textDocument/documentSymbol` (the key tree)
//! and `textDocument/documentLink` (the workspace files a document names),
//! which `extractor:lsp-json` reads ([`taggart_lsp_extractor::json`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lsp_server::{Connection, ErrorCode, Message, Request, Response};
use serde_json::{json, Value};
use taggart_lsp_extractor::{decode, json};

fn path(uri: &str) -> Option<PathBuf> {
    uri.strip_prefix("file://").map(|p| PathBuf::from(decode(p)))
}

struct Server {
    workspace: Option<PathBuf>,
    texts: BTreeMap<String, String>,
}

impl Server {
    fn request(&self, req: &Request) -> Result<Value, String> {
        let uri = req.params.pointer("/textDocument/uri").and_then(Value::as_str).ok_or("no textDocument.uri")?;
        let Some(text) = self.texts.get(uri) else { return Ok(json!([])) };
        let Ok(root) = json::parse(text) else { return Ok(json!([])) };
        Ok(match req.method.as_str() {
            "textDocument/documentSymbol" => json::symbols(&root),
            _ => {
                let file = path(uri).ok_or("not a file URI")?;
                let dir = file.parent().unwrap_or(Path::new("/"));
                json::links(&root, self.workspace.as_deref().unwrap_or(dir), dir)
            }
        })
    }

    fn notification(&mut self, method: &str, params: &Value) {
        let uri = params.pointer("/textDocument/uri").and_then(Value::as_str).unwrap_or_default().to_string();
        match method {
            "textDocument/didOpen" => {
                self.texts.insert(uri, params.pointer("/textDocument/text").and_then(Value::as_str).unwrap_or_default().to_string());
            }
            "textDocument/didChange" => {
                if let Some(text) = params["contentChanges"].as_array().and_then(|c| c.last()).and_then(|c| c["text"].as_str()) {
                    self.texts.insert(uri, text.to_string());
                }
            }
            "textDocument/didClose" => {
                self.texts.remove(&uri);
            }
            _ => {}
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if std::env::args().any(|a| a == "--version") {
        println!("taggart-json-ls {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let (connection, io) = Connection::stdio();
    let caps = json!({ "textDocumentSync": 1, "documentSymbolProvider": true, "documentLinkProvider": { "resolveProvider": false } });
    let init = connection.initialize(caps)?;
    let workspace = init
        .pointer("/workspaceFolders/0/uri")
        .or_else(|| init.get("rootUri"))
        .and_then(Value::as_str)
        .and_then(path)
        .and_then(|p| p.canonicalize().ok());
    let mut server = Server { workspace, texts: BTreeMap::new() };
    for msg in &connection.receiver {
        match msg {
            Message::Request(req) => {
                if connection.handle_shutdown(&req)? {
                    break;
                }
                let resp = match req.method.as_str() {
                    "textDocument/documentSymbol" | "textDocument/documentLink" => match server.request(&req) {
                        Ok(v) => Response::new_ok(req.id, v),
                        Err(e) => Response::new_err(req.id, ErrorCode::InvalidParams as i32, e),
                    },
                    m => Response::new_err(req.id, ErrorCode::MethodNotFound as i32, format!("{m} is not served")),
                };
                connection.sender.send(Message::Response(resp))?;
            }
            Message::Notification(n) => server.notification(&n.method, &n.params),
            Message::Response(_) => {}
        }
    }
    drop(connection);
    io.join()?;
    Ok(())
}
