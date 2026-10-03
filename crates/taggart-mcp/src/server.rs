//! MCP over stdio: JSON-RPC 2.0, one message a line.

use std::io::{self, BufRead, Write};

use serde_json::{json, Value};
use taggart_wire::{read_frame, Class, Error, ErrorCode, Request, Response, Transport};

use crate::tools::{self, Refusal};
use crate::Daemon;

/// The protocol versions spoken, newest first.
pub const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// How many claims about a node a `taggart://node/` resource reads.
const NODE_LIMIT: usize = 200;

const INSTRUCTIONS: &str = "Taggart is a governed store of claims (`subject MODALITY RELATION object`) about code and \
the things around it. Each tool is one taggart/1 operation, answered as this session's principal.
- Every read says the view it answered in, with the log head. `as_of` is a log sequence number from `head` or `log`, never a time.
- References are exact: full 64-hex claim ids, a prefix of at least 4 hex digits, or claim text. An ambiguous one lists candidates; choose one and call again.
- Retract by `id` with `expect` (the text you read), so a claim that changed since is not retracted.
- Give writes a `request_key` to make them safe to resend.
- Outcomes and errors say what to do next (`next`, `hint`): follow them rather than retrying blindly. A blocked write waits on a law; polling will not help.
- Resources: taggart://node/{node} (claims about a node) and taggart://claim/{id} (why a claim holds).";

/// What a server talks to: the store's daemon, or a stand-in in tests.
pub trait Session {
    fn call(&mut self, request: Request) -> Result<Response, String>;
    /// The tier asked for.
    fn tier(&self) -> Class;
    /// The tier granted, once connected.
    fn granted(&self) -> Option<Class>;
}

impl Session for Daemon {
    fn call(&mut self, request: Request) -> Result<Response, String> {
        Transport::call(self, request)
    }

    fn tier(&self) -> Class {
        Daemon::tier(self)
    }

    fn granted(&self) -> Option<Class> {
        Daemon::granted(self)
    }
}

