//! `taggart-hub`: many Taggart stores behind one HTTP service.
//!
//! Each store is its own `taggartd`, run under `litestream replicate
//! -exec` so its database is replicated as it changes ([`supervisor`]).
//! Agents reach the stores over MCP's streamable HTTP ([`mcp`]); people
//! manage them, and review what agents suggested, through REST ([`admin`],
//! [`review`]) whose bodies are in [`api`]. Who may do what comes from the
//! [`registry`] and the caller's platform token ([`auth`]). At start the
//! hub brings each store's pins up to the artifacts it ships ([`repin`]).

pub mod admin;
pub mod api;
pub mod archive;
pub mod auth;
pub mod codeartifact;
pub mod config;
pub mod ingest;
pub mod invites;
pub mod mcp;
pub mod oauth;
pub mod registry;
pub mod repin;
pub mod review;
pub mod secrets;
pub mod supervisor;

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::json;
use taggart_mcp::Daemon;
use taggart_wire::{Class, Reply, Request, Transport};

use crate::api::{Access, ErrorBody, Store, Tier};
use crate::archive::Archive;
use crate::auth::Identity;
use crate::config::{Auth, Config, HUB_PRINCIPAL};
use crate::registry::Registry;
use crate::supervisor::Supervisor;

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// An error as the APIs answer it.
#[derive(Debug)]
pub struct HubError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl HubError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> HubError {
        HubError { status, code, message: message.into() }
    }

    pub fn bad_request(message: impl Into<String>) -> HubError {
        HubError::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }

    pub fn forbidden(message: impl Into<String>) -> HubError {
        HubError::new(StatusCode::FORBIDDEN, "forbidden", message)
    }

    pub fn not_found(message: impl Into<String>) -> HubError {
        HubError::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    pub fn conflict(message: impl Into<String>) -> HubError {
        HubError::new(StatusCode::CONFLICT, "conflict", message)
    }

    pub fn internal(message: impl Into<String>) -> HubError {
        HubError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", message)
    }

    /// The store could not be started or did not answer.
    pub fn unavailable(message: impl Into<String>) -> HubError {
        HubError::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", message)
    }
}

impl From<String> for HubError {
    fn from(message: String) -> HubError {
        HubError::internal(message)
    }
}

impl From<taggart_wire::Error> for HubError {
    fn from(e: taggart_wire::Error) -> HubError {
        use taggart_wire::ErrorCode::*;
        let (status, code) = match e.code {
            BadRequest | Protocol | Ambiguous => (StatusCode::BAD_REQUEST, "bad_request"),
            NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Refused => (StatusCode::UNPROCESSABLE_ENTITY, "refused"),
            Stale | Busy => (StatusCode::CONFLICT, "conflict"),
            Engine => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        };
        let message = match e.hint {
            Some(h) => format!("{}; {h}", e.message),
            None => e.message,
        };
        HubError::new(status, code, message)
    }
}

impl IntoResponse for HubError {
    fn into_response(self) -> Response {
        (self.status, Json(ErrorBody { error: self.message, code: self.code.into() })).into_response()
    }
}

pub type HubResult<T> = Result<T, HubError>;

/// What a call needs of the caller in a store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// Any member.
    Member(Tier),
    /// A store admin, or a platform admin.
    StoreAdmin,
}

pub struct Hub {
    pub config: Arc<Config>,
    pub registry: Box<dyn Registry>,
    pub archive: Box<dyn Archive>,
    pub supervisor: Supervisor,
    pub sessions: mcp::Sessions,
    pub ingest: ingest::Ingest,
    /// The sign-in for MCP clients; `None` in dev mode or with no auth server.
    pub oauth: Option<Box<dyn oauth::OAuthStore>>,
    /// The access tokens that sign-in mints; `None` when it is off.
    pub tokens: Option<auth::HubTokens>,
    audit: Mutex<Option<File>>,
    /// The people whose invitations this process has claimed already.
    invitations_checked: Mutex<HashSet<String>>,
    /// The `<store> <agent>` pairs whose kind this process has written.
    agents_recorded: Mutex<HashSet<String>>,
}

