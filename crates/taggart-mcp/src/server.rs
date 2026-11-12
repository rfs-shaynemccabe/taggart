//! MCP over stdio: JSON-RPC 2.0, one message a line.

use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use taggart_wire::{read_frame, Class, Error, ErrorCode, Note, NoteKind, OpStatus, Reply, Request, Response, Transport};

use crate::tools::{self, Refusal};
use crate::Daemon;

/// The protocol versions spoken, newest first.
pub const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// How many claims about a node a `taggart://node/` resource reads.
const NODE_LIMIT: usize = 200;

const INSTRUCTIONS: &str = "Taggart is a governed store of claims (`subject MODALITY RELATION object`) about code and \
the things around it. Each tool is one taggart/1 operation, answered as this session's principal.
- Call `help` first: it explains claims, node names, the store's dialect, how to read and write, and what to trust.
- Every read says the view it answered in, with the log head. `as_of` is a log sequence number from `head` or `log`, never a time.
- References are exact: full 64-hex claim ids, a prefix of at least 4 hex digits, or claim text. An ambiguous one lists candidates; choose one and call again.
- Retract by `id` with `expect` (the text you read), so a claim that changed since is not retracted.
- Give writes a `request_key` to make them safe to resend.
- Outcomes and errors say what to do next (`next`, `hint`): follow them rather than retrying blindly. A blocked write waits on a law; polling will not help.
- Resources: taggart://node/{node} (claims about a node), taggart://claim/{id} (why a claim holds) and taggart://guide (what `help` says).";

const GUIDE_URI: &str = "taggart://guide";

