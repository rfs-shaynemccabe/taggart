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
//! forgotten after 12 hours without one (`TAGGART_HUB_SESSION_IDLE`).
//!
//! Where the hub has a sign-in store, a session is also kept there (its
//! caller, cap and store, by its id's hash), so one this process does not
//! hold, after a restart or on another task, is rebuilt on its next
//! request. The record's lifetime is renewed every few minutes of use,
//! not on every request.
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
use serde::{Deserialize, Serialize};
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

/// How often a session in use has its record's lifetime renewed.
const RENEW_EVERY: Duration = Duration::from_secs(5 * 60);

/// What a session is rebuilt from.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    caller: String,
    cap: Tier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    store: Option<String>,
    /// Started at `/mcp`, with the store-choosing tools.
    unbound: bool,
}

/// A session's record, kept as `session` by `key`, its id's hash.
struct Saved {
    key: String,
    record: Record,
    written: Instant,
}

impl Saved {
    /// Writes the record, renewing its lifetime. A failure is logged: the
    /// session goes on, only not past this process.
    fn write(&mut self, hub: &Hub) {
        if let Some(store) = &hub.oauth {
            let doc = serde_json::to_string(&self.record).expect("a session record serializes");
            if let Err(e) = store.put("session", &self.key, &doc, hub.config.session_idle.as_secs()) {
                eprintln!("taggart-hub: keeping an MCP session: {e}");
            }
        }
        self.written = Instant::now();
    }
}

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
    saved: Option<Arc<Mutex<Saved>>>,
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
        if let Some(saved) = &self.saved {
            let mut saved = saved.lock().expect("a session record's lock");
            saved.record.store = Some(store.id.clone());
            saved.write(&hub);
        }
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
    /// The platform roles it was opened with.
    roles: Vec<String>,
    server: Mutex<Server<HubSession>>,
    last_used: Mutex<Instant>,
    saved: Option<Arc<Mutex<Saved>>>,
}

impl McpSession {
    fn renewal_due(&self) -> bool {
        self.saved.as_ref().is_some_and(|s| s.lock().expect("a session record's lock").written.elapsed() >= RENEW_EVERY)
    }

    fn renew(&self, hub: &Hub) {
        if let Some(saved) = &self.saved {
            let mut saved = saved.lock().expect("a session record's lock");
            if saved.written.elapsed() >= RENEW_EVERY {
                saved.write(hub);
            }
        }
    }
}

/// A session this process does not hold, looked up in the sign-in store.
enum Restored {
    Live(Arc<McpSession>),
    /// Another caller's.
    Another,
    Gone,
}

#[derive(Default)]
pub struct Sessions {
    map: Mutex<HashMap<String, Arc<McpSession>>>,
}