impl Hub {
    /// The hub `config` describes. `runtime` serves the AWS clients' calls,
    /// which are made from blocking threads; call this outside it.
    pub fn open(mut config: Config, runtime: &tokio::runtime::Handle) -> Result<Arc<Hub>, String> {
        std::fs::create_dir_all(&config.data).map_err(|e| format!("{}: {e}", config.data.display()))?;
        if let Auth::JwtSecretIn { asm_path, issuer, audience } = &config.auth {
            let secret = secrets::jwt_secret(asm_path, runtime)?;
            config.auth = Auth::Jwt { secret, issuer: issuer.clone(), audience: audience.clone() };
        }
        if let Some(domain) = &config.codeartifact {
            if let Err(e) = codeartifact::start(domain, config.codeartifact_role.as_deref(), &codeartifact::token_file(&config.data), runtime) {
                eprintln!("taggart-hub: {e}; the daemons get TAGGART_REGISTRY_TOKEN, if set, instead");
                config.codeartifact = None;
            }
        }
        let registry = registry::open(&config.registry, runtime)?;
        let archive = archive::open(&config.archive, runtime)?;
        let ingest = ingest::Ingest::open(&config, runtime)?;
        let (oauth, tokens) = match (&config.auth, &config.auth_server_url) {
            (Auth::Jwt { secret, .. }, Some(_)) => (
                Some(oauth::open(config.oauth_table.as_deref(), config.data.join("oauth.json"), runtime)?),
                Some(auth::HubTokens::new(secret, config.token_secret.as_deref(), &config.public_url)),
            ),
            _ => (None, None),
        };
        let audit = match &config.audit {
            Some(p) => Some(OpenOptions::new().create(true).append(true).open(p).map_err(|e| format!("{}: {e}", p.display()))?),
            None => None,
        };
        let config = Arc::new(config);
        Ok(Arc::new(Hub {
            supervisor: Supervisor::new(config.clone()),
            sessions: mcp::Sessions::default(),
            ingest,
            config,
            registry,
            archive,
            oauth,
            tokens,
            audit: Mutex::new(audit),
            invitations_checked: Mutex::new(HashSet::new()),
            agents_recorded: Mutex::new(HashSet::new()),
        }))
    }

    fn agent_recorded(&self, store: &str, agent: &str) -> bool {
        self.agents_recorded.lock().expect("the agents lock").contains(&format!("{store} {agent}"))
    }

    fn mark_agent_recorded(&self, store: &str, agent: &str) {
        self.agents_recorded.lock().expect("the agents lock").insert(format!("{store} {agent}"));
    }

    fn invitations_checked(&self, principal: &str) -> bool {
        self.invitations_checked.lock().expect("the invitations lock").contains(principal)
    }

    fn mark_invitations_checked(&self, principal: &str) {
        self.invitations_checked.lock().expect("the invitations lock").insert(principal.to_string());
    }

    /// Has every caller's invitations looked up again on their next
    /// request: after an invitation is made, for someone already seen.
    pub fn recheck_invitations(&self) {
        self.invitations_checked.lock().expect("the invitations lock").clear();
    }

    pub fn is_platform_admin(&self, who: &Identity) -> bool {
        who.platform_admin() || self.config.admins.contains(&who.principal)
    }

    pub fn store(&self, id: &str) -> HubResult<Store> {
        self.registry.store(id)?.ok_or_else(|| HubError::not_found(format!("no store {id}")))
    }

    /// What `who` may do in `store`: a platform admin anything, a member
    /// what its membership says.
    pub fn access(&self, who: &Identity, store: &str) -> HubResult<Option<Access>> {
        if self.is_platform_admin(who) {
            return Ok(Some(Access { tier: Tier::Govern, store_admin: true }));
        }
        Ok(self.registry.member(store, &who.principal)?.map(|m| Access { tier: m.tier, store_admin: m.store_admin }))
    }

    /// The store, if `who` may do what `need` says in it. A store the
    /// caller is no member of is not found, so ids are not disclosed.
    pub fn require(&self, who: &Identity, id: &str, need: Need) -> HubResult<(Store, Access)> {
        let store = self.store(id)?;
        let Some(access) = self.access(who, id)? else {
            return Err(HubError::not_found(format!("no store {id}")));
        };
        match need {
            Need::Member(tier) if access.tier < tier => {
                Err(HubError::forbidden(format!("this needs the {} tier in {id}, and {} has {}", tier.class().name(), who.principal, access.tier.class().name())))
            }
            Need::StoreAdmin if !access.store_admin => Err(HubError::forbidden(format!("{} is not an admin of {id}", who.principal))),
            _ => Ok((store, access)),
        }
    }

