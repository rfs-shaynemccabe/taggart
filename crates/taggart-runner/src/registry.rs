//! An npm-style package registry: `GET {base}/{name}` returns metadata whose
//! `versions[v].dist.tarball` names a gzipped tarball with the package under
//! `package/`.
//!
//! The base may be `https://…` (or `http://…`), or `file:///dir`, which reads
//! `{dir}/{name}.json` and the tarball path it names, relative to `dir`, so
//! tests and development need no network.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Where packages come from when nothing else says: the environment's
/// `TAGGART_REGISTRY`, or the workspace registry lawbuild publishes.
pub const DEFAULT: &str = "file://target/registry";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registry {
    pub base: String,
    token: Token,
}

/// The bearer token sent with a registry's HTTP requests.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    source: TokenSource,
    /// The hosts it is sent to, by suffix; every host when empty.
    hosts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TokenSource {
    None,
    Value(String),
    /// Read on every request, so whoever writes it can refresh it under a
    /// long-running daemon.
    File(PathBuf),
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl Token {
    fn from_env() -> Token {
        let source = match (env("TAGGART_REGISTRY_TOKEN_FILE"), env("TAGGART_REGISTRY_TOKEN")) {
            (Some(file), _) => TokenSource::File(PathBuf::from(file)),
            (None, Some(token)) => TokenSource::Value(token),
            (None, None) => TokenSource::None,
        };
        let hosts = env("TAGGART_REGISTRY_TOKEN_HOSTS")
            .map(|h| h.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        Token { source, hosts }
    }

    /// The token to send to `url`, if any.
    fn for_url(&self, url: &str) -> Result<Option<String>, String> {
        if !self.hosts.is_empty() {
            let host = host(url);
            if !self.hosts.iter().any(|h| host == *h || host.ends_with(&format!(".{h}"))) {
                return Ok(None);
            }
        }
        match &self.source {
            TokenSource::None => Ok(None),
            TokenSource::Value(t) => Ok(Some(t.clone())),
            TokenSource::File(path) => {
                let text = std::fs::read_to_string(path).map_err(|e| format!("the registry token at {}: {e}", path.display()))?;
                Ok(Some(text.trim().to_string()).filter(|t| !t.is_empty()))
            }
        }
    }
}

/// The lowercased host of an `http(s)://` URL, without userinfo or port.
fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    authority.split(':').next().unwrap_or("").to_ascii_lowercase()
}

enum Base<'a> {
    Dir(PathBuf),
    Http(&'a str),
}

impl Registry {
    /// A registry at `base`, with a bearer token from
    /// `TAGGART_REGISTRY_TOKEN_FILE` (read on each request) or
    /// `TAGGART_REGISTRY_TOKEN`, sent only to the hosts
    /// `TAGGART_REGISTRY_TOKEN_HOSTS` lists (comma-separated, matching
    /// subdomains too) when it is set.
    pub fn new(base: impl Into<String>) -> Registry {
        let base = base.into().trim_end_matches('/').to_string();
        Registry { base, token: Token::from_env() }
    }

    /// `TAGGART_REGISTRY`, else [`DEFAULT`].
    pub fn from_env() -> Registry {
        Registry::new(std::env::var("TAGGART_REGISTRY").unwrap_or_else(|_| DEFAULT.to_string()))
    }

    /// A `file://` registry over a directory.
    pub fn dir(dir: &Path) -> Registry {
        Registry::new(format!("file://{}", dir.display()))
    }

    fn base(&self) -> Base<'_> {
        match self.base.strip_prefix("file://") {
            Some(p) => Base::Dir(PathBuf::from(p)),
            None => Base::Http(&self.base),
        }
    }

    fn http(&self, url: &str) -> Result<Vec<u8>, String> {
        let mut req = ureq::get(url);
        if let Some(t) = self.token.for_url(url)? {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        let resp = req.call().map_err(|e| format!("GET {url}: {e}"))?;
        resp.into_body().with_config().limit(512 << 20).read_to_vec().map_err(|e| format!("GET {url}: {e}"))
    }

    /// The package's metadata document.
    pub fn metadata(&self, name: &str) -> Result<Value, String> {
        let bytes = match self.base() {
            Base::Dir(dir) => {
                let path = dir.join(format!("{name}.json"));
                std::fs::read(&path).map_err(|e| format!("{name} is not in the registry at {}: {e}", self.base))?
            }
            Base::Http(base) => self.http(&format!("{base}/{}", name.replace('/', "%2f")))?,
        };
        serde_json::from_slice(&bytes).map_err(|e| format!("the registry's metadata for {name} is not JSON: {e}"))
    }

    /// The versions the registry has for a package.
    pub fn versions(&self, name: &str) -> Result<Vec<String>, String> {
        let meta = self.metadata(name)?;
        let versions = meta.get("versions").and_then(Value::as_object).ok_or_else(|| format!("{name} lists no versions"))?;
        Ok(versions.keys().cloned().collect())
    }

    /// The package's tarball at an exact version.
    pub fn tarball(&self, name: &str, version: &str) -> Result<Vec<u8>, String> {
        let meta = self.metadata(name)?;
        let url = meta
            .pointer(&format!("/versions/{}/dist/tarball", version.replace('~', "~0").replace('/', "~1")))
            .and_then(Value::as_str)
            .ok_or_else(|| format!("the registry has no {name}@{version}"))?;
        match self.base() {
            Base::Dir(dir) => {
                let path = url.strip_prefix("file://").map(PathBuf::from).unwrap_or_else(|| dir.join(url));
                std::fs::read(&path).map_err(|e| format!("{name}@{version}: {}: {e}", path.display()))
            }
            Base::Http(base) if !url.contains("://") => self.http(&format!("{base}/{}", url.trim_start_matches('/'))),
            Base::Http(_) => self.http(url),
        }
    }

    /// Fetches and unpacks a package into `into`.
    pub fn fetch(&self, name: &str, version: &str, into: &Path) -> Result<(), String> {
        let bytes = self.tarball(name, version)?;
        crate::pack::unpack_tarball(&bytes, into).map_err(|e| format!("unpacking {name}@{version}: {e}"))
    }
}

/// Writes a package into a `file://` registry directory: its metadata,
/// merged with the versions already there, and its tarball.
pub fn publish(registry: &Path, name: &str, version: &str, artifact: &Path) -> std::io::Result<()> {
    publish_all(registry, name, &[(version, artifact)])
}

/// Writes several versions of a package, with one metadata write, so a
/// reader never sees some of them without the others.
pub fn publish_all(registry: &Path, name: &str, versions: &[(&str, &Path)]) -> std::io::Result<()> {
    let meta_path = registry.join(format!("{name}.json"));
    let mut meta: Value = std::fs::read(&meta_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| serde_json::json!({ "name": name, "versions": {} }));
    for (version, artifact) in versions {
        let tarball = crate::pack::tarball(artifact)?;
        let rel = format!("{name}-{version}.tgz");
        let path = registry.join(&rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::write_atomic(&path, &tarball)?;
        meta["versions"][*version] = serde_json::json!({ "dist": { "tarball": rel } });
    }
    let text = serde_json::to_string_pretty(&meta).map_err(std::io::Error::other)?;
    crate::write_atomic(&meta_path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch;

    #[test]
    fn hosts_are_lowercased_without_userinfo_or_port() {
        assert_eq!(host("https://Repo-1.d.codeartifact.us-east-1.amazonaws.com/npm/r/"), "repo-1.d.codeartifact.us-east-1.amazonaws.com");
        assert_eq!(host("http://u:p@example.com:8080/x?y"), "example.com");
        assert_eq!(host("https://example.com"), "example.com");
    }

    #[test]
    fn a_token_file_is_read_on_every_request() {
        let dir = scratch("registry-token");
        let path = dir.join("token");
        let token = Token { source: TokenSource::File(path.clone()), hosts: Vec::new() };
        assert!(token.for_url("https://r.example/p").unwrap_err().contains("registry token"));
        std::fs::write(&path, "one\n").unwrap();
        assert_eq!(token.for_url("https://r.example/p").unwrap().as_deref(), Some("one"));
        std::fs::write(&path, "two").unwrap();
        assert_eq!(token.for_url("https://r.example/p").unwrap().as_deref(), Some("two"));
    }

    #[test]
    fn a_token_goes_only_to_the_hosts_named() {
        let token = Token { source: TokenSource::Value("t".into()), hosts: vec!["codeartifact.example".into()] };
        assert_eq!(token.for_url("https://d-1.d.codeartifact.example/npm/r").unwrap().as_deref(), Some("t"));
        assert_eq!(token.for_url("https://codeartifact.example/x").unwrap().as_deref(), Some("t"));
        assert_eq!(token.for_url("https://evil.example/x").unwrap(), None);
        assert_eq!(token.for_url("https://notcodeartifact.example/x").unwrap(), None);
        let anywhere = Token { source: TokenSource::Value("t".into()), hosts: Vec::new() };
        assert_eq!(anywhere.for_url("https://evil.example/x").unwrap().as_deref(), Some("t"));
    }
}
