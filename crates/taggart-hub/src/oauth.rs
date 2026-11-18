//! The hub's own sign-in for MCP clients: an OAuth 2.1 authorization
//! server in front of the platform's Entra login, served beside the stores
//! and so behind the same network gate.
//!
//! Entra implements neither dynamic client registration nor client ID
//! metadata documents, and an editor cannot be pre-registered, so a client
//! registers here; the Entra hop happens behind `authorize`, through the
//! Authentication-Server, which delivers a platform JWT to `entra_callback`.
//! The hub checks that JWT and keeps only who it names; it never hands it
//! on. What the client gets are the hub's own tokens: an access token only
//! the hub takes ([`auth::HubTokens`]), living an hour, and a refresh token
//! that renews it. Anyone the platform signs in is admitted; whether they
//! may use a store is the stores' membership's to say, on each request.
//!
//! A sign-in is a family of refresh tokens. Each refresh spends the token
//! presented and issues the next; a spent token presented again means it
//! was copied, and ends the whole family. A family is renewed for 90 days
//! at most, a refresh token lapses after 30 unused, and platform roles are
//! carried only for the first 12 hours after the Entra sign-in (each
//! configurable). Refresh tokens are kept only as their SHA-256.
//!
//! PKCE with S256 is required: the client has no secret, and a code
//! delivered to a private-use scheme (`cursor://`) has no provable
//! recipient, so the verifier is the only thing binding a code to the
//! client that asked for it. Login nonces and codes travel through browser
//! redirects, so only their SHA-256 is stored, and each is used once.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Json};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::auth::{HubTokens, Identity};
use crate::{auth, blocking, now, Hub, HubError};

pub const CLIENT_TTL: u64 = 90 * 24 * 3600;
pub const LOGIN_TTL: u64 = 600;
pub const CODE_TTL: u64 = 60;
const MAX_REDIRECT_URIS: usize = 10;
const MAX_CLIENT_NAME: usize = 200;
pub const CALLBACK_PATH: &str = "/oauth/entra/callback";

/// Schemes that must never reach a `Location` header.
const REFUSED_SCHEMES: [&str; 6] = ["javascript", "data", "vbscript", "file", "blob", "about"];
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

/// A client that registered itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Client {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub created_at: u64,
}

/// An authorization waiting on the Entra hop.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Login {
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// Who the platform signed in, and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedIn {
    pub principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    pub auth_time: u64,
}

impl SignedIn {
    pub fn new(who: &Identity, auth_time: u64) -> SignedIn {
        SignedIn { principal: who.principal.clone(), email: who.email.clone(), roles: who.roles.clone(), api_key: who.api_key.clone(), auth_time }
    }

    /// The caller a token minted `now` names: its roles only within
    /// `admin_max_age` of the sign-in.
    pub fn identity(&self, now: u64, admin_max_age: u64) -> Identity {
        Identity {
            principal: self.principal.clone(),
            roles: auth::roles_at(&self.roles, self.auth_time, now, admin_max_age),
            email: self.email.clone(),
            api_key: self.api_key.clone(),
            via: None,
        }
    }
}

/// What an authorization code redeems for.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub who: SignedIn,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// A sign-in's refresh tokens: whose, through which client, and until when
/// they are renewed. Kept as `family`, by an id the access tokens carry as
/// `sid`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Family {
    pub client_id: String,
    pub who: SignedIn,
    pub expires: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// A live refresh token, kept as `refresh` by its hash; once used, its
/// hash is kept as `spent`, naming the family.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Refresh {
    family: String,
    client_id: String,
}

/// How long what sign-in issues lives, in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lifetimes {
    pub access: u64,
    pub refresh_idle: u64,
    pub refresh_max: u64,
    pub admin_max_age: u64,
}

impl Lifetimes {
    pub fn of(config: &crate::config::Config) -> Lifetimes {
        Lifetimes {
            access: config.access_ttl.as_secs(),
            refresh_idle: config.refresh_idle.as_secs(),
            refresh_max: config.refresh_max.as_secs(),
            admin_max_age: config.admin_max_age.as_secs(),
        }
    }
}

/// What a grant gives the client.
#[derive(Debug)]
pub struct Issued {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
    pub scope: Option<String>,
    pub principal: String,
    pub client_id: String,
}

/// Why a grant gave nothing.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// An OAuth error and its description.
    Invalid(&'static str, String),
    /// A spent refresh token came back: its sign-in is ended.
    Reused { principal: String, client_id: String },
    /// The sign-in store failed.
    Store(String),
}

impl From<String> for Refused {
    fn from(e: String) -> Refused {
        Refused::Store(e)
    }
}

fn invalid_grant(description: &str) -> Refused {
    Refused::Invalid("invalid_grant", description.into())
}

