//! Who is calling: a platform JWT's user, or in dev mode the
//! `X-Taggart-Dev-Principal` header.
//!
//! Tokens are checked as `rfsmart-oauth-consumer` checks them: HS256 only,
//! pinned to the shared secret; `exp` required, `nbf` and `iat` not in the
//! future, `iss` and `aud` when configured, each with 10 s of tolerance.
//! An on-behalf token (`platform: "internal"`, minted by another service for
//! its user) is taken only when it is addressed to this hub and from a
//! service the hub trusts ([`OnBehalf`]); the caller is still the user, and
//! [`Identity::via`] names the service. MCP takes them, and ingest's driving
//! routes take the ingest service's.
//!
//! A token exchanged for a Studio-issued API key carries the key's
//! fingerprint as `apiKey`: a store can admit a service by that key.
//!
//! A person is `person:<oid>`, the Entra object id, which never changes;
//! `userPrincipal`, an email that can, is kept only to claim invitations
//! made to it. A token without `oid` (a NetSuite login, or an API key made
//! before tokens carried it) is refused.
//!
//! The hub also mints access tokens of its own for the MCP clients that
//! sign in through it ([`HubTokens`]): HS256 with a key only the hub holds,
//! from the hub and for its MCP, so no other platform service takes them.
//! A token that says it is from the hub is checked as one and nothing else.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::config::Auth;

pub const DEV_PRINCIPAL_HEADER: &str = "x-taggart-dev-principal";
pub const DEV_ROLES_HEADER: &str = "x-taggart-dev-roles";
pub const DEV_EMAIL_HEADER: &str = "x-taggart-dev-email";
pub const DEV_API_KEY_HEADER: &str = "x-taggart-dev-api-key";
/// In dev mode, the service an on-behalf token would name.
pub const DEV_VIA_HEADER: &str = "x-taggart-dev-via";

/// The platform role that may do anything in any store.
pub const PLATFORM_ADMIN: &str = "PlatformAdministrator";

const TOLERANCE: i64 = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// `person:<oid>`.
    pub principal: String,
    pub roles: Vec<String>,
    /// The caller's email, lower-cased: a token's `userPrincipal`.
    pub email: Option<String>,
    /// The fingerprint of the API key the token was exchanged for.
    pub api_key: Option<String>,
    /// The service that sent an on-behalf token for this user.
    pub via: Option<String>,
}

impl Identity {
    pub fn platform_admin(&self) -> bool {
        self.roles.iter().any(|r| r == PLATFORM_ADMIN)
    }

    /// Who is calling, finer than the principal: the same person with
    /// another key, or through a service, is another caller.
    pub fn caller(&self) -> String {
        format!("{} key={} via={}", self.principal, self.api_key.as_deref().unwrap_or(""), self.via.as_deref().unwrap_or(""))
    }
}

/// Which on-behalf tokens the hub takes: those addressed to `audience`,
/// from one of `from`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnBehalf {
    pub audience: String,
    pub from: Vec<String>,
}

/// What the hub's own access tokens are signed with, and whom they are
/// from and for.
#[derive(Clone)]
pub struct HubTokens {
    key: String,
    /// The hub's public URL.
    pub issuer: String,
    /// The hub's MCP endpoint.
    pub audience: String,
}

impl std::fmt::Debug for HubTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubTokens").field("issuer", &self.issuer).field("audience", &self.audience).finish_non_exhaustive()
    }
}

/// What the hub's signing key is derived from the platform secret with.
const KEY_LABEL: &[u8] = b"taggart-hub/access-token/v1";

