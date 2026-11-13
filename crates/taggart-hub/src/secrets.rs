//! The platform's JWT secret, from the Secrets Manager secret every
//! platform service reads (`ASM_PATH`): `{ "OAuth": { "JWTSecret": ... } }`.
//! The hub takes that one value; the secret's other entries never reach
//! its environment.

/// `OAuth.JWTSecret` in a secret's JSON.
pub fn jwt_secret_in(doc: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(doc).map_err(|e| format!("the secret is not JSON: {e}"))?;
    v.pointer("/OAuth/JWTSecret").and_then(|s| s.as_str()).filter(|s| !s.is_empty()).map(String::from).ok_or_else(|| "the secret has no OAuth.JWTSecret".into())
}

/// The JWT secret in the Secrets Manager secret `path`.
pub fn jwt_secret(path: &str, runtime: &tokio::runtime::Handle) -> Result<String, String> {
    #[cfg(feature = "aws")]
    {
        let doc = runtime.block_on(async {
            let config = aws_config::load_from_env().await;
            aws_sdk_secretsmanager::Client::new(&config)
                .get_secret_value()
                .secret_id(path)
                .send()
                .await
                .map_err(|e| format!("reading {path}: {}", aws_sdk_secretsmanager::error::DisplayErrorContext(e)))?
                .secret_string
                .ok_or_else(|| format!("{path} has no string value"))
        })?;
        jwt_secret_in(&doc).map_err(|e| format!("{path}: {e}"))
    }
    #[cfg(not(feature = "aws"))]
    {
        let _ = runtime;
        Err(format!("reading the JWT secret from {path} needs taggart-hub built with the `aws` feature; set JWT_SECRET instead"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_jwt_secret_is_taken_from_the_platform_secret() {
        assert_eq!(jwt_secret_in(r#"{"OAuth":{"JWTSecret":"s","StateEncryptionKey":"k"},"EntraClientSecret":"e"}"#).unwrap(), "s");
        assert!(jwt_secret_in(r#"{"OAuth":{}}"#).unwrap_err().contains("JWTSecret"));
        assert!(jwt_secret_in(r#"{"OAuth":{"JWTSecret":""}}"#).is_err());
        assert!(jwt_secret_in("nope").unwrap_err().contains("JSON"));
    }
}
