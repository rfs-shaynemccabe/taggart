//! A stand-in for an MCP-Gateway relay to Atlassian's MCP server, for
//! `producer:confluence` tests. It answers `tools/call getConfluencePage` as
//! a Streamable HTTP event stream, the way the relay does, from three pages
//! of the space `ENG`:
//!
//! - 100, "Picking", the parent of 101, in the folder 90, "Outbound";
//! - 101, "Pick Order", which links to 102 and is edited between fetches:
//!   each fetch is its next version, starting at 1;
//! - 102, "Pick Task", a child of 101, always at version 3.
//!
//! It answers `searchConfluenceUsingCql` for `id in (...)` with those
//! pages' ancestors, as `expand: content.ancestors` gives them. Any other
//! page is a tool error, and a request without a bearer token is a 401.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

/// The cloud id it expects.
pub const CLOUD_ID: &str = "cloud-test";

/// A running stand-in. It serves until the process exits.
pub struct MockConfluence {
    /// The relay URL: `http://127.0.0.1:<port>/v1/mcp/relay/test`.
    pub url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl MockConfluence {
    pub fn start() -> MockConfluence {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binding the mock relay");
        let url = format!("http://{}/v1/mcp/relay/test", listener.local_addr().unwrap());
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let fetches: Arc<Mutex<HashMap<String, u64>>> = Arc::default();
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (seen, fetches) = (seen.clone(), fetches.clone());
                std::thread::spawn(move || {
                    let _ = serve(stream, &seen, &fetches);
                });
            }
        });
        MockConfluence { url, requests }
    }

    /// Every request body so far.
    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

fn serve(stream: std::net::TcpStream, seen: &Mutex<Vec<Value>>, fetches: &Mutex<HashMap<String, u64>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let (mut length, mut authorized) = (0, false);
    loop {
        let mut h = String::new();
        reader.read_line(&mut h)?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let Some((name, value)) = h.split_once(':') else { continue };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap_or(0),
            "authorization" => authorized = value.trim().starts_with("Bearer ") && value.trim().len() > 7,
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let mut stream = stream;
    let (status, reply) = match serde_json::from_slice::<Value>(&body) {
        _ if !line.starts_with("POST /v1/mcp/relay/") => (404, json!({ "message": "not found" })),
        _ if !authorized => (401, json!({ "message": "no token" })),
        Ok(v) => {
            seen.lock().unwrap().push(v.clone());
            let answer = answer(&v, fetches);
            let text = format!("event: message\ndata: {answer}\n\n");
            return write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                text.len()
            );
        }
        Err(e) => (400, json!({ "message": e.to_string() })),
    };
    let text = reply.to_string();
    write!(stream, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len())
}

fn tool_text(id: &Value, text: String, error: bool) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": text }], "isError": error } })
}

fn answer(request: &Value, fetches: &Mutex<HashMap<String, u64>>) -> Value {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let params = &request["params"];
    let args = &params["arguments"];
    if request["method"] != "tools/call" || !matches!(params["name"].as_str(), Some("getConfluencePage" | "searchConfluenceUsingCql")) {
        return tool_text(&id, format!("unknown tool {}", params["name"]), true);
    }
    if args["cloudId"] != CLOUD_ID {
        return tool_text(&id, format!("no site with cloud id {}", args["cloudId"]), true);
    }
    if params["name"] == "searchConfluenceUsingCql" {
        return search(&id, args);
    }
    let page = args["pageId"].as_str().unwrap_or_default().to_string();
    let n = {
        let mut f = fetches.lock().unwrap();
        let n = f.entry(page.clone()).or_default();
        *n += 1;
        *n
    };
    let (title, parent, version, body) = match page.as_str() {
        "100" => ("Picking", Some("90"), 1, "# Picking\n\nHow orders are picked in the warehouse.".to_string()),
        "101" => (
            "Pick Order",
            Some("100"),
            n,
            format!(
                "## Overview\n\nPick Order walks a picker through the lines of a sales order, bin by bin.\n\n\
                 ## Steps\n\nScan the order, then each item, then confirm the quantity. Short picks go to \
                 [Pick Task](https://test.atlassian.net/wiki/spaces/ENG/pages/102/Pick+Task).\n\n\
                 Edited {n} times."
            ),
        ),
        "102" => ("Pick Task", Some("101"), 3, "A pick task holds the lines a picker still owes.".to_string()),
        _ => return tool_text(&id, format!("page {page} was not found"), true),
    };
    let page = json!({
        "id": page,
        "title": title,
        "parentId": parent,
        "parentType": parent.map(|p| if p == "90" { "folder" } else { "page" }),
        "version": { "number": version, "createdAt": format!("2026-01-0{version}T00:00:00.000Z") },
        "body": body,
    });
    tool_text(&id, page.to_string(), false)
}

/// The tree above each page, root first.
fn ancestors(page: &str) -> Option<Vec<Value>> {
    let outbound = json!({ "id": "90", "type": "folder", "title": "Outbound" });
    let picking = json!({ "id": "100", "type": "page", "title": "Picking" });
    let pick_order = json!({ "id": "101", "type": "page", "title": "Pick Order" });
    match page {
        "100" => Some(vec![outbound]),
        "101" => Some(vec![outbound, picking]),
        "102" => Some(vec![outbound, picking, pick_order]),
        _ => None,
    }
}

/// A CQL search `id in (...)`: each page found, with its ancestors.
fn search(id: &Value, args: &Value) -> Value {
    let cql = args["cql"].as_str().unwrap_or_default();
    let Some(ids) = cql.strip_prefix("id in (").and_then(|r| r.strip_suffix(')')) else {
        return tool_text(id, format!("the stand-in reads only `id in (...)`, not {cql}"), true);
    };
    let results: Vec<Value> = (ids.split(',').map(str::trim))
        .filter_map(|p| Some(json!({ "content": { "id": p, "type": "page", "ancestors": ancestors(p)? } })))
        .collect();
    tool_text(id, json!({ "results": results, "size": results.len() }).to_string(), false)
}