/// A new sign-in for `who` through `client_id`: its family, its first
/// refresh token and an access token.
pub fn start(store: &dyn OAuthStore, tokens: &HubTokens, life: Lifetimes, who: SignedIn, client_id: &str, scope: Option<String>, now: u64) -> Result<Issued, String> {
    let id = secret();
    let family = Family { client_id: client_id.to_string(), who, expires: now + life.refresh_max, scope };
    store.put("family", &id, &doc(&family), life.refresh_max)?;
    issue(store, tokens, life, &id, &family, now)
}

/// The next refresh token in `family`, and an access token.
fn issue(store: &dyn OAuthStore, tokens: &HubTokens, life: Lifetimes, id: &str, family: &Family, now: u64) -> Result<Issued, String> {
    let left = family.expires.saturating_sub(now);
    let refresh_token = secret();
    let record = Refresh { family: id.to_string(), client_id: family.client_id.clone() };
    store.put("refresh", &hash(&refresh_token), &doc(&record), life.refresh_idle.min(left))?;
    let expires_in = life.access.min(left);
    let access_token = tokens.mint(&family.who.identity(now, life.admin_max_age), id, now as i64, expires_in as i64);
    Ok(Issued { access_token, refresh_token, expires_in, scope: family.scope.clone(), principal: family.who.principal.clone(), client_id: family.client_id.clone() })
}

/// `grant_type=refresh_token`: spends `token` and issues the next in its
/// family. A spent token ends the family. A client that names itself must
/// be the one the token was issued to.
pub fn refresh(store: &dyn OAuthStore, tokens: &HubTokens, life: Lifetimes, token: &str, client_id: Option<&str>, now: u64) -> Result<Issued, Refused> {
    let key = hash(token);
    let Some(record) = parse::<Refresh>(store.take("refresh", &key)?)? else {
        if let Some(id) = store.get("spent", &key)? {
            if let Some(family) = parse::<Family>(store.take("family", &id)?)? {
                return Err(Refused::Reused { principal: family.who.principal, client_id: family.client_id });
            }
        }
        return Err(invalid_grant("the refresh token is invalid, expired or already used: sign in again"));
    };
    let Some(family) = parse::<Family>(store.get("family", &record.family)?)? else {
        return Err(invalid_grant("this sign-in has ended: sign in again"));
    };
    if client_id.is_some_and(|c| c != record.client_id) {
        return Err(invalid_grant("the refresh token was issued to another client"));
    }
    if family.expires <= now {
        return Err(invalid_grant("this sign-in is too old to renew: sign in again"));
    }
    store.put("spent", &key, &record.family, life.refresh_idle.min(family.expires - now))?;
    Ok(issue(store, tokens, life, &record.family, &family, now)?)
}

/// RFC 7009: ends the sign-in behind `token`, a refresh token or one of the
/// hub's access tokens, and gives its family; nothing for a token that is
/// unknown, or issued to a client other than the one named.
pub fn revoke_token(store: &dyn OAuthStore, tokens: &HubTokens, token: &str, client_id: Option<&str>, now: u64) -> Result<Option<Family>, String> {
    let key = hash(token);
    let id = match parse::<Refresh>(store.get("refresh", &key)?)? {
        Some(r) => Some(r.family),
        None => match store.get("spent", &key)? {
            Some(id) => Some(id),
            None if tokens.claims_to_be_ours(token) => {
                tokens.verify(token, now as i64).ok().and_then(|c| c.get("sid").and_then(Value::as_str).map(String::from))
            }
            None => None,
        },
    };
    let Some(id) = id else { return Ok(None) };
    let Some(family) = parse::<Family>(store.get("family", &id)?)? else { return Ok(None) };
    if client_id.is_some_and(|c| c != family.client_id) {
        return Ok(None);
    }
    store.take("refresh", &key)?;
    store.take("family", &id)?;
    Ok(Some(family))
}

/// Where clients, pending logins and codes are kept, each for a while.
pub trait OAuthStore: Send + Sync {
    /// Keeps `doc` as `kind`/`key` for `ttl` seconds.
    fn put(&self, kind: &str, key: &str, doc: &str, ttl: u64) -> Result<(), String>;
    fn get(&self, kind: &str, key: &str) -> Result<Option<String>, String>;
    /// Removes and gives the item: the first caller gets it, and nobody after.
    fn take(&self, kind: &str, key: &str) -> Result<Option<String>, String>;
}