impl HubTokens {
    /// Tokens for the hub at `public_url`, signed with `own`, or else with a
    /// key derived from the platform secret: one platform services, which
    /// check the secret itself, do not take.
    pub fn new(platform_secret: &str, own: Option<&str>, public_url: &str) -> HubTokens {
        let key = match own {
            Some(k) => k.to_string(),
            None => {
                let mut mac = Hmac::<Sha256>::new_from_slice(platform_secret.as_bytes()).expect("HMAC takes a key of any length");
                mac.update(KEY_LABEL);
                URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
            }
        };
        let issuer = public_url.trim_end_matches('/').to_string();
        HubTokens { key, audience: format!("{issuer}/mcp"), issuer }
    }

    /// An access token for `who`, living `ttl` seconds, in the sign-in `sid`.
    pub fn mint(&self, who: &Identity, sid: &str, now: i64, ttl: i64) -> String {
        let oid = who.principal.strip_prefix("person:").unwrap_or(&who.principal);
        let mut claims = json!({
            "iss": self.issuer, "aud": self.audience, "sub": who.principal, "oid": oid,
            "roles": who.roles, "sid": sid, "iat": now, "exp": now + ttl,
        });
        if let Some(e) = &who.email {
            claims["userPrincipal"] = json!(e);
        }
        if let Some(k) = &who.api_key {
            claims["apiKey"] = json!(k);
        }
        sign(&claims, &self.key)
    }

    /// Whether `token` says it is the hub's, read without verifying it: to
    /// choose how to verify it.
    pub fn claims_to_be_ours(&self, token: &str) -> bool {
        token.split('.').nth(1).and_then(decode).is_some_and(|c| c.get("iss").and_then(Value::as_str) == Some(&self.issuer))
    }

    /// The verified claims of one of the hub's tokens.
    pub fn verify(&self, token: &str, now: i64) -> Result<Value, String> {
        verify(token, &self.key, Some(&self.issuer), Some(&self.audience), now)
    }
}

/// The platform roles a hub token carries `now`, for a sign-in at
/// `auth_time`: none once it is older than `max_age`.
pub fn roles_at(roles: &[String], auth_time: u64, now: u64, max_age: u64) -> Vec<String> {
    if now.saturating_sub(auth_time) <= max_age {
        roles.to_vec()
    } else {
        Vec::new()
    }
}

/// The caller, from the request's `Authorization` and dev headers: one of
/// the hub's own tokens when `own` is given and the token says it is the
/// hub's, else a platform token; on-behalf tokens only as `on_behalf`
/// allows, none when it is `None`.
pub fn identify(
    auth: &Auth,
    own: Option<&HubTokens>,
    authorization: Option<&str>,
    dev: DevHeaders<'_>,
    on_behalf: Option<&OnBehalf>,
    now: i64,
) -> Result<Identity, String> {
    match auth {
        Auth::Dev => {
            let p = dev.principal.ok_or("no X-Taggart-Dev-Principal header")?.trim();
            let principal = if p.contains(':') { p.to_string() } else { format!("person:{p}") };
            check_principal(&principal)?;
            let roles = dev.roles.map(|r| r.split(',').map(str::trim).filter(|r| !r.is_empty()).map(String::from).collect()).unwrap_or_default();
            let api_key = dev.api_key.map(str::trim).filter(|k| !k.is_empty()).map(String::from);
            let via = dev.via.map(str::trim).filter(|v| !v.is_empty()).map(String::from);
            Ok(Identity { principal, roles, email: dev.email.map(normal_email), api_key, via })
        }
        Auth::JwtSecretIn { .. } => Err("the hub has not read its JWT secret".into()),
        Auth::Jwt { secret, issuer, audience } => {
            let header = authorization.ok_or("no Authorization header")?;
            let token = header.strip_prefix("Bearer ").ok_or("the Authorization header is not a Bearer token")?.trim();
            if let Some(own) = own.filter(|o| o.claims_to_be_ours(token)) {
                return person(&own.verify(token, now)?, None);
            }
            let claims = verify(token, secret, None, None, now)?;
            let text = |k: &str| claims.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
            let via = if text("platform") == Some("internal") {
                let Some(ob) = on_behalf else {
                    return Err("service tokens name no user; the hub takes a user's token".into());
                };
                let from = text("from").ok_or("the on-behalf token names no service in `from`")?;
                if !ob.from.iter().any(|s| s == from) {
                    return Err(format!("the hub does not take on-behalf tokens from {from}"));
                }
                check_claims(&claims, None, Some(&ob.audience)).map_err(|_| "the on-behalf token is not addressed to this hub".to_string())?;
                Some(from.to_string())
            } else {
                check_claims(&claims, issuer.as_deref(), audience.as_deref())?;
                None
            };
            person(&claims, via)
        }
    }
}

