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
        let mut req = HttpRequest::builder().method(method).uri(path);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let req = match body {
            Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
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
    session: Option<String>,
    id: u64,
}

impl<'a> Mcp<'a> {
    fn new(h: &'a TestHub, path: &str, who: &str) -> Mcp<'a> {
        Mcp { h, path: path.into(), who: who.into(), session: None, id: 0 }
    }

    fn post(&mut self, message: Value, extra: &[(&str, &str)]) -> Answer {
        let mut headers = vec![("x-taggart-dev-principal", self.who.as_str()), ("accept", "application/json, text/event-stream")];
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
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/members/agent:eve"), ADMIN, Some(json!({ "tier": "write" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);

    // Without a principal, a 401 says where to find out how to authenticate.
    let a = h.send(Method::POST, "/mcp", &[], Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} })));
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert!(a.headers["www-authenticate"].to_str().unwrap().contains("/.well-known/oauth-protected-resource/mcp"));
    let a = h.send(Method::GET, "/.well-known/oauth-protected-resource/mcp", &[], None);
    assert_eq!(a.body["resource"], "http://localhost:3000/mcp", "{}", a.text);
    assert_eq!(h.send(Method::GET, "/mcp", &[], None).status, StatusCode::METHOD_NOT_ALLOWED);

    // An unbound session chooses its store.
    let mut eve = Mcp::new(&h, "/mcp", "agent:eve");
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
    assert_eq!(out["current"]["store"], id.as_str(), "{out}");
    let (out, is_error) = eve.call("head", json!({}));
    assert!(!is_error && out["value"]["seq"].as_u64().unwrap() > 0, "{out}");
    let (out, is_error) = eve.call("write", json!({ "claims": ["path:x MUST IS Scope"] }));
    assert!(!is_error, "{out}");
    assert_eq!(out["value"][0]["status"], "committed_with_changes", "an agent's norm is a suggestion: {out}");
    let (out, _) = eve.call("suggested", json!({}));
    assert_eq!(out["value"]["items"].as_array().unwrap().len(), 1, "{out}");

    // A request that asks for progress is answered as an event stream.
    eve.id += 1;
    let message = json!({ "jsonrpc": "2.0", "id": eve.id, "method": "tools/call", "params": { "name": "head", "arguments": {}, "_meta": { "progressToken": "p1" } } });
    let a = eve.post(message, &[]);
    assert!(a.headers["content-type"].to_str().unwrap().starts_with("text/event-stream"), "{:?}", a.headers);
    assert!(a.text.contains("event: message") && a.text.contains("\"seq\""), "{}", a.text);

    // The session is eve's alone.
    let mut mallory = Mcp::new(&h, "/mcp", "agent:mallory");
    mallory.session = eve.session.clone();
    assert_eq!(mallory.ask("tools/list", json!({})).status, StatusCode::FORBIDDEN);
    let mut stranger = Mcp::new(&h, &format!("/mcp/s/{id}"), "agent:mallory");
    assert_eq!(stranger.initialize().status, StatusCode::NOT_FOUND, "a store is not found by those who may not use it");

    // A bound session, capped to read.
    let mut reader = Mcp::new(&h, &format!("/mcp/s/{id}?tier=read"), "agent:eve");
    assert_eq!(reader.initialize().status, StatusCode::OK);
    let tools = reader.tools();
    assert!(!tools.contains(&"use_store".to_string()) && !tools.contains(&"write".to_string()), "{tools:?}");
    let (out, is_error) = reader.call("write", json!({ "claims": ["path:y MUST IS Scope"] }));
    assert!(is_error && out["error"]["code"] == "forbidden", "{out}");
    let (out, is_error) = reader.call("head", json!({}));
    assert!(!is_error, "{out}");

    // Ending a session.
    let s = eve.session.clone().unwrap();
    let a = h.send(Method::DELETE, "/mcp", &[("x-taggart-dev-principal", "agent:eve"), ("mcp-session-id", &s)], None);
    assert_eq!(a.status, StatusCode::NO_CONTENT);
    assert_eq!(eve.ask("tools/list", json!({})).status, StatusCode::NOT_FOUND);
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
    for (who, tier) in [("agent:eve", "write"), ("person:ann", "write"), ("person:bob", "write")] {
        let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/members/{who}"), ADMIN, Some(json!({ "tier": tier })));
        assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    }
    let a = h.rest(Method::PUT, &format!("/v1/stores/{id}/owners"), ADMIN, Some(json!({ "principal": "person:ann", "scope": "path:web/" })));
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    h.declare(&id, &["person:bob MUST IS Human"]);

    // An agent proposes norms in a scope it does not own.
    let mut eve = Mcp::new(&h, &format!("/mcp/s/{id}"), "agent:eve");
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
