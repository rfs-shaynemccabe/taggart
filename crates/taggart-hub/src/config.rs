//! The hub's configuration, from flags and the environment; a flag wins.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const USAGE: &str = "usage: taggart-hub [--dev] [--listen ADDR] [--data DIR] [--registry URL] [--replica URL] [--archive URL]
                   [--litestream PATH] [--taggartd PATH|self] [--root DIR] [--law-registry URL] [--codeartifact URL]
                   [--prebuilt] [--embed]
       taggart-hub taggartd TAGGARTD_FLAGS...
  --dev           local mode: data, registry, replica and archive under ./target/hub, and the
                  X-Taggart-Dev-Principal header instead of a token
  --listen        where to serve HTTP (TAGGART_HUB_LISTEN; default 0.0.0.0:3000, 127.0.0.1:3000 with --dev)
  --data          where the stores' files live (TAGGART_HUB_DATA; default /data)
  --registry      file:PATH or dynamodb (TAGGART_HUB_REGISTRY; default file:DATA/registry.json)
  --replica       file://DIR or s3://BUCKET/PREFIX, where Litestream replicates each store (TAGGART_HUB_REPLICA)
  --archive       DIR or s3://BUCKET/PREFIX, where installed dialects are kept (TAGGART_HUB_ARCHIVE)
  --litestream    the litestream binary (LITESTREAM; default litestream on PATH)
  --taggartd      the taggartd binary, or `self` for this binary's taggartd command
                  (TAGGARTD; default taggartd beside this binary if there is one, else self)
  --root          what taggartd's file:// specifiers are relative to (TAGGART_HUB_ROOT; default .)
  --law-registry  taggartd's law registry (TAGGART_HUB_LAW_REGISTRY)
  --codeartifact  a CodeArtifact repository endpoint, whose domain's token the hub fetches and refreshes
                  for taggartd's registry requests to that host (TAGGART_HUB_CODEARTIFACT; default the
                  law registry, when that is CodeArtifact)
  --prebuilt      taggartd takes laws an earlier build left under target/ (TAGGART_HUB_PREBUILT)
  --embed         taggartd embeds with bge-small