/// The person verified claims name.
fn person(claims: &Value, via: Option<String>) -> Result<Identity, String> {
    let text = |k: &str| claims.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
    let oid = text("oid").ok_or("the token has no oid (Entra object id): sign in with Entra again, or re-create an API key made before tokens carried it")?;
    let principal = format!("person:{oid}");
    check_principal(&principal)?;
    let email = text("userPrincipal").map(normal_email);
    let roles = match claims.get("roles") {
        Some(Value::Array(rs)) => rs.iter().filter_map(Value::as_str).map(String::from).collect(),
        Some(Value::String(r)) => vec![r.clone()],
        _ => Vec::new(),
    };
    let api_key = text("apiKey").map(String::from);
    Ok(Identity { principal, roles, email, api_key, via })
}

/// The dev-mode headers that stand in for a token.
#[derive(Clone, Copy, Debug, Default)]
pub struct DevHeaders<'a> {
    pub principal: Option<&'a str>,
    pub roles: Option<&'a str>,
    pub email: Option<&'a str>,
    pub api_key: Option<&'a str>,
    pub via: Option<&'a str>,
}

/// An email as invitations are keyed: trimmed and lower-cased.
pub fn normal_email(e: &str) -> String {
    e.trim().to_ascii_lowercase()
}

/// Whether a principal is a node name Taggart reads back as written, and
/// names a caller rather than an invitation.
fn check_principal(p: &str) -> Result<(), String> {
    if p.starts_with(crate::invites::PREFIX) {
        return Err(format!("{p:?} names an invitation, not a caller"));
    }
    let ok_char = |c: char| c.is_ascii_alphanumeric() || "_-/.@~:".contains(c);
    let starts = p.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if starts && p.chars().all(ok_char) && !p.ends_with(':') && !p.contains("::") {
        Ok(())
    } else {
        Err(format!("{p:?} is not a principal Taggart can name"))
    }
}

/// The verified claims of an HS256 token.
pub fn verify(token: &str, secret: &str, issuer: Option<&str>, audience: Option<&str>, now: i64) -> Result<Value, String> {
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err("the token is not a JWT".into());
    };
    let header: Value = decode(h).ok_or("the token's header is not JSON")?;
    if header.get("alg").and_then(Value::as_str) != Some("HS256") {
        return Err("the token is not HS256".into());
    }
    let signature = URL_SAFE_NO_PAD.decode(s).map_err(|_| "the token's signature is not base64url")?;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(format!("{h}.{p}").as_bytes());
    mac.verify_slice(&signature).map_err(|_| "the token's signature does not verify")?;
    let claims: Value = decode(p).ok_or("the token's payload is not JSON")?;
    let int = |k: &str| claims.get(k).map(|v| v.as_i64());
    match int("exp") {
        Some(Some(exp)) if exp > now - TOLERANCE => {}
        Some(Some(_)) => return Err("the token has expired".into()),
        _ => return Err("the token has no exp".into()),
    }
    for k in ["nbf", "iat"] {
        match int(k) {
            None => {}
            Some(Some(t)) if t <= now + TOLERANCE => {}
            _ => return Err(format!("the token's {k} is in the future")),
        }
    }
    check_claims(&claims, issuer, audience)?;
    Ok(claims)
}