/// The store `table` names (DynamoDB, with the `aws` feature), else a
/// JSON file under the hub's data.
pub fn open(table: Option<&str>, file: PathBuf, runtime: &tokio::runtime::Handle) -> Result<Box<dyn OAuthStore>, String> {
    match table {
        Some(t) => {
            #[cfg(feature = "aws")]
            return Ok(Box::new(dynamo::DynamoOAuth::new(t, runtime.clone())));
            #[cfg(not(feature = "aws"))]
            {
                let _ = (t, runtime);
                Err("a DynamoDB sign-in table needs taggart-hub built with the `aws` feature".into())
            }
        }
        None => Ok(Box::new(FileOAuth::open(file)?)),
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Item {
    doc: String,
    expires: u64,
}

/// The store in one JSON file, rewritten on each change.
pub struct FileOAuth {
    path: PathBuf,
    items: Mutex<HashMap<String, Item>>,
}

impl FileOAuth {
    pub fn open(path: PathBuf) -> Result<FileOAuth, String> {
        let items = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        Ok(FileOAuth { path, items: Mutex::new(items) })
    }

    fn change<T>(&self, f: impl FnOnce(&mut HashMap<String, Item>) -> T) -> Result<T, String> {
        let mut items = self.items.lock().expect("the sign-in store's lock");
        let t = now();
        items.retain(|_, i| i.expires > t);
        let out = f(&mut items);
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let text = serde_json::to_string(&*items).expect("the sign-in store serializes");
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &self.path)).map_err(|e| format!("{}: {e}", self.path.display()))?;
        Ok(out)
    }
}

impl OAuthStore for FileOAuth {
    fn put(&self, kind: &str, key: &str, doc: &str, ttl: u64) -> Result<(), String> {
        self.change(|items| {
            items.insert(format!("{kind}#{key}"), Item { doc: doc.to_string(), expires: now() + ttl });
        })
    }

    fn get(&self, kind: &str, key: &str) -> Result<Option<String>, String> {
        let items = self.items.lock().expect("the sign-in store's lock");
        Ok(items.get(&format!("{kind}#{key}")).filter(|i| i.expires > now()).map(|i| i.doc.clone()))
    }

    fn take(&self, kind: &str, key: &str) -> Result<Option<String>, String> {
        self.change(|items| items.remove(&format!("{kind}#{key}")).map(|i| i.doc))
    }
}

#[cfg(feature = "aws")]
mod dynamo {
    //! One table keyed by `pk` (`<kind>#<key>`), each item's JSON in `doc`
    //! and its expiry, in epoch seconds, in `ttl` (the table's TTL
    //! attribute). DynamoDB deletes expired items late, so reads check it.

    use aws_sdk_dynamodb::types::{AttributeValue, ReturnValue};
    use aws_sdk_dynamodb::Client;

    use super::OAuthStore;
    use crate::now;

    pub struct DynamoOAuth {
        client: Client,
        runtime: tokio::runtime::Handle,
        table: String,
    }

    fn fail(e: impl std::fmt::Display) -> String {
        format!("dynamodb: {e}")
    }

    fn live(item: &std::collections::HashMap<String, AttributeValue>) -> Option<String> {
        let expires: u64 = item.get("ttl")?.as_n().ok()?.parse().ok()?;
        (expires > now()).then(|| item.get("doc")?.as_s().ok().cloned()).flatten()
    }

    impl DynamoOAuth {
        pub fn new(table: &str, runtime: tokio::runtime::Handle) -> DynamoOAuth {
            let config = runtime.block_on(aws_config::load_from_env());
            DynamoOAuth { client: Client::new(&config), runtime, table: table.to_string() }
        }
    }

    impl OAuthStore for DynamoOAuth {
        fn put(&self, kind: &str, key: &str, doc: &str, ttl: u64) -> Result<(), String> {
            let put = self
                .client
                .put_item()
                .table_name(&self.table)
                .item("pk", AttributeValue::S(format!("{kind}#{key}")))
                .item("doc", AttributeValue::S(doc.to_string()))
                .item("ttl", AttributeValue::N((now() + ttl).to_string()))
                .send();
            self.runtime.block_on(put).map(|_| ()).map_err(fail)
        }

        fn get(&self, kind: &str, key: &str) -> Result<Option<String>, String> {
            let get = self.client.get_item().table_name(&self.table).key("pk", AttributeValue::S(format!("{kind}#{key}"))).consistent_read(true).send();
            let got = self.runtime.block_on(get).map_err(fail)?;
            Ok(got.item().and_then(live))
        }

        fn take(&self, kind: &str, key: &str) -> Result<Option<String>, String> {
            let delete = self
                .client
                .delete_item()
                .table_name(&self.table)
                .key("pk", AttributeValue::S(format!("{kind}#{key}")))
                .condition_expression("attribute_exists(pk)")
                .return_values(ReturnValue::AllOld)
                .send();
            match self.runtime.block_on(delete) {
                Ok(out) => Ok(out.attributes().and_then(live)),
                Err(e) if e.as_service_error().is_some_and(|e| e.is_conditional_check_failed_exception()) => Ok(None),
                Err(e) => Err(fail(e)),
            }
        }
    }
}

