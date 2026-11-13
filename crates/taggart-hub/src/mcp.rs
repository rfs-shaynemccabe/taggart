//! MCP over streamable HTTP (2025-06-18): `taggart-mcp`'s server, one per
//! session, talking to the store the session is bound to.
//!
//! `POST /mcp` starts a session bound to no store; the `stores`,
//! `use_store` and `current_store` tools choose one, and the store's tools
//! answer "call `use_store` first" until then. `POST /mcp/s/{store}` starts
//! one bound to that store. `?tier=read|write|govern` caps a session's
//! tier below the caller's membership. A request that asks for progress
//! is answered as an event stream, any other as JSON, and notifications
//! with 202. A session is the caller's alone (the person, with the same API
//! key and through the same service), takes one request at a time, and is
//! forgotten after 30 minutes without one.
//!
//! No one reaches a store over MCP as themselves. A token exchanged for an
//! API key that a store binds to a service member (`app:<name>`) acts as
//! that service. Otherwise a member person acts as their agent,
//! `agent:<oid>`, at their tier capped at write; it owns no scope, so its
//! rules wait for review as suggestions. The hub records it as an `Agent`,
//! glossed with the person's email, the first time it reaches each store.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use taggart_mcp::server::Notify;
use taggart_mcp::tools::Refusal;
use taggart_mcp::{Daemon, Extension, Server, Session};
use taggart_wire::{ClaimInput, Class, Error, ErrorCode, Reply, Request, Response as WireResponse};
use tokio_stream::StreamExt as _;

use crate::api::{Store, Tier};
use crate::auth::Identity;
use crate::config::HUB_PRINCIPAL;
use crate::supervisor::Hold;
use crate::{identify, Hub, HubError, HubResult};

pub const SESSION_HEADER: &str = "mcp-session-id";

/// The store a session talks to.
struct Bound {
    store: Store,
    /// Who the session acts as there.
    principal: String,
    tier: Tier,
    daemon: Daemon,
    _hold: Hold,
}

/// The most an agent may do: it writes, and governs nothing.
const AGENT_TIER: Tier = Tier::Write;

impl Hub {
    /// Who `who` acts as in store `id` over MCP, and at what tier: the
    /// service its API key is bound to there, else its person's agent. A
    /// store neither reaches is not found.
    pub fn mcp_access(&self, who: &Identity, id: &str) -> HubResult<(Store, String, Tier)> {
        let store = self.store(id)?;
        if let Some(key) = &who.api_key {
            let service = self.registry.members(id)?.into_iter().find(|m| m.principal.starts_with("app:") && m.api_key.as_deref() == Some(key));
            if let Some(m) = service {
                return Ok((store, m.principal, m.tier));
            }
        }
        if let (Some(oid), Some(access)) = (who.principal.strip_prefix("person:"), self.access(who, id)?) {
            let agent = format!("agent:{oid}");
            self.record_agent(&store, &agent, who.email.as_deref())?;
            return Ok((store, agent, access.tier.min(AGENT_TIER)));
        }
        Err(HubError::not_found(format!("no store {id}")))
    }

    /// Writes that `agent` is an `Agent`, glossed with its person's email,
    /// before it writes anything: once per store and process.
    fn record_agent(&self, store: &Store, agent: &str, email: Option<&str>) -> HubResult<()> {
        if self.agent_recorded(&store.id, agent) {
            return Ok(());
        }
        let mut claims = vec![format!("{agent} MUST IS Agent")];
        if let Some(e) = email {
            claims.push(crate::invites::gloss_claim(agent, &format!("{e}'s agent")));
        }
        let mut d = self.attach_hub(store, Class::Write)?;
        let write = Request::Write { claims: claims.iter().cloned().map(ClaimInput::Text).collect(), stamp: false, request_key: None };
        let Reply::Outcomes(outcomes) = crate::call(&mut d, write)? else {
            return Err(HubError::internal("write answered something else"));
        };
        if let Some((claim, o)) = claims.iter().zip(&outcomes).find(|(_, o)| !o.is_committed()) {
            return Err(HubError::unavailable(format!("the store did not take {claim}: {}", o.why.join("; "))));
        }
        self.mark_agent_recorded(&store.id, agent);
        self.audit(HUB_PRINCIPAL, &store.id, "record_agent", agent, email.unwrap_or("no email"));
        Ok(())
    }
}