/// Whether verified claims are from `issuer` and for `audience`, each when given.
fn check_claims(claims: &Value, issuer: Option<&str>, audience: Option<&str>) -> Result<(), String> {
    if let Some(iss) = issuer {
        if claims.get("iss").and_then(Value::as_str) != Some(iss) {
            return Err("the token's issuer is not the platform's".into());
        }
    }
    if let Some(aud) = audience {
        let ok = match claims.get("aud") {
            Some(Value::String(a)) => a == aud,
            Some(Value::Array(a)) => a.iter().any(|v| v.as_str() == Some(aud)),
            _ => false,
        };
        if !ok {
            return Err("the token is not for this audience".into());
        }
    }
    Ok(())
}

fn decode(part: &str) -> Option<Value> {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).ok()?).ok()
}

/// A token's `exp`, read without verifying it: for one verified already.
pub fn expiry(token: &str) -> Option<i64> {
    decode(token.split('.').nth(1)?)?.get("exp")?.as_i64()
}

/// An HS256 token with `claims`, for tests and local tools.
pub fn sign(claims: &Value, secret: &str) -> String {
    let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let p = URL_SAFE_NO_PAD.encode(claims.to_string());
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(format!("{h}.{p}").as_bytes());
    format!("{h}.{p}.{}", URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000;

    fn jwt() -> Auth {
        Auth::Jwt { secret: "s3cret".into(), issuer: Some("platform".into()), audience: Some("ai-platform".into()) }
    }

    fn token(extra: Value) -> String {
        let mut c = json!({ "userPrincipal": "Ann@RFSmart.com", "oid": "3f2a5c1e-8b7d-4c1a-9e2f-0a1b2c3d4e5f", "platform": "entra", "exp": NOW + 60, "iss": "platform", "aud": ["ai-platform"], "roles": ["PlatformAdministrator"] });
        for (k, v) in extra.as_object().unwrap() {
            if v.is_null() {
                c.as_object_mut().unwrap().remove(k);
            } else {
                c[k] = v.clone();
            }
        }
        format!("Bearer {}", sign(&c, "s3cret"))
    }

    fn who(t: &str) -> Result<Identity, String> {
        identify(&jwt(), None, Some(t), DevHeaders::default(), None, NOW)
    }

    fn dev(principal: Option<&str>, roles: Option<&str>) -> Result<Identity, String> {
        identify(&Auth::Dev, None, None, DevHeaders { principal, roles, ..Default::default() }, None, NOW)
    }

    #[test]
    fn a_token_from_an_api_key_names_the_key() {
        let id = who(&token(json!({ "apiKey": "sk-1a2b" }))).unwrap();
        assert_eq!(id.api_key.as_deref(), Some("sk-1a2b"));
        assert_eq!(who(&token(json!({}))).unwrap().api_key, None);
        assert_ne!(id.caller(), who(&token(json!({}))).unwrap().caller(), "another key is another caller");
    }

    #[test]
    fn on_behalf_tokens_only_from_trusted_services_to_this_hub() {
        let ob = OnBehalf { audience: "_svc:taggart-hub".into(), from: vec!["_svc:inference-server".into()] };
        let obo = |extra: Value| {
            let base = json!({ "platform": "internal", "from": "_svc:inference-server", "to": "_svc:taggart-hub", "iss": "_svc:inference-server", "aud": "_svc:taggart-hub" });
            let mut c = base.as_object().unwrap().clone();
            for (k, v) in extra.as_object().unwrap() {
                c.insert(k.clone(), v.clone());
            }
            identify(&jwt(), None, Some(&token(Value::Object(c))), DevHeaders::default(), Some(&ob), NOW)
        };
        let id = obo(json!({})).unwrap();
        assert_eq!(id.principal, "person:3f2a5c1e-8b7d-4c1a-9e2f-0a1b2c3d4e5f");
        assert_eq!(id.via.as_deref(), Some("_svc:inference-server"));
        assert!(obo(json!({ "from": "_svc:mallory" })).unwrap_err().contains("_svc:mallory"));
        assert!(obo(json!({ "aud": "_svc:mcp-gateway" })).unwrap_err().contains("addressed"));
        assert!(obo(json!({ "from": null })).unwrap_err().contains("from"));
        let t = token(json!({ "platform": "internal", "from": "_svc:inference-server", "aud": "_svc:taggart-hub" }));
        assert!(identify(&jwt(), None, Some(&t), DevHeaders::default(), None, NOW).unwrap_err().contains("service tokens"), "not where they are not taken");
        assert!(identify(&jwt(), None, Some(&token(json!({}))), DevHeaders::default(), Some(&ob), NOW).unwrap().via.is_none());
    }

    #[test]
    fn a_platform_token_names_a_person_by_oid() {
        let id = who(&token(json!({}))).unwrap();
        assert_eq!(id.principal, "person:3f2a5c1e-8b7d-4c1a-9e2f-0a1b2c3d4e5f");
        assert_eq!(id.email.as_deref(), Some("ann@rfsmart.com"));
        assert!(id.platform_admin());
    }

    #[test]
    fn a_token_without_an_oid_is_refused() {
        assert!(who(&token(json!({ "oid": null }))).unwrap_err().contains("no oid"));
        assert!(who(&token(json!({ "oid": "" }))).unwrap_err().contains("no oid"));
        assert!(who(&token(json!({ "oid": "a b" }))).unwrap_err().contains("principal"));
    }

    #[test]
    fn bad_tokens_are_refused() {
        assert!(who(&token(json!({ "exp": NOW - 11 }))).unwrap_err().contains("expired"));
        assert!(who(&token(json!({ "exp": NOW - 5 }))).is_ok(), "within the tolerance");
        assert!(who(&token(json!({ "exp": null }))).unwrap_err().contains("no exp"));
        assert!(who(&token(json!({ "nbf": NOW + 60 }))).unwrap_err().contains("nbf"));
        assert!(who(&token(json!({ "iss": "elsewhere" }))).unwrap_err().contains("issuer"));
        assert!(who(&token(json!({ "aud": "other" }))).unwrap_err().contains("audience"));
        assert!(who(&token(json!({ "platform": "internal" }))).unwrap_err().contains("service tokens"));
        let forged = format!("Bearer {}", sign(&json!({ "userPrincipal": "x", "oid": "x", "exp": NOW + 60 }), "guess"));
        assert!(who(&forged).unwrap_err().contains("signature"));
        let none = format!("Bearer {}.{}.", URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#), URL_SAFE_NO_PAD.encode(b"{}"));
        assert!(who(&none).unwrap_err().contains("HS256"));
        let dev_only = DevHeaders { principal: Some("person:x"), ..Default::default() };
        assert!(identify(&jwt(), None, None, dev_only, None, NOW).is_err(), "the dev header is ignored with tokens");
    }

    fn hub() -> HubTokens {
        HubTokens::new("s3cret", None, "https://taggart.example.com/")
    }

    fn ann() -> Identity {
        who(&token(json!({ "apiKey": "sk-1a2b" }))).unwrap()
    }

    #[test]
    fn the_hubs_own_tokens_name_the_same_caller() {
        let t = hub().mint(&ann(), "fam-1", NOW, 3600);
        let id = identify(&jwt(), Some(&hub()), Some(&format!("Bearer {t}")), DevHeaders::default(), None, NOW).unwrap();
        assert_eq!(id, ann());
        assert_eq!(id.caller(), ann().caller());
        let claims = hub().verify(&t, NOW).unwrap();
        assert_eq!((claims["iss"].as_str(), claims["aud"].as_str()), (Some("https://taggart.example.com"), Some("https://taggart.example.com/mcp")));
        assert_eq!(claims["sid"], "fam-1");
        assert!(identify(&jwt(), Some(&hub()), Some(&format!("Bearer {t}")), DevHeaders::default(), None, NOW + 3611).unwrap_err().contains("expired"));
    }

    #[test]
    fn hub_tokens_are_checked_as_hub_tokens_only() {
        let base = || json!({ "iss": "https://taggart.example.com", "aud": "https://taggart.example.com/mcp", "oid": "ann", "exp": NOW + 60 });
        let own = |claims: Value, key: &str| identify(&jwt(), Some(&hub()), Some(&format!("Bearer {}", sign(&claims, key))), DevHeaders::default(), None, NOW);
        let key = hub().key.clone();
        assert!(own(base(), &key).is_ok());
        assert!(own(base(), "s3cret").unwrap_err().contains("signature"), "not with the platform secret itself");
        let mut c = base();
        c["aud"] = json!("ai-platform");
        assert!(own(c, &key).unwrap_err().contains("audience"));
        let mut c = base();
        c["iss"] = json!("platform");
        c["aud"] = json!(["ai-platform"]);
        assert!(own(c, &key).unwrap_err().contains("signature"), "a platform token signed with the hub key is not the platform's");
        // The platform checks the raw secret and its audience: a hub token is no platform token.
        let t = hub().mint(&ann(), "fam-1", NOW, 3600);
        assert!(who(&format!("Bearer {t}")).is_err());
        // Its own key, when given, is used instead of the derived one.
        let other = HubTokens::new("s3cret", Some("own-key"), "https://taggart.example.com");
        assert_ne!(other.key, key);
        assert!(other.verify(&hub().mint(&ann(), "f", NOW, 60), NOW).is_err());
    }

    #[test]
    fn platform_and_on_behalf_tokens_still_work_beside_hub_tokens() {
        let id = identify(&jwt(), Some(&hub()), Some(&token(json!({}))), DevHeaders::default(), None, NOW).unwrap();
        assert!(id.platform_admin());
        let ob = OnBehalf { audience: "_svc:taggart-hub".into(), from: vec!["_svc:inference-server".into()] };
        let t = token(json!({ "platform": "internal", "from": "_svc:inference-server", "iss": "_svc:inference-server", "aud": "_svc:taggart-hub" }));
        let id = identify(&jwt(), Some(&hub()), Some(&t), DevHeaders::default(), Some(&ob), NOW).unwrap();
        assert_eq!(id.via.as_deref(), Some("_svc:inference-server"));
    }

    #[test]
    fn platform_roles_lapse_after_the_admin_age() {
        let roles = vec![PLATFORM_ADMIN.to_string()];
        assert_eq!(roles_at(&roles, 1_000, 1_000 + 3600, 12 * 3600), roles);
        assert_eq!(roles_at(&roles, 1_000, 1_000 + 12 * 3600, 12 * 3600), roles);
        assert!(roles_at(&roles, 1_000, 1_001 + 12 * 3600, 12 * 3600).is_empty());
    }

    #[test]
    fn dev_mode_takes_the_header() {
        let id = dev(Some("ann"), Some("PlatformAdministrator")).unwrap();
        assert_eq!(id.principal, "person:ann");
        assert!(id.platform_admin());
        assert_eq!(dev(Some("agent:bot"), None).unwrap().principal, "agent:bot");
        assert!(dev(None, None).is_err());
        assert!(dev(Some("email:ann@example.com"), None).unwrap_err().contains("invitation"));
        let id = identify(&Auth::Dev, None, None, DevHeaders { principal: Some("ann"), email: Some(" Ann@Example.com "), api_key: Some("k1"), ..Default::default() }, None, NOW).unwrap();
        assert_eq!(id.email.as_deref(), Some("ann@example.com"));
        assert_eq!(id.api_key.as_deref(), Some("k1"));
    }
}