pub(crate) fn hash(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

/// 32 random bytes, base64url: a client id, a login nonce or a code.
pub fn secret() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the OS gives random bytes");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// PKCE S256, compared in constant time: both values are the caller's in
/// the case that matters.
pub fn verify_challenge(verifier: &str, challenge: &str) -> bool {
    let derived = hash(verifier);
    let (a, b) = (derived.as_bytes(), challenge.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Whether a client may register `uri`: https, http on loopback, or a
/// private-use scheme (RFC 8252), with no fragment. The private-use scheme
/// is allowed knowingly: Cursor registers its loopback, private-use and
/// hosted callbacks in one call, and refusing one refuses them all; PKCE is
/// what makes a code sent there useless to anyone else.
pub fn redirect_uri_ok(uri: &str) -> bool {
    let Ok(url) = Url::parse(uri) else { return false };
    let scheme = url.scheme();
    if url.fragment().is_some() || REFUSED_SCHEMES.contains(&scheme) {
        return false;
    }
    match scheme {
        "https" => true,
        "http" => url.host_str().is_some_and(|h| LOOPBACK_HOSTS.contains(&h)),
        _ => true,
    }
}

fn doc<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).expect("a sign-in record serializes")
}

fn parse<T: DeserializeOwned>(text: Option<String>) -> Result<Option<T>, String> {
    text.map(|t| serde_json::from_str(&t).map_err(|e| format!("a sign-in record: {e}"))).transpose()
}

/// An OAuth error body (RFC 6749 section 5.2).
fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (status, Json(json!({ "error": error, "error_description": description }))).into_response()
}

/// An OAuth error on the client's own callback, so its error handling fires.
fn error_redirect(redirect_uri: &str, error: &str, description: Option<&str>, state: Option<&str>) -> Response {
    let Ok(mut url) = Url::parse(redirect_uri) else {
        return oauth_error(StatusCode::BAD_REQUEST, error, description.unwrap_or(error));
    };
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("error", error);
        if let Some(d) = description {
            q.append_pair("error_description", d);
        }
        if let Some(s) = state {
            q.append_pair("state", s);
        }
    }
    Redirect::to(url.as_str()).into_response()
}

/// The answer to every sign-in route on a hub that takes none.
fn disabled(hub: &Hub) -> Option<Response> {
    hub.oauth.is_none().then(|| {
        oauth_error(
            StatusCode::NOT_FOUND,
            "unsupported",
            "this hub takes no sign-in: it is in dev mode (send X-Taggart-Dev-Principal) or TAGGART_HUB_AUTH_SERVER_URL is unset",
        )
    })
}

fn failed(e: impl std::fmt::Display) -> Response {
    eprintln!("taggart-hub: sign-in: {e}");
    oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "the hub could not complete the sign-in")
}

/// RFC 8414 authorization server metadata.
pub async fn metadata(State(hub): State<Arc<Hub>>) -> Response {
    if let Some(r) = disabled(&hub) {
        return r;
    }
    let base = &hub.config.public_url;
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "revocation_endpoint_auth_methods_supported": ["none"],
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "authorization_response_iss_parameter_supported": true,
        "service_documentation": format!("{base}/"),
    }))
    .into_response()
}

/// RFC 7591 dynamic registration. Only the fields the hub acts on are
/// read; the rest of a client's metadata is accepted and ignored.
pub async fn register(State(hub): State<Arc<Hub>>, Json(body): Json<Value>) -> Response {
    if let Some(r) = disabled(&hub) {
        return r;
    }
    let uris: Vec<String> = match body.get("redirect_uris").and_then(Value::as_array) {
        Some(a) if !a.is_empty() => a.iter().filter_map(Value::as_str).map(String::from).collect(),
        _ => return oauth_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri", "redirect_uris is required"),
    };
    if uris.len() > MAX_REDIRECT_URIS || uris.len() != body["redirect_uris"].as_array().map_or(0, Vec::len) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri", "redirect_uris is at most 10 strings");
    }
    if let Some(bad) = uris.iter().find(|u| !redirect_uri_ok(u)) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            &format!("{bad} is not a redirect URI the hub takes: https, http on loopback, or a private-use scheme, with no fragment"),
        );
    }
    let name = body.get("client_name").and_then(Value::as_str).unwrap_or("MCP client");
    if name.is_empty() || name.chars().count() > MAX_CLIENT_NAME {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata", "client_name is 1 to 200 characters");
    }
    let client = Client { client_id: secret(), client_name: name.to_string(), redirect_uris: uris, created_at: now() };
    let h = hub.clone();
    let c = client.clone();
    if let Err(e) = blocking(move || h.oauth.as_deref().expect("checked above").put("client", &c.client_id, &doc(&c), CLIENT_TTL).map_err(HubError::from)).await {
        return failed(e.message);
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": client.client_id,
            "client_id_issued_at": client.created_at,
            "client_name": client.client_name,
            "redirect_uris": client.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        })),
    )
        .into_response()
}

