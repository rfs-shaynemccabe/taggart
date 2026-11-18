//! The hub end to end: its HTTP routes in process, each store a real
//! `taggartd` (this package's binary, as `taggart-hub taggartd`) under a
//! real Litestream replicating to a directory.
//!
//! Litestream comes from `$LITESTREAM`, else where `cargo xtask litestream`
//! puts it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request as HttpRequest, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use taggart_hub::api::{Store, StoreStatus};
use taggart_hub::config::Config;
use taggart_hub::{call, router, Hub};
use taggart_wire::{ClaimInput, Class, Reply, Request};
use tower::ServiceExt;

const ADMIN: &str = "person:root";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

fn litestream() -> PathBuf {
    if let Some(p) = std::env::var_os("LITESTREAM") {
        return PathBuf::from(p);
    }
    let version = std::fs::read_to_string(repo().join("packaging/litestream.version")).unwrap();
    let p = repo().join("target/litestream").join(version.trim()).join("litestream");
    assert!(p.is_file(), "no Litestream at {}: run `cargo xtask litestream`, or set LITESTREAM", p.display());
    p
}

fn setup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Sockets are named under here; a short path keeps them under the limit.
        let run = std::env::temp_dir().join(format!("tgh-{}", std::process::id()));
        std::env::set_var("TAGGART_RUNTIME_DIR", &run);
        taggart_lawbuild::built_for_tests().expect("building the laws and sources");
    });
}

struct TestHub {
    hub: Arc<Hub>,
    app: Router,
    rt: tokio::runtime::Runtime,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
    text: String,
}

impl TestHub {
    fn new(dir: &Path, tweak: impl FnOnce(&mut Config)) -> TestHub {
        setup();
        let mut config = Config::local(dir, Path::new(env!("CARGO_BIN_EXE_taggart-hub")));
        config.litestream = litestream();
        config.root = repo();
        config.prebuilt = true;
        config.admins = vec![ADMIN.into()];
        tweak(&mut config);
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let hub = Hub::open(config, rt.handle()).unwrap();
        TestHub { app: router(hub.clone()), hub, rt }
    }

    fn send(&self, method: Method, path: &str, headers: &[(&str, &str)], body: Option<Value>) -> Answer {
        match body {
            Some(b) => self.send_raw(method, path, headers, Some(("application/json", b.to_string()))),
            None => self.send_raw(method, path, headers, None::<(&str, String)>),
        }
    }

    fn send_raw(&self, method: Method, path: &str, headers: &[(&str, &str)], body: Option<(&str, impl Into<Body>)>) -> Answer {
        let mut req = HttpRequest::builder().method(method).uri(path);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let req = match body {
            Some((kind, b)) => req.header("content-type", kind).body(b.into()),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let app = self.app.clone();
        self.rt.block_on(async move {
            let r = app.oneshot(req).await.unwrap();
            let (status, headers) = (r.status(), r.headers().clone());
            let bytes = r.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8_lossy(&bytes).to_string();
            let body = serde_json::from_str(&text).unwrap_or(Value::Null);
            Answer { status, headers, body, text }
        })
    }

    /// A REST call as `who`.
    fn rest(&self, method: Method, path: &str, who: &str, body: Option<Value>) -> Answer {
        self.send(method, path, &[("x-taggart-dev-principal", who)], body)
    }

    fn create(&self, name: &str) -> String {
        let a = self.rest(Method::POST, "/v1/stores", ADMIN, Some(json!({ "name": name })));
        assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
        a.body["id"].as_str().unwrap().to_string()
    }

    fn store(&self, id: &str) -> Store {
        self.hub.store(id).unwrap()
    }

    /// Writes claims as the hub, which owns every store.
    fn declare(&self, id: &str, claims: &[&str]) {
        let mut d = self.hub.attach_hub(&self.store(id), Class::Write).unwrap();
        let claims = claims.iter().map(|c| ClaimInput::Text(c.to_string())).collect();
        let Reply::Outcomes(os) = call(&mut d, Request::Write { claims, stamp: false, request_key: None }).unwrap() else { panic!() };
        for o in os {
            assert!(o.is_committed() && !o.claim.as_ref().unwrap().has_tag("suggested"), "{o:?}");
        }
    }

    fn head(&self, id: &str) -> u64 {
        let mut d = self.hub.attach_hub(&self.store(id), Class::Read).unwrap();
        let Reply::Head { seq } = call(&mut d, Request::Head).unwrap() else { panic!() };
        seq
    }

    fn install_code_dialect(&self, id: &str) {
        let text = std::fs::read_to_string(repo().join("crates/taggart-testkit/fixtures/dialect-code.tg")).unwrap();
        let a = self.rest(Method::POST, &format!("/v1/stores/{id}/dialects"), ADMIN, Some(json!({ "label": "dialect/code", "text": text })));
        assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    }
}

impl Drop for TestHub {
    fn drop(&mut self) {
        self.hub.shutdown();
    }
}

fn wait_until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn files_under(dir: &Path) -> usize {
    std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| if e.path().is_dir() { files_under(&e.path()) } else { 1 }).sum()).unwrap_or(0)
}

#[test]
fn a_store_survives_losing_its_data() {
    let dir = tempfile::tempdir().unwrap();
    let id = {
        let h = TestHub::new(dir.path(), |c| c.idle_stop = Duration::from_secs(1));
        let id = h.create("Survives Loss");
        assert_eq!(id, "survives-loss");
        h.declare(&id, &["path:web/ MUST IS Scope"]);
        let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/owners"), ADMIN, Some(json!({ "principal": "person:ann", "scope": "path:web/" })));
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        let head = h.head(&id);

        // Idle, it is stopped; used again, it is started.
        assert!(h.hub.supervisor.running(&id));
        std::thread::sleep(Duration::from_millis(1200));
        h.hub.sweep();
        assert!(!h.hub.supervisor.running(&id), "an idle store is stopped");
        assert_eq!(h.head(&id), head, "a stopped store starts again on use");
        assert!(h.hub.supervisor.running(&id));

        wait_until("the replica", Duration::from_secs(30), || files_under(&dir.path().join("replica").join(&id)) > 0);
        std::thread::sleep(Duration::from_secs(2));
        id
    };

    // The hub stopped; its data goes, and the store comes back from its replica.
    std::fs::remove_dir_all(dir.path().join("data")).unwrap();
    let h = TestHub::new(dir.path(), |_| {});
    let a = h.rest(Method::GET, &format!("/v1/stores/{id}/owners"), ADMIN, None);
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let owners = a.body.as_array().unwrap();
    assert!(owners.iter().any(|o| o["principal"] == "person:ann" && o["scope"] == "path:web/"), "{}", a.text);

    // An active store with neither a database nor a replica is not booted empty.
    let ghost = Store { id: "ghost".into(), name: "ghost".into(), description: String::new(), status: StoreStatus::Active, created_by: ADMIN.into(), created_at: 0 };
    assert!(h.hub.registry.create_store(&ghost).unwrap());
    let e = h.hub.supervisor.ensure(&ghost).unwrap_err();
    assert!(e.contains("not booted empty"), "{e}");
    let a = h.rest(Method::GET, "/v1/stores/ghost/owners", ADMIN, None);
    assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE, "{}", a.text);
    assert!(!h.hub.supervisor.db("ghost").exists(), "no database was made for it");
}

/// An MCP session's requests, as one principal.
struct Mcp<'a> {
    h: &'a TestHub,
    path: String,
    who: String,
    /// Sent with every request: a dev email or API key.
    with: Vec<(&'static str, String)>,
    session: Option<String>,
    id: u64,
}

impl<'a> Mcp<'a> {
    fn new(h: &'a TestHub, path: &str, who: &str) -> Mcp<'a> {
        Mcp { h, path: path.into(), who: who.into(), with: Vec::new(), session: None, id: 0 }
    }

    fn with(mut self, header: &'static str, value: &str) -> Mcp<'a> {
        self.with.push((header, value.into()));
        self
    }

    fn post(&mut self, message: Value, extra: &[(&str, &str)]) -> Answer {
        let mut headers = vec![("x-taggart-dev-principal", self.who.as_str()), ("accept", "application/json, text/event-stream")];
        headers.extend(self.with.iter().map(|(k, v)| (*k, v.as_str())));
        let session = self.session.clone();
        if let Some(s) = &session {
            headers.push(("mcp-session-id", s.as_str()));
        }
        headers.extend_from_slice(extra);
        self.h.send(Method::POST, &self.path, &headers, Some(message))
    }

    fn ask(&mut self, method: &str, params: Value) -> Answer {
        self.id += 1;
        self.post(json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params }), &[])
    }

    fn initialize(&mut self) -> Answer {
        let a = self.ask("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }));
        if a.status == StatusCode::OK {
            self.session = Some(a.headers["mcp-session-id"].to_str().unwrap().to_string());
            let n = self.post(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }), &[]);
            assert_eq!(n.status, StatusCode::ACCEPTED);
        }
        a
    }

    fn tools(&mut self) -> Vec<String> {
        let a = self.ask("tools/list", json!({}));
        a.body["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
    }

    /// A tool's structured result, and whether it is an error.
    fn call(&mut self, name: &str, arguments: Value) -> (Value, bool) {
        let a = self.ask("tools/call", json!({ "name": name, "arguments": arguments }));
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        let r = &a.body["result"];
        (r["structuredContent"].clone(), r["isError"].as_bool().unwrap_or(false))
    }
}