Also: JWT_SECRET (or ASM_PATH, a Secrets Manager secret holding OAuth.JWTSecret), JWT_ISSUER, JWT_AUDIENCE,
TAGGART_HUB_AUTH_SERVER_URL (the Authentication-Server MCP clients sign in through; no sign-in without it),
TAGGART_HUB_OAUTH_TABLE (a DynamoDB table for that sign-in; default DATA/oauth.json),
TAGGART_HUB_TOKEN_SECRET (the key the hub signs its own access tokens with; default derived from the JWT secret),
TAGGART_HUB_ACCESS_TTL, TAGGART_HUB_REFRESH_IDLE, TAGGART_HUB_REFRESH_MAX, TAGGART_HUB_ADMIN_MAX_AGE (seconds: how long
an access token lives, a refresh token unused, a sign-in at most, and platform roles after the Entra sign-in;
default 1 hour, 30 days, 90 days, 12 hours), TAGGART_HUB_SESSION_IDLE (seconds an MCP session lives unused; default 12 hours),
TAGGART_HUB_SERVICE_IDENTITY (the audience of on-behalf tokens MCP takes, e.g. _svc:taggart-hub; none without it),
TAGGART_HUB_TRUSTED_SERVICES (comma-separated services whose on-behalf tokens MCP takes),
TAGGART_HUB_PUBLIC_URL, TAGGART_HUB_CODEARTIFACT_ROLE (a role to fetch the token as),
TAGGART_HUB_IDLE_STOP (seconds), TAGGART_HUB_MAX_RUNNING, TAGGART_DEFAULT_KERNELS (comma-separated
files), TAGGART_HUB_KERNELS_DIR, TAGGART_HUB_AUDIT (file), TAGGART_HUB_ADMINS (comma-separated principals),
TAGGART_HUB_PENDING_DOMAINS (comma-separated email domains members may be invited by before they sign in),
TAGGART_HUB_INGEST_BUCKET (s3://BUCKET[/PREFIX] or a directory, where ingest tarballs are uploaded; default DATA/ingest),
TAGGART_HUB_INGEST_QUEUE_URL (the SQS FIFO queue ingest messages go to; kept in memory without it),
TAGGART_HUB_INGEST_PARALLELISM (extractions ingest runs at once; default 2),
TAGGART_HUB_INGEST_SERVICE (the service whose on-behalf tokens drive ingest; default _svc:taggart-ingest).";

/// The principal the hub writes as, and every store's genesis owner.
pub const HUB_PRINCIPAL: &str = "app:taggart-hub";

/// The service that drives ingest, by default.
pub const INGEST_SERVICE: &str = "_svc:taggart-ingest";

const ACCESS_TTL: u64 = 3600;
const REFRESH_IDLE: u64 = 30 * 24 * 3600;
const REFRESH_MAX: u64 = 90 * 24 * 3600;
const ADMIN_MAX_AGE: u64 = 12 * 3600;
const SESSION_IDLE: u64 = 12 * 3600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taggartd {
    Path(PathBuf),
    /// A `taggart-hub` binary's `taggartd` command.
    Hub(PathBuf),
}

fn this_hub() -> Result<Taggartd, String> {
    std::env::current_exe().map(Taggartd::Hub).map_err(|e| format!("finding taggart-hub: {e}"))
}

#[derive(Clone, Debug)]
pub enum Auth {
    /// The `X-Taggart-Dev-Principal` header names the caller.
    Dev,
    /// A platform JWT, HS256 with this secret.
    Jwt { secret: String, issuer: Option<String>, audience: Option<String> },
    /// A platform JWT whose secret is `OAuth.JWTSecret` in this Secrets
    /// Manager secret; `Hub::open` reads it and makes this `Jwt`.
    JwtSecretIn { asm_path: String, issuer: Option<String>, audience: Option<String> },
}

#[derive(Clone, Debug)]
pub struct Config {
    pub dev: bool,
    pub listen: SocketAddr,
    pub data: PathBuf,
    pub registry: String,
    pub replica: String,
    pub archive: String,
    pub auth: Auth,
    /// The URL clients reach the hub at, for discovery.
    pub public_url: String,
    /// The Authentication-Server whose Entra login the hub's own sign-in
    /// for MCP clients sends people through; that sign-in is off without it.
    pub auth_server_url: Option<String>,
    /// The DynamoDB table the sign-in keeps clients, logins and codes in;
    /// `DATA/oauth.json` when `None`.
    pub oauth_table: Option<String>,
    /// The key the hub signs its own access tokens with; derived from the
    /// platform JWT secret when `None`.
    pub token_secret: Option<String>,
    /// How long a hub access token lives.
    pub access_ttl: Duration,
    /// How long a refresh token lives unused.
    pub refresh_idle: Duration,
    /// How long a sign-in's refresh tokens go on being renewed, at most.
    pub refresh_max: Duration,
    /// How long after the Entra sign-in a hub token carries its platform roles.
    pub admin_max_age: Duration,
    /// The on-behalf tokens MCP takes; none when `None`.
    pub on_behalf: Option<crate::auth::OnBehalf>,
    pub litestream: PathBuf,
    pub taggartd: Taggartd,
    pub root: PathBuf,
    pub law_registry: Option<String>,
    /// The CodeArtifact domain whose token the daemons send to its host.
    pub codeartifact: Option<crate::codeartifact::Domain>,
    /// A role, in the domain's account, the hub fetches that token as.
    pub codeartifact_role: Option<String>,
    pub prebuilt: bool,
    pub embed: bool,
    /// How long a store with no use runs before it is stopped.
    pub idle_stop: Duration,
    /// How many stores run at once.
    pub max_running: usize,
    /// How long an MCP session lives with no request.
    pub session_idle: Duration,
    /// Where `kernels` in a store's creation are looked up by name.
    pub kernels_dir: Option<PathBuf>,
    /// The kernel files every new store gets.
    pub default_kernels: Vec<PathBuf>,
    /// Where audit lines go; stdout when `None`.
    pub audit: Option<PathBuf>,
    /// Principals that are platform administrators besides those whose
    /// token's roles say so.
    pub admins: Vec<String>,
    /// The email domains members may be invited by before they sign in.
    pub pending_domains: Vec<String>,
    /// How long to wait for a store's daemon to answer after starting it.
    pub start_timeout: Duration,
    /// Where ingest tarballs are uploaded: `s3://BUCKET/PREFIX` or a directory.
    pub ingest_bucket: String,
    /// The SQS queue ingest messages go to; in memory when `None`.
    pub ingest_queue: Option<String>,
    /// How many extractions ingest runs at once, across stores.
    pub ingest_parallelism: usize,
    /// The service whose on-behalf tokens drive ingest's steps and tasks.
    pub ingest_service: String,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn list(v: Option<String>) -> Vec<String> {
    v.map(|s| s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default()
}

fn secs(name: &str, default: u64) -> Result<Duration, String> {
    match env(name) {
        None => Ok(Duration::from_secs(default)),
        Some(v) => v.parse().map(Duration::from_secs).map_err(|_| format!("{name} is a number of seconds, not {v}")),
    }
}

fn absolute(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    }
}

/// `file://` with an absolute path.
fn file_url(dir: &Path) -> String {
    format!("file://{}", dir.display())
}

impl Config {
    /// The configuration `args` (without the program name) and the
    /// environment give. An empty error means help was asked for.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Config, String> {
        let mut flags: Vec<(String, Option<String>)> = Vec::new();
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--dev" | "--prebuilt" | "--embed" => flags.push((arg, None)),
                "--listen" | "--data" | "--registry" | "--replica" | "--archive" | "--litestream" | "--taggartd" | "--root" | "--law-registry"
                | "--codeartifact" => {
                    let v = it.next().ok_or_else(|| format!("{arg} needs a value"))?;
                    flags.push((arg, Some(v)));
                }
                "-h" | "--help" => return Err(String::new()),
                other => return Err(format!("unexpected argument {other}")),
            }
        }
        let flag = |name: &str| flags.iter().rev().find(|(n, _)| n == name).and_then(|(_, v)| v.clone());
        let has = |name: &str| flags.iter().any(|(n, _)| n == name);
        let dev = has("--dev");

        let data = absolute(PathBuf::from(flag("--data").or_else(|| env("TAGGART_HUB_DATA")).unwrap_or_else(|| {
            if dev { "target/hub" } else { "/data" }.into()
        })));
        let hub_dir = data.clone();
        let listen = flag("--listen")
            .or_else(|| env("TAGGART_HUB_LISTEN"))
            .unwrap_or_else(|| if dev { "127.0.0.1:3000" } else { "0.0.0.0:3000" }.into());
        let listen: SocketAddr = listen.parse().map_err(|e| format!("--listen {listen}: {e}"))?;
        let registry = flag("--registry")
            .or_else(|| env("TAGGART_HUB_REGISTRY"))
            .unwrap_or_else(|| format!("file:{}", hub_dir.join("registry.json").display()));
        let replica = flag("--replica").or_else(|| env("TAGGART_HUB_REPLICA"));
        let replica = match replica {
            Some(r) => r,
            None if dev => file_url(&hub_dir.join("replica")),
            None => return Err("--replica (TAGGART_HUB_REPLICA) is required: file://DIR or s3://BUCKET/PREFIX".into()),
        };
        let archive = flag("--archive").or_else(|| env("TAGGART_HUB_ARCHIVE")).unwrap_or_else(|| hub_dir.join("archive").display().to_string());
        let auth = match (env("JWT_SECRET"), env("ASM_PATH")) {
            _ if dev => Auth::Dev,
            (Some(secret), _) => Auth::Jwt { secret, issuer: env("JWT_ISSUER"), audience: env("JWT_AUDIENCE") },
            (None, Some(asm_path)) => Auth::JwtSecretIn { asm_path, issuer: env("JWT_ISSUER"), audience: env("JWT_AUDIENCE") },
            (None, None) => return Err("JWT_SECRET or ASM_PATH is required, unless --dev".into()),
        };
        let taggartd = match flag("--taggartd").or_else(|| env("TAGGARTD")) {
            Some(s) if s == "self" => this_hub()?,
            Some(p) => Taggartd::Path(absolute(PathBuf::from(p))),
            None => match std::env::current_exe().ok().map(|e| e.with_file_name("taggartd")).filter(|p| p.is_file()) {
                Some(p) => Taggartd::Path(p),
                None => this_hub()?,
            },
        };
        let law_registry = flag("--law-registry").or_else(|| env("TAGGART_HUB_LAW_REGISTRY"));
        let codeartifact = match flag("--codeartifact").or_else(|| env("TAGGART_HUB_CODEARTIFACT")) {
            Some(url) => Some(
                crate::codeartifact::Domain::parse(&url)
                    .ok_or_else(|| format!("--codeartifact {url} is not a CodeArtifact repository endpoint"))?,
            ),
            None => law_registry.as_deref().and_then(crate::codeartifact::Domain::parse),
        };
        let public_url = env("TAGGART_HUB_PUBLIC_URL").unwrap_or_else(|| format!("http://{listen}"));
        let positive = |name: &str, default: usize| match env(name) {
            Some(v) => v.parse().ok().filter(|n| *n > 0).ok_or_else(|| format!("{name} is a positive number, not {v}")),
            None => Ok(default),
        };
        let max_running = positive("TAGGART_HUB_MAX_RUNNING", 16)?;
        let ingest_parallelism = positive("TAGGART_HUB_INGEST_PARALLELISM", 2)?;
        let ingest_bucket = env("TAGGART_HUB_INGEST_BUCKET").unwrap_or_else(|| hub_dir.join("ingest").display().to_string());
        Ok(Config {
            dev,
            listen,
            data,
            registry,
            replica: replica.trim_end_matches('/').to_string(),
            archive,
            auth,
            public_url: public_url.trim_end_matches('/').to_string(),
            auth_server_url: env("TAGGART_HUB_AUTH_SERVER_URL").map(|u| u.trim_end_matches('/').to_string()),
            oauth_table: env("TAGGART_HUB_OAUTH_TABLE"),
            token_secret: env("TAGGART_HUB_TOKEN_SECRET"),
            access_ttl: secs("TAGGART_HUB_ACCESS_TTL", ACCESS_TTL)?,
            refresh_idle: secs("TAGGART_HUB_REFRESH_IDLE", REFRESH_IDLE)?,
            refresh_max: secs("TAGGART_HUB_REFRESH_MAX", REFRESH_MAX)?,
            admin_max_age: secs("TAGGART_HUB_ADMIN_MAX_AGE", ADMIN_MAX_AGE)?,
            on_behalf: env("TAGGART_HUB_SERVICE_IDENTITY")
                .map(|audience| crate::auth::OnBehalf { audience, from: list(env("TAGGART_HUB_TRUSTED_SERVICES")) }),
            litestream: PathBuf::from(flag("--litestream").or_else(|| env("LITESTREAM")).unwrap_or_else(|| "litestream".into())),
            taggartd,
            root: absolute(PathBuf::from(flag("--root").or_else(|| env("TAGGART_HUB_ROOT")).unwrap_or_else(|| ".".into()))),
            law_registry,
            codeartifact,
            codeartifact_role: env("TAGGART_HUB_CODEARTIFACT_ROLE"),
            prebuilt: has("--prebuilt") || env("TAGGART_HUB_PREBUILT").is_some(),
            embed: has("--embed"),
            idle_stop: secs("TAGGART_HUB_IDLE_STOP", 30 * 60)?,
            max_running,
            session_idle: secs("TAGGART_HUB_SESSION_IDLE", SESSION_IDLE)?,
            kernels_dir: env("TAGGART_HUB_KERNELS_DIR").map(|d| absolute(PathBuf::from(d))),
            default_kernels: list(env("TAGGART_DEFAULT_KERNELS")).into_iter().map(|p| absolute(PathBuf::from(p))).collect(),
            audit: env("TAGGART_HUB_AUDIT").map(PathBuf::from),
            admins: list(env("TAGGART_HUB_ADMINS")),
            pending_domains: list(env("TAGGART_HUB_PENDING_DOMAINS")).into_iter().map(|d| d.to_ascii_lowercase()).collect(),
            start_timeout: secs("TAGGART_HUB_START_TIMEOUT", 120)?,
            ingest_bucket,
            ingest_queue: env("TAGGART_HUB_INGEST_QUEUE_URL"),
            ingest_parallelism,
            ingest_service: env("TAGGART_HUB_INGEST_SERVICE").unwrap_or_else(|| INGEST_SERVICE.into()),
        })
    }

    /// A local configuration under `dir`, for tests: dev auth, `file://`
    /// replica, nothing from the environment; stores run by the
    /// `taggart-hub` binary `hub`.
    pub fn local(dir: &Path, hub: &Path) -> Config {
        Config {
            dev: true,
            listen: "127.0.0.1:0".parse().expect("an address"),
            data: dir.join("data"),
            registry: format!("file:{}", dir.join("registry.json").display()),
            replica: file_url(&dir.join("replica")),
            archive: dir.join("archive").display().to_string(),
            auth: Auth::Dev,
            public_url: "http://localhost:3000".into(),
            auth_server_url: None,
            oauth_table: None,
            token_secret: None,
            access_ttl: Duration::from_secs(ACCESS_TTL),
            refresh_idle: Duration::from_secs(REFRESH_IDLE),
            refresh_max: Duration::from_secs(REFRESH_MAX),
            admin_max_age: Duration::from_secs(ADMIN_MAX_AGE),
            on_behalf: None,
            litestream: PathBuf::from("litestream"),
            taggartd: Taggartd::Hub(hub.to_path_buf()),
            root: absolute(PathBuf::from(".")),
            law_registry: None,
            codeartifact: None,
            codeartifact_role: None,
            prebuilt: false,
            embed: false,
            idle_stop: Duration::from_secs(30 * 60),
            max_running: 16,
            session_idle: Duration::from_secs(SESSION_IDLE),
            kernels_dir: None,
            default_kernels: Vec::new(),
            audit: Some(dir.join("audit.log")),
            admins: Vec::new(),
            pending_domains: Vec::new(),
            start_timeout: Duration::from_secs(300),
            ingest_bucket: dir.join("ingest").display().to_string(),
            ingest_queue: None,
            ingest_parallelism: 2,
            ingest_service: INGEST_SERVICE.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_mode_needs_nothing_else() {
        let c = Config::parse(["--dev".to_string()]).unwrap();
        assert!(matches!(c.auth, Auth::Dev));
        assert!(c.replica.starts_with("file:///"), "{}", c.replica);
        assert!(c.registry.starts_with("file:/"), "{}", c.registry);
        assert!(c.data.ends_with("target/hub"));
        assert_eq!(c.listen.port(), 3000);
    }

    #[test]
    fn flags_are_checked() {
        assert_eq!(Config::parse(["--help".to_string()]).unwrap_err(), "");
        assert!(Config::parse(["--bogus".to_string()]).unwrap_err().contains("--bogus"));
        assert!(Config::parse(["--dev".to_string(), "--listen".to_string()]).unwrap_err().contains("needs a value"));
        let c = Config::parse(["--dev", "--taggartd", "self", "--replica", "s3://b/p/"].map(String::from)).unwrap();
        assert_eq!(c.taggartd, Taggartd::Hub(std::env::current_exe().unwrap()));
        assert_eq!(c.replica, "s3://b/p");
    }

    #[test]
    fn a_codeartifact_law_registry_names_the_token_domain() {
        let url = "https://d-679500838013.d.codeartifact.us-east-1.amazonaws.com/npm/r/";
        let c = Config::parse(["--dev", "--law-registry", url].map(String::from)).unwrap();
        assert_eq!(c.codeartifact.map(|d| d.domain), Some("d".to_string()));
        let c = Config::parse(["--dev", "--law-registry", "file://laws"].map(String::from)).unwrap();
        assert_eq!(c.codeartifact, None);
        assert!(Config::parse(["--dev", "--codeartifact", "https://example.com/"].map(String::from)).unwrap_err().contains("CodeArtifact"));
    }
}