/// Where the browser goes for the Entra hop: the Authentication-Server's
/// Entra login, told to come back to this hub with `login`. `callback` is
/// encoded once more than a query value needs, as the Authentication-Server
/// decodes it once more.
pub fn kickoff_url(auth_server: &str, public_url: &str, nonce: &str) -> String {
    let mut callback = Url::parse(&format!("{public_url}{CALLBACK_PATH}")).expect("the public URL is a URL");
    callback.query_pairs_mut().append_pair("login", nonce);
    let encoded: String = url::form_urlencoded::byte_serialize(callback.as_str().as_bytes()).collect();
    let mut url = Url::parse(&format!("{}/v1/oauth/authenticate", auth_server.trim_end_matches('/'))).expect("the auth server URL is a URL");
    url.query_pairs_mut().append_pair("provider", "entra-login").append_pair("callback", &encoded);
    url.to_string()
}

/// The authorization endpoint. It asks the user nothing itself: who they
/// are is Entra's to say.
pub async fn authorize(State(hub): State<Arc<Hub>>, Query(q): Query<HashMap<String, String>>) -> Response {
    if let Some(r) = disabled(&hub) {
        return r;
    }
    let get = |k: &str| q.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let (Some(client_id), Some(redirect_uri)) = (get("client_id"), get("redirect_uri")) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "client_id and redirect_uri are required");
    };
    let h = hub.clone();
    let id = client_id.to_string();
    let client: Option<Client> = match blocking(move || Ok(parse(h.oauth.as_deref().expect("checked above").get("client", &id)?)?)).await {
        Ok(c) => c,
        Err(e) => return failed(e.message),
    };
    let Some(client) = client else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client", "unknown client_id: register again");
    };
    // Never redirect to a URI the client did not register: compared exactly.
    if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "redirect_uri is not one this client registered");
    }
    let state = get("state");
    if get("response_type") != Some("code") {
        return error_redirect(redirect_uri, "unsupported_response_type", Some("response_type must be code"), state);
    }
    let Some(challenge) = get("code_challenge") else {
        return error_redirect(redirect_uri, "invalid_request", Some("code_challenge is required"), state);
    };
    if get("code_challenge_method") != Some("S256") {
        return error_redirect(redirect_uri, "invalid_request", Some("code_challenge_method must be S256"), state);
    }
    let Some(auth_server) = hub.config.auth_server_url.clone() else {
        return failed("no auth server URL");
    };
    let login = Login {
        client_id: client.client_id.clone(),
        redirect_uri: redirect_uri.to_string(),
        code_challenge: challenge.to_string(),
        state: state.map(String::from),
        scope: get("scope").map(String::from),
    };
    let nonce = secret();
    let (h, key) = (hub.clone(), hash(&nonce));
    if let Err(e) = blocking(move || h.oauth.as_deref().expect("checked above").put("login", &key, &doc(&login), LOGIN_TTL).map_err(HubError::from)).await {
        eprintln!("taggart-hub: sign-in: {}", e.message);
        return error_redirect(redirect_uri, "server_error", None, state);
    }
    Redirect::to(&kickoff_url(&auth_server, &hub.config.public_url, &nonce)).into_response()
}

/// Where the Authentication-Server sends the browser back, with the
/// platform JWT or the reason there is none. Anyone the platform signs in
/// gets a code; the stores' membership decides the rest.
pub async fn entra_callback(State(hub): State<Arc<Hub>>, Query(q): Query<HashMap<String, String>>) -> Response {
    if let Some(r) = disabled(&hub) {
        return r;
    }
    let get = |k: &str| q.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let Some(nonce) = get("login") else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "missing login reference");
    };
    let (h, key) = (hub.clone(), hash(nonce));
    let login: Option<Login> = match blocking(move || Ok(parse(h.oauth.as_deref().expect("checked above").take("login", &key)?)?)).await {
        Ok(l) => l,
        Err(e) => return failed(e.message),
    };
    let Some(login) = login else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "this sign-in has expired: start again");
    };
    let state = login.state.as_deref();
    if let Some(error) = get("error") {
        return error_redirect(&login.redirect_uri, "access_denied", get("error_description").or(Some(error)), state);
    }
    let Some(token) = get("token") else {
        return error_redirect(&login.redirect_uri, "server_error", Some("the sign-in returned no token"), state);
    };
    let who = match auth::identify(&hub.config.auth, None, Some(&format!("Bearer {token}")), auth::DevHeaders::default(), None, now() as i64) {
        Ok(w) => w,
        Err(why) => {
            eprintln!("taggart-hub: sign-in refused a token: {why}");
            return error_redirect(&login.redirect_uri, "access_denied", Some("the sign-in could not be verified"), state);
        }
    };
    let grant = Grant {
        client_id: login.client_id.clone(),
        redirect_uri: login.redirect_uri.clone(),
        code_challenge: login.code_challenge.clone(),
        who: SignedIn::new(&who, now()),
        scope: login.scope.clone(),
    };
    let code = secret();
    let (h, key) = (hub.clone(), hash(&code));
    if let Err(e) = blocking(move || h.oauth.as_deref().expect("checked above").put("code", &key, &doc(&grant), CODE_TTL).map_err(HubError::from)).await {
        eprintln!("taggart-hub: sign-in: {}", e.message);
        return error_redirect(&login.redirect_uri, "server_error", None, state);
    }
    hub.audit(&who.principal, "", "sign_in", &login.client_id, "code issued");
    let Ok(mut url) = Url::parse(&login.redirect_uri) else {
        return failed("a registered redirect URI no longer parses");
    };
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("code", &code);
        if let Some(s) = state {
            qp.append_pair("state", s);
        }
        // RFC 9207: lets the client tell this response from one injected by another server.
        qp.append_pair("iss", &hub.config.public_url);
    }
    Redirect::to(url.as_str()).into_response()
}