    /// A connection to the store's daemon as `principal` at `tier`,
    /// starting the store if need be.
    pub fn attach(&self, store: &Store, principal: &str, tier: Class) -> HubResult<Daemon> {
        let db = self.supervisor.ensure(store).map_err(HubError::unavailable)?;
        Ok(Daemon::attach(db, principal, tier))
    }

    /// A connection as the hub itself, at `tier`.
    pub fn attach_hub(&self, store: &Store, tier: Class) -> HubResult<Daemon> {
        self.attach(store, HUB_PRINCIPAL, tier)
    }

    /// One audit line for a change: who did what to what, and how it went.
    pub fn audit(&self, actor: &str, store: &str, action: &str, target: &str, outcome: &str) {
        let line = json!({ "at": now(), "audit": true, "actor": actor, "store": store, "action": action, "target": target, "outcome": outcome });
        let mut audit = self.audit.lock().expect("the audit lock");
        match audit.as_mut() {
            Some(f) => {
                let _ = writeln!(f, "{line}");
            }
            None => println!("{line}"),
        }
    }

    /// Stops idle stores and forgets idle sessions; run now and then.
    pub fn sweep(&self) {
        self.sessions.evict(self.config.session_idle);
        self.supervisor.stop_idle();
    }

    /// How often [`sweep`](Hub::sweep) runs.
    pub fn sweep_every(&self) -> Duration {
        (self.config.idle_stop / 4).clamp(Duration::from_millis(200), Duration::from_secs(30))
    }

    pub fn shutdown(&self) {
        self.sessions.clear();
        self.supervisor.shutdown();
    }
}

/// Sends `request` and gives its reply, or its error as an API error.
pub fn call(daemon: &mut Daemon, request: Request) -> HubResult<Reply> {
    let response = daemon.call_finished(request).map_err(|e| HubError::unavailable(format!("the store's daemon did not answer: {e}")))?;
    response.into_result().map_err(HubError::from)
}

/// Runs `f` on a blocking thread: everything that talks to a daemon, or to
/// the registry, blocks.
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> HubResult<T> + Send + 'static) -> HubResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| HubError::internal(format!("a request's task failed: {e}")))?
}

/// The caller of a REST route.
pub struct Caller(pub Identity);

/// A 401, with where to find out how to authenticate.
pub fn unauthorized(hub: &Hub, why: &str) -> Response {
    let mut r = HubError::new(StatusCode::UNAUTHORIZED, "unauthorized", why).into_response();
    let metadata = format!("Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"", hub.config.public_url);
    if let Ok(v) = HeaderValue::from_str(&metadata) {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    r
}

/// The caller, once any invitations to their email are theirs. On-behalf
/// tokens are taken here as the hub's configuration says; REST routes, as
/// [`Caller`], refuse them, and ingest's, as [`IngestCaller`], take only
/// the ingest service's.
pub async fn identify(hub: &Arc<Hub>, headers: &HeaderMap) -> Result<Identity, Response> {
    let h = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let dev = auth::DevHeaders {
        principal: h(auth::DEV_PRINCIPAL_HEADER),
        roles: h(auth::DEV_ROLES_HEADER),
        email: h(auth::DEV_EMAIL_HEADER),
        api_key: h(auth::DEV_API_KEY_HEADER),
        via: h(auth::DEV_VIA_HEADER),
    };
    let who = auth::identify(&hub.config.auth, hub.tokens.as_ref(), h("authorization"), dev, hub.config.on_behalf.as_ref(), now() as i64).map_err(|why| unauthorized(hub, &why))?;
    if who.email.is_some() {
        let (h, w) = (hub.clone(), who.clone());
        if let Err(e) = blocking(move || h.claim_invitations(&w)).await {
            eprintln!("taggart-hub: claiming {}'s invitations: {}", who.principal, e.message);
        }
    }
    Ok(who)
}

impl FromRequestParts<Arc<Hub>> for Caller {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, hub: &Arc<Hub>) -> Result<Caller, Response> {
        let who = identify(hub, &parts.headers).await?;
        if let Some(service) = &who.via {
            return Err(unauthorized(hub, &format!("an on-behalf token from {service} reaches the hub's MCP only")));
        }
        Ok(Caller(who))
    }
}

/// The caller of an ingest route: a service by its API key, or the ingest
/// service acting for one through an on-behalf token. Another service's
/// on-behalf token is refused.
pub struct IngestCaller(pub Identity);

impl FromRequestParts<Arc<Hub>> for IngestCaller {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, hub: &Arc<Hub>) -> Result<IngestCaller, Response> {
        let who = identify(hub, &parts.headers).await?;
        match &who.via {
            Some(service) if *service != hub.config.ingest_service => {
                Err(unauthorized(hub, &format!("an on-behalf token from {service} reaches the hub's MCP only; ingest takes {}'s", hub.config.ingest_service)))
            }
            _ => Ok(IngestCaller(who)),
        }
    }
}