#[test]
fn agents_reach_stores_over_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |_| {});
    let id = h.create("Agents");
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/members/person:eve"), ADMIN, Some(json!({ "tier": "write" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/members/agent:eve"), ADMIN, Some(json!({ "tier": "write" })));
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "agents are not members of their own: {}", a.text);

    // Without a principal, a 401 says where to find out how to authenticate.
    let a = h.send(Method::POST, "/mcp", &[], Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} })));
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert!(a.headers["www-authenticate"].to_str().unwrap().contains("/.well-known/oauth-protected-resource/mcp"));
    let a = h.send(Method::GET, "/.well-known/oauth-protected-resource/mcp", &[], None);
    assert_eq!(a.body["resource"], "http://localhost:3000/mcp", "{}", a.text);
    assert_eq!(h.send(Method::GET, "/mcp", &[], None).status, StatusCode::METHOD_NOT_ALLOWED);

    // An unbound session chooses its store; a person reaches it as their agent.
    let mut eve = Mcp::new(&h, "/mcp", "person:eve").with("x-taggart-dev-email", "eve@example.com");
    let init = eve.initialize();
    assert_eq!(init.status, StatusCode::OK, "{}", init.text);
    assert!(init.body["result"]["instructions"].as_str().unwrap().contains("use_store"));
    let tools = eve.tools();
    assert_eq!(tools[..5], ["help", "wait", "stores", "use_store", "current_store"], "{tools:?}");
    assert!(tools.contains(&"write".to_string()) && !tools.contains(&"settle".to_string()), "{tools:?}");
    let (out, is_error) = eve.call("head", json!({}));
    assert!(is_error && out["error"]["message"].as_str().unwrap().contains("use_store"), "{out}");
    let (out, _) = eve.call("stores", json!({}));
    assert_eq!(out["stores"][0]["store"], id.as_str(), "{out}");
    assert_eq!(out["stores"][0]["tier"], "write");
    let (out, is_error) = eve.call("use_store", json!({ "store": "nope" }));
    assert!(is_error && out["error"]["code"] == "not_found", "{out}");
    let (out, is_error) = eve.call("use_store", json!({ "store": id }));
    assert!(!is_error, "{out}");
    let (out, _) = eve.call("current_store", json!({}));
    assert_eq!((out["current"]["store"].as_str(), out["current"]["as"].as_str()), (Some(id.as_str()), Some("agent:eve")), "{out}");
    let (out, is_error) = eve.call("head", json!({}));
    assert!(!is_error && out["value"]["seq"].as_u64().unwrap() > 0, "{out}");
    let (out, is_error) = eve.call("write", json!({ "claims": ["path:x MUST IS Scope"] }));
    assert!(!is_error, "{out}");
    assert_eq!(out["value"][0]["status"], "committed_with_changes", "an agent's norm is a suggestion: {out}");
    let (out, _) = eve.call("suggested", json!({}));
    assert_eq!(out["value"]["items"].as_array().unwrap().len(), 1, "{out}");
    let (out, _) = eve.call("query", json!({ "pattern": "agent:eve MUST IS ?k" }));
    assert_eq!(out["value"]["items"][0]["bindings"]["k"], "Agent", "recorded on first contact: {out}");
    let (out, _) = eve.call("query", json!({ "pattern": "agent:eve MUST HAS gloss: ?g" }));
    assert!(out["value"]["items"][0]["bindings"]["g"].as_str().unwrap().contains("eve@example.com's agent"), "{out}");

    // Even a platform admin's agent governs nothing.
    let mut root = Mcp::new(&h, &format!("/mcp/s/{id}"), ADMIN);
    assert_eq!(root.initialize().status, StatusCode::OK);
    let tools = root.tools();
    assert!(tools.contains(&"write".to_string()) && !tools.contains(&"settle".to_string()), "{tools:?}");

    // A request that asks for progress is answered as an event stream.
    eve.id += 1;
    let message = json!({ "jsonrpc": "2.0", "id": eve.id, "method": "tools/call", "params": { "name": "head", "arguments": {}, "_meta": { "progressToken": "p1" } } });
    let a = eve.post(message, &[]);
    assert!(a.headers["content-type"].to_str().unwrap().starts_with("text/event-stream"), "{:?}", a.headers);
    assert!(a.text.contains("event: message") && a.text.contains("\"seq\""), "{}", a.text);

    // The session is eve's alone, and not hers with another key.
    let mut mallory = Mcp::new(&h, "/mcp", "person:mallory");
    mallory.session = eve.session.clone();
    assert_eq!(mallory.ask("tools/list", json!({})).status, StatusCode::FORBIDDEN);
    let mut keyed = Mcp::new(&h, "/mcp", "person:eve").with("x-taggart-dev-api-key", "k-eve");
    keyed.session = eve.session.clone();
    assert_eq!(keyed.ask("tools/list", json!({})).status, StatusCode::FORBIDDEN);
    let mut stranger = Mcp::new(&h, &format!("/mcp/s/{id}"), "person:mallory");
    assert_eq!(stranger.initialize().status, StatusCode::NOT_FOUND, "a store is not found by those who may not use it");

    // A bound session, capped to read.
    let mut reader = Mcp::new(&h, &format!("/mcp/s/{id}?tier=read"), "person:eve");
    assert_eq!(reader.initialize().status, StatusCode::OK);
    let tools = reader.tools();
    assert!(!tools.contains(&"use_store".to_string()) && !tools.contains(&"write".to_string()), "{tools:?}");
    let (out, is_error) = reader.call("write", json!({ "claims": ["path:y MUST IS Scope"] }));
    assert!(is_error && out["error"]["code"] == "forbidden", "{out}");
    let (out, is_error) = reader.call("head", json!({}));
    assert!(!is_error, "{out}");

    // Ending a session.
    let s = eve.session.clone().unwrap();
    let a = h.send(Method::DELETE, "/mcp", &[("x-taggart-dev-principal", "person:eve"), ("mcp-session-id", &s)], None);
    assert_eq!(a.status, StatusCode::NO_CONTENT);
    assert_eq!(eve.ask("tools/list", json!({})).status, StatusCode::NOT_FOUND);
}

#[test]
fn services_act_by_their_api_key() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |_| {});
    let (a_id, b_id) = (h.create("Service A"), h.create("Service B"));
    for id in [&a_id, &b_id] {
        let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/members/person:sam"), ADMIN, Some(json!({ "tier": "write" })));
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    }
    let put = |principal: &str, body: Value| h.rest(Method::PUT, &format!("/v1/stores/{a_id}/members/{principal}"), ADMIN, Some(body));

    // A service is bound to one key; no one else is.
    assert_eq!(put("app:probe", json!({ "tier": "write" })).status, StatusCode::BAD_REQUEST, "a service needs a key");
    assert_eq!(put("app:probe", json!({ "tier": "write", "apiKey": "not a key" })).status, StatusCode::BAD_REQUEST);
    assert_eq!(put("person:pat", json!({ "tier": "read", "apiKey": "k-probe" })).status, StatusCode::BAD_REQUEST);
    assert_eq!(put("app:taggart-hub", json!({ "tier": "write", "apiKey": "k-hub" })).status, StatusCode::UNPROCESSABLE_ENTITY);
    let a = put("app:probe", json!({ "tier": "write", "apiKey": "k-probe" }));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body["apiKey"], "k-probe");
    assert_eq!(put("app:other", json!({ "tier": "read", "apiKey": "k-probe" })).status, StatusCode::UNPROCESSABLE_ENTITY, "one key, one service");
    let a = h.rest(Method::GET, &format!("/v1/stores/{a_id}/members"), ADMIN, None);
    assert!(a.body.as_array().unwrap().iter().any(|m| m["principal"] == "app:probe" && m["apiKey"] == "k-probe"), "{}", a.text);

    // With that key, sam's token acts as the service in A, whose rules are suggestions too.
    let mut probe = Mcp::new(&h, &format!("/mcp/s/{a_id}"), "person:sam").with("x-taggart-dev-api-key", "k-probe");
    assert_eq!(probe.initialize().status, StatusCode::OK);
    let (out, _) = probe.call("query", json!({ "pattern": "app:probe MUST IS ?k" }));
    assert_eq!(out["value"]["items"][0]["bindings"]["k"], "Agent", "{out}");
    let (out, _) = probe.call("write", json!({ "claims": ["path:p MUST IS Scope"] }));
    assert_eq!(out["value"][0]["status"], "committed_with_changes", "{out}");
    let (out, _) = probe.call("suggested", json!({}));
    assert!(out.to_string().contains("\"app:probe\"") && !out.to_string().contains("agent:sam"), "{out}");

    // The same key where it binds no service, and sam without it, are sam's agent.
    let mut elsewhere = Mcp::new(&h, &format!("/mcp/s/{b_id}"), "person:sam").with("x-taggart-dev-api-key", "k-probe");
    assert_eq!(elsewhere.initialize().status, StatusCode::OK);
    elsewhere.call("write", json!({ "claims": ["path:q MUST IS Scope"] }));
    let (out, _) = elsewhere.call("suggested", json!({}));
    assert!(out.to_string().contains("\"agent:sam\"") && !out.to_string().contains("app:probe"), "{out}");
    let mut sam = Mcp::new(&h, &format!("/mcp/s/{a_id}"), "person:sam");
    assert_eq!(sam.initialize().status, StatusCode::OK);
    sam.call("write", json!({ "claims": ["path:r MUST IS Scope"] }));
    let (out, _) = sam.call("suggested", json!({}));
    assert!(out.to_string().contains("\"agent:sam\""), "{out}");

    // Nor does a key reach a store its service is not in for a stranger.
    let mut stranger = Mcp::new(&h, &format!("/mcp/s/{b_id}"), "person:zed").with("x-taggart-dev-api-key", "k-probe");
    assert_eq!(stranger.initialize().status, StatusCode::NOT_FOUND);
}