/// The token endpoint: a code and its verifier, or a refresh token, for
/// the hub's tokens. Every failure after the code or refresh token is
/// found leaves it spent.
pub async fn token(State(hub): State<Arc<Hub>>, Form(body): Form<HashMap<String, String>>) -> Response {
    if let Some(r) = disabled(&hub) {
        return r;
    }
    let get = |k: &str| body.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let client_id = get("client_id").map(String::from);
    let life = Lifetimes::of(&hub.config);
    let h = hub.clone();
    let outcome = match get("grant_type") {
        Some("authorization_code") => {
            let (Some(code), Some(verifier)) = (get("code"), get("code_verifier")) else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "code and code_verifier are required");
            };
            let (key, verifier, redirect_uri) = (hash(code), verifier.to_string(), get("redirect_uri").map(String::from));
            blocking(move || {
                let store = h.oauth.as_deref().expect("checked above");
                Ok(redeem(store, h.tokens.as_ref().expect("sign-in has tokens"), life, &key, client_id.as_deref(), redirect_uri.as_deref(), &verifier, now()))
            })
            .await
        }
        Some("refresh_token") => {
            let Some(token) = get("refresh_token").map(String::from) else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "refresh_token is required");
            };
            blocking(move || {
                let store = h.oauth.as_deref().expect("checked above");
                Ok(refresh(store, h.tokens.as_ref().expect("sign-in has tokens"), life, &token, client_id.as_deref(), now()))
            })
            .await
        }
        Some(other) => return oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type", &format!("{other} is not supported")),
        None => return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "grant_type is required"),
    };
    let refreshed = get("grant_type") == Some("refresh_token");
    let issued = match outcome {
        Err(e) => return failed(e.message),
        Ok(Err(Refused::Store(e))) => return failed(e),
        Ok(Err(Refused::Invalid(error, description))) => return oauth_error(StatusCode::BAD_REQUEST, error, &description),
        Ok(Err(Refused::Reused { principal, client_id })) => {
            hub.audit(&principal, "", "refresh_reuse", &client_id, "a spent refresh token came back; the sign-in is ended");
            return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "the refresh token was already used: this sign-in is ended, sign in again");
        }
        Ok(Ok(issued)) => issued,
    };
    if refreshed {
        hub.audit(&issued.principal, "", "refresh", &issued.client_id, "tokens renewed");
    }
    let mut body = json!({
        "access_token": issued.access_token,
        "token_type": "Bearer",
        "expires_in": issued.expires_in,
        "refresh_token": issued.refresh_token,
    });
    if let Some(s) = issued.scope {
        body["scope"] = Value::String(s);
    }
    let mut r = Json(body).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// `grant_type=authorization_code`: the code whose hash is `key`, checked
/// against the client, the redirect and the PKCE verifier, starts a sign-in.
#[allow(clippy::too_many_arguments)]
fn redeem(
    store: &dyn OAuthStore,
    tokens: &HubTokens,
    life: Lifetimes,
    key: &str,
    client_id: Option<&str>,
    redirect_uri: Option<&str>,
    verifier: &str,
    now: u64,
) -> Result<Issued, Refused> {
    let Some(grant) = parse::<Grant>(store.take("code", key)?)? else {
        return Err(invalid_grant("the authorization code is invalid or already used"));
    };
    if client_id.is_some_and(|c| c != grant.client_id) {
        return Err(invalid_grant("the authorization code was issued to another client"));
    }
    if redirect_uri.is_some_and(|r| r != grant.redirect_uri) {
        return Err(invalid_grant("redirect_uri does not match the authorization request"));
    }
    if !verify_challenge(verifier, &grant.code_challenge) {
        return Err(invalid_grant("code_verifier does not match the code_challenge"));
    }
    Ok(start(store, tokens, life, grant.who, &grant.client_id, grant.scope, now)?)
}