pub struct Server<S> {
    session: S,
    /// Whether the session has been told it was granted less than it asked.
    told_grant: bool,
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>, data: Option<Value>) -> Value {
    let mut error = json!({ "code": code, "message": message.into() });
    if let Some(d) = data {
        error["data"] = d;
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

/// Decodes `%XX` escapes.
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The tool call a resource URI reads as.
fn resource_call(uri: &str) -> Option<(&'static str, Value)> {
    if let Some(node) = uri.strip_prefix("taggart://node/") {
        let node = percent_decode(node).filter(|n| !n.is_empty())?;
        return Some(("about", json!({ "node": node, "page": { "limit": NODE_LIMIT } })));
    }
    let claim = percent_decode(uri.strip_prefix("taggart://claim/")?)?;
    if claim.len() < 4 || !claim.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let claim = claim.to_ascii_lowercase();
    let key = if claim.len() == 64 { "id" } else { "prefix" };
    Some(("why", json!({ "claim": { key: claim } })))
}

impl<S: Session> Server<S> {
    pub fn new(session: S) -> Server<S> {
        Server { session, told_grant: false }
    }

    /// Serves `input` until it ends, answering on `output`.
    pub fn run(&mut self, input: impl BufRead, mut output: impl Write) -> io::Result<()> {
        let mut input = input;
        while let Some(line) = read_frame(&mut input)? {
            if let Some(reply) = self.line(&line) {
                output.write_all(reply.as_bytes())?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
        }
        Ok(())
    }

    /// The answer to one line, if it needs one.
    pub fn line(&mut self, line: &str) -> Option<String> {
        if line.trim().is_empty() {
            return None;
        }
        let reply = match serde_json::from_str::<Value>(line) {
            Ok(message) => self.handle(message),
            Err(e) => Some(rpc_error(Value::Null, -32700, format!("parse error: {e}"), None)),
        };
        reply.map(|r| r.to_string())
    }

    /// The answer to one message or batch, if it needs one.
    pub fn handle(&mut self, message: Value) -> Option<Value> {
        let message = match message {
            Value::Array(batch) => {
                let replies: Vec<Value> = batch.into_iter().filter_map(|m| self.handle(m)).collect();
                return (!replies.is_empty()).then_some(Value::Array(replies));
            }
            Value::Object(m) => m,
            _ => return Some(rpc_error(Value::Null, -32600, "invalid request: a message is an object", None)),
        };
        let id = message.get("id").cloned();
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // A response to a request of ours; we send none.
            return None;
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            // A notification: `initialized`, `cancelled`, and the rest need nothing.
            return None;
        };
        let result = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools::listed(self.session.tier()).iter().map(|t| t.definition()).collect::<Vec<_>>() })),
            "tools/call" => self.call_tool(&params),
            "resources/list" => Ok(json!({ "resources": [] })),
            "resources/templates/list" => Ok(templates()),
            "resources/read" => self.read_resource(&params),
            other => Err((-32601, format!("method not found: {other}"), None)),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, message, data)) => rpc_error(id, code, message, data),
        })
    }

    fn initialize(&self, params: &Value) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = asked.filter(|v| VERSIONS.contains(v)).unwrap_or(VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false }, "resources": {} },
            "serverInfo": { "name": "taggart-mcp", "title": "Taggart", "version": env!("CARGO_PKG_VERSION") },
            "instructions": INSTRUCTIONS,
        })
    }

    /// Sends a request, as a response or an error saying why it was not answered.
    fn send(&mut self, request: Request) -> (Response, Option<String>) {
        let response = self.session.call(request).unwrap_or_else(|e| {
            Response::err(
                0,
                Error::new(ErrorCode::Engine, format!("the store's daemon did not answer: {e}"))
                    .hint("taggart-mcp starts taggartd when nobody is listening; its log is beside the store, as <store>.taggartd.log"),
            )
        });
        let note = match self.session.granted() {
            Some(g) if g < self.session.tier() && !self.told_grant => {
                self.told_grant = true;
                Some(format!("the daemon granted this session the {} tier, not {}; calls above it are forbidden", g.name(), self.session.tier().name()))
            }
            _ => None,
        };
        (response, note)
    }

    fn call_tool(&mut self, params: &Value) -> Result<Value, (i64, String, Option<Value>)> {
        let name = params.get("name").and_then(Value::as_str).ok_or((-32602, "tools/call needs a tool `name`".to_string(), None))?;
        let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
        let request = match tools::request(name, arguments, self.session.tier()) {
            Ok(r) => r,
            Err(Refusal::Error(e)) => return Ok(tools::error(e)),
            Err(Refusal::Unknown(n)) => return Err((-32602, format!("unknown tool: {n}"), None)),
        };
        let (response, note) = self.send(request);
        Ok(tools::result(response, note.as_deref()))
    }

    fn read_resource(&mut self, params: &Value) -> Result<Value, (i64, String, Option<Value>)> {
        let uri = params.get("uri").and_then(Value::as_str).ok_or((-32602, "resources/read needs a `uri`".to_string(), None))?;
        let unknown = || (-32602, format!("unknown resource {uri}: read taggart://node/{{node}} or taggart://claim/{{id or hex prefix}}"), None);
        let (op, arguments) = resource_call(uri).ok_or_else(unknown)?;
        let request = match tools::request(op, arguments, Class::Read) {
            Ok(r) => r,
            Err(_) => return Err(unknown()),
        };
        let (response, note) = self.send(request);
        match tools::payload(response, note.as_deref()) {
            Ok(out) => Ok(json!({ "contents": [{ "uri": uri, "mimeType": "application/json", "text": out.to_string() }] })),
            Err(e) => {
                let code = match e.code {
                    ErrorCode::NotFound => -32002,
                    ErrorCode::BadRequest | ErrorCode::Ambiguous => -32602,
                    _ => -32603,
                };
                Err((code, e.message.clone(), Some(serde_json::to_value(&e).expect("an error serializes"))))
            }
        }
    }
}