#[test]
fn admins_manage_stores_and_dialects() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |_| {});
    assert_eq!(h.rest(Method::POST, "/v1/stores", "person:bob", Some(json!({ "name": "x" }))).status, StatusCode::FORBIDDEN);
    let id = h.create("Dialects");
    assert_eq!(h.rest(Method::POST, "/v1/stores", ADMIN, Some(json!({ "name": "Dialects" }))).status, StatusCode::CONFLICT);

    // Members: bob reads; only admins see the list.
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/members/person:bob"), ADMIN, Some(json!({ "tier": "read" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let a = h.rest(Method::GET, "/v1/stores", "person:bob", None);
    assert_eq!(a.body[0]["id"], id.as_str(), "{}", a.text);
    assert_eq!(h.rest(Method::GET, &format!("/v1/stores/{id}/members"), "person:bob", None).status, StatusCode::FORBIDDEN);
    let a = h.rest(Method::GET, &format!("/v1/stores/{id}/members"), ADMIN, None);
    assert_eq!(a.body.as_array().unwrap().len(), 2, "the creator and bob: {}", a.text);
    assert_eq!(h.rest(Method::GET, "/v1/stores/dialects", "person:carol", None).status, StatusCode::NOT_FOUND);
    let a = h.rest(Method::GET, &format!("/v1/stores/{id}"), "person:bob", None);
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body["status"], "active");
    assert!(a.body["head"].as_u64().unwrap() > 0, "{}", a.text);
    assert_eq!(a.body["access"]["tier"], "read");

    // Owners: a scope must exist first, and a refusal is not remembered
    // against the same request once it does.
    let ann = json!({ "principal": "person:ann", "scope": "path:web/" });
    let owned_by_ann = |who: &str| {
        let a = h.rest(Method::GET, &format!("/v1/stores/{id}/owners"), who, None);
        a.body.as_array().unwrap().iter().any(|o| o["principal"] == "person:ann")
    };
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/owners"), ADMIN, Some(ann.clone()));
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", a.text);
    h.declare(&id, &["path:web/ MUST IS Scope"]);
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/owners"), ADMIN, Some(ann.clone()));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert!(owned_by_ann("person:bob"));
    let a = h.rest(Method::DELETE, &format!("/v1/stores/{id}/owners"), ADMIN, Some(ann.clone()));
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    assert!(!owned_by_ann(ADMIN));
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/owners"), ADMIN, Some(ann.clone()));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert!(owned_by_ann(ADMIN), "adding an owner back writes the claim again");
    let a = h.rest(Method::DELETE, &format!("/v1/stores/{id}/owners"), ADMIN, Some(ann));
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);

    // Dialects: validated on a scratch copy, then installed and archived.
    let text = std::fs::read_to_string(repo().join("crates/taggart-testkit/fixtures/dialect-code.tg")).unwrap();
    let body = json!({ "label": "dialect/code", "text": text });
    assert_eq!(h.rest(Method::POST, &format!("/v1/stores/{id}/dialects/validate"), "person:bob", Some(body.clone())).status, StatusCode::FORBIDDEN);
    let head = h.head(&id);
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/dialects/validate"), ADMIN, Some(body.clone()));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body["ok"], true, "{}", a.text);
    assert_eq!(h.head(&id), head, "validating leaves the store as it was");
    assert_eq!(files_under(&dir.path().join("data/scratch")), 0, "the scratch copy is gone");
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/dialects"), ADMIN, Some(body));
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    let url = a.body["record"]["url"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(url.strip_prefix("file://").unwrap()).unwrap(), text);
    assert!(h.head(&id) > head);
    let a = h.rest(Method::GET, &format!("/v1/stores/{id}/dialects"), "person:bob", None);
    assert_eq!(a.body.as_array().unwrap().len(), 1, "{}", a.text);
    assert_eq!(a.body[0]["installedBy"], ADMIN);

    // Any member reads an installed dialect's text, by sha; nobody else learns of it.
    let sha = a.body[0]["sha"].as_str().unwrap().to_string();
    let a = h.rest(Method::GET, &format!("/v1/stores/{id}/dialects/{sha}"), "person:bob", None);
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!((a.body["label"].as_str(), a.body["sha"].as_str(), a.body["text"].as_str()), (Some("dialect/code"), Some(sha.as_str()), Some(text.as_str())));
    assert_eq!(a.body["installedBy"], ADMIN);
    assert_eq!(h.rest(Method::GET, &format!("/v1/stores/{id}/dialects/{}", sha.to_uppercase()), "person:bob", None).status, StatusCode::OK);
    assert_eq!(h.rest(Method::GET, &format!("/v1/stores/{id}/dialects/{sha}"), "person:carol", None).status, StatusCode::NOT_FOUND);
    assert_eq!(h.rest(Method::GET, &format!("/v1/stores/{id}/dialects/not-a-sha"), "person:bob", None).status, StatusCode::BAD_REQUEST);
    let a = h.rest(Method::GET, &format!("/v1/stores/{id}/dialects/{}", "0".repeat(64)), "person:bob", None);
    assert_eq!(a.status, StatusCode::NOT_FOUND, "a sha never installed: {}", a.text);
    std::fs::remove_file(url.strip_prefix("file://").unwrap()).unwrap();
    let a = h.rest(Method::GET, &format!("/v1/stores/{id}/dialects/{sha}"), "person:bob", None);
    assert_eq!(a.status, StatusCode::NOT_FOUND, "a text gone from the archive: {}", a.text);
    assert!(a.text.contains("not in the archive"), "{}", a.text);

    // A dialect the store would refuse leaves it untouched.
    let head = h.head(&id);
    let bad = json!({ "label": "dialect/bad", "text": "Thing MUST IS Type\nlaw/x MUST IS Law\n  HAS implementation: `@nobody/nothing@1.0.0#law/x@sha256:00`\n  HAS hook: admit\n" });
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/dialects"), ADMIN, Some(bad));
    assert!(a.status.is_client_error() || a.status.is_server_error(), "{} {}", a.status, a.text);
    assert_eq!(h.head(&id), head, "{}", a.text);
    let a = h.rest(Method::GET, &format!("/v1/stores/{id}/dialects"), ADMIN, None);
    assert_eq!(a.body.as_array().unwrap().len(), 1, "a refused install is not recorded");

    let audit = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
    for action in ["create_store", "put_member", "put_owner", "delete_owner", "install_dialect"] {
        assert!(audit.contains(&format!("\"action\":\"{action}\"")), "{action} in {audit}");
    }
}

/// Whether the store holds `claim` live, stamped as the hub's daemons stamp.
fn holds(h: &TestHub, id: &str, claim: &str) -> bool {
    let mut d = h.hub.attach_hub(&h.store(id), Class::Read).unwrap();
    let request = Request::Lookup { view: Default::default(), claim: taggart_wire::ClaimRef::Text(claim.into()), stamp: true };
    call(&mut d, request).is_ok()
}

#[test]
fn a_store_s_pins_follow_the_artifacts_the_hub_ships() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |_| {});
    let id = h.create("Pins");
    h.install_code_dialect(&id);
    assert_eq!(h.hub.repin(), [], "a store installed from this image is current");

    // As an older image left it: extractor:lsp pinned to another artifact,
    // and an input of the dialect retracted by the owner since.
    let current = "extractor:lsp MUST HAS implementation: `file://target/sources/lsp-process@sha256:{{lsp-process}}` @kernel:dialect/code";
    let old = format!("extractor:lsp MUST HAS implementation: `file://target/sources/lsp-process@sha256:{}` @kernel:dialect/code", "0".repeat(64));
    let input = "extractor:lsp MUST HAS input: `Tree` @kernel:dialect/code";
    let mut d = h.hub.attach_hub(&h.store(&id), Class::Operator).unwrap();
    let Reply::Installed(i) = call(&mut d, Request::Install { label: "dialect/code".into(), text: old.clone(), stamp: false }).unwrap() else { panic!() };
    assert!(i.outcomes.iter().all(|o| o.is_committed()), "{i:?}");
    let retract = Request::Retract { id: None, claim: Some(ClaimInput::Text(input.into())), expect: None, stamp: false, request_key: None };
    let Reply::Outcomes(os) = call(&mut d, retract).unwrap() else { panic!() };
    assert!(os.iter().all(|o| o.is_committed()), "{os:?}");
    drop(d);
    assert!(holds(&h, &id, &old) && !holds(&h, &id, current) && !holds(&h, &id, input));

    let r = h.hub.repin();
    assert_eq!(r.len(), 1, "{r:#?}");
    assert_eq!((r[0].store.as_str(), r[0].label.as_str()), (id.as_str(), "dialect/code"));
    assert_eq!((r[0].written.as_slice(), r[0].refused.as_slice()), ([current.to_string()].as_slice(), [].as_slice()), "only the stale pin");
    assert!(holds(&h, &id, current) && !holds(&h, &id, &old), "the pin is this image's again");
    assert!(!holds(&h, &id, input), "what the owner retracted stays retracted");
    assert_eq!(h.hub.repin(), [], "and nothing is written again");

    let audit = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
    assert!(audit.contains("\"action\":\"repin\"") && audit.contains("1 of 1 pins written"), "{audit}");
}