/// RFC 7009 revocation. It answers 200 whether or not the token was live,
/// so it tells nobody which tokens are.
pub async fn revoke(State(hub): State<Arc<Hub>>, Form(body): Form<HashMap<String, String>>) -> Response {
    if let Some(r) = disabled(&hub) {
        return r;
    }
    let get = |k: &str| body.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let Some(token) = get("token").map(String::from) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "token is required");
    };
    let client_id = get("client_id").map(String::from);
    let h = hub.clone();
    let ended = blocking(move || {
        let store = h.oauth.as_deref().expect("checked above");
        Ok(revoke_token(store, h.tokens.as_ref().expect("sign-in has tokens"), &token, client_id.as_deref(), now())?)
    })
    .await;
    match ended {
        Ok(Some(family)) => hub.audit(&family.who.principal, "", "revoke", &family.client_id, "sign-in ended"),
        Ok(None) => {}
        Err(e) => return failed(e.message),
    }
    let mut r = StatusCode::OK.into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_uris_a_client_may_register() {
        for ok in ["https://example.com/cb", "http://localhost:4567/cb", "http://127.0.0.1/cb", "http://[::1]:9/cb", "cursor://anysphere.cursor-retrieval/oauth/callback"] {
            assert!(redirect_uri_ok(ok), "{ok}");
        }
        for bad in ["http://example.com/cb", "https://example.com/cb#x", "javascript:alert(1)", "data:text/html,x", "file:///etc/passwd", "not a url", ""] {
            assert!(!redirect_uri_ok(bad), "{bad}");
        }
    }

    #[test]
    fn pkce_is_s256() {
        // RFC 7636 appendix B.
        assert!(verify_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!verify_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXl", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!verify_challenge("x", ""));
    }

    #[test]
    fn the_kickoff_names_the_entra_login_and_comes_back_here() {
        let u = Url::parse(&kickoff_url("https://auth.example.com/", "https://taggart.example.com", "n1")).unwrap();
        assert_eq!(u.path(), "/v1/oauth/authenticate");
        let q: HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["provider"], "entra-login");
        let once: String = url::form_urlencoded::parse(format!("x={}", q["callback"]).as_bytes()).map(|(_, v)| v.into_owned()).next().unwrap();
        assert_eq!(once, "https://taggart.example.com/oauth/entra/callback?login=n1");
    }

    const LIFE: Lifetimes = Lifetimes { access: 3600, refresh_idle: 30 * 86400, refresh_max: 90 * 86400, admin_max_age: 12 * 3600 };
    const T0: u64 = 1_800_000_000;

    fn signed_in() -> (tempfile::TempDir, FileOAuth, HubTokens, Issued) {
        let dir = tempfile::tempdir().unwrap();
        let store = FileOAuth::open(dir.path().join("oauth.json")).unwrap();
        let tokens = HubTokens::new("s3cret", None, "https://taggart.example.com");
        let who = SignedIn { principal: "person:ann".into(), email: Some("ann@example.com".into()), roles: vec![auth::PLATFORM_ADMIN.into()], api_key: None, auth_time: T0 };
        let first = start(&store, &tokens, LIFE, who, "cursor", Some("mcp".into()), T0).unwrap();
        (dir, store, tokens, first)
    }

    fn named(tokens: &HubTokens, access: &str, now: u64) -> Identity {
        let header = format!("Bearer {access}");
        let platform = crate::config::Auth::Jwt { secret: "s3cret".into(), issuer: None, audience: None };
        auth::identify(&platform, Some(tokens), Some(&header), auth::DevHeaders::default(), None, now as i64).unwrap()
    }

    #[test]
    fn a_refresh_rotates_and_the_spent_token_stops_working() {
        let (_d, store, tokens, first) = signed_in();
        assert_eq!((first.expires_in, first.scope.as_deref()), (3600, Some("mcp")));
        assert_eq!(named(&tokens, &first.access_token, T0).principal, "person:ann");
        assert!(store.items.lock().unwrap().keys().all(|k| !k.contains(&first.refresh_token)), "kept only hashed");
        let next = refresh(&store, &tokens, LIFE, &first.refresh_token, Some("cursor"), T0 + 7200).unwrap();
        assert_ne!(next.refresh_token, first.refresh_token);
        assert_eq!(named(&tokens, &next.access_token, T0 + 7200).principal, "person:ann");
        assert!(refresh(&store, &tokens, LIFE, &next.refresh_token, None, T0 + 9000).is_ok(), "a client need not name itself");
        assert_eq!(refresh(&store, &tokens, LIFE, "never-issued", None, T0).unwrap_err(), invalid_grant("the refresh token is invalid, expired or already used: sign in again"));
    }

    #[test]
    fn a_spent_token_presented_again_ends_the_sign_in() {
        let (_d, store, tokens, first) = signed_in();
        let next = refresh(&store, &tokens, LIFE, &first.refresh_token, Some("cursor"), T0 + 60).unwrap();
        let replay = refresh(&store, &tokens, LIFE, &first.refresh_token, Some("cursor"), T0 + 120).unwrap_err();
        assert_eq!(replay, Refused::Reused { principal: "person:ann".into(), client_id: "cursor".into() });
        let after = refresh(&store, &tokens, LIFE, &next.refresh_token, Some("cursor"), T0 + 180).unwrap_err();
        assert!(matches!(after, Refused::Invalid("invalid_grant", ref d) if d.contains("ended")), "{after:?}");
    }

    #[test]
    fn a_sign_in_is_renewed_only_so_long() {
        let (_d, store, tokens, first) = signed_in();
        let late = T0 + LIFE.refresh_max - 600;
        let next = refresh(&store, &tokens, LIFE, &first.refresh_token, None, late).unwrap();
        assert_eq!(next.expires_in, 600, "no access token outlives its sign-in");
        let mut items = store.items.lock().unwrap();
        for item in items.values_mut() {
            item.expires = u64::MAX;
        }
        drop(items);
        let over = refresh(&store, &tokens, LIFE, &next.refresh_token, None, T0 + LIFE.refresh_max).unwrap_err();
        assert!(matches!(over, Refused::Invalid("invalid_grant", ref d) if d.contains("too old")), "{over:?}");
    }

    #[test]
    fn a_refresh_token_is_its_clients_alone() {
        let (_d, store, tokens, first) = signed_in();
        let e = refresh(&store, &tokens, LIFE, &first.refresh_token, Some("someone-else"), T0 + 60).unwrap_err();
        assert!(matches!(e, Refused::Invalid("invalid_grant", ref d) if d.contains("another client")), "{e:?}");
    }

    #[test]
    fn revoking_either_token_ends_the_sign_in() {
        let (_d, store, tokens, first) = signed_in();
        assert!(revoke_token(&store, &tokens, &first.refresh_token, Some("someone-else"), T0).unwrap().is_none(), "not another client's");
        let ended = revoke_token(&store, &tokens, &first.refresh_token, Some("cursor"), T0).unwrap().unwrap();
        assert_eq!(ended.who.principal, "person:ann");
        assert!(refresh(&store, &tokens, LIFE, &first.refresh_token, None, T0).is_err());
        assert!(revoke_token(&store, &tokens, &first.refresh_token, None, T0).unwrap().is_none(), "unknown now");

        let (_d, store, tokens, first) = signed_in();
        assert!(revoke_token(&store, &tokens, &first.access_token, None, T0 + 10).unwrap().is_some(), "by the access token's sid");
        let e = refresh(&store, &tokens, LIFE, &first.refresh_token, None, T0 + 20).unwrap_err();
        assert!(matches!(e, Refused::Invalid("invalid_grant", ref d) if d.contains("ended")), "{e:?}");
        assert!(revoke_token(&store, &tokens, "not-a-token", None, T0).unwrap().is_none());
    }

    #[test]
    fn refreshed_tokens_carry_platform_roles_only_for_a_while() {
        let (_d, store, tokens, first) = signed_in();
        assert!(named(&tokens, &first.access_token, T0).platform_admin());
        let soon = refresh(&store, &tokens, LIFE, &first.refresh_token, None, T0 + 3600).unwrap();
        assert!(named(&tokens, &soon.access_token, T0 + 3600).platform_admin());
        let later = refresh(&store, &tokens, LIFE, &soon.refresh_token, None, T0 + LIFE.admin_max_age + 1).unwrap();
        let ann = named(&tokens, &later.access_token, T0 + LIFE.admin_max_age + 1);
        assert!(!ann.platform_admin() && ann.roles.is_empty(), "{ann:?}");
        assert_eq!(ann.email.as_deref(), Some("ann@example.com"));
    }

    #[test]
    fn the_file_store_uses_each_item_once() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileOAuth::open(dir.path().join("oauth.json")).unwrap();
        s.put("code", "k", "v", 60).unwrap();
        assert_eq!(s.get("code", "k").unwrap().as_deref(), Some("v"));
        assert_eq!(s.take("code", "k").unwrap().as_deref(), Some("v"));
        assert_eq!(s.take("code", "k").unwrap(), None);
        s.put("client", "c", "d", 60).unwrap();
        let again = FileOAuth::open(dir.path().join("oauth.json")).unwrap();
        assert_eq!(again.get("client", "c").unwrap().as_deref(), Some("d"), "kept across a restart");
        s.put("login", "old", "x", 0).unwrap();
        assert_eq!(s.get("login", "old").unwrap(), None, "expired");
    }
}