pub struct HubSession {
    hub: Weak<Hub>,
    identity: Identity,
    /// The `?tier=` cap.
    cap: Tier,
    /// The tier listed before a store is chosen: the most the caller has
    /// in any store, capped.
    listed: Tier,
    bound: Option<Bound>,
}

impl HubSession {
    fn hub(&self) -> Result<Arc<Hub>, String> {
        self.hub.upgrade().ok_or_else(|| "the hub is shutting down".to_string())
    }

    /// Binds the session to `id`, if the caller may use it.
    fn bind(&mut self, id: &str) -> Result<&Bound, HubError> {
        let hub = self.hub().map_err(HubError::unavailable)?;
        let (store, principal, tier) = hub.mcp_access(&self.identity, id)?;
        let tier = tier.min(self.cap);
        let db = hub.supervisor.ensure(&store).map_err(HubError::unavailable)?;
        let daemon = Daemon::attach(db, &principal, tier.class());
        let hold = hub.supervisor.hold(&store.id);
        Ok(self.bound.insert(Bound { store, principal, tier, daemon, _hold: hold }))
    }
}

impl Session for HubSession {
    fn call(&mut self, request: Request) -> Result<WireResponse, String> {
        let hub = self.hub()?;
        let bound = self.bound.as_mut().ok_or("no store is bound")?;
        hub.supervisor.ensure(&bound.store)?;
        Session::call(&mut bound.daemon, request)
    }

    fn tier(&self) -> Class {
        self.bound.as_ref().map_or(self.listed, |b| b.tier).class()
    }

    fn granted(&self) -> Option<Class> {
        self.bound.as_ref().and_then(|b| b.daemon.granted())
    }

    fn unbound(&self) -> Option<Error> {
        self.bound.is_none().then(|| {
            Error::bad_request("this session has no store yet: call `use_store` first")
                .hint("`stores` lists the stores you may use; `use_store` with one's id binds this session to it")
        })
    }

    fn unreachable_hint(&self) -> String {
        "the hub starts a store when it is used; if this persists, the store's admin can see its status in Agent Studio".into()
    }
}

/// The store-choosing tools of an unbound session.
struct StoreTools;

fn tool(name: &str, description: &str, properties: Value, required: &[&str], read_only: bool) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required, "additionalProperties": false },
        "annotations": { "readOnlyHint": read_only, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
    })
}

fn refusal(e: HubError) -> Refusal {
    let code = match e.status {
        StatusCode::NOT_FOUND => ErrorCode::NotFound,
        StatusCode::FORBIDDEN => ErrorCode::Forbidden,
        StatusCode::BAD_REQUEST => ErrorCode::BadRequest,
        _ => ErrorCode::Engine,
    };
    let mut error = Error::new(code, e.message);
    if code == ErrorCode::NotFound {
        error = error.hint("`stores` lists the stores you may use");
    }
    Refusal::Error(error)
}

fn bound_json(b: &Bound) -> Value {
    json!({ "store": b.store.id, "name": b.store.name, "tier": b.tier, "as": b.principal })
}

impl Extension<HubSession> for StoreTools {
    fn tools(&self, _: &HubSession) -> Vec<Value> {
        vec![
            tool("stores", "The stores you may use, with your tier in each, and the one this session uses.", json!({}), &[], true),
            tool(
                "use_store",
                "Makes this session use a store: every other tool then reads and writes it, at your tier there. Call `stores` for the ids.",
                json!({ "store": { "type": "string", "description": "A store's id, from `stores`" } }),
                &["store"],
                false,
            ),
            tool("current_store", "The store this session uses, if any, and your tier in it.", json!({}), &[], true),
        ]
    }