#[test]
fn owners_review_what_agents_suggest() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |_| {});
    let id = h.create("Review");
    h.install_code_dialect(&id);
    h.declare(
        &id,
        &["path:web/ MUST IS Scope", "mod:a MUST IS Module", "mod:a MUST PART-OF path:web/", "cap:y MUST IS Capability", "cap:z MUST IS Capability", "cap:w MUST IS Capability"],
    );
    for (who, tier) in [("person:eve", "write"), ("person:ann", "write"), ("person:bob", "write")] {
        let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/members/{who}"), ADMIN, Some(json!({ "tier": tier })));
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    }
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/members/person:eve"), ADMIN, Some(json!({ "tier": "write", "email": "eve@example.com" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/owners"), ADMIN, Some(json!({ "principal": "person:ann", "scope": "path:web/" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    h.declare(&id, &["person:bob MUST IS Human"]);

    // An agent proposes norms in a scope it does not own.
    let mut eve = Mcp::new(&h, &format!("/mcp/s/{id}"), "person:eve");
    assert_eq!(eve.initialize().status, StatusCode::OK);
    for cap in ["cap:y", "cap:z", "cap:w"] {
        let (out, _) = eve.call("write", json!({ "claims": [format!("mod:a MUST REQUIRES {cap}")] }));
        assert_eq!(out["value"][0]["status"], "committed_with_changes", "{out}");
    }

    // The owner sees them.
    let review = |who: &str| h.rest(Method::GET, &format!("/v1/stores/{id}/review"), who, None);
    let a = review("person:ann");
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body["scopes"], json!(["path:web/"]));
    let items = a.body["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 3, "{}", a.text);
    let id_of = |cap: &str| items.iter().find(|i| i["text"].as_str().unwrap().contains(cap)).unwrap()["id"].as_str().unwrap().to_string();
    let (y, z, w) = (id_of("cap:y"), id_of("cap:z"), id_of("cap:w"));
    assert_eq!(items[0]["kind"], "suggested");
    assert_eq!(items[0]["proposer"], json!(["agent:eve"]));
    assert_eq!(a.body["emails"], json!({ "agent:eve": "eve@example.com" }), "the owner, not an admin, sees whose agent it is");
    assert!(items[0]["reasons"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().contains("own")), "{}", a.text);
    let a = review("person:bob");
    assert!(a.body["items"].as_array().unwrap().is_empty(), "bob owns nothing: {}", a.text);
    let a = h.rest(Method::GET, &format!("/v1/stores/{id}/review/{y}"), "person:ann", None);
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert!(a.body["why"]["verdicts"].as_array().is_some(), "{}", a.text);

    // Approving makes the norm bind.
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/review/{y}/approve"), "person:ann", Some(json!({ "note": "agreed" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body["committed"], true, "{}", a.text);
    let mut ann = Mcp::new(&h, &format!("/mcp/s/{id}"), "person:ann");
    assert_eq!(ann.initialize().status, StatusCode::OK);
    let (out, _) = ann.call("query", json!({ "pattern": "mod:a MUST REQUIRES ?c" }));
    let found: Vec<&str> = out["value"]["items"].as_array().unwrap().iter().map(|r| r["bindings"]["c"].as_str().unwrap()).collect();
    assert_eq!(found, ["cap:y"], "{out}");

    // Rejecting removes it from the list.
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/review/{z}/reject"), "person:ann", Some(json!({ "note": "no" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let a = review("person:ann");
    let left: Vec<&str> = a.body["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(left, [w.as_str()], "{}", a.text);

    // Someone who does not own the scope can neither approve nor reject.
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/review/{w}/approve"), "person:bob", None);
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body["committed"], false, "{}", a.text);
    assert_eq!(a.body["demoted"], true, "{}", a.text);
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/review/{w}/reject"), "person:bob", None);
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", a.text);
    assert!(a.text.contains("law/dismissal"), "{}", a.text);
    assert_eq!(review("person:ann").body["items"].as_array().unwrap().len(), 1);
}

#[test]
fn invitations_by_email_become_memberships_on_first_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |c| c.pending_domains = vec!["icsfl.com".into()]);
    let id = h.create("Invites");
    h.declare(&id, &["path:web/ MUST IS Scope"]);
    let members = format!("/v1/stores/{id}/members");
    let owners = format!("/v1/stores/{id}/owners");

    // Only the hub's domains take invitations, and an invitation writes nothing.
    let a = h.rest(Method::PUT, &format!("{members}/email:eve@example.com"), ADMIN, Some(json!({ "tier": "read" })));
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", a.text);
    let head = h.head(&id);
    let a = h.rest(Method::PUT, &format!("{members}/email:Alice@ICSFL.com"), ADMIN, Some(json!({ "tier": "write" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body["principal"], "email:alice@icsfl.com");
    assert_eq!(a.body["pending"], true, "{}", a.text);
    let a = h.rest(Method::PUT, &owners, ADMIN, Some(json!({ "principal": "email:alice@icsfl.com", "scope": "path:web/" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body["pending"], true, "{}", a.text);
    let a = h.rest(Method::PUT, &owners, ADMIN, Some(json!({ "principal": "email:bob@icsfl.com", "scope": "path:web/" })));
    assert_eq!(a.status, StatusCode::NOT_FOUND, "an owner is invited as a member first: {}", a.text);
    let a = h.rest(Method::GET, &owners, ADMIN, None);
    assert!(a.body.as_array().unwrap().iter().any(|o| o["principal"] == "email:alice@icsfl.com" && o["pending"] == true), "{}", a.text);
    assert_eq!(h.head(&id), head, "nothing is written until she signs in");
    assert_eq!(h.rest(Method::GET, "/v1/stores", "email:alice@icsfl.com", None).status, StatusCode::UNAUTHORIZED, "no one calls as an invitation");

    // Her first call, by oid with that email, makes the invitation hers.
    let alice = |path: &str| h.send(Method::GET, path, &[("x-taggart-dev-principal", "person:oid-alice"), ("x-taggart-dev-email", "alice@icsfl.com")], None);
    let a = alice("/v1/stores");
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body[0]["id"], id.as_str(), "{}", a.text);
    assert_eq!(alice(&format!("/v1/stores/{id}")).body["access"]["tier"], "write");
    let a = h.rest(Method::GET, &members, ADMIN, None);
    let rows = a.body.as_array().unwrap();
    assert!(!rows.iter().any(|m| m["principal"] == "email:alice@icsfl.com"), "{}", a.text);
    let row = rows.iter().find(|m| m["principal"] == "person:oid-alice").unwrap_or_else(|| panic!("{}", a.text));
    assert_eq!(row["email"], "alice@icsfl.com");
    assert_eq!(row["tier"], "write");
    let a = h.rest(Method::GET, &owners, ADMIN, None);
    let own = a.body.as_array().unwrap();
    assert!(own.iter().any(|o| o["principal"] == "person:oid-alice" && o["scope"] == "path:web/" && o["claimId"] != ""), "{}", a.text);
    assert!(!own.iter().any(|o| o["pending"] == true), "{}", a.text);
    let mut mcp = Mcp::new(&h, &format!("/mcp/s/{id}"), ADMIN);
    assert_eq!(mcp.initialize().status, StatusCode::OK);
    let (out, _) = mcp.call("query", json!({ "pattern": "person:oid-alice MUST IS ?k" }));
    assert_eq!(out["value"]["items"][0]["bindings"]["k"], "Human", "{out}");

    // Again is a no-op; a later invitation is still picked up.
    let head = h.head(&id);
    assert_eq!(alice("/v1/stores").status, StatusCode::OK);
    assert_eq!(h.head(&id), head);
    let later = h.create("Later");
    let a = h.rest(Method::PUT, &format!("/v1/stores/{later}/members/email:alice@icsfl.com"), ADMIN, Some(json!({ "tier": "read" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let a = alice("/v1/stores");
    assert_eq!(a.body.as_array().unwrap().len(), 2, "{}", a.text);

    let audit = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
    assert!(audit.contains("\"action\":\"claim_invitation\""), "{audit}");
}

const SECRET: &str = "a-test-secret";
const AUTH_SERVER: &str = "https://auth.example.com";
const CURSOR: &str = "cursor://anysphere.cursor-retrieval/oauth/callback";

/// A platform JWT for the Entra user `oid`.
fn platform_token(oid: &str) -> String {
    platform_token_lasting(oid, 3600)
}

/// A platform JWT for `oid` that expires in `secs`.
fn platform_token_lasting(oid: &str, secs: u64) -> String {
    let exp = taggart_hub::now() + secs;
    taggart_hub::auth::sign(&json!({ "oid": oid, "userPrincipal": format!("{oid}@example.com"), "exp": exp }), SECRET)
}

/// A hub configured as deployed: platform tokens, and its own sign-in.
fn signing_in(c: &mut Config) {
    c.auth = taggart_hub::config::Auth::Jwt { secret: SECRET.into(), issuer: None, audience: None };
    c.auth_server_url = Some(AUTH_SERVER.into());
}

fn location(a: &Answer) -> url::Url {
    let l = a.headers.get("location").unwrap_or_else(|| panic!("no Location: {} {}", a.status, a.text));
    url::Url::parse(l.to_str().unwrap()).unwrap()
}

fn param(u: &url::Url, name: &str) -> Option<String> {
    u.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
}

fn challenge(verifier: &str) -> String {
    use base64::Engine as _;
    use sha2::Digest as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()))
}

fn path_and_query(u: &url::Url) -> String {
    format!("{}?{}", u.path(), u.query().unwrap_or(""))
}

impl TestHub {
    /// `/oauth/authorize`, followed to the login reference the
    /// Authentication-Server would bring back.
    fn authorize(&self, client: &str, verifier: &str, state: &str) -> String {
        let q = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", client)
            .append_pair("redirect_uri", CURSOR)
            .append_pair("response_type", "code")
            .append_pair("code_challenge", &challenge(verifier))
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .finish();
        let a = self.send(Method::GET, &format!("/oauth/authorize?{q}"), &[], None);
        assert!(a.status.is_redirection(), "{} {}", a.status, a.text);
        let kickoff = location(&a);
        assert!(kickoff.as_str().starts_with(&format!("{AUTH_SERVER}/v1/oauth/authenticate?")), "{kickoff}");
        assert_eq!(param(&kickoff, "provider").as_deref(), Some("entra-login"));
        // The Authentication-Server decodes `callback` once more than a query value.
        let once = param(&kickoff, "callback").unwrap();
        let callback: String = url::form_urlencoded::parse(format!("c={once}").as_bytes()).next().unwrap().1.into_owned();
        let callback = url::Url::parse(&callback).unwrap();
        assert_eq!(callback.as_str().split('?').next(), Some("http://localhost:3000/oauth/entra/callback"));
        path_and_query(&callback)
    }

    /// The Authentication-Server's bounce back with `token`, to the client's redirect.
    fn come_back(&self, callback: &str, token: &str) -> url::Url {
        let a = self.send(Method::GET, &format!("{callback}&token={token}"), &[], None);
        assert!(a.status.is_redirection(), "{} {}", a.status, a.text);
        location(&a)
    }

    fn redeem(&self, client: &str, code: &str, verifier: &str) -> Answer {
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", code)
            .append_pair("code_verifier", verifier)
            .append_pair("client_id", client)
            .append_pair("redirect_uri", CURSOR)
            .finish();
        self.send_raw(Method::POST, "/oauth/token", &[], Some(("application/x-www-form-urlencoded", form)))
    }

    fn refresh(&self, client: &str, token: &str) -> Answer {
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", token)
            .append_pair("client_id", client)
            .finish();
        self.send_raw(Method::POST, "/oauth/token", &[], Some(("application/x-www-form-urlencoded", form)))
    }

    fn revoke(&self, client: &str, token: &str) -> Answer {
        let form = url::form_urlencoded::Serializer::new(String::new()).append_pair("token", token).append_pair("client_id", client).finish();
        self.send_raw(Method::POST, "/oauth/revoke", &[], Some(("application/x-www-form-urlencoded", form)))
    }

    /// Signs `oid` in through `client`: the token response.
    fn sign_in(&self, client: &str, platform: &str) -> Answer {
        let verifier = "a-verifier-0123456789-0123456789-0123456789";
        let code = param(&self.come_back(&self.authorize(client, verifier, "s"), platform), "code").unwrap();
        let a = self.redeem(client, &code, verifier);
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        a
    }

    fn register(&self) -> String {
        let a = self.send(Method::POST, "/oauth/register", &[], Some(json!({ "client_name": "Cursor", "redirect_uris": [CURSOR] })));
        assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
        a.body["client_id"].as_str().unwrap().to_string()
    }

    /// An MCP message with `token`, in `session` if given.
    fn mcp_as(&self, path: &str, token: &str, session: Option<&str>, message: Value) -> Answer {
        let bearer = format!("Bearer {token}");
        let mut headers = vec![("authorization", bearer.as_str()), ("accept", "application/json, text/event-stream")];
        if let Some(s) = session {
            headers.push(("mcp-session-id", s));
        }
        self.send(Method::POST, path, &headers, Some(message))
    }

    fn initialize_as(&self, path: &str, token: &str) -> Answer {
        let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } } });
        let bearer = format!("Bearer {token}");
        self.send(Method::POST, path, &[("authorization", &bearer), ("accept", "application/json, text/event-stream")], Some(message))
    }
}

#[test]
fn mcp_clients_sign_in_through_the_platform_and_membership_decides() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |c| {
        signing_in(c);
        c.on_behalf = Some(taggart_hub::auth::OnBehalf { audience: "_svc:taggart-hub".into(), from: vec!["_svc:inference-server".into()] });
    });
    let root = format!("Bearer {}", platform_token("root"));
    let a = h.send(Method::POST, "/v1/stores", &[("authorization", &root)], Some(json!({ "name": "Signed In" })));
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    let id = a.body["id"].as_str().unwrap().to_string();
    let a = h.send(Method::PUT, &format!("/v1/stores/{id}/members/person:ann"), &[("authorization", &root)], Some(json!({ "tier": "read" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);

    // Discovery names the hub as its own authorization server.
    let a = h.send(Method::GET, "/.well-known/oauth-protected-resource/mcp", &[], None);
    assert_eq!(a.body["authorization_servers"], json!(["http://localhost:3000"]), "{}", a.text);
    let a = h.send(Method::GET, "/.well-known/oauth-authorization-server", &[], None);
    assert_eq!(a.body["issuer"], "http://localhost:3000", "{}", a.text);
    assert_eq!(a.body["token_endpoint"], "http://localhost:3000/oauth/token");
    assert_eq!(a.body["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(a.body["grant_types_supported"], json!(["authorization_code", "refresh_token"]));
    assert_eq!(a.body["revocation_endpoint"], "http://localhost:3000/oauth/revoke");

    // Registration takes https, loopback http and private-use schemes.
    let a = h.send(Method::POST, "/oauth/register", &[], Some(json!({ "client_name": "Evil", "redirect_uris": ["http://evil.example/cb"] })));
    assert_eq!((a.status, a.body["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_redirect_uri")), "{}", a.text);
    let a = h.send(Method::POST, "/oauth/register", &[], Some(json!({ "client_name": "Cursor", "redirect_uris": [CURSOR, "http://127.0.0.1:5555/cb"], "logo_uri": "ignored" })));
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(a.body["grant_types"], json!(["authorization_code", "refresh_token"]));
    let client = a.body["client_id"].as_str().unwrap().to_string();

    // A redirect URI the client did not register is never redirected to.
    let q = format!("client_id={client}&redirect_uri=https%3A%2F%2Fevil.example%2Fcb&response_type=code&code_challenge=x&code_challenge_method=S256");
    let a = h.send(Method::GET, &format!("/oauth/authorize?{q}"), &[], None);
    assert_eq!(a.status, StatusCode::BAD_REQUEST, "{}", a.text);
    assert!(a.headers.get("location").is_none());
    // Nor is a challenge method other than S256 accepted; that is said on the client's callback.
    let q = format!("client_id={client}&redirect_uri={}&response_type=code&code_challenge=x&code_challenge_method=plain&state=s0", url::form_urlencoded::byte_serialize(CURSOR.as_bytes()).collect::<String>());
    let back = location(&h.send(Method::GET, &format!("/oauth/authorize?{q}"), &[], None));
    assert_eq!((param(&back, "error").as_deref(), param(&back, "state").as_deref()), (Some("invalid_request"), Some("s0")));

    // Ann signs in: the code redeems, once, for the hub's own tokens.
    let verifier = "ann-verifier-0123456789-0123456789-0123456789";
    let callback = h.authorize(&client, verifier, "s1");
    let ann = platform_token("ann");
    let back = h.come_back(&callback, &ann);
    assert!(back.as_str().starts_with(CURSOR), "{back}");
    assert_eq!(param(&back, "state").as_deref(), Some("s1"));
    assert_eq!(param(&back, "iss").as_deref(), Some("http://localhost:3000"));
    let code = param(&back, "code").unwrap();
    let a = h.send(Method::GET, &format!("{callback}&token={ann}"), &[], None);
    assert_eq!(a.status, StatusCode::BAD_REQUEST, "a login reference is used once: {}", a.text);
    let a = h.redeem(&client, &code, verifier);
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let ann_access = a.body["access_token"].as_str().unwrap().to_string();
    assert_ne!(ann_access, ann, "the platform token is never handed on");
    assert!(a.body["refresh_token"].as_str().is_some_and(|r| !r.is_empty()), "{}", a.text);
    assert_eq!(a.body["token_type"], "Bearer");
    assert!(a.body["expires_in"].as_i64().unwrap() > 3500, "{}", a.text);
    assert_eq!(a.headers["cache-control"], "no-store");
    let a = h.redeem(&client, &code, verifier);
    assert_eq!((a.status, a.body["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_grant")), "a code is used once: {}", a.text);

    // A wrong verifier spends the code for nothing.
    let code = param(&h.come_back(&h.authorize(&client, verifier, "s2"), &ann), "code").unwrap();
    let a = h.redeem(&client, &code, "someone-elses-verifier-0123456789-0123456789");
    assert_eq!((a.status, a.body["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_grant")), "{}", a.text);
    assert_eq!(h.redeem(&client, &code, verifier).status, StatusCode::BAD_REQUEST);

    // Entra refusing, or a token that does not verify, is access_denied on the client's callback.
    let callback = h.authorize(&client, verifier, "s3");
    let back = location(&h.send(Method::GET, &format!("{callback}&error=access_denied&error_description=declined"), &[], None));
    assert_eq!((param(&back, "error").as_deref(), param(&back, "state").as_deref()), (Some("access_denied"), Some("s3")));
    let forged = taggart_hub::auth::sign(&json!({ "oid": "ann", "exp": taggart_hub::now() + 3600 }), "not-the-secret");
    let back = h.come_back(&h.authorize(&client, verifier, "s4"), &forged);
    assert_eq!(param(&back, "error").as_deref(), Some("access_denied"));
    assert!(param(&back, "code").is_none());

    // Anyone the platform signs in gets a token; the store's membership decides.
    let bob = platform_token("bob");
    let code = param(&h.come_back(&h.authorize(&client, verifier, "s5"), &bob), "code").unwrap();
    assert_eq!(h.redeem(&client, &code, verifier).status, StatusCode::OK);
    let store = format!("/mcp/s/{id}");
    let a = h.initialize_as(&store, &ann_access);
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(h.initialize_as(&store, &ann).status, StatusCode::OK, "platform tokens still work");
    let a = h.initialize_as(&store, &bob);
    assert_eq!(a.status, StatusCode::NOT_FOUND, "{}", a.text);
    assert!(a.text.contains(&format!("no store {id}")), "{}", a.text);

    // A trusted service's on-behalf token for ann reaches MCP, and only MCP.
    let obo = |from: &str| {
        let exp = taggart_hub::now() + 30;
        let claims = json!({ "oid": "ann", "userPrincipal": "ann@example.com", "platform": "internal", "from": from, "to": "_svc:taggart-hub", "iss": from, "aud": "_svc:taggart-hub", "exp": exp });
        taggart_hub::auth::sign(&claims, SECRET)
    };
    let a = h.initialize_as(&store, &obo("_svc:inference-server"));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let a = h.send(Method::GET, "/v1/me", &[("authorization", &format!("Bearer {}", obo("_svc:inference-server")))], None);
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.text);
    assert_eq!(h.initialize_as(&store, &obo("_svc:mallory")).status, StatusCode::UNAUTHORIZED);

    // A refresh renews the sign-in however short-lived the platform token
    // was, and rotates; a spent refresh token coming back ends the sign-in.
    let first = h.sign_in(&client, &platform_token_lasting("ann", 20));
    assert!(first.body["expires_in"].as_u64().unwrap() > 3500, "{}", first.text);
    let r1 = first.body["refresh_token"].as_str().unwrap().to_string();
    let a = h.refresh(&client, &r1);
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.headers["cache-control"], "no-store");
    assert!(a.body["expires_in"].as_u64().unwrap() > 3500, "{}", a.text);
    let (renewed, r2) = (a.body["access_token"].as_str().unwrap().to_string(), a.body["refresh_token"].as_str().unwrap().to_string());
    assert_ne!(r2, r1);
    assert_eq!(h.initialize_as(&store, &renewed).status, StatusCode::OK);
    let a = h.refresh(&client, &r1);
    assert_eq!((a.status, a.body["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_grant")), "{}", a.text);
    let a = h.refresh(&client, &r2);
    assert_eq!((a.status, a.body["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_grant")), "the whole sign-in ended: {}", a.text);
    assert!(a.text.contains("ended"), "{}", a.text);

    // A refresh token is its client's alone, and revoking one ends its sign-in.
    let r3 = h.sign_in(&client, &ann).body["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(h.refresh("another-client", &r3).status, StatusCode::BAD_REQUEST);
    let r4 = h.sign_in(&client, &ann).body["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(h.revoke(&client, &r4).status, StatusCode::OK);
    assert_eq!(h.refresh(&client, &r4).status, StatusCode::BAD_REQUEST);
    assert_eq!(h.revoke(&client, "never-issued").status, StatusCode::OK, "revocation tells nobody which tokens were live");
    let a = h.refresh(&client, "");
    assert_eq!(a.body["error"], "invalid_request", "{}", a.text);

    let audit = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
    assert!(audit.contains("\"action\":\"sign_in\"") && audit.contains("person:ann"), "{audit}");
    for action in ["refresh", "refresh_reuse", "revoke"] {
        assert!(audit.contains(&format!("\"action\":\"{action}\"")), "{action}: {audit}");
    }
    for token in [&r1, &r2, &r3, &r4, &renewed, &ann_access] {
        assert!(!audit.contains(token.as_str()), "no token is audited");
    }
}

#[test]
fn mcp_sessions_outlive_the_process_that_opened_them() {
    let dir = tempfile::tempdir().unwrap();
    let rpc = |id: u64, method: &str, params: Value| json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    let (id, access, unbound, bound) = {
        let h = TestHub::new(dir.path(), signing_in);
        let root = format!("Bearer {}", platform_token("root"));
        let a = h.send(Method::POST, "/v1/stores", &[("authorization", &root)], Some(json!({ "name": "Kept" })));
        assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
        let id = a.body["id"].as_str().unwrap().to_string();
        let a = h.send(Method::PUT, &format!("/v1/stores/{id}/members/person:ann"), &[("authorization", &root)], Some(json!({ "tier": "read" })));
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        let client = h.register();
        let access = h.sign_in(&client, &platform_token("ann")).body["access_token"].as_str().unwrap().to_string();

        let a = h.initialize_as("/mcp", &access);
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        let unbound = a.headers["mcp-session-id"].to_str().unwrap().to_string();
        let a = h.mcp_as("/mcp", &access, Some(&unbound), rpc(2, "tools/call", json!({ "name": "use_store", "arguments": { "store": id } })));
        assert_eq!(a.body["result"]["isError"], json!(false), "{}", a.text);
        let a = h.initialize_as(&format!("/mcp/s/{id}"), &access);
        let bound = a.headers["mcp-session-id"].to_str().unwrap().to_string();

        // Forgotten by this process, a session is rebuilt, bound where it was.
        h.hub.sessions.clear();
        let a = h.mcp_as("/mcp", &access, Some(&unbound), rpc(3, "tools/call", json!({ "name": "current_store", "arguments": {} })));
        assert_eq!(a.body["result"]["structuredContent"]["current"]["store"], id.as_str(), "{}", a.text);
        assert_eq!(h.hub.sessions.len(), 1);

        // Another caller does not get it back.
        let bob = h.sign_in(&client, &platform_token("bob")).body["access_token"].as_str().unwrap().to_string();
        h.hub.sessions.clear();
        let a = h.mcp_as("/mcp", &bob, Some(&unbound), rpc(4, "tools/list", json!({})));
        assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text);
        let a = h.send(Method::DELETE, "/mcp", &[("authorization", &format!("Bearer {bob}")), ("mcp-session-id", &unbound)], None);
        assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text);
        (id, access, unbound, bound)
    };

    // A restart loses nothing either.
    let h = TestHub::new(dir.path(), signing_in);
    assert!(h.hub.sessions.is_empty());
    let a = h.mcp_as(&format!("/mcp/s/{id}"), &access, Some(&bound), rpc(5, "tools/call", json!({ "name": "head", "arguments": {} })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.body["result"]["isError"], json!(false), "{}", a.text);
    let a = h.mcp_as("/mcp", &access, Some(&unbound), rpc(6, "tools/call", json!({ "name": "current_store", "arguments": {} })));
    assert_eq!(a.body["result"]["structuredContent"]["current"]["store"], id.as_str(), "{}", a.text);

    // Ended, it stays ended.
    let a = h.send(Method::DELETE, "/mcp", &[("authorization", &format!("Bearer {access}")), ("mcp-session-id", &unbound)], None);
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    h.hub.sessions.clear();
    let a = h.mcp_as("/mcp", &access, Some(&unbound), rpc(7, "tools/list", json!({})));
    assert_eq!(a.status, StatusCode::NOT_FOUND, "{}", a.text);
}

const SAM: &str = "person:sam";
const INGEST_KEY: &str = "k-ingest";

/// Headers for the ingest service's token, acting for sam's key.
const DRIVER: [(&str, &str); 3] = [("x-taggart-dev-principal", SAM), ("x-taggart-dev-api-key", INGEST_KEY), ("x-taggart-dev-via", "_svc:taggart-ingest")];
/// Sam's token, exchanged for the key `app:ingest` is bound to.
const SERVICE: [(&str, &str); 2] = [("x-taggart-dev-principal", SAM), ("x-taggart-dev-api-key", INGEST_KEY)];

fn write_file(dir: &Path, path: &str, text: &str) {
    let p = dir.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// `dir` as `git archive --format=tar.gz` would give it.
fn tarball(dir: &Path) -> Vec<u8> {
    let mut b = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
    b.append_dir_all(".", dir).unwrap();
    b.into_inner().unwrap().finish().unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

impl TestHub {
    /// Asks to ingest `dir` as commit `rev`, uploads it and submits it, as
    /// the action does; answers the job, or `None` when it was unchanged.
    fn ingest(&self, id: &str, dir: &Path, rev: &str, committed_at: u64) -> Option<String> {
        self.ingest_as(&SERVICE, id, dir, rev, committed_at)
    }

    fn ingest_as(&self, who: &[(&str, &str)], id: &str, dir: &Path, rev: &str, committed_at: u64) -> Option<String> {
        let tar = tarball(dir);
        let body = json!({ "node": "repo:shop", "rev": rev, "repo": "rfsmart/shop", "ref": "refs/heads/main", "committedAt": committed_at, "sha256": sha256(&tar), "size": tar.len() });
        let a = self.send(Method::POST, &format!("/v1/stores/{id}/ingest"), who, Some(body));
        if a.status == StatusCode::OK {
            assert_eq!(a.body["status"], "unchanged", "{}", a.text);
            return None;
        }
        assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text);
        let job = a.body["job"].as_str().unwrap().to_string();
        let url = a.body["uploadUrl"].as_str().unwrap();
        let path = url.strip_prefix(&self.hub.config.public_url).unwrap();
        let up = self.send_raw(Method::PUT, path, who, Some(("application/gzip", tar)));
        assert_eq!(up.status, StatusCode::NO_CONTENT, "{}", up.text);
        let a = self.send(Method::POST, &format!("/v1/stores/{id}/ingest/{job}/submit"), who, None);
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        assert_eq!(a.body["status"], "queued", "{}", a.text);
        Some(job)
    }

    fn job(&self, id: &str, job: &str) -> Value {
        let a = self.send(Method::GET, &format!("/v1/stores/{id}/ingest/{job}"), &SERVICE, None);
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        a.body
    }

    /// Does what the ingest Lambda does with each message, until the queue
    /// is empty. The first time a phase has more tasks than may run at once,
    /// it starts one too many and checks that it is told to wait.
    fn drive(&self, id: &str) {
        let deadline = Instant::now() + Duration::from_secs(900);
        let mut over_the_limit = false;
        loop {
            let messages = self.hub.ingest.queue.take();
            if messages.is_empty() {
                return;
            }
            let tasks: Vec<&Value> = messages.iter().map(|m| &m.body).filter(|b| b["kind"] == "task").collect();
            if tasks.len() > self.hub.config.ingest_parallelism && !over_the_limit {
                over_the_limit = true;
                for (i, t) in tasks.iter().take(self.hub.config.ingest_parallelism + 1).enumerate() {
                    let a = self.send(Method::POST, &format!("/v1/stores/{id}/ingest/{}/tasks/{}/start", t["job"].as_str().unwrap(), t["task"].as_str().unwrap()), &DRIVER, None);
                    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
                    let expect = if i < self.hub.config.ingest_parallelism { "running" } else { "pending" };
                    assert_eq!(a.body["task"]["status"], expect, "{}", a.text);
                }
            }
            for m in &messages {
                let job = m.body["job"].as_str().unwrap();
                let base = format!("/v1/stores/{id}/ingest/{job}");
                let (path, then) = match m.body["kind"].as_str() {
                    Some("commit") => (format!("{base}/advance"), None),
                    _ => {
                        let task = format!("{base}/tasks/{}", m.body["task"].as_str().unwrap());
                        (format!("{task}/start"), Some(format!("{task}/done")))
                    }
                };
                loop {
                    let a = self.send(Method::POST, &path, &DRIVER, None);
                    assert_eq!(a.status, StatusCode::OK, "{path}: {}", a.text);
                    if a.body["wait"].is_null() {
                        break;
                    }
                    assert!(Instant::now() < deadline, "{path} did not finish: {}", a.text);
                    std::thread::sleep(Duration::from_millis(200));
                }
                if let Some(done) = then {
                    let a = self.send(Method::POST, &done, &DRIVER, None);
                    assert_eq!(a.status, StatusCode::OK, "{done}: {}", a.text);
                }
            }
        }
    }

    fn query(&self, id: &str, pattern: &str) -> Vec<Value> {
        let mut d = self.hub.attach_hub(&self.store(id), Class::Read).unwrap();
        let Reply::Matches(p) = call(&mut d, Request::Query { pattern: pattern.into(), stamp: false, page: Default::default() }).unwrap() else { panic!() };
        p.items.into_iter().map(|r| serde_json::to_value(r.bindings).unwrap()).collect()
    }
}

#[test]
fn a_service_reads_a_repository_in_phases() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |_| {});
    let id = h.create("Ingest");
    let text = std::fs::read_to_string(repo().join("crates/taggart-testkit/fixtures/dialect-code.tg")).unwrap();
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/dialects"), ADMIN, Some(json!({ "label": "dialect/code", "text": text })));
    let refused: Vec<&Value> = a.body["outcomes"].as_array().unwrap().iter().filter(|o| o["status"] != "committed").collect();
    assert!(refused.is_empty(), "{}", serde_json::to_string_pretty(&refused).unwrap());
    // A dialect is validated on a copy restored from the replica, which
    // has dialect/code once Litestream has synced it.
    let text = std::fs::read_to_string(repo().join("crates/taggart-testkit/fixtures/dialect-ingest.tg")).unwrap();
    let mut installed = None;
    wait_until("dialect/ingest to install", Duration::from_secs(60), || {
        let a = h.rest(Method::POST, &format!("/v1/stores/{id}/dialects"), ADMIN, Some(json!({ "label": "dialect/ingest", "text": text })));
        let ok = a.status == StatusCode::CREATED;
        installed = Some(a);
        ok
    });
    assert_eq!(installed.unwrap().body["ok"], true);
    for (who, body) in [("person:sam", json!({ "tier": "write" })), ("app:ingest", json!({ "tier": "write", "apiKey": INGEST_KEY }))] {
        let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/members/{who}"), ADMIN, Some(body));
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    }

    let tree = tempfile::tempdir().unwrap();
    let t = tree.path();
    write_file(t, "shop/tsconfig.json", r#"{ "include": ["src"] }"#);
    write_file(t, "shop/package.json", r#"{ "name": "shop", "version": "1.0.0", "dependencies": { "left-pad": "1.0.0" } }"#);
    write_file(t, "shop/src/ledger.ts", "export class Ledger {\n  total(): number {\n    return 1;\n  }\n}\n");
    write_file(t, "shop/src/bill.ts", "import { Ledger } from \"./ledger\";\n\nexport function bill(l: Ledger): number {\n  return l.total();\n}\n");
    write_file(t, "shop/package-lock.json", "{}");
    write_file(t, "extra/tsconfig.json", r#"{ "include": ["src"] }"#);
    write_file(t, "extra/src/x.ts", "export const x = 1;\n");

    // A person is refused; so is the service's key without the write tier.
    let tar = tarball(t);
    let body = json!({ "node": "repo:shop", "rev": "a1a1a1a", "repo": "rfsmart/shop", "committedAt": 1_000, "sha256": sha256(&tar), "size": tar.len() });
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/ingest"), SAM, Some(body.clone()));
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text);
    let a = h.rest(Method::POST, &format!("/v1/stores/{id}/ingest"), ADMIN, Some(body.clone()));
    assert_eq!(a.status, StatusCode::FORBIDDEN, "a platform admin is a person too: {}", a.text);
    let a = h.rest(Method::POST, "/v1/stores/elsewhere/ingest", SAM, Some(body));
    assert_eq!(a.status, StatusCode::NOT_FOUND, "{}", a.text);

    // The first commit: every segment is read, phase by phase.
    let head = h.head(&id);
    let job = h.ingest(&id, t, "a1a1a1a", 1_000).unwrap();
    let a = h.send(Method::POST, &format!("/v1/stores/{id}/ingest/{job}/advance"), &SERVICE, None);
    assert_eq!(a.status, StatusCode::FORBIDDEN, "only the ingest service drives a job: {}", a.text);
    h.drive(&id);
    let first = h.job(&id, &job);
    assert_eq!(first["status"], "done", "{first:#}");
    assert_eq!(first["phase"], "finished");
    let declare = &first["tasks"]["declare"];
    assert!(declare["total"].as_u64().unwrap() >= 3, "{first:#}");
    assert_eq!(declare["done"], declare["total"], "{first:#}");
    assert_eq!(first["tasks"]["link"]["failed"], 0, "{first:#}");
    assert!(first["claims"]["committed"].as_u64().unwrap() > 0, "{first:#}");
    assert!(h.head(&id) > head);
    let uses = h.query(&id, "mod:repo:shop/shop/src/bill.ts REQUIRES ?c");
    assert!(uses.iter().any(|b| b["c"] == "cap:repo:shop/shop/src/ledger.ts#Ledger"), "{uses:?}");
    assert!(h.query(&id, "?m IS Module").iter().all(|b| !b["m"].as_str().unwrap().contains("package-lock")), "the defaults leave lock files out");

    // The same commit again is unchanged: no job, no message, no claim.
    let head = h.head(&id);
    assert_eq!(h.ingest(&id, t, "a1a1a1a", 1_000), None);
    assert!(h.hub.ingest.queue.take().is_empty());
    assert_eq!(h.head(&id), head);

    // A new build of the extractors, which the first job's tasks ran before:
    // the same commit is read again, every segment of it, and only once.
    let tasks: Vec<_> = h.hub.registry.tasks(&id, &job).unwrap().into_iter().map(|t| taggart_hub::api::Task { implementation: Some("an older build".into()), ..t }).collect();
    h.hub.registry.put_tasks(&tasks).unwrap();
    let again = h.ingest(&id, t, "a1a1a1a", 1_000).expect("a new build reads the commit again");
    h.drive(&id);
    let reread = h.job(&id, &again);
    assert_eq!(reread["status"], "done", "{reread:#}");
    assert_eq!(reread["tasks"]["declare"]["total"], first["tasks"]["declare"]["total"], "{reread:#}");
    assert_eq!(reread["tasks"]["link"]["total"], first["tasks"]["link"]["total"], "{reread:#}");
    assert_eq!(h.ingest(&id, t, "a1a1a1a", 1_000), None, "read under this build already");

    // One file changed: one decl task, and the links of its segment.
    write_file(t, "shop/src/bill.ts", "import { Ledger } from \"./ledger\";\n\nexport function bill(l: Ledger): number {\n  return l.total() + 1;\n}\n");
    let job = h.ingest(&id, t, "b2b2b2b", 2_000).unwrap();
    h.drive(&id);
    let second = h.job(&id, &job);
    assert_eq!(second["status"], "done", "{second:#}");
    assert_eq!(second["tasks"]["declare"]["total"], 1, "{second:#}");
    let links = second["tasks"]["link"]["total"].as_u64().unwrap();
    assert!(links >= 1 && links < first["tasks"]["link"]["total"].as_u64().unwrap(), "{second:#}");

    // A program deleted: its segments are tombstoned, and what they said goes.
    std::fs::remove_dir_all(t.join("extra")).unwrap();
    let job = h.ingest(&id, t, "c3c3c3c", 3_000).unwrap();
    h.drive(&id);
    assert_eq!(h.job(&id, &job)["status"], "done");
    assert!(h.query(&id, "?s IS Segment").iter().all(|b| !b["s"].as_str().unwrap().contains("/extra")));
    assert!(h.query(&id, "?m IS Module").iter().all(|b| !b["m"].as_str().unwrap().contains("extra/")), "the deleted program's modules are retracted");

    // An older commit, sent late, is superseded by the tree's later head.
    write_file(t, "late.ts", "export const late = 1;\n");
    let job = h.ingest(&id, t, "d4d4d4d", 1_500).unwrap();
    let head = h.head(&id);
    h.drive(&id);
    let late = h.job(&id, &job);
    assert_eq!(late["status"], "superseded", "{late:#}");
    assert_eq!(h.head(&id), head, "a superseded commit records nothing");

    let audit = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
    for action in ["ingest", "ingest_submit", "ingest_plan"] {
        assert!(audit.contains(&format!("\"action\":\"{action}\"")), "{action} in {audit}");
    }
}

#[test]
fn only_the_ingest_service_drives_a_job_for_the_key_that_sent_it() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |c| {
        c.auth = taggart_hub::config::Auth::Jwt { secret: SECRET.into(), issuer: None, audience: None };
        c.on_behalf = Some(taggart_hub::auth::OnBehalf {
            audience: "_svc:taggart-hub".into(),
            from: vec!["_svc:inference-server".into(), taggart_hub::config::INGEST_SERVICE.into()],
        });
    });
    let bearer = |claims: Value| format!("Bearer {}", taggart_hub::auth::sign(&claims, SECRET));
    let exp = taggart_hub::now() + 3600;
    let root = bearer(json!({ "oid": "root", "exp": exp }));
    let a = h.send(Method::POST, "/v1/stores", &[("authorization", &root)], Some(json!({ "name": "Ingest" })));
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    let id = a.body["id"].as_str().unwrap().to_string();
    for (who, body) in [("person:sam", json!({ "tier": "write" })), ("app:ingest", json!({ "tier": "write", "apiKey": INGEST_KEY })), ("app:other", json!({ "tier": "write", "apiKey": "k-other" }))] {
        let a = h.send(Method::PUT, &format!("/v1/stores/{id}/members/{who}"), &[("authorization", &root)], Some(body));
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    }
    let key = |k: &str| bearer(json!({ "oid": "sam", "userPrincipal": "sam@example.com", "apiKey": k, "exp": exp }));
    let obo = |from: &str, k: &str| {
        bearer(json!({ "oid": "sam", "userPrincipal": "sam@example.com", "apiKey": k, "platform": "internal", "from": from, "to": "_svc:taggart-hub", "iss": from, "aud": "_svc:taggart-hub", "exp": exp }))
    };

    let tree = tempfile::tempdir().unwrap();
    write_file(tree.path(), "src/a.ts", "export const a = 1;\n");
    let body = json!({ "node": "repo:shop", "rev": "a1a1a1a", "repo": "rfsmart/shop", "committedAt": 1_000, "sha256": "0".repeat(64), "size": 1 });
    let a = h.send(Method::POST, &format!("/v1/stores/{id}/ingest"), &[("authorization", &bearer(json!({ "oid": "sam", "exp": exp })))], Some(body));
    assert_eq!(a.status, StatusCode::FORBIDDEN, "a person's own token sends nothing: {}", a.text);
    let service = key(INGEST_KEY);
    let job = h.ingest_as(&[("authorization", &service)], &id, tree.path(), "a1a1a1a", 1_000).unwrap();
    let base = format!("/v1/stores/{id}/ingest/{job}");

    // The service's own token, and other services' on-behalf tokens, drive nothing.
    let a = h.send(Method::POST, &format!("{base}/advance"), &[("authorization", &service)], None);
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text);
    let a = h.send(Method::POST, &format!("{base}/advance"), &[("authorization", &obo("_svc:inference-server", INGEST_KEY))], None);
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.text);
    let a = h.send(Method::POST, &format!("{base}/advance"), &[("authorization", &obo("_svc:mallory", INGEST_KEY))], None);
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.text);
    let a = h.send(Method::POST, &format!("{base}/advance"), &[("authorization", &obo(taggart_hub::config::INGEST_SERVICE, "k-other"))], None);
    assert_eq!(a.status, StatusCode::FORBIDDEN, "the ingest service acts for the key that sent the job: {}", a.text);

    // Nor do the ingest service's tokens reach the rest of the hub.
    let driver = obo(taggart_hub::config::INGEST_SERVICE, INGEST_KEY);
    let a = h.send(Method::GET, "/v1/me", &[("authorization", &driver)], None);
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.text);
    let a = h.send(Method::GET, &format!("/v1/stores/{id}/members"), &[("authorization", &driver)], None);
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.text);

    // The ingest service, for the key, drives the job: here to its end,
    // since the store has no dialect/ingest.
    let a = h.send(Method::GET, &base, &[("authorization", &driver)], None);
    assert_eq!((a.status, a.body["status"].as_str()), (StatusCode::OK, Some("queued")), "{}", a.text);
    wait_until("the job to end", Duration::from_secs(60), || {
        let a = h.send(Method::POST, &format!("{base}/advance"), &[("authorization", &driver)], None);
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
        a.body["wait"].is_null()
    });
    let job = h.send(Method::GET, &base, &[("authorization", &service)], None).body;
    assert_eq!(job["status"], "failed", "{job:#}");
    assert!(job["error"].as_str().unwrap().contains("dialect/ingest"), "{job:#}");
    assert_eq!(job["principal"], "app:ingest");
}

#[test]
fn a_dev_hub_takes_no_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let h = TestHub::new(dir.path(), |c| c.auth_server_url = Some(AUTH_SERVER.into()));
    let a = h.send(Method::GET, "/.well-known/oauth-protected-resource/mcp", &[], None);
    assert_eq!(a.body["authorization_servers"], json!([]), "{}", a.text);
    let a = h.send(Method::GET, "/.well-known/oauth-authorization-server", &[], None);
    assert_eq!(a.status, StatusCode::NOT_FOUND);
    assert!(a.text.contains("X-Taggart-Dev-Principal"), "{}", a.text);
    let a = h.send(Method::POST, "/oauth/register", &[], Some(json!({ "redirect_uris": [CURSOR] })));
    assert_eq!(a.status, StatusCode::NOT_FOUND);
}
