//! Who is calling: a platform JWT's user, or in dev mode the
//! `X-Taggart-Dev-Principal` header.
//!
//! Tokens are checked as `rfsmart-oauth-consumer` checks them: HS256 only,
//! pinned to the shared secret; `exp` required, `nbf` and `iat` not in the
//! future, `iss` and `aud` when configured, each with 10 s of tolerance.
//! Service tokens (`platform: "internal"`) name no user and are refused.
//!
//! A person is `person:<oid>`, the Entra object id, which never changes;
//! `userPrincipal`, an email that can, is kept only to claim invitations
//! made to it. A token without `oid` (a NetSuite login, or an API key made
//! before tokens carried it) is refused.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;

use crate::config::Auth;

pub const DEV_PRINCIPAL_HEADER: &str = "x-taggart-dev-principal";
pub const DEV_ROLES_HEADER: &str = "x-taggart-dev-roles";
pub const DEV_EMAIL_HEADER: &str = "x-taggart-dev-email";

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
}

impl Identity {
    pub fn platform_admin(&self) -> bool {
        self.roles.iter().any(|r| r == PLATFORM_ADMIN)
    }
}

/// The caller, from the request's `Authorization` and dev headers.
pub fn identify(auth: &Auth, authorization: Option<&str>, dev: DevHeaders<'_>, now: i64) -> Result<Identity, String> {
    match auth {
        Auth::Dev => {
            let p = dev.principal.ok_or("no X-Taggart-Dev-Principal header")?.trim();
            let principal = if p.contains(':') { p.to_string() } else { format!("person:{p}") };
            check_principal(&principal)?;
            let roles = dev.roles.map(|r| r.split(',').map(str::trim).filter(|r| !r.is_empty()).map(String::from).collect()).unwrap_or_default();
            Ok(Identity { principal, roles, email: dev.email.map(normal_email) })
        }
        Auth::JwtSecretIn { .. } => Err("the hub has not read its JWT secret".into()),
        Auth::Jwt { secret, issuer, audience } => {
            let header = authorization.ok_or("no Authorization header")?;
            let token = header.strip_prefix("Bearer ").ok_or("the Authorization header is not a Bearer token")?.trim();
            let claims = verify(token, secret, issuer.as_deref(), audience.as_deref(), now)?;
            if claims.get("platform").and_then(Value::as_str) == Some("internal") {
                return Err("service tokens name no user; the hub takes a user's token".into());
            }
            let oid = claims
                .get("oid")
                .and_then(Value::as_str)
                .filter(|o| !o.is_empty())
                .ok_or("the token has no oid (Entra object id): sign in with Entra again, or re-create an API key made before tokens carried it")?;
            let principal = format!("person:{oid}");
            check_principal(&principal)?;
            let email = claims.get("userPrincipal").and_then(Value::as_str).filter(|u| !u.is_empty()).map(normal_email);
            let roles = match claims.get("roles") {
                Some(Value::Array(rs)) => rs.iter().filter_map(Value::as_str).map(String::from).collect(),
                Some(Value::String(r)) => vec![r.clone()],
                _ => Vec::new(),
            };
            Ok(Identity { principal, roles, email })
        }
    }
}

/// The dev-mode headers that stand in for a token.
#[derive(Clone, Copy, Debug, Default)]
pub struct DevHeaders<'a> {
    pub principal: Option<&'a str>,
    pub roles: Option<&'a str>,
    pub email: Option<&'a str>,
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
    Ok(claims)
}

fn decode(part: &str) -> Option<Value> {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).ok()?).ok()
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
        identify(&jwt(), Some(t), DevHeaders::default(), NOW)
    }

    fn dev(principal: Option<&str>, roles: Option<&str>) -> Result<Identity, String> {
        identify(&Auth::Dev, None, DevHeaders { principal, roles, email: None }, NOW)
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
        assert!(identify(&jwt(), None, dev_only, NOW).is_err(), "the dev header is ignored with tokens");
    }

    #[test]
    fn dev_mode_takes_the_header() {
        let id = dev(Some("ann"), Some("PlatformAdministrator")).unwrap();
        assert_eq!(id.principal, "person:ann");
        assert!(id.platform_admin());
        assert_eq!(dev(Some("agent:bot"), None).unwrap().principal, "agent:bot");
        assert!(dev(None, None).is_err());
        assert!(dev(Some("email:ann@example.com"), None).unwrap_err().contains("invitation"));
        let id = identify(&Auth::Dev, None, DevHeaders { principal: Some("ann"), roles: None, email: Some(" Ann@Example.com ") }, NOW).unwrap();
        assert_eq!(id.email.as_deref(), Some("ann@example.com"));
    }
}