    fn call(&mut self, session: &mut HubSession, name: &str, arguments: &Value) -> Option<Result<Value, Refusal>> {
        Some(match name {
            "stores" => (|| {
                let hub = session.hub().map_err(HubError::unavailable)?;
                let stores = crate::admin::stores_for(&hub, &session.identity)?;
                let current = session.bound.as_ref().map(|b| b.store.id.clone());
                let items: Vec<Value> = stores
                    .into_iter()
                    .map(|(s, a)| {
                        let tier = a.tier.min(AGENT_TIER).min(session.cap);
                        json!({ "store": s.id, "name": s.name, "description": s.description, "tier": tier, "current": current.as_deref() == Some(s.id.as_str()) })
                    })
                    .collect();
                Ok(json!({ "stores": items }))
            })()
            .map_err(refusal),
            "use_store" => match arguments.get("store").and_then(Value::as_str) {
                Some(id) => session.bind(id).map(bound_json).map_err(refusal),
                None => Err(Refusal::Error(Error::bad_request("`use_store` needs the store's id as `store`").hint("`stores` lists them"))),
            },
            "current_store" => Ok(json!({ "current": session.bound.as_ref().map(bound_json) })),
            _ => return None,
        })
    }

    fn instructions(&self) -> Option<String> {
        Some("- This server hosts several stores: call `stores`, then `use_store`, before any other tool.".into())
    }
}

pub struct McpSession {
    /// [`Identity::caller`] of whoever started it.
    pub caller: String,
    server: Mutex<Server<HubSession>>,
    last_used: Mutex<Instant>,
}

#[derive(Default)]
pub struct Sessions {
    map: Mutex<HashMap<String, Arc<McpSession>>>,
}

impl Sessions {
    fn insert(&self, session: McpSession) -> String {
        let id = session_id();
        self.map.lock().expect("the sessions' lock").insert(id.clone(), Arc::new(session));
        id
    }

    fn get(&self, id: &str) -> Option<Arc<McpSession>> {
        let s = self.map.lock().expect("the sessions' lock").get(id).cloned()?;
        *s.last_used.lock().expect("a session's lock") = Instant::now();
        Some(s)
    }

    fn remove(&self, id: &str) -> Option<Arc<McpSession>> {
        self.map.lock().expect("the sessions' lock").remove(id)
    }