impl Sessions {
    fn insert(&self, id: &str, session: McpSession) -> Arc<McpSession> {
        let session = Arc::new(session);
        self.map.lock().expect("the sessions' lock").insert(id.to_string(), session.clone());
        session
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
    getrandom::fill(&mut bytes).expect("the OS gives random bytes");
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
    let presented = headers.get(SESSION_HEADER).and_then(|v| v.to_str().ok()).map(String::from);
    let gone = || json_status(StatusCode::NOT_FOUND, rpc_error(Value::Null, -32001, "no such session: it ended or expired; initialize a new one"));
    let another = || json_status(StatusCode::FORBIDDEN, rpc_error(Value::Null, -32001, "this session belongs to another caller"));
    let (id, session, created) = match presented {
        Some(id) => {
            // A kept session is rebuilt when the caller's roles changed, so
            // a platform role that lapsed does not live on in it.
            let held = hub.sessions.get(&id).filter(|s| hub.oauth.is_none() || s.caller != identity.caller() || s.roles == identity.roles);
            let session = match held {
                Some(s) => s,
                None => {
                    let (h, i, sid) = (hub.clone(), identity.clone(), id.clone());
                    match crate::blocking(move || restore(&h, &sid, i)).await {
                        Ok(Restored::Live(s)) => s,
                        Ok(Restored::Another) => return another(),
                        Ok(Restored::Gone) => return gone(),
                        Err(e) => return e.into_response(),
                    }
                }
            };
            if session.caller != identity.caller() {
                return another();
            }
            if session.renewal_due() {
                let (h, s) = (hub.clone(), session.clone());
                let _ = crate::blocking(move || {
                    s.renew(&h);
                    Ok(())
                })
                .await;
            }
            (id, session, false)
        }
        None if is_initialize(&message) => {
            let cap = match q.get("tier").map(|t| Tier::parse(t)) {
                None => Tier::Govern,
                Some(Some(t)) => t,
                Some(None) => return json_status(StatusCode::BAD_REQUEST, rpc_error(Value::Null, -32602, "`tier` is read, write or govern")),
            };
            let (hub2, id) = (hub.clone(), session_id());
            let sid = id.clone();
            let made = crate::blocking(move || {
                let unbound = store.is_none();
                open_session(&hub2, &sid, identity, cap, store, unbound)
            })
            .await;
            match made {
                Ok(session) => (id.clone(), hub.sessions.insert(&id, session), true),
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

/// Session `id` for `identity`, capped at `cap` and bound to `store`.
/// An `unbound` one has the store-choosing tools, and is opened unbound
/// if `store` no longer takes the caller; any other fails then.
fn open_session(hub: &Arc<Hub>, id: &str, identity: Identity, cap: Tier, store: Option<String>, unbound: bool) -> Result<McpSession, HubError> {
    let most = if hub.is_platform_admin(&identity) {
        Tier::Govern
    } else {
        hub.registry.memberships(&identity.principal)?.iter().map(|m| m.tier).max().unwrap_or(Tier::Read)
    };
    let (caller, roles) = (identity.caller(), identity.roles.clone());
    let mut session = HubSession { hub: Arc::downgrade(hub), identity, cap, listed: most.min(AGENT_TIER).min(cap), bound: None, saved: None };
    if let Some(s) = &store {
        match session.bind(s) {
            Ok(_) => {}
            Err(e) if unbound => eprintln!("taggart-hub: a restored MCP session could not use {s} again, and starts with no store: {}", e.message),
            Err(e) => return Err(e),
        }
    }
    let saved = hub.oauth.as_ref().map(|_| {
        let record = Record { caller: caller.clone(), cap, store: session.bound.as_ref().map(|b| b.store.id.clone()), unbound };
        let mut saved = Saved { key: crate::oauth::hash(id), record, written: Instant::now() };
        saved.write(hub);
        Arc::new(Mutex::new(saved))
    });
    session.saved = saved.clone();
    let server = if unbound { Server::new(session).with_extension(StoreTools) } else { Server::new(session) };
    Ok(McpSession { caller, roles, server: Mutex::new(server), last_used: Mutex::new(Instant::now()), saved })
}

/// Rebuilds session `id` from its record, if it is `identity`'s.
fn restore(hub: &Arc<Hub>, id: &str, identity: Identity) -> HubResult<Restored> {
    let Some(store) = hub.oauth.as_deref() else { return Ok(Restored::Gone) };
    let Some(text) = store.get("session", &crate::oauth::hash(id))? else { return Ok(Restored::Gone) };
    let record: Record = serde_json::from_str(&text).map_err(|e| HubError::internal(format!("a session record: {e}")))?;
    if record.caller != identity.caller() {
        return Ok(Restored::Another);
    }
    let session = open_session(hub, id, identity, record.cap, record.store, record.unbound)?;
    Ok(Restored::Live(hub.sessions.insert(id, session)))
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
    let Some(id) = headers.get(SESSION_HEADER).and_then(|v| v.to_str().ok()).map(String::from) else {
        return (StatusCode::BAD_REQUEST, "no Mcp-Session-Id").into_response();
    };
    let h = hub.clone();
    let ended = crate::blocking(move || {
        let key = crate::oauth::hash(&id);
        let caller = match h.sessions.get(&id) {
            Some(s) => Some(s.caller.clone()),
            None => match h.oauth.as_deref() {
                Some(store) => store
                    .get("session", &key)?
                    .map(|t| serde_json::from_str::<Record>(&t).map(|r| r.caller).map_err(|e| HubError::internal(format!("a session record: {e}"))))
                    .transpose()?,
                None => None,
            },
        };
        match caller {
            None => Ok(StatusCode::NOT_FOUND),
            Some(c) if c != identity.caller() => Ok(StatusCode::FORBIDDEN),
            Some(_) => {
                h.sessions.remove(&id);
                if let Some(store) = h.oauth.as_deref() {
                    store.take("session", &key)?;
                }
                Ok(StatusCode::NO_CONTENT)
            }
        }
    })
    .await;
    match ended {
        Ok(status) => status.into_response(),
        Err(e) => e.into_response(),
    }
}