/// RFC 9728 metadata. The hub is its own authorization server, when it
/// has one.
async fn protected_resource(State(hub): State<Arc<Hub>>) -> Json<serde_json::Value> {
    let servers: Vec<&str> = hub.oauth.as_ref().map(|_| hub.config.public_url.as_str()).into_iter().collect();
    Json(json!({
        "resource": format!("{}/mcp", hub.config.public_url),
        "authorization_servers": servers,
        "bearer_methods_supported": ["header"],
        "resource_name": "Taggart",
    }))
}

/// The hub's routes.
pub fn router(hub: Arc<Hub>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/.well-known/oauth-protected-resource", get(protected_resource))
        .route("/.well-known/oauth-protected-resource/mcp", get(protected_resource))
        .route("/.well-known/oauth-authorization-server", get(oauth::metadata))
        .route("/oauth/register", post(oauth::register))
        .route("/oauth/authorize", get(oauth::authorize))
        .route(oauth::CALLBACK_PATH, get(oauth::entra_callback))
        .route("/oauth/token", post(oauth::token))
        .route("/oauth/revoke", post(oauth::revoke))
        .route("/mcp", post(mcp::post_unbound).get(mcp::get).delete(mcp::delete))
        .route("/mcp/s/{store}", post(mcp::post_bound).get(mcp::get).delete(mcp::delete))
        .route("/v1/me", get(admin::me))
        .route("/v1/stores", get(admin::list_stores).post(admin::create_store))
        .route("/v1/stores/{id}", get(admin::store_detail))
        .route("/v1/stores/{id}/members", get(admin::list_members))
        .route("/v1/stores/{id}/members/{principal}", get(admin::get_member).put(admin::put_member).delete(admin::delete_member))
        .route("/v1/stores/{id}/owners", get(admin::list_owners).put(admin::put_owner).delete(admin::delete_owner))
        .route("/v1/stores/{id}/dialects", get(admin::list_dialects).post(admin::install_dialect))
        .route("/v1/stores/{id}/dialects/validate", post(admin::validate_dialect))
        .route("/v1/stores/{id}/dialects/{sha}", get(admin::get_dialect))
        .route("/v1/stores/{id}/review", get(review::list))
        .route("/v1/stores/{id}/review/{claim}", get(review::detail))
        .route("/v1/stores/{id}/review/{claim}/approve", post(review::approve))
        .route("/v1/stores/{id}/review/{claim}/reject", post(review::reject))
        .route("/v1/stores/{id}/ingest", post(ingest::ingest))
        .route("/v1/stores/{id}/ingest/{job}", get(ingest::status))
        .route("/v1/stores/{id}/ingest/{job}/upload", put(ingest::upload).layer(DefaultBodyLimit::max(ingest::MAX_TARBALL as usize)))
        .route("/v1/stores/{id}/ingest/{job}/submit", post(ingest::submit))
        .route("/v1/stores/{id}/ingest/{job}/advance", post(ingest::advance))
        .route("/v1/stores/{id}/ingest/{job}/tasks/{task}/start", post(ingest::start))
        .route("/v1/stores/{id}/ingest/{job}/tasks/{task}/done", post(ingest::done))
        .with_state(hub)
}