fn templates() -> Value {
    json!({
        "resourceTemplates": [
            {
                "uriTemplate": "taggart://node/{node}",
                "name": "node",
                "title": "Claims about a node",
                "description": "The claims about a node, as its subject or object, at the head (the first 200)",
                "mimeType": "application/json",
            },
            {
                "uriTemplate": "taggart://claim/{claim}",
                "name": "claim",
                "title": "Why a claim holds",
                "description": "A claim's supports, verdicts and laws; {claim} is its id or a hex prefix of at least 4 digits",
                "mimeType": "application/json",
            },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use taggart_wire::{EffectiveView, Reply};

    /// Answers `head` with 7 and refuses everything else as not found.
    struct Stub {
        tier: Class,
        granted: Option<Class>,
        sent: Vec<Request>,
    }

    impl Session for Stub {
        fn call(&mut self, request: Request) -> Result<Response, String> {
            self.granted.get_or_insert(self.tier);
            self.sent.push(request.clone());
            Ok(match request {
                Request::Head => {
                    let mut r = Response::ok(1, Reply::Head { seq: 7 });
                    r.view = Some(EffectiveView { branch: None, as_of: None, head: 7 });
                    r
                }
                _ => Response::err(1, Error::not_found("nothing here").hint("look elsewhere")),
            })
        }

        fn tier(&self) -> Class {
            self.tier
        }

        fn granted(&self) -> Option<Class> {
            self.granted
        }
    }

    fn server(tier: Class) -> Server<Stub> {
        Server::new(Stub { tier, granted: None, sent: Vec::new() })
    }

    fn ask(s: &mut Server<Stub>, method: &str, params: Value) -> Value {
        s.handle(json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })).expect("an answer")
    }

    #[test]
    fn initialize_agrees_a_version() {
        let mut s = server(Class::Write);
        for (asked, want) in [("2025-06-18", "2025-06-18"), ("2025-03-26", "2025-03-26"), ("2024-11-05", "2024-11-05"), ("2099-01-01", VERSIONS[0])] {
            let r = ask(&mut s, "initialize", json!({ "protocolVersion": asked, "capabilities": {}, "clientInfo": { "name": "t" } }));
            assert_eq!(r["result"]["protocolVersion"], want, "{asked}");
        }
        let r = ask(&mut s, "initialize", json!({}));
        assert_eq!(r["result"]["capabilities"]["tools"]["listChanged"], false);
        assert!(r["result"]["instructions"].as_str().unwrap().contains("log sequence number"));
        assert!(s.session.sent.is_empty(), "initialize does not need the daemon");
    }

    #[test]
    fn notifications_and_responses_get_no_answer() {
        let mut s = server(Class::Read);
        assert_eq!(s.handle(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })), None);
        assert_eq!(s.handle(json!({ "jsonrpc": "2.0", "id": 3, "result": {} })), None);
        assert_eq!(s.line(""), None);
        let parse = s.line("{not json").unwrap();
        assert!(parse.contains("-32700"), "{parse}");
        let r = ask(&mut s, "sampling/createMessage", json!({}));
        assert_eq!(r["error"]["code"], -32601);
        assert_eq!(ask(&mut s, "ping", Value::Null)["result"], json!({}));
    }

    #[test]
    fn a_batch_is_answered_as_one() {
        let mut s = server(Class::Read);
        let r = s.handle(json!([
            { "jsonrpc": "2.0", "id": 1, "method": "ping" },
            { "jsonrpc": "2.0", "method": "notifications/initialized" },
            { "jsonrpc": "2.0", "id": 2, "method": "ping" },
        ]));
        assert_eq!(r.unwrap().as_array().unwrap().len(), 2);
    }

    #[test]
    fn tools_are_listed_and_called() {
        let mut s = server(Class::Read);
        let list = ask(&mut s, "tools/list", json!({}));
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"head") && !names.contains(&"write"));
        let r = ask(&mut s, "tools/call", json!({ "name": "head" }));
        assert_eq!(r["result"]["structuredContent"]["value"]["seq"], 7);
        let r = ask(&mut s, "tools/call", json!({ "name": "write", "arguments": { "claims": ["a MUST R b"] } }));
        assert_eq!(r["result"]["isError"], true);
        assert_eq!(r["result"]["structuredContent"]["error"]["code"], "forbidden");
        let r = ask(&mut s, "tools/call", json!({ "name": "nope" }));
        assert_eq!(r["error"]["code"], -32602);
        assert_eq!(s.session.sent, [Request::Head], "refused calls never reach the daemon");
    }

    #[test]
    fn a_lower_grant_is_said_once() {
        let mut s = Server::new(Stub { tier: Class::Write, granted: Some(Class::Read), sent: Vec::new() });
        let first = ask(&mut s, "tools/call", json!({ "name": "head" }));
        assert!(first["result"]["structuredContent"]["notes"][0]["text"].as_str().unwrap().contains("granted this session the read tier"));
        let second = ask(&mut s, "tools/call", json!({ "name": "head" }));
        assert!(second["result"]["structuredContent"].get("notes").is_none());
    }

    #[test]
    fn resources_read_through_about_and_why() {
        assert_eq!(
            resource_call("taggart://node/mod%3Aapp%3Ashop%2Fsrc%2Fa.ts"),
            Some(("about", json!({ "node": "mod:app:shop/src/a.ts", "page": { "limit": NODE_LIMIT } })))
        );
        assert_eq!(resource_call("taggart://node/mod:a"), Some(("about", json!({ "node": "mod:a", "page": { "limit": NODE_LIMIT } }))));
        assert_eq!(resource_call("taggart://claim/ABCD"), Some(("why", json!({ "claim": { "prefix": "abcd" } }))));
        let id = "ab".repeat(32);
        assert_eq!(resource_call(&format!("taggart://claim/{id}")), Some(("why", json!({ "claim": { "id": id } }))));
        assert_eq!(resource_call("taggart://claim/abc"), None);
        assert_eq!(resource_call("taggart://claim/mod:a"), None);
        assert_eq!(resource_call("taggart://node/"), None);
        assert_eq!(resource_call("https://x"), None);

        let mut s = server(Class::Read);
        let r = ask(&mut s, "resources/read", json!({ "uri": "taggart://node/mod:a" }));
        assert_eq!(r["error"]["code"], -32002, "{r}");
        assert_eq!(r["error"]["data"]["hint"], "look elsewhere");
        let r = ask(&mut s, "resources/templates/list", json!({}));
        assert_eq!(r["result"]["resourceTemplates"].as_array().unwrap().len(), 2);
    }
}
