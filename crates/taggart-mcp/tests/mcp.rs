//! The binary over stdio against a store's running daemon.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use taggart_daemon::{server, Options, Service};
use taggart_wire::{ClaimInput, Class, Client, Hello, Request, Transport};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn operator(socket: &Path) -> Client {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let hello = Hello { protocol: taggart_wire::PROTOCOL.into(), client: "mcp".into(), principal: "user:owner".into(), tier: Class::Operator };
        match Client::connect(socket, hello) {
            Ok(c) => return c,
            Err(e) if Instant::now() > deadline => panic!("the daemon never listened: {e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn ok(c: &mut Client, r: Request) {
    c.call(r).unwrap().into_result().unwrap_or_else(|e| panic!("{e}"));
}

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    id: u64,
}

impl Mcp {
    fn start(store: &Path, run: &Path, tier: &str) -> Mcp {
        let mut child = Command::new(env!("CARGO_BIN_EXE_taggart-mcp"))
            .args(["--store".as_ref(), store.as_os_str(), "--principal".as_ref(), "agent:eve".as_ref(), "--tier".as_ref(), tier.as_ref()])
            .env("TAGGART_RUNTIME_DIR", run)
            .env("TAGGARTD", "/nonexistent/taggartd")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut mcp = Mcp { child, stdin, stdout, id: 0 };
        let init = mcp.ask("initialize", json!({ "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }));
        assert_eq!(init["protocolVersion"], "2025-03-26");
        mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        mcp
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// The whole answer to a request.
    fn answer(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params }));
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"));
        assert_eq!(answer["id"], self.id, "{answer}");
        answer
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        let answer = self.answer(method, params);
        assert!(answer.get("error").is_none(), "{method}: {answer}");
        answer["result"].clone()
    }

    fn tools(&mut self) -> Vec<String> {
        let list = self.ask("tools/list", json!({}));
        list["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
    }

    /// A tool's structured result, and whether it is an error.
    fn call(&mut self, name: &str, arguments: Value) -> (Value, bool) {
        let r = self.ask("tools/call", json!({ "name": name, "arguments": arguments }));
        let text: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text, r["structuredContent"], "the text is the structured content");
        (r["structuredContent"].clone(), r["isError"].as_bool().unwrap())
    }

    fn done(mut self) {
        drop(self.stdin);
        let status = self.child.wait().unwrap();
        assert!(status.success(), "{status}");
    }
}

#[test]
fn an_agent_works_the_store_through_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let run = dir.path().join("run");
    std::env::set_var("TAGGART_RUNTIME_DIR", &run);
    let root = repo();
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
    let dialect = std::fs::read_to_string(root.join("crates/taggart-testkit/fixtures/dialect-code.tg")).unwrap();
    ok(&mut op, Request::Install { label: "dialect/code".into(), text: dialect, stamp: true });
    let facts = ["cap:y MUST IS Capability", "mod:a MUST IS Module"].map(|c| ClaimInput::Text(c.into())).to_vec();
    ok(&mut op, Request::Write { claims: facts, stamp: false, request_key: None });

    // A read session lists only reads, and is refused a write before it is sent.
    let mut reader = Mcp::start(&store, &run, "read");
    let tools = reader.tools();
    assert!(tools.contains(&"about".to_string()) && !tools.contains(&"write".to_string()), "{tools:?}");
    assert_eq!(tools[0], "help");
    let (out, is_error) = reader.call("write", json!({ "claims": ["mod:a LIKELY REQUIRES cap:y"] }));
    assert!(is_error && out["error"]["code"] == "forbidden", "{out}");
    assert!(out["error"]["hint"].as_str().unwrap().contains("--tier write"), "{out}");
    reader.done();

    let mut agent = Mcp::start(&store, &run, "write");
    let tools = agent.tools();
    for t in ["write", "retract", "extract", "about", "why", "head"] {
        assert!(tools.contains(&t.to_string()), "{t} in {tools:?}");
    }
    for t in ["install", "settle", "shutdown", "hello", "emit"] {
        assert!(!tools.contains(&t.to_string()), "{t} in {tools:?}");
    }

    // A write commits as the session's principal and says so.
    let (out, is_error) = agent.call("write", json!({ "claims": ["mod:a LIKELY REQUIRES cap:y"], "request_key": "mcp-1" }));
    assert!(!is_error, "{out}");
    assert_eq!(out["type"], "outcomes", "{out}");
    let outcome = &out["value"][0];
    assert_eq!(outcome["status"], "committed", "{out}");
    let id = outcome["id"].as_str().unwrap().to_string();
    let (again, _) = agent.call("write", json!({ "claims": ["mod:a LIKELY REQUIRES cap:y"], "request_key": "mcp-1" }));
    assert_eq!(again["replayed"], true, "{again}");

    // Reads say the view they answered in.
    let (about, _) = agent.call("about", json!({ "node": "mod:a" }));
    assert!(about["value"]["items"].as_array().unwrap().iter().any(|c| c["id"] == id.as_str()), "{about}");
    let head = about["view"]["head"].as_u64().unwrap();
    assert!(head > 0, "{about}");
    let (why, _) = agent.call("why", json!({ "claim": { "id": id } }));
    let text = why["value"]["text"].as_str().unwrap().to_string();
    assert!(text.contains("REQUIRES cap:y"), "{why}");
    let (now, _) = agent.call("head", json!({}));
    assert_eq!(now["value"]["seq"], head);

    // A write the agent has no grant for is kept as a suggestion, which `find` shows.
    let (out, _) = agent.call("write", json!({ "claims": ["mod:a LIKELY PROVIDES cap:y"] }));
    assert_eq!(out["value"][0]["status"], "committed_with_changes", "{out}");
    let (found, _) = agent.call("find", json!({ "subject": "mod:a", "relation": "PROVIDES", "object": "cap:y" }));
    let items = found["value"]["items"].as_array().unwrap();
    assert!(items.len() == 1 && items[0]["claim"]["tags"] == json!(["suggested"]), "{found}");

    // Mistakes come back as tool errors that say what to do instead.
    let find = json!({ "subject": "mod:a", "relation": "REQUIRES", "object": "cap:y", "view": { "as_of": "2026-01-01" } });
    let (out, is_error) = agent.call("find", find);
    assert!(is_error && out["error"]["code"] == "bad_request", "{out}");
    assert!(out["error"]["hint"].as_str().is_some_and(|h| h.contains("log")), "{out}");
    let (out, is_error) = agent.call("install", json!({ "label": "x", "text": "" }));
    assert!(is_error && out["error"]["code"] == "forbidden", "{out}");
    let (out, is_error) = agent.call("write", json!({ "claims": ["mod:a LIKELY REQUIRES cap:y"], "stamp": true }));
    assert!(is_error && out["error"]["code"] == "bad_request", "{out}");
    let unknown = agent.answer("tools/call", json!({ "name": "nope", "arguments": {} }));
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");

    // A retract that expects other text retracts nothing.
    let (out, is_error) = agent.call("retract", json!({ "id": id, "expect": "mod:a MUST REQUIRES cap:y" }));
    assert!(is_error && out["error"]["code"] == "bad_request", "{out}");
    let (about, _) = agent.call("about", json!({ "node": "mod:a" }));
    assert!(about["value"]["items"].as_array().unwrap().iter().any(|c| c["id"] == id.as_str()), "{about}");

    // Resources read a node's claims and a claim's reasons.
    let templates = agent.ask("resources/templates/list", json!({}));
    assert_eq!(templates["resourceTemplates"].as_array().unwrap().len(), 2);
    let node = agent.ask("resources/read", json!({ "uri": "taggart://node/mod%3Aa" }));
    let content: Value = serde_json::from_str(node["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(content["type"], "claims", "{content}");
    let claim = agent.ask("resources/read", json!({ "uri": format!("taggart://claim/{}", &id[..12]) }));
    let content: Value = serde_json::from_str(claim["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(content["value"]["text"], text.as_str(), "{content}");
    let missing = agent.answer("resources/read", json!({ "uri": "taggart://claim/0000000000" }));
    assert_eq!(missing["error"]["code"], -32002, "{missing}");

    // The retract that expects what is there goes through.
    let (out, is_error) = agent.call("retract", json!({ "id": id, "expect": text }));
    assert!(!is_error, "{out}");
    agent.done();

    ok(&mut op, Request::Shutdown);
    daemon.join().unwrap();
}
