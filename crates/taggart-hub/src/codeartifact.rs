//! A CodeArtifact authorization token for the stores' law registries,
//! kept fresh in a file every `taggartd` the hub starts reads on each
//! request (`TAGGART_REGISTRY_TOKEN_FILE`), and sent only to the
//! CodeArtifact domain's host (`TAGGART_REGISTRY_TOKEN_HOSTS`), so a
//! registry a dialect names elsewhere never sees it.

use std::path::{Path, PathBuf};

/// A CodeArtifact domain, from one of its repositories' endpoints:
/// `https://{domain}-{owner}.d.codeartifact.{region}.amazonaws.com/...`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Domain {
    pub domain: String,
    pub owner: String,
    pub region: String,
    pub host: String,
}

impl Domain {
    pub fn parse(url: &str) -> Option<Domain> {
        let rest = url.strip_prefix("https://")?;
        let host = rest.split('/').next()?.to_ascii_lowercase();
        let (name, region) = host.split_once(".d.codeartifact.")?;
        let region = region.strip_suffix(".amazonaws.com")?;
        let (domain, owner) = name.rsplit_once('-')?;
        if domain.is_empty() || owner.len() != 12 || !owner.bytes().all(|b| b.is_ascii_digit()) || region.is_empty() {
            return None;
        }
        Some(Domain { domain: domain.into(), owner: owner.into(), region: region.into(), host })
    }
}

/// Where the token is kept, under the hub's data directory.
pub fn token_file(data: &Path) -> PathBuf {
    data.join("registry-token")
}

/// Writes the token where a reader never sees half of it, readable only by
/// the hub's user.
pub fn write_token(path: &Path, token: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(token.as_bytes()).and_then(|_| f.sync_all()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Fetches a first token and keeps it fresh on `runtime`, as `role` when
/// there is one: a role in the domain's account, for a hub in another.
/// Without the `aws` feature there is nothing to fetch with;
/// `TAGGART_REGISTRY_TOKEN` still reaches the daemons from the hub's
/// environment.
pub fn start(domain: &Domain, role: Option<&str>, file: &Path, runtime: &tokio::runtime::Handle) -> Result<(), String> {
    #[cfg(feature = "aws")]
    return aws::start(domain.clone(), role.map(String::from), file.to_path_buf(), runtime);
    #[cfg(not(feature = "aws"))]
    {
        let _ = (role, file, runtime);
        Err(format!("refreshing a CodeArtifact token for {} needs taggart-hub built with the `aws` feature", domain.host))
    }
}

#[cfg(feature = "aws")]
mod aws {
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use aws_sdk_codeartifact::Client;

    use super::{write_token, Domain};

    /// The longest a token may live.
    const LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
    const RETRY: Duration = Duration::from_secs(60);

    /// A token lives `LIFETIME`, or, fetched as an assumed role, as long
    /// as that role's session (0), which it may not outlive.
    async fn fetch(client: &Client, domain: &Domain, assumed: bool) -> Result<(String, Option<SystemTime>), String> {
        let out = client
            .get_authorization_token()
            .domain(&domain.domain)
            .domain_owner(&domain.owner)
            .duration_seconds(if assumed { 0 } else { LIFETIME.as_secs() as i64 })
            .send()
            .await
            .map_err(|e| format!("codeartifact: {}", aws_sdk_codeartifact::error::DisplayErrorContext(e)))?;
        let token = out.authorization_token.ok_or("codeartifact answered without a token")?;
        let expires = out.expiration.and_then(|t| SystemTime::try_from(t).ok());
        Ok((token, expires))
    }

    /// Half of what is left of a token's life, so a refresh that fails has
    /// the other half to retry in.
    fn refresh_after(expires: Option<SystemTime>) -> Duration {
        let left = expires.and_then(|e| e.duration_since(SystemTime::now()).ok()).unwrap_or(LIFETIME);
        (left / 2).max(RETRY)
    }

    pub fn start(domain: Domain, role: Option<String>, file: PathBuf, runtime: &tokio::runtime::Handle) -> Result<(), String> {
        let region = aws_config::Region::new(domain.region.clone());
        let mut config = runtime.block_on(aws_config::from_env().region(region.clone()).load());
        let assumed = role.is_some();
        if let Some(role) = role {
            let provider = runtime.block_on(
                aws_config::sts::AssumeRoleProvider::builder(role).session_name("taggart-hub").region(region).configure(&config).build(),
            );
            config = config.into_builder().credentials_provider(aws_credential_types::provider::SharedCredentialsProvider::new(provider)).build();
        }
        let client = Client::new(&config);
        let first = runtime.block_on(fetch(&client, &domain, assumed)).and_then(|(token, expires)| write_token(&file, &token).map(|_| expires));
        let mut wait = match first {
            Ok(expires) => refresh_after(expires),
            Err(e) => {
                eprintln!("taggart-hub: no CodeArtifact token for {} yet: {e}", domain.host);
                RETRY
            }
        };
        runtime.spawn(async move {
            loop {
                tokio::time::sleep(wait).await;
                wait = match fetch(&client, &domain, assumed).await.and_then(|(token, expires)| write_token(&file, &token).map(|_| expires)) {
                    Ok(expires) => refresh_after(expires),
                    Err(e) => {
                        eprintln!("taggart-hub: refreshing the CodeArtifact token for {} failed: {e}", domain.host);
                        RETRY
                    }
                };
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_endpoint_names_its_domain() {
        let d = Domain::parse("https://rfsmart-internal-679500838013.d.codeartifact.us-east-1.amazonaws.com/npm/rfsmart-internal-repository/").unwrap();
        assert_eq!(d.domain, "rfsmart-internal");
        assert_eq!(d.owner, "679500838013");
        assert_eq!(d.region, "us-east-1");
        assert_eq!(d.host, "rfsmart-internal-679500838013.d.codeartifact.us-east-1.amazonaws.com");
    }

    #[test]
    fn other_urls_are_not_codeartifact() {
        for url in [
            "https://registry.npmjs.org/",
            "http://rfsmart-internal-679500838013.d.codeartifact.us-east-1.amazonaws.com/npm/r/",
            "https://rfsmart-internal-6795.d.codeartifact.us-east-1.amazonaws.com/npm/r/",
            "https://-679500838013.d.codeartifact.us-east-1.amazonaws.com/npm/r/",
            "file:///tmp/registry",
        ] {
            assert_eq!(Domain::parse(url), None, "{url}");
        }
    }

    #[test]
    fn the_token_file_is_private_and_replaced_whole() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = token_file(dir.path());
        write_token(&path, "one").unwrap();
        write_token(&path, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!path.with_extension("tmp").exists());
    }
}
