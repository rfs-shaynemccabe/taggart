//! The hub's own sign-in for MCP clients: an OAuth 2.1 authorization
//! server in front of the platform's Entra login, served beside the stores
//! and so behind the same network gate.
//!
//! Entra implements neither dynamic client registration nor client ID
//! metadata documents, and an editor cannot be pre-registered, so a client
//! registers here; the Entra hop happens behind `authorize`, through the
//! Authentication-Server, which delivers a platform JWT to `entra_callback`.
//! That JWT is the access token: the hub mints nothing of its own, offers no
//! refresh (only a fresh sign-in renews it), and admits anyone the platform
//! signs in. Whether they may use a store is the stores' membership's to
//! say, on each request.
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

use crate::{auth, blocking, now, Hub, HubError};

pub const CLIENT_TTL: u64 = 90 * 24 * 3600;
pub const LOGIN_TTL: u64 = 600;
pub const CODE_TTL: u64 = 60;
/// `expires_in` when the token's own `exp` cannot be read.
const FALLBACK_EXPIRES_IN: i64 = 3600;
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

/// What an authorization code redeems for.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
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

fn hash(value: &str) -> String {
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
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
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
            "grant_types": ["authorization_code"],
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
    let who = match auth::identify(&hub.config.auth, Some(&format!("Bearer {token}")), auth::DevHeaders::default(), None, now() as i64) {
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
        token: token.to_string(),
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

/// The token endpoint: a code and its verifier for the platform JWT.
/// Every failure after the code is found leaves it spent.
pub async fn token(State(hub): State<Arc<Hub>>, Form(body): Form<HashMap<String, String>>) -> Response {
    if let Some(r) = disabled(&hub) {
        return r;
    }
    let get = |k: &str| body.get(k).map(String::as_str).filter(|v| !v.is_empty());
    match get("grant_type") {
        Some("authorization_code") => {}
        Some(other) => return oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type", &format!("{other} is not supported")),
        None => return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "grant_type is required"),
    }
    let (Some(code), Some(verifier)) = (get("code"), get("code_verifier")) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "code and code_verifier are required");
    };
    let (h, key) = (hub.clone(), hash(code));
    let grant: Option<Grant> = match blocking(move || Ok(parse(h.oauth.as_deref().expect("checked above").take("code", &key)?)?)).await {
        Ok(g) => g,
        Err(e) => return failed(e.message),
    };
    let Some(grant) = grant else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "the authorization code is invalid or already used");
    };
    if get("client_id").is_some_and(|c| c != grant.client_id) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "the authorization code was issued to another client");
    }
    if get("redirect_uri").is_some_and(|r| r != grant.redirect_uri) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "redirect_uri does not match the authorization request");
    }
    if !verify_challenge(verifier, &grant.code_challenge) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "code_verifier does not match the code_challenge");
    }
    let t = now() as i64;
    let expires_in = auth::expiry(&grant.token).map_or(FALLBACK_EXPIRES_IN, |exp| (exp - t).max(0));
    let mut body = json!({ "access_token": grant.token, "token_type": "Bearer", "expires_in": expires_in });
    if let Some(s) = grant.scope {
        body["scope"] = Value::String(s);
    }
    let mut r = Json(body).into_response();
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
