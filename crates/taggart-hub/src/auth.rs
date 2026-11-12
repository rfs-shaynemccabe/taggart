//! Who is calling: a platform JWT's user, or in dev mode the
//! `X-Taggart-Dev-Principal` header.
//!
//! Tokens are checked as `rfsmart-oauth-consumer` checks them: HS256 only,
//! pinned to the shared secret; `exp` required, `nbf` and `iat` not in the
//! future, `iss` and `aud` when configured, each with 10 s of tolerance.
//! Service tokens (`platform: "internal"`) name no user and are refused.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;

use crate::config::Auth;

pub const DEV_PRINCIPAL_HEADER: &str = "x-taggart-dev-principal";
pub const DEV_ROLES_HEADER: &str = "x-taggart-dev-roles";

/// The platform role that may do anything in any store.
pub const PLATFORM_ADMIN: &str = "PlatformAdministrator";

const TOLERANCE: i64 = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// `person:<userPrincipal>`.
    pub principal: String,
    pub roles: Vec<String>,
}

impl Identity {
    pub fn platform_admin(&self) -> bool {
        self.roles.iter().any(|r| r == PLATFORM_ADMIN)
    }
}

/// The caller, from the request's `Authorization` and dev headers.
pub fn identify(auth: &Auth, authorization: Option<&str>, dev_principal: Option<&str>, dev_roles: Option<&str>, now: i64) -> Result<Identity, String> {
    match auth {
        Auth::Dev => {
            let p = dev_principal.ok_or("no X-Taggart-Dev-Principal header")?.trim();
            let principal = if p.contains(':') { p.to_string() } else { format!("person:{p}") };
            check_principal(&principal)?;
            let roles = dev_roles.map(|r| r.split(',').map(str::trim).filter(|r| !r.is_empty()).map(String::from).collect()).unwrap_or_default();
            Ok(Identity { principal, roles })
        }
        Auth::Jwt { secret, issuer, audience } => {
            let header = authorization.ok_or("no Authorization header")?;
            let token = header.strip_prefix("Bearer ").ok_or("the Authorization header is not a Bearer token")?.trim();
            let claims = verify(token, secret, issuer.as_deref(), audience.as_deref(), now)?;
            if claims.get("platform").and_then(Value::as_str) == Some("internal") {
                return Err("service tokens name no user; the hub takes a user's token".into());
            }
            let user = claims.get("userPrincipal").and_then(Value::as_str).filter(|u| !u.is_empty()).ok_or("the token has no userPrincipal")?;
            let principal = format!("person:{user}");
            check_principal(&principal)?;
            let roles = match claims.get("roles") {
                Some(Value::Array(rs)) => rs.iter().filter_map(Value::as_str).map(String::from).collect(),
                Some(Value::String(r)) => vec![r.clone()],
                _ => Vec::new(),
            };
            Ok(Identity { principal, roles })
        }
    }
}

/// Whether a principal is a node name Taggart reads back as written.
fn check_principal(p: &str) -> Result<(), String> {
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
        let mut c = json!({ "userPrincipal": "ann@rfsmart.com", "platform": "netsuite", "exp": NOW + 60, "iss": "platform", "aud": ["ai-platform"], "roles": ["PlatformAdministrator"] });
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
        identify(&jwt(), Some(t), None, None, NOW)
    }

    #[test]
    fn a_platform_token_names_a_person() {
        let id = who(&token(json!({}))).unwrap();
        assert_eq!(id.principal, "person:ann@rfsmart.com");
        assert!(id.platform_admin());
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
        assert!(who(&token(json!({ "userPrincipal": "a b" }))).unwrap_err().contains("principal"));
        let forged = format!("Bearer {}", sign(&json!({ "userPrincipal": "x", "exp": NOW + 60 }), "guess"));
        assert!(who(&forged).unwrap_err().contains("signature"));
        let none = format!("Bearer {}.{}.", URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#), URL_SAFE_NO_PAD.encode(b"{}"));
        assert!(who(&none).unwrap_err().contains("HS256"));
        assert!(identify(&jwt(), None, Some("person:x"), None, NOW).is_err(), "the dev header is ignored with tokens");
    }

    #[test]
    fn dev_mode_takes_the_header() {
        let id = identify(&Auth::Dev, None, Some("ann"), Some("PlatformAdministrator"), NOW).unwrap();
        assert_eq!(id.principal, "person:ann");
        assert!(id.platform_admin());
        assert_eq!(identify(&Auth::Dev, None, Some("agent:bot"), None, NOW).unwrap().principal, "agent:bot");
        assert!(identify(&Auth::Dev, None, None, None, NOW).is_err());
    }
}