/// How long `extract`, `run_jobs` and `wait` wait for an operation:
/// `$TAGGART_MCP_WAIT_MS`, else 25 s.
fn wait_budget() -> Duration {
    Duration::from_millis(std::env::var("TAGGART_MCP_WAIT_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(25_000))
}

/// What a tool call reports progress through.
pub type Notify<'a> = &'a mut dyn FnMut(&Value);

/// What a server talks to: the store's daemon, or a stand-in in tests.
pub trait Session {
    fn call(&mut self, request: Request) -> Result<Response, String>;
    /// The tier asked for.
    fn tier(&self) -> Class;
    /// The tier granted, once connected.
    fn granted(&self) -> Option<Class>;
    /// Why the store's tools cannot be called yet, when the session has no
    /// store to call: a session that chooses its store later says so here.
    fn unbound(&self) -> Option<Error> {
        None
    }
    /// What to do when the daemon does not answer.
    fn unreachable_hint(&self) -> String {
        "taggart-mcp starts taggartd when nobody is listening; its log is beside the store, as <store>.taggartd.log".into()
    }
}

/// Tools a server offers beside the store's operations, such as choosing
/// which store a session talks to. They are listed after `help` and `wait`
/// and asked before the store's tools, and are given the session, to rebind
/// or to read.
pub trait Extension<S> {
    /// Its tools' MCP definitions.
    fn tools(&self, session: &S) -> Vec<Value>;
    /// What a call of `name` answers, as the result's structured content, or
    /// `None` if it is not one of its tools.
    fn call(&mut self, session: &mut S, name: &str, arguments: &Value) -> Option<Result<Value, Refusal>>;
    /// What it adds to the server's instructions.
    fn instructions(&self) -> Option<String> {
        None
    }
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
    extension: Option<Box<dyn Extension<S> + Send>>,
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
        Server { session, told_grant: false, extension: None }
    }

    /// The server with `extension`'s tools beside the store's.
    pub fn with_extension(mut self, extension: impl Extension<S> + Send + 'static) -> Server<S> {
        self.extension = Some(Box::new(extension));
        self
    }

    /// The session it talks through.
    pub fn session(&self) -> &S {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut S {
        &mut self.session
    }

    /// Serves `input` until it ends, answering on `output`.
    pub fn run(&mut self, input: impl BufRead, mut output: impl Write) -> io::Result<()> {
        let mut input = input;
        while let Some(line) = read_frame(&mut input)? {
            let mut failed = None;
            let reply = self.line_with(&line, &mut |n: &Value| {
                let sent = writeln!(output, "{n}").and_then(|_| output.flush());
                if let Err(e) = sent {
                    failed.get_or_insert(e);
                }
            });
            if let Some(e) = failed {
                return Err(e);
            }
            if let Some(reply) = reply {
                output.write_all(reply.as_bytes())?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
        }
        Ok(())
    }

    /// The answer to one line, if it needs one.
    pub fn line(&mut self, line: &str) -> Option<String> {
        self.line_with(line, &mut |_| {})
    }

    /// The answer to one line, sending the notifications it makes on the way.
    pub fn line_with(&mut self, line: &str, notify: Notify<'_>) -> Option<String> {
        if line.trim().is_empty() {
            return None;
        }
        let reply = match serde_json::from_str::<Value>(line) {
            Ok(message) => self.handle_with(message, notify),
            Err(e) => Some(rpc_error(Value::Null, -32700, format!("parse error: {e}"), None)),
        };
        reply.map(|r| r.to_string())
    }

    /// The answer to one message or batch, if it needs one.
    pub fn handle(&mut self, message: Value) -> Option<Value> {
        self.handle_with(message, &mut |_| {})
    }

    fn handle_with(&mut self, message: Value, notify: Notify<'_>) -> Option<Value> {
        let message = match message {
            Value::Array(batch) => {
                let replies: Vec<Value> = batch.into_iter().filter_map(|m| self.handle_with(m, notify)).collect();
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
            "tools/list" => Ok(self.list_tools()),
            "tools/call" => self.call_tool(&params, notify),
            "resources/list" => Ok(resources()),
            "resources/templates/list" => Ok(templates()),
            "resources/read" => self.read_resource(&params),
            other => Err((-32601, format!("method not found: {other}"), None)),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, message, data)) => rpc_error(id, code, message, data),
        })
    }

    fn list_tools(&self) -> Value {
        let mut listed: Vec<Value> = tools::listed(self.session.tier()).iter().map(|t| t.definition()).collect();
        if let Some(x) = &self.extension {
            listed.splice(2..2, x.tools(&self.session));
        }
        json!({ "tools": listed })
    }

    fn initialize(&self, params: &Value) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = asked.filter(|v| VERSIONS.contains(v)).unwrap_or(VERSIONS[0]);
        let instructions = match self.extension.as_ref().and_then(|x| x.instructions()) {
            Some(more) => format!("{INSTRUCTIONS}\n{more}"),
            None => INSTRUCTIONS.to_string(),
        };
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": { "listChanged": false }, "resources": {} },
            "serverInfo": { "name": "taggart-mcp", "title": "Taggart", "version": env!("CARGO_PKG_VERSION") },
            "instructions": instructions,
        })
    }

    /// Sends a request, as a response or an error saying why it was not answered.
    fn send(&mut self, request: Request) -> (Response, Option<String>) {
        if let Some(e) = self.session.unbound() {
            return (Response::err(0, e), None);
        }
        let response = self.session.call(request).unwrap_or_else(|e| {
            Response::err(
                0,
                Error::new(ErrorCode::Engine, format!("the store's daemon did not answer: {e}")).hint(self.session.unreachable_hint()),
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

    fn call_tool(&mut self, params: &Value, notify: Notify<'_>) -> Result<Value, (i64, String, Option<Value>)> {
        let name = params.get("name").and_then(Value::as_str).ok_or((-32602, "tools/call needs a tool `name`".to_string(), None))?;
        if name == tools::help().name {
            return Ok(tools::guide());
        }
        let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
        if let Some(x) = &mut self.extension {
            match x.call(&mut self.session, name, &arguments) {
                Some(Ok(out)) => return Ok(tools::structured(out)),
                Some(Err(Refusal::Error(e))) => return Ok(tools::error(e)),
                Some(Err(Refusal::Unknown(n))) => return Err((-32602, format!("unknown tool: {n}"), None)),
                None => {}
            }
        }
        let token = params.pointer("/_meta/progressToken").cloned();
        if name == tools::wait().name {
            let Some(id) = arguments.get("id").and_then(Value::as_u64) else {
                return Ok(tools::error(Error::bad_request("`wait` needs the operation's `id`").hint("`started` and `operations` give it")));
            };
            let budget = arguments.get("timeout_ms").and_then(Value::as_u64).map_or_else(wait_budget, Duration::from_millis);
            let (response, note) = self.wait(id, budget, token.as_ref(), notify);
            return Ok(tools::result(response, note.as_deref()));
        }
        let request = match tools::request(name, arguments, self.session.tier()) {
            Ok(r) => r,
            Err(Refusal::Error(e)) => return Ok(tools::error(e)),
            Err(Refusal::Unknown(n)) => return Err((-32602, format!("unknown tool: {n}"), None)),
        };
        let (response, note) = self.send(request);
        if let Some(Reply::Started(op)) = &response.result {
            let (id, budget) = (op.id, wait_budget());
            let (response, note) = self.wait(id, budget, token.as_ref(), notify);
            return Ok(tools::result(response, note.as_deref()));
        }
        Ok(tools::result(response, note.as_deref()))
    }

    /// Polls operation `id` for up to `budget`: its answer once it finished,
    /// else `operation`, with a note saying to wait again. Reports progress
    /// on `token` as it changes.
    fn wait(&mut self, id: u64, budget: Duration, token: Option<&Value>, notify: Notify<'_>) -> (Response, Option<String>) {
        let until = Instant::now() + budget;
        let mut pause = Duration::from_millis(2);
        let mut told = None;
        loop {
            let (response, note) = self.send(Request::Operation { id });
            let op = match &response.result {
                Some(Reply::Operation(op)) => op.clone(),
                _ => return (response, note),
            };
            if op.status.finished() {
                let mut done = match (op.status, op.result, op.error) {
                    (OpStatus::Done, Some(reply), _) => Response::ok(response.id, *reply),
                    (_, _, Some(e)) => Response::err(response.id, e),
                    (status, ..) => Response::err(response.id, Error::new(ErrorCode::Engine, format!("operation {id} was {}", status.name()))),
                };
                done.notes = op.notes;
                done.notes.extend(response.notes);
                return (done, note);
            }
            if let Some(token) = token {
                let at = (op.progress.done, op.progress.text.clone());
                if told.as_ref() != Some(&at) {
                    let mut p = json!({ "progressToken": token, "progress": op.progress.done, "message": op.progress.text });
                    if let Some(t) = op.progress.total {
                        p["total"] = json!(t);
                    }
                    notify(&json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": p }));
                    told = Some(at);
                }
            }
            if Instant::now() >= until || op.status == OpStatus::Paused {
                let mut response = response;
                let why = if op.status == OpStatus::Paused { "is paused" } else { "is still running" };
                let text = format!("operation {id} {why}; call `wait` with its id to wait again, or `operation` to look in on it");
                response.notes.push(Note { kind: NoteKind::Warning, text });
                return (response, note);
            }
            std::thread::sleep(pause.min(until.saturating_duration_since(Instant::now())));
            pause = (pause * 2).min(Duration::from_millis(250));
        }
    }

    fn read_resource(&mut self, params: &Value) -> Result<Value, (i64, String, Option<Value>)> {
        let uri = params.get("uri").and_then(Value::as_str).ok_or((-32602, "resources/read needs a `uri`".to_string(), None))?;
        if uri == GUIDE_URI {
            return Ok(json!({ "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": tools::GUIDE }] }));
        }
        let unknown = || (-32602, format!("unknown resource {uri}: read taggart://node/{{node}}, taggart://claim/{{id or hex prefix}} or {GUIDE_URI}"), None);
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

fn resources() -> Value {
    json!({
        "resources": [{
            "uri": GUIDE_URI,
            "name": "guide",
            "title": "Using Taggart",
            "description": "How Taggart works and how an agent uses this server; what the `help` tool returns",
            "mimeType": "text/markdown",
        }],
    })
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
    fn help_is_answered_by_the_shim() {
        let mut s = server(Class::Read);
        let list = ask(&mut s, "tools/list", json!({}));
        let help = &list["result"]["tools"][0];
        assert_eq!(help["name"], "help");
        assert_eq!(help["annotations"]["readOnlyHint"], true);
        let r = ask(&mut s, "tools/call", json!({ "name": "help", "arguments": {} }));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(r["result"]["content"][0]["text"], tools::GUIDE);
        assert!(tools::GUIDE.starts_with("# Using Taggart"));

        let r = ask(&mut s, "resources/list", json!({}));
        assert_eq!(r["result"]["resources"][0]["uri"], GUIDE_URI);
        let r = ask(&mut s, "resources/read", json!({ "uri": GUIDE_URI }));
        assert_eq!(r["result"]["contents"][0]["text"], tools::GUIDE);
        assert!(s.session.sent.is_empty(), "help needs no daemon");
    }

    /// A stub that has no store until the `bind` tool gives it one.
    struct Unbound {
        stub: Stub,
        bound: bool,
    }

    impl Session for Unbound {
        fn call(&mut self, request: Request) -> Result<Response, String> {
            self.stub.call(request)
        }

        fn tier(&self) -> Class {
            self.stub.tier
        }

        fn granted(&self) -> Option<Class> {
            self.stub.granted
        }

        fn unbound(&self) -> Option<Error> {
            (!self.bound).then(|| Error::bad_request("no store yet").hint("call `bind`"))
        }
    }

    struct Binder;

    impl Extension<Unbound> for Binder {
        fn tools(&self, _: &Unbound) -> Vec<Value> {
            vec![json!({ "name": "bind", "inputSchema": { "type": "object" } })]
        }

        fn call(&mut self, session: &mut Unbound, name: &str, _: &Value) -> Option<Result<Value, Refusal>> {
            (name == "bind").then(|| {
                session.bound = true;
                Ok(json!({ "bound": true }))
            })
        }

        fn instructions(&self) -> Option<String> {
            Some("- Call `bind` first.".into())
        }
    }

    #[test]
    fn an_extension_adds_tools_and_rebinds_the_session() {
        let stub = Stub { tier: Class::Read, granted: None, sent: Vec::new() };
        let mut s = Server::new(Unbound { stub, bound: false }).with_extension(Binder);
        let r = s.handle(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} })).unwrap();
        assert!(r["result"]["instructions"].as_str().unwrap().ends_with("- Call `bind` first."));
        let r = s.handle(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} })).unwrap();
        let names: Vec<&str> = r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names[..3], ["help", "wait", "bind"]);
        let call = |s: &mut Server<Unbound>, name: &str| {
            s.handle(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name } })).unwrap()
        };
        let r = call(&mut s, "head");
        assert_eq!(r["result"]["structuredContent"]["error"]["hint"], "call `bind`");
        assert!(s.session().stub.sent.is_empty(), "an unbound session sends nothing");
        assert_eq!(call(&mut s, "bind")["result"]["structuredContent"]["bound"], true);
        assert_eq!(call(&mut s, "head")["result"]["structuredContent"]["value"]["seq"], 7);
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