    pub fn len(&self) -> usize {
        self.map.lock().expect("the sessions' lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Forgets the sessions unused for `idle`.
    pub fn evict(&self, idle: Duration) {
        self.map.lock().expect("the sessions' lock").retain(|_, s| s.last_used.lock().map(|t| t.elapsed() < idle).unwrap_or(false));
    }

    pub fn clear(&self) {
        self.map.lock().expect("the sessions' lock").clear();
    }
}

/// A session id no one can guess: 128 random bits.
fn session_id() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut bytes);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn json_status(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn is_initialize(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("initialize")
}

/// Whether a message needs an answer: it is a request, or a batch with one.
fn needs_answer(message: &Value) -> bool {
    match message {
        Value::Array(b) => b.iter().any(needs_answer),
        m => m.get("method").is_some() && m.get("id").is_some(),
    }
}

fn wants_progress(message: &Value) -> bool {
    message.pointer("/params/_meta/progressToken").is_some()
}

pub async fn post_unbound(State(hub): State<Arc<Hub>>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, body: String) -> Response {
    post(hub, None, q, headers, body).await
}

pub async fn post_bound(
    State(hub): State<Arc<Hub>>,
    Path(store): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    post(hub, Some(store), q, headers, body).await
}

async fn post(hub: Arc<Hub>, store: Option<String>, q: HashMap<String, String>, headers: HeaderMap, body: String) -> Response {
    let identity = match identify(&hub, &headers).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    let message: Value = match serde_json::from_str(&body) {
        Ok(m) => m,
        Err(e) => return json_status(StatusCode::BAD_REQUEST, rpc_error(Value::Null, -32700, &format!("parse error: {e}"))),
    };
    let session_id = headers.get(SESSION_HEADER).and_then(|v| v.to_str().ok()).map(String::from);
    let (id, session, created) = match session_id {
        Some(id) => match hub.sessions.get(&id) {
            None => return json_status(StatusCode::NOT_FOUND, rpc_error(Value::Null, -32001, "no such session: it ended or expired; initialize a new one")),
            Some(s) if s.caller != identity.caller() => {
                return json_status(StatusCode::FORBIDDEN, rpc_error(Value::Null, -32001, "this session belongs to another caller"))
            }
            Some(s) => (id, s, false),
        },
        None if is_initialize(&message) => {
            let cap = match q.get("tier").map(|t| Tier::parse(t)) {
                None => Tier::Govern,
                Some(Some(t)) => t,
                Some(None) => return json_status(StatusCode::BAD_REQUEST, rpc_error(Value::Null, -32602, "`tier` is read, write or govern")),
            };
            let hub2 = hub.clone();
            let made = crate::blocking(move || open_session(&hub2, identity, cap, store)).await;
            match made {
                Ok(session) => {
                    let id = hub.sessions.insert(session);
                    let s = hub.sessions.get(&id).expect("just inserted");
                    (id, s, true)
                }
                Err(e) => return e.into_response(),
            }
        }
        None => return json_status(StatusCode::BAD_REQUEST, rpc_error(Value::Null, -32600, "no Mcp-Session-Id: send `initialize` first")),
    };

    if !needs_answer(&message) {
        let s = session.clone();
        let _ = tokio::task::spawn_blocking(move || s.server.lock().expect("a session's lock").handle(message)).await;
        return StatusCode::ACCEPTED.into_response();
    }
    let streams = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()).is_some_and(|a| a.contains("text/event-stream"));
    let mut response = if streams && wants_progress(&message) {
        stream(session, message)
    } else {
        let s = session.clone();
        match tokio::task::spawn_blocking(move || s.server.lock().expect("a session's lock").handle(message)).await {
            Ok(Some(reply)) => Json(reply).into_response(),
            Ok(None) => StatusCode::ACCEPTED.into_response(),
            Err(e) => HubError::internal(format!("a request's task failed: {e}")).into_response(),
        }
    };
    if created {
        if let Ok(v) = HeaderValue::from_str(&id) {
            response.headers_mut().insert(SESSION_HEADER, v);
        }
    }
    response
}

/// Answers as an event stream: the progress notifications as they come,
/// then the reply.
fn stream(session: Arc<McpSession>, message: Value) -> Response {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    tokio::task::spawn_blocking(move || {
        let mut server = session.server.lock().expect("a session's lock");
        let line = message.to_string();
        let notify: Notify<'_> = &mut |n: &Value| {
            let _ = tx.send(n.clone());
        };
        if let Some(reply) = server.line_with(&line, notify) {
            if let Ok(v) = serde_json::from_str(&reply) {
                let _ = tx.send(v);
            }
        }
    });
    let events = tokio_stream::wrappers::UnboundedReceiverStream::new(rx).map(|v| Ok::<Event, Infallible>(Event::default().event("message").data(v.to_string())));
    Sse::new(events).into_response()
}

fn open_session(hub: &Arc<Hub>, identity: Identity, cap: Tier, store: Option<String>) -> Result<McpSession, HubError> {
    let most = if hub.is_platform_admin(&identity) {
        Tier::Govern
    } else {
        hub.registry.memberships(&identity.principal)?.iter().map(|m| m.tier).max().unwrap_or(Tier::Read)
    };
    let caller = identity.caller();
    let mut session = HubSession { hub: Arc::downgrade(hub), identity, cap, listed: most.min(AGENT_TIER).min(cap), bound: None };
    let server = match store {
        Some(id) => {
            session.bind(&id)?;
            Server::new(session)
        }
        None => Server::new(session).with_extension(StoreTools),
    };
    Ok(McpSession { caller, server: Mutex::new(server), last_used: Mutex::new(Instant::now()) })
}

pub async fn get() -> Response {
    let mut r = (StatusCode::METHOD_NOT_ALLOWED, "this server sends no unprompted messages; POST requests to it").into_response();
    r.headers_mut().insert(header::ALLOW, HeaderValue::from_static("POST, DELETE"));
    r
}

pub async fn delete(State(hub): State<Arc<Hub>>, headers: HeaderMap) -> Response {
    let identity = match identify(&hub, &headers).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    let Some(id) = headers.get(SESSION_HEADER).and_then(|v| v.to_str().ok()) else {
        return (StatusCode::BAD_REQUEST, "no Mcp-Session-Id").into_response();
    };
    match hub.sessions.get(id) {
        None => StatusCode::NOT_FOUND.into_response(),
        Some(s) if s.caller != identity.caller() => StatusCode::FORBIDDEN.into_response(),
        Some(_) => {
            hub.sessions.remove(id);
            StatusCode::NO_CONTENT.into_response()
        }
    }
}
