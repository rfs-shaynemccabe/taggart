//! Reading a repository's commits into a store, in phases.
//!
//! A service (`app:<name>`, by its API key) asks to `ingest` a commit. The
//! hub answers `unchanged` when a job for that tree and rev is done, else a
//! job and where to upload the commit's `git archive` tarball. `submit`
//! sends the job's commit message to the ingest queue, whose consumer (the
//! ingest Lambda, acting for the service through an on-behalf token from
//! [`Config::ingest_service`](crate::config::Config)) drives it:
//!
//! 1. `advance` records the tree: the tarball, less what the defaults and
//!    the repository's `.taggartignore` leave out, packed canonically, as
//!    the tree node's revision at the commit's sha.
//! 2. `advance` then cuts it into segments with `extractor:segment`, and
//!    records an empty tombstone revision for each of the repository's
//!    segments the cut no longer has.
//! 3. One task per extraction due, a phase at a time: each changed `seg:`
//!    node's decl pass; once all of those finished and none failed, each
//!    changed `link:` node's link pass; then `extractor:cluster` over the
//!    tree, when the hub embeds. The hub sends a phase's task messages;
//!    the consumer `start`s a task until it finishes and then says it is
//!    `done`, and the last of a phase opens the next.
//!
//! An extraction is due where the extractor has not completed a run over
//! the node's head, its last run there failed a task, or it ran there
//! under another `HAS implementation:` than the extractor pins now: reading
//! a commit again runs nothing until a new build of an extractor ships,
//! which reads every segment again, and a commit that changes one
//! segment's files runs that segment's decl pass and the link passes of it
//! and its dependents.
//! A link pass with a refused claim fails its task, so that the edge is
//! linked again next time rather than missing for good. One commit of a
//! repository runs at a time, and a waiting commit is superseded by a
//! later one. At most [`Config::ingest_parallelism`](crate::config::Config)
//! extractions run at once, across stores; a task over the limit is told
//! to wait.
//!
//! Jobs and tasks change only under [`Ingest`]'s lock, in the one hub
//! process that serves the stores.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read as _;
use std::path::{Component, Path};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::Json;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use taggart_lsp_extractor::segment;
use taggart_mcp::Daemon;
use taggart_wire::{Class, Content, OpInfo, OpStatus, Page, Reply, Request, Status, Transport};

use crate::api::{IngestAccepted, IngestRequest, IngestStep, Job, JobPhase, JobStatus, Member, Store, Task, TaskCounts, TaskStatus, Tier};
use crate::auth::Identity;
use crate::config::Config;
use crate::supervisor::Hold;
use crate::{blocking, now, Hub, HubError, HubResult, IngestCaller};

/// The largest tarball taken.
pub const MAX_TARBALL: u64 = 4 << 30;

/// What every tree leaves out, before the repository's own
/// `.taggartignore`: lock files, build output, binaries and secrets.
pub const DEFAULT_IGNORE: &str = "package-lock.json
yarn.lock
pnpm-lock.yaml
*.lock
.env
.env.*
!.env.example
*.pem
*.key
node_modules/
dist/
build/
.next/
coverage/
*.zip
*.pdf
*.xlsx
*.png
*.jpg
*.jpeg
*.gif
*.ico
*.svg
*.woff
*.woff2
*.ttf
*.eot
*.min.js
*.min.css
*third_party*/
webfonts/
lodash.js
";

pub const SEGMENTER: &str = "extractor:segment";
pub const CLUSTER: &str = "extractor:cluster";

/// How long a running job may go without progress before a later commit
/// of its repository takes its turn.
const ABANDONED: u64 = 6 * 60 * 60;

/// Seconds to wait before asking again: while the tree is recorded or cut,
/// while a task runs, and while a task waits for a free extraction.
const WAIT_STEP: u64 = 5;
const WAIT_TASK: u64 = 10;
const WAIT_TURN: u64 = 15;

// ---------------------------------------------------------------- uploads

/// Where tarballs are uploaded to and read from.
pub trait Uploads: Send + Sync {
    /// Where to `PUT` the job's tarball, and the headers the `PUT` must send.
    fn url(&self, job: &Job) -> Result<(String, BTreeMap<String, String>), String>;
    /// The size of the job's tarball, if it was uploaded.
    fn size(&self, store: &str, job: &str) -> Result<Option<u64>, String>;
    fn get(&self, store: &str, job: &str) -> Result<Option<Vec<u8>>, String>;
    /// Keeps a tarball the hub itself was sent; false where uploads go
    /// straight to storage instead.
    fn put(&self, store: &str, job: &str, bytes: &[u8]) -> Result<bool, String>;
}

fn upload_key(store: &str, job: &str) -> String {
    format!("ingest/{store}/{job}.tar.gz")
}

/// Uploads in a directory, sent to the hub's own upload route.
pub struct DirUploads {
    dir: std::path::PathBuf,
    public_url: String,
}

impl DirUploads {
    fn path(&self, store: &str, job: &str) -> std::path::PathBuf {
        self.dir.join(upload_key(store, job))
    }
}

impl Uploads for DirUploads {
    fn url(&self, job: &Job) -> Result<(String, BTreeMap<String, String>), String> {
        Ok((format!("{}/v1/stores/{}/ingest/{}/upload", self.public_url, job.store, job.id), BTreeMap::new()))
    }

    fn size(&self, store: &str, job: &str) -> Result<Option<u64>, String> {
        match std::fs::metadata(self.path(store, job)) {
            Ok(m) => Ok(Some(m.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn get(&self, store: &str, job: &str) -> Result<Option<Vec<u8>>, String> {
        match std::fs::read(self.path(store, job)) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn put(&self, store: &str, job: &str, bytes: &[u8]) -> Result<bool, String> {
        let path = self.path(store, job);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(true)
    }
}

#[cfg(feature = "aws")]
mod s3 {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use aws_sdk_s3::presigning::PresigningConfig;
    use aws_sdk_s3::Client;
    use base64::Engine as _;

    use super::{upload_key, Uploads};
    use crate::api::Job;

    pub struct S3Uploads {
        client: Client,
        runtime: tokio::runtime::Handle,
        bucket: String,
        prefix: String,
    }

    impl S3Uploads {
        /// `rest` is `BUCKET/PREFIX`, after `s3://`.
        pub fn new(rest: &str, runtime: tokio::runtime::Handle) -> S3Uploads {
            let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
            let config = runtime.block_on(aws_config::load_from_env());
            S3Uploads { client: Client::new(&config), runtime, bucket: bucket.into(), prefix: prefix.trim_matches('/').into() }
        }

        fn key(&self, store: &str, job: &str) -> String {
            match self.prefix.as_str() {
                "" => upload_key(store, job),
                p => format!("{p}/{}", upload_key(store, job)),
            }
        }
    }

    impl Uploads for S3Uploads {
        /// A presigned `PUT` for 30 minutes, with the size and sha256 signed
        /// in: S3 refuses other bytes.
        fn url(&self, job: &Job) -> Result<(String, BTreeMap<String, String>), String> {
            let sha = hex::decode(&job.sha256).map_err(|_| "the sha256 is not hex".to_string())?;
            let checksum = base64::engine::general_purpose::STANDARD.encode(sha);
            let presigning = PresigningConfig::expires_in(Duration::from_secs(30 * 60)).map_err(|e| e.to_string())?;
            let put = self
                .client
                .put_object()
                .bucket(&self.bucket)
                .key(self.key(&job.store, &job.id))
                .content_length(job.size as i64)
                .checksum_sha256(checksum)
                .content_type("application/gzip")
                .presigned(presigning);
            let signed = self.runtime.block_on(put).map_err(|e| format!("s3: {e}"))?;
            let headers = signed.headers().filter(|(k, _)| !k.eq_ignore_ascii_case("host")).map(|(k, v)| (k.to_string(), v.to_string())).collect();
            Ok((signed.uri().to_string(), headers))
        }

        fn size(&self, store: &str, job: &str) -> Result<Option<u64>, String> {
            let head = self.client.head_object().bucket(&self.bucket).key(self.key(store, job)).send();
            match self.runtime.block_on(head) {
                Ok(out) => Ok(out.content_length().map(|n| n as u64)),
                Err(e) if e.as_service_error().is_some_and(|e| e.is_not_found()) => Ok(None),
                Err(e) => Err(format!("s3: {e}")),
            }
        }

        fn get(&self, store: &str, job: &str) -> Result<Option<Vec<u8>>, String> {
            let get = self.client.get_object().bucket(&self.bucket).key(self.key(store, job)).send();
            self.runtime.block_on(async {
                let out = match get.await {
                    Ok(out) => out,
                    Err(e) if e.as_service_error().is_some_and(|e| e.is_no_such_key()) => return Ok(None),
                    Err(e) => return Err(format!("s3: {e}")),
                };
                Ok(Some(out.body.collect().await.map_err(|e| format!("s3: {e}"))?.into_bytes().to_vec()))
            })
        }

        fn put(&self, _: &str, _: &str, _: &[u8]) -> Result<bool, String> {
            Ok(false)
        }
    }
}

// ---------------------------------------------------------------- queue

/// A message for the ingest queue, FIFO within its group.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub group: String,
    pub dedup: String,
    pub body: Value,
}

pub trait Queue: Send + Sync {
    fn send(&self, message: Message) -> Result<(), String>;
    /// The messages an in-memory queue holds, taken; none for a real one.
    fn take(&self) -> Vec<Message> {
        Vec::new()
    }
}

/// A queue in memory, for tests and local runs, which take its messages.
#[derive(Default)]
pub struct MemoryQueue(Mutex<Vec<Message>>);

impl Queue for MemoryQueue {
    fn send(&self, message: Message) -> Result<(), String> {
        self.0.lock().expect("the queue's lock").push(message);
        Ok(())
    }

    fn take(&self) -> Vec<Message> {
        std::mem::take(&mut *self.0.lock().expect("the queue's lock"))
    }
}

#[cfg(feature = "aws")]
mod sqs {
    use aws_sdk_sqs::Client;

    use super::{Message, Queue};

    pub struct SqsQueue {
        client: Client,
        runtime: tokio::runtime::Handle,
        url: String,
    }

    impl SqsQueue {
        pub fn new(url: &str, runtime: tokio::runtime::Handle) -> SqsQueue {
            let config = runtime.block_on(aws_config::load_from_env());
            SqsQueue { client: Client::new(&config), runtime, url: url.into() }
        }
    }

    impl Queue for SqsQueue {
        fn send(&self, m: Message) -> Result<(), String> {
            let send = self
                .client
                .send_message()
                .queue_url(&self.url)
                .message_group_id(m.group)
                .message_deduplication_id(m.dedup)
                .message_body(m.body.to_string())
                .send();
            self.runtime.block_on(send).map(|_| ()).map_err(|e| format!("sqs: {e}"))
        }
    }
}

/// A message group or deduplication id: itself while SQS takes it, else
/// its sha256.
fn sqs_id(s: &str) -> String {
    let ok = s.len() <= 128 && s.chars().all(|c| c.is_ascii_graphic());
    if ok {
        s.to_string()
    } else {
        hex::encode(Sha256::digest(s.as_bytes()))
    }
}

// ---------------------------------------------------------------- state

pub struct Ingest {
    pub uploads: Box<dyn Uploads>,
    pub queue: Box<dyn Queue>,
    parallelism: usize,
    lock: Mutex<()>,
    /// The extractions ingest runs, by `store/job/task`, each holding its
    /// store up.
    running: Mutex<HashMap<String, Hold>>,
    /// The jobs, by `store/job`, whose tree is being recorded.
    recording: Mutex<HashSet<String>>,
}

impl Ingest {
    pub fn open(config: &Config, runtime: &tokio::runtime::Handle) -> Result<Ingest, String> {
        let uploads: Box<dyn Uploads> = match config.ingest_bucket.strip_prefix("s3://") {
            #[cfg(feature = "aws")]
            Some(rest) => Box::new(s3::S3Uploads::new(rest, runtime.clone())),
            #[cfg(not(feature = "aws"))]
            Some(_) => return Err("an s3:// ingest bucket needs taggart-hub built with the `aws` feature".into()),
            None => Box::new(DirUploads {
                dir: config.ingest_bucket.strip_prefix("file://").unwrap_or(&config.ingest_bucket).into(),
                public_url: config.public_url.clone(),
            }),
        };
        let queue: Box<dyn Queue> = match &config.ingest_queue {
            #[cfg(feature = "aws")]
            Some(url) => Box::new(sqs::SqsQueue::new(url, runtime.clone())),
            #[cfg(not(feature = "aws"))]
            Some(_) => return Err("an SQS ingest queue needs taggart-hub built with the `aws` feature".into()),
            None => Box::<MemoryQueue>::default(),
        };
        let _ = runtime;
        Ok(Ingest {
            uploads,
            queue,
            parallelism: config.ingest_parallelism,
            lock: Mutex::new(()),
            running: Mutex::new(HashMap::new()),
            recording: Mutex::new(HashSet::new()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many extractions ingest runs now.
    pub fn running(&self) -> usize {
        self.running.lock().expect("the running lock").len()
    }
}

fn load(hub: &Hub, store: &str, id: &str) -> HubResult<Job> {
    hub.registry.job(store, id)?.ok_or_else(|| HubError::not_found(format!("no ingest job {id} in {store}")))
}

fn load_task(hub: &Hub, store: &str, job: &str, id: &str) -> HubResult<Task> {
    hub.registry.tasks(store, job)?.into_iter().find(|t| t.id == id).ok_or_else(|| HubError::not_found(format!("no task {id} in ingest job {job}")))
}

fn save(hub: &Hub, job: &mut Job) -> HubResult<()> {
    job.updated_at = now();
    Ok(hub.registry.put_job(job)?)
}

fn save_task(hub: &Hub, task: &mut Task) -> HubResult<()> {
    task.updated_at = now();
    Ok(hub.registry.put_tasks(std::slice::from_ref(task))?)
}

fn step(job: Job, task: Option<Task>, wait: Option<u64>) -> IngestStep {
    IngestStep { job, task, wait }
}

fn fail(job: &mut Job, why: impl Into<String>) {
    job.status = JobStatus::Failed;
    job.error.get_or_insert_with(|| why.into());
}

fn name<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

fn random_id() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("the OS gives random bytes");
    hex::encode(bytes)
}

// ---------------------------------------------------------------- who

impl Hub {
    /// The service (`app:<name>`) whose API key `who`'s token carries, as a
    /// member of `id` with the write tier. A person is refused, and a store
    /// the caller is nothing in is not found.
    pub fn ingest_member(&self, who: &Identity, id: &str) -> HubResult<(Store, Member)> {
        let store = self.store(id)?;
        let service = match &who.api_key {
            Some(key) => self.registry.members(id)?.into_iter().find(|m| m.principal.starts_with("app:") && m.api_key.as_deref() == Some(key)),
            None => None,
        };
        match service {
            Some(m) if m.tier >= Tier::Write => Ok((store, m)),
            Some(m) => Err(HubError::forbidden(format!("{} has the {} tier in {id}; ingest needs write", m.principal, name(&m.tier)))),
            None if self.access(who, id)?.is_some() => Err(HubError::forbidden(
                "ingest is for services: send a token exchanged for the API key of an app: member with the write tier",
            )),
            None => Err(HubError::not_found(format!("no store {id}"))),
        }
    }

    /// Whether `who` is the ingest service acting for the service that
    /// sent `job`.
    fn require_driver(&self, who: &Identity, job: &Job) -> HubResult<Store> {
        if who.via.as_deref() != Some(self.config.ingest_service.as_str()) {
            return Err(HubError::forbidden(format!("only {} drives an ingest job", self.config.ingest_service)));
        }
        let (store, m) = self.ingest_member(who, &job.store)?;
        if m.principal != job.principal {
            return Err(HubError::forbidden(format!("ingest job {} is {}'s", job.id, job.principal)));
        }
        Ok(store)
    }
}

/// The request, normalized, if it names a tree, a commit and a tarball
/// the hub can take.
fn check(mut r: IngestRequest) -> HubResult<IngestRequest> {
    let name = r.node.strip_prefix("repo:").unwrap_or_default();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.~".contains(c)) || !name.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return Err(HubError::bad_request(format!("node {:?} is not repo:<name>, a name of letters, digits and _-.~", r.node)));
    }
    r.rev = r.rev.to_ascii_lowercase();
    if !(7..=64).contains(&r.rev.len()) || !r.rev.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(HubError::bad_request(format!("rev {:?} is not a commit sha", r.rev)));
    }
    r.sha256 = r.sha256.to_ascii_lowercase();
    if r.sha256.len() != 64 || !r.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(HubError::bad_request("sha256 is the tarball's hex sha256"));
    }
    if r.size == 0 || r.size > MAX_TARBALL {
        return Err(HubError::bad_request(format!("size is the tarball's size in bytes, at most {MAX_TARBALL}")));
    }
    if r.committed_at == 0 {
        return Err(HubError::bad_request("committedAt is the commit's time in seconds since the epoch"));
    }
    Ok(r)
}

// ---------------------------------------------------------------- routes

/// `POST /v1/stores/{id}/ingest`.
pub async fn ingest(State(hub): State<Arc<Hub>>, IngestCaller(who): IngestCaller, UrlPath(id): UrlPath<String>, Json(body): Json<IngestRequest>) -> HubResult<(StatusCode, Json<IngestAccepted>)> {
    blocking(move || {
        let r = check(body)?;
        let (store, member) = hub.ingest_member(&who, &id)?;
        let done = hub.registry.jobs(&id)?.into_iter().find(|j| j.node == r.node && j.rev == r.rev && j.status == JobStatus::Done);
        let reread = match &done {
            Some(j) => due(&hub, &store, j)?,
            None => false,
        };
        let _g = hub.ingest.lock();
        let same: Vec<Job> = hub.registry.jobs(&id)?.into_iter().filter(|j| j.node == r.node && j.rev == r.rev).collect();
        let accepted = |job: &Job, status| IngestAccepted { job: job.id.clone(), status, upload_url: None, upload_headers: BTreeMap::new() };
        if let Some(done) = same.iter().find(|j| j.status == JobStatus::Done).filter(|_| !reread) {
            return Ok((StatusCode::OK, Json(accepted(done, JobStatus::Unchanged))));
        }
        let mut job = match same.into_iter().find(|j| !j.status.finished()) {
            Some(j) if j.status != JobStatus::Uploading => return Ok((StatusCode::ACCEPTED, Json(accepted(&j, j.status)))),
            Some(mut j) => {
                (j.sha256, j.size) = (r.sha256, r.size);
                j
            }
            None => Job {
                store: id.clone(),
                id: random_id(),
                node: r.node,
                rev: r.rev,
                repo: r.repo,
                git_ref: r.git_ref,
                committed_at: r.committed_at,
                sha256: r.sha256,
                size: r.size,
                principal: member.principal.clone(),
                caller: who.principal.clone(),
                email: who.email.clone(),
                api_key: who.api_key.clone(),
                status: JobStatus::Uploading,
                phase: JobPhase::Record,
                created_at: now(),
                updated_at: now(),
                error: None,
                unchanged: false,
                segment_op: None,
                before: None,
                tasks: BTreeMap::new(),
                claims: BTreeMap::new(),
                relations: BTreeMap::new(),
            },
        };
        save(&hub, &mut job)?;
        let (url, headers) = hub.ingest.uploads.url(&job)?;
        hub.audit(&member.principal, &id, "ingest", &format!("{}@{}", job.node, job.rev), &job.id);
        Ok((StatusCode::ACCEPTED, Json(IngestAccepted { job: job.id, status: job.status, upload_url: Some(url), upload_headers: headers })))
    })
    .await
}

/// `PUT /v1/stores/{id}/ingest/{job}/upload`: the tarball, where the hub
/// keeps uploads itself.
pub async fn upload(State(hub): State<Arc<Hub>>, IngestCaller(who): IngestCaller, UrlPath((id, job)): UrlPath<(String, String)>, body: Bytes) -> HubResult<StatusCode> {
    blocking(move || {
        let (_, member) = hub.ingest_member(&who, &id)?;
        let j = load(&hub, &id, &job)?;
        if j.principal != member.principal {
            return Err(HubError::not_found(format!("no ingest job {job} in {id}")));
        }
        if j.status != JobStatus::Uploading {
            return Err(HubError::conflict(format!("ingest job {job} is {}", name(&j.status))));
        }
        if body.len() as u64 != j.size || hex::encode(Sha256::digest(&body)) != j.sha256 {
            return Err(HubError::bad_request("the tarball is not the size and sha256 ingest was told"));
        }
        if !hub.ingest.uploads.put(&id, &job, &body)? {
            return Err(HubError::not_found("tarballs go to the uploadUrl ingest answered"));
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// `POST /v1/stores/{id}/ingest/{job}/submit`: the tarball is uploaded;
/// send the job on.
pub async fn submit(State(hub): State<Arc<Hub>>, IngestCaller(who): IngestCaller, UrlPath((id, job)): UrlPath<(String, String)>) -> HubResult<Json<Job>> {
    blocking(move || {
        let (_, member) = hub.ingest_member(&who, &id)?;
        let _g = hub.ingest.lock();
        let mut j = load(&hub, &id, &job)?;
        if j.principal != member.principal {
            return Err(HubError::not_found(format!("no ingest job {job} in {id}")));
        }
        if j.status != JobStatus::Uploading {
            return Ok(Json(j));
        }
        match hub.ingest.uploads.size(&id, &job)? {
            None => return Err(HubError::bad_request(format!("no tarball was uploaded for ingest job {job}"))),
            Some(n) if n != j.size => return Err(HubError::bad_request(format!("the uploaded tarball is {n} bytes, and ingest was told {}", j.size))),
            Some(_) => {}
        }
        j.status = JobStatus::Queued;
        save(&hub, &mut j)?;
        let message = Message { group: sqs_id(&format!("{id}/{}", j.node)), dedup: sqs_id(&format!("{id}/{job}/commit")), body: message(&j, None) };
        if let Err(e) = hub.ingest.queue.send(message) {
            j.status = JobStatus::Uploading;
            save(&hub, &mut j)?;
            return Err(HubError::unavailable(format!("the ingest queue did not take the job: {e}")));
        }
        hub.audit(&member.principal, &id, "ingest_submit", &format!("{}@{}", j.node, j.rev), &j.id);
        Ok(Json(j))
    })
    .await
}

/// A commit message, or a task's: who the consumer acts for, by the claims
/// its on-behalf token carries.
fn message(job: &Job, task: Option<&Task>) -> Value {
    let identity = json!({
        "oid": job.caller.strip_prefix("person:").unwrap_or(&job.caller),
        "userPrincipal": job.email,
        "apiKey": job.api_key,
    });
    match task {
        None => json!({ "kind": "commit", "store": job.store, "job": job.id, "identity": identity }),
        Some(t) => json!({ "kind": "task", "store": job.store, "job": job.id, "task": t.id, "identity": identity }),
    }
}

/// `GET /v1/stores/{id}/ingest/{job}`: for the service that sent it, the
/// ingest service, and the store's members.
pub async fn status(State(hub): State<Arc<Hub>>, IngestCaller(who): IngestCaller, UrlPath((id, job)): UrlPath<(String, String)>) -> HubResult<Json<Job>> {
    blocking(move || {
        let j = load(&hub, &id, &job)?;
        let service = hub.ingest_member(&who, &id).ok().map(|(_, m)| m.principal);
        if service.as_deref() == Some(j.principal.as_str()) || (who.via.is_none() && hub.access(&who, &id)?.is_some()) {
            return Ok(Json(j));
        }
        Err(HubError::not_found(format!("no ingest job {job} in {id}")))
    })
    .await
}

/// `POST /v1/stores/{id}/ingest/{job}/advance`: the commit's next step,
/// for the ingest service. Ask again after `wait` seconds while it is
/// given; once the job is past segmenting, its tasks carry it.
pub async fn advance(State(hub): State<Arc<Hub>>, IngestCaller(who): IngestCaller, UrlPath((id, job)): UrlPath<(String, String)>) -> HubResult<Json<IngestStep>> {
    blocking(move || advance_job(&hub, &who, &id, &job).map(Json)).await
}

/// `POST /v1/stores/{id}/ingest/{job}/tasks/{task}/start`: starts the
/// task's extraction, or says how it is going. Ask again after `wait`
/// seconds until it is finished, then say it is `done`.
pub async fn start(State(hub): State<Arc<Hub>>, IngestCaller(who): IngestCaller, UrlPath((id, job, task)): UrlPath<(String, String, String)>) -> HubResult<Json<IngestStep>> {
    blocking(move || start_task(&hub, &who, &id, &job, &task).map(Json)).await
}

/// `POST /v1/stores/{id}/ingest/{job}/tasks/{task}/done`: counts a
/// finished task toward its phase; the last of a phase opens the next.
pub async fn done(State(hub): State<Arc<Hub>>, IngestCaller(who): IngestCaller, UrlPath((id, job, task)): UrlPath<(String, String, String)>) -> HubResult<Json<IngestStep>> {
    blocking(move || done_task(&hub, &who, &id, &job, &task).map(Json)).await
}

// ---------------------------------------------------------------- the commit

pub fn advance_job(hub: &Arc<Hub>, who: &Identity, id: &str, job_id: &str) -> HubResult<IngestStep> {
    let (store, mut job) = {
        let _g = hub.ingest.lock();
        let mut job = load(hub, id, job_id)?;
        let store = hub.require_driver(who, &job)?;
        match job.status {
            JobStatus::Uploading => return Err(HubError::conflict(format!("ingest job {job_id} has not been submitted"))),
            s if s.finished() => return Ok(step(job, None, None)),
            JobStatus::Queued => {
                if let Some(wait) = take_turn(hub, &mut job)? {
                    return Ok(step(job, None, Some(wait)));
                }
                if job.status != JobStatus::Running {
                    return Ok(step(job, None, None));
                }
            }
            _ => {}
        }
        (store, job)
    };
    match job.phase {
        JobPhase::Record => {
            let key = format!("{id}/{job_id}");
            if hub.ingest.recording.lock().expect("the recording lock").insert(key.clone()) {
                let (hub, job) = (hub.clone(), job.clone());
                std::thread::spawn(move || {
                    let hold = hub.supervisor.hold(&store.id);
                    let recorded = record(&hub, &store, &job);
                    drop(hold);
                    let _g = hub.ingest.lock();
                    if let Ok(mut job) = load(&hub, &store.id, &job.id) {
                        match recorded {
                            Ok(unchanged) => {
                                job.unchanged = unchanged;
                                job.phase = JobPhase::Segment;
                            }
                            Err(e) => {
                                let why = format!("recording {}@{}: {e}", job.node, job.rev);
                                fail(&mut job, why)
                            }
                        }
                        let _ = save(&hub, &mut job);
                    }
                    hub.ingest.recording.lock().expect("the recording lock").remove(&key);
                });
            }
            Ok(step(job, None, Some(WAIT_STEP)))
        }
        JobPhase::Segment => cut(hub, &store, &mut job),
        _ => Ok(step(job, None, None)),
    }
}

/// Starts a queued job if it is its repository's turn: superseded by a
/// later commit that waits or is done, waiting while another runs.
/// Answers how long to wait, if it must.
fn take_turn(hub: &Hub, job: &mut Job) -> HubResult<Option<u64>> {
    let mut others: Vec<Job> = hub.registry.jobs(&job.store)?.into_iter().filter(|j| j.node == job.node && j.id != job.id).collect();
    for other in others.iter_mut().filter(|o| o.status == JobStatus::Running && now().saturating_sub(o.updated_at) > ABANDONED) {
        fail(other, format!("abandoned: no progress for {} hours", ABANDONED / 3600));
        save(hub, other)?;
    }
    if others.iter().any(|o| o.status == JobStatus::Running) {
        return Ok(Some(WAIT_TURN));
    }
    if let Some(later) = others.iter().find(|o| matches!(o.status, JobStatus::Queued | JobStatus::Done) && o.committed_at > job.committed_at) {
        job.status = JobStatus::Superseded;
        job.error = Some(format!("{}@{} is a later commit", later.node, later.rev));
    } else {
        job.status = JobStatus::Running;
        job.phase = JobPhase::Record;
    }
    save(hub, job)?;
    Ok(None)
}

/// Records the job's tree from its tarball; answers whether it was
/// recorded at that rev already.
fn record(hub: &Hub, store: &Store, job: &Job) -> Result<bool, String> {
    let bytes = hub.ingest.uploads.get(&store.id, &job.id)?.ok_or("no tarball was uploaded")?;
    if bytes.len() as u64 != job.size || hex::encode(Sha256::digest(&bytes)) != job.sha256 {
        return Err("the tarball is not the size and sha256 ingest was told".into());
    }
    let dir = tempfile::tempdir().map_err(|e| format!("a scratch directory: {e}"))?;
    unpack(&bytes, dir.path())?;
    drop(bytes);
    let pack = tree(dir.path())?;
    let mut d = hub.attach(store, &job.principal, Class::Write).map_err(|e| e.message)?;
    let content = chunked(&mut d, pack).map_err(|e| e.message)?;
    match send(&mut d, Request::RecordRevision { node: job.node.clone(), rev: Some(job.rev.clone()), content, stamp: false }).map_err(|e| e.message)? {
        Reply::Recorded(r) => Ok(r.unchanged),
        r => Err(format!("record_revision answered {r:?}")),
    }
}

/// Unpacks a `.tar.gz` (or `.tar`) into `dir`: its regular files and
/// directories, with their executable bits. Links, devices and paths that
/// leave `dir` are left out.
pub fn unpack(bytes: &[u8], dir: &Path) -> Result<(), String> {
    let gz = bytes.starts_with(&[0x1f, 0x8b]);
    let reader: Box<dyn std::io::Read> = if gz { Box::new(flate2::read::GzDecoder::new(bytes)) } else { Box::new(bytes) };
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries().map_err(|e| format!("the tarball: {e}"))? {
        let mut entry = entry.map_err(|e| format!("the tarball: {e}"))?;
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_dir()) {
            continue;
        }
        let path = entry.path().map_err(|e| format!("the tarball: {e}"))?.into_owned();
        if path.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) {
            continue;
        }
        let to = dir.join(&path);
        if kind.is_dir() {
            std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", path.display()))?;
            continue;
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let mut content = Vec::new();
        entry.read_to_end(&mut content).map_err(|e| format!("{}: {e}", path.display()))?;
        std::fs::write(&to, content).map_err(|e| format!("{}: {e}", path.display()))?;
        #[cfg(unix)]
        if entry.header().mode().is_ok_and(|m| m & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// The canonical pack of an unpacked tree, less what [`DEFAULT_IGNORE`]
/// and its own `.taggartignore` leave out; the merged rules are packed as
/// its `.taggartignore`.
pub fn tree(dir: &Path) -> Result<Vec<u8>, String> {
    let rules = dir.join(taggart_runner::pack::SNAPSHOT_IGNORE);
    let own = std::fs::read_to_string(&rules).unwrap_or_default();
    let merged = if own.trim().is_empty() { DEFAULT_IGNORE.to_string() } else { format!("{DEFAULT_IGNORE}{own}") };
    std::fs::write(&rules, merged).map_err(|e| format!("{}: {e}", rules.display()))?;
    let (files, _) = taggart_runner::pack::snapshot_files(dir).map_err(|e| format!("the tree: {e}"))?;
    taggart_runner::pack::pack_files(&files).map_err(|e| format!("packing the tree: {e}"))
}

/// Puts `bytes` to the daemon a chunk at a time when they need more than
/// one frame: content that names them.
fn chunked(d: &mut Daemon, bytes: Vec<u8>) -> HubResult<Content> {
    if bytes.len() <= taggart_wire::CHUNK {
        return Ok(Content::from_bytes(bytes));
    }
    let mut shas = Vec::new();
    for part in bytes.chunks(taggart_wire::CHUNK) {
        match send(d, Request::PutChunk { content: Content::from_bytes(part.to_vec()) })? {
            Reply::Chunk { sha256, .. } => shas.push(sha256),
            r => return Err(HubError::internal(format!("put_chunk answered {r:?}"))),
        }
    }
    Ok(Content::Chunks(shas))
}

/// Sends `request` and gives its reply; one that starts an operation
/// answers `started`, not the operation's result.
fn send(d: &mut Daemon, request: Request) -> HubResult<Reply> {
    let response = d.call(request).map_err(|e| HubError::unavailable(format!("the store's daemon did not answer: {e}")))?;
    response.into_result().map_err(HubError::from)
}

fn operation(d: &mut Daemon, id: u64) -> HubResult<OpInfo> {
    match send(d, Request::Operation { id })? {
        Reply::Operation(op) => Ok(op),
        r => Err(HubError::internal(format!("operation answered {r:?}"))),
    }
}

fn extract(d: &mut Daemon, extractor: &str, node: &str) -> HubResult<u64> {
    match send(d, Request::Extract { extractor: extractor.into(), node: node.into() })? {
        Reply::Started(op) => Ok(op.id),
        r => Err(HubError::internal(format!("extract answered {r:?}"))),
    }
}

/// Every value `?v` takes in `pattern`, page by page.
fn values(d: &mut Daemon, pattern: &str, v: &str) -> HubResult<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    let mut page = Page::default();
    loop {
        let Reply::Matches(p) = send(d, Request::Query { pattern: pattern.into(), stamp: false, page: page.clone() })? else {
            return Err(HubError::internal("query answered something else"));
        };
        out.extend(p.items.into_iter().filter_map(|row| row.bindings.get(v).cloned()));
        match p.next_cursor {
            Some(c) => page.cursor = Some(c),
            None => return Ok(out),
        }
    }
}

/// The tree's segment nodes, live at the head.
fn segments(d: &mut Daemon, tree: &str) -> HubResult<BTreeSet<String>> {
    Ok(values(d, "?s IS Segment", "s")?.into_iter().filter(|s| segment::of_tree(s, tree)).collect())
}

/// The head of `node`, and the rev of `extractor`'s last completed run over it.
fn last_run(d: &mut Daemon, extractor: &str, node: &str) -> HubResult<(Option<String>, Option<String>)> {
    match send(d, Request::LastRun { extractor: extractor.into(), node: node.into() })? {
        Reply::LastRun { head, rev } => Ok((head, rev)),
        r => Err(HubError::internal(format!("last_run answered {r:?}"))),
    }
}

/// The segment step: lists the tree's segments, runs the segmenter, then
/// records tombstones for the segments it no longer has and makes the
/// tasks.
fn cut(hub: &Arc<Hub>, store: &Store, job: &mut Job) -> HubResult<IngestStep> {
    let mut d = hub.attach(store, &job.principal, Class::Write)?;
    let _hold = hub.supervisor.hold(&store.id);
    let Some(op) = job.segment_op else {
        if !values(&mut d, "?e MUST IS Extractor", "e")?.contains(SEGMENTER) {
            return finish(hub, job, format!("{SEGMENTER} is not declared in {}: install dialect/ingest", store.id));
        }
        let before = segments(&mut d, &job.node)?;
        let op = extract(&mut d, SEGMENTER, &job.node)?;
        let _g = hub.ingest.lock();
        let mut fresh = load(hub, &store.id, &job.id)?;
        fresh.before.get_or_insert(before.into_iter().collect());
        fresh.segment_op = Some(op);
        save(hub, &mut fresh)?;
        return Ok(step(fresh, None, Some(WAIT_STEP)));
    };
    let info = operation(&mut d, op)?;
    if !info.status.finished() {
        return Ok(step(job.clone(), None, Some(WAIT_STEP)));
    }
    if info.status != OpStatus::Done {
        let why = info.error.map(|e| e.message).unwrap_or_else(|| info.status.name().to_string());
        return finish(hub, job, format!("{SEGMENTER} on {}@{}: {why}", job.node, job.rev));
    }
    if let Some(Reply::Report(r)) = info.result.as_deref() {
        if let Some(o) = r.outcomes.iter().find(|o| o.status == Status::Refused) {
            return finish(hub, job, format!("{SEGMENTER}'s claims were refused: {}", o.why.join("; ")));
        }
    }
    let after = segments(&mut d, &job.node)?;
    let before: BTreeSet<String> = job.before.clone().unwrap_or_default().into_iter().collect();
    for gone in before.difference(&after) {
        let Some((rev, content)) = segment::tombstone(gone, &job.node) else { continue };
        let content = chunked(&mut d, content)?;
        send(&mut d, Request::RecordRevision { node: gone.clone(), rev: Some(rev), content, stamp: false })?;
    }
    let nodes: BTreeSet<String> = before.union(&after).cloned().collect();
    let tasks = plan(hub, &mut d, job, &nodes)?;
    let _g = hub.ingest.lock();
    let mut fresh = load(hub, &store.id, &job.id)?;
    if let Err(why) = tasks {
        fail(&mut fresh, why);
        save(hub, &mut fresh)?;
        return Ok(step(fresh, None, None));
    }
    let mut tasks = tasks.unwrap_or_default();
    fresh.tasks.clear();
    for t in &tasks {
        fresh.tasks.entry(name(&t.phase)).or_default().total += 1;
    }
    fresh.phase = JobPhase::Declare;
    hub.registry.put_tasks(&tasks)?;
    settle(hub, &mut fresh, &mut tasks)?;
    hub.audit(&fresh.principal, &store.id, "ingest_plan", &format!("{}@{}", fresh.node, fresh.rev), &format!("{} tasks", tasks.len()));
    Ok(step(fresh, None, None))
}

fn finish(hub: &Hub, job: &Job, why: String) -> HubResult<IngestStep> {
    let _g = hub.ingest.lock();
    let mut fresh = load(hub, &job.store, &job.id)?;
    fail(&mut fresh, why);
    save(hub, &mut fresh)?;
    Ok(step(fresh, None, None))
}

/// Whether a done commit has an extraction due again: an extractor of its
/// segments, or the cluster, was built anew since it read them.
fn due(hub: &Hub, store: &Store, job: &Job) -> HubResult<bool> {
    let mut d = hub.attach(store, &job.principal, Class::Read)?;
    let nodes = segments(&mut d, &job.node)?;
    Ok(plan(hub, &mut d, job, &nodes)?.is_ok_and(|tasks| !tasks.is_empty()))
}

/// What `extractor` pins as its `HAS implementation:`.
fn implementation(d: &mut Daemon, extractor: &str) -> HubResult<Option<String>> {
    let pins = values(d, &format!("{extractor} MUST HAS implementation: ?i"), "i")?;
    Ok((!pins.is_empty()).then(|| pins.into_iter().collect::<Vec<_>>().join(" ")))
}

/// The tasks a commit needs: each extraction due over its segment nodes,
/// and the cluster over its tree. An extractor the store does not declare
/// is an error.
fn plan(hub: &Hub, d: &mut Daemon, job: &Job, nodes: &BTreeSet<String>) -> HubResult<Result<Vec<Task>, String>> {
    let declared = values(d, "?e MUST IS Extractor", "e")?;
    let earlier: Vec<Task> = hub
        .registry
        .jobs(&job.store)?
        .into_iter()
        .filter(|j| j.node == job.node)
        .map(|j| hub.registry.tasks(&job.store, &j.id))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();
    let failed: HashSet<(&str, &str, &str)> =
        earlier.iter().filter(|t| t.status == TaskStatus::Failed).map(|t| (t.extractor.as_str(), t.node.as_str(), t.rev.as_str())).collect();
    let read: HashSet<(&str, &str, &str, Option<&str>)> = earlier
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .map(|t| (t.extractor.as_str(), t.node.as_str(), t.rev.as_str(), t.implementation.as_deref()))
        .collect();
    let mut pins: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut wanted: Vec<(JobPhase, String, String)> = Vec::new();
    for node in nodes {
        let Some(extractor) = segment::extractor(node, &job.node) else { continue };
        if !declared.contains(&extractor) {
            return Ok(Err(format!("{extractor} is not declared in {}: install dialect/ingest", job.store)));
        }
        let phase = if node.starts_with("seg:") { JobPhase::Declare } else { JobPhase::Link };
        wanted.push((phase, extractor, node.clone()));
    }
    if hub.config.embed && declared.contains(CLUSTER) {
        wanted.push((JobPhase::Cluster, CLUSTER.into(), job.node.clone()));
    }
    let mut tasks = Vec::new();
    for (phase, extractor, node) in wanted {
        let (Some(head), ran) = last_run(d, &extractor, &node)? else { continue };
        if !pins.contains_key(&extractor) {
            let pin = implementation(d, &extractor)?;
            pins.insert(extractor.clone(), pin);
        }
        let pin = pins[&extractor].clone();
        let retry = failed.contains(&(extractor.as_str(), node.as_str(), head.as_str()));
        let rebuilt = pin.is_some() && !read.contains(&(extractor.as_str(), node.as_str(), head.as_str(), pin.as_deref()));
        if ran.as_deref() == Some(head.as_str()) && !retry && !rebuilt {
            continue;
        }
        let letter = match phase {
            JobPhase::Declare => "d",
            JobPhase::Link => "l",
            _ => "c",
        };
        tasks.push(Task {
            store: job.store.clone(),
            job: job.id.clone(),
            id: format!("{letter}{}", tasks.len()),
            phase,
            extractor,
            node,
            rev: head,
            status: TaskStatus::Pending,
            sent: false,
            counted: false,
            retry: retry || rebuilt,
            implementation: pin,
            op: None,
            error: None,
            claims: BTreeMap::new(),
            relations: BTreeMap::new(),
            updated_at: now(),
        });
    }
    Ok(Ok(tasks))
}

/// Carries a running job on from its phase: sends the phase's task
/// messages while any of its tasks is not counted, else opens the next
/// phase, until one has tasks or the job is done. Saves the job, and the
/// tasks it sent.
fn settle(hub: &Hub, job: &mut Job, tasks: &mut [Task]) -> HubResult<()> {
    while job.status == JobStatus::Running {
        if job.phase == JobPhase::Finished {
            job.status = JobStatus::Done;
            break;
        }
        let open: Vec<usize> = (0..tasks.len()).filter(|&i| tasks[i].phase == job.phase && !tasks[i].counted).collect();
        let unsent: Vec<usize> = open.iter().copied().filter(|&i| !tasks[i].sent).collect();
        if open.is_empty() {
            job.phase = match job.phase {
                JobPhase::Record => JobPhase::Segment,
                JobPhase::Segment => JobPhase::Declare,
                JobPhase::Declare => JobPhase::Link,
                JobPhase::Link => JobPhase::Cluster,
                JobPhase::Cluster | JobPhase::Finished => JobPhase::Finished,
            };
            continue;
        }
        let mut sent = Vec::new();
        for i in unsent {
            let t = &mut tasks[i];
            let m = Message { group: sqs_id(&format!("{}/{}", t.store, t.node)), dedup: sqs_id(&format!("{}/{}/{}", t.store, t.job, t.id)), body: message(job, Some(t)) };
            hub.ingest.queue.send(m).map_err(|e| HubError::unavailable(format!("the ingest queue did not take task {}: {e}", t.id)))?;
            t.sent = true;
            t.updated_at = now();
            sent.push(t.clone());
        }
        hub.registry.put_tasks(&sent)?;
        break;
    }
    save(hub, job)
}

// ---------------------------------------------------------------- tasks

pub fn start_task(hub: &Arc<Hub>, who: &Identity, id: &str, job_id: &str, task_id: &str) -> HubResult<IngestStep> {
    let (store, job, mut task) = {
        let _g = hub.ingest.lock();
        let job = load(hub, id, job_id)?;
        let store = hub.require_driver(who, &job)?;
        let mut task = load_task(hub, id, job_id, task_id)?;
        if task.status == TaskStatus::Pending && job.status != JobStatus::Running {
            task.status = TaskStatus::Skipped;
            task.error = Some(format!("the job is {}", name(&job.status)));
            save_task(hub, &mut task)?;
        }
        if task.status.finished() {
            return Ok(step(job, Some(task), None));
        }
        if task.status == TaskStatus::Pending && task.phase != job.phase {
            return Err(HubError::conflict(format!("task {task_id} is of the {} phase, and the job is in {}", name(&task.phase), name(&job.phase))));
        }
        (store, job, task)
    };
    let key = format!("{id}/{job_id}/{task_id}");
    let mut d = hub.attach(&store, &job.principal, Class::Write)?;
    if task.status == TaskStatus::Pending {
        {
            let mut running = hub.ingest.running.lock().expect("the running lock");
            if !running.contains_key(&key) && running.len() >= hub.ingest.parallelism {
                return Ok(step(job, Some(task), Some(WAIT_TURN)));
            }
            running.insert(key.clone(), hub.supervisor.hold(&store.id));
        }
        let ran = last_run(&mut d, &task.extractor, &task.node);
        let started = match ran {
            Ok((Some(head), Some(rev))) if head == rev && !task.retry => Ok(None),
            Ok(_) => extract(&mut d, &task.extractor, &task.node).map(Some),
            Err(e) => Err(e),
        };
        let _g = hub.ingest.lock();
        task = load_task(hub, id, job_id, task_id)?;
        match started {
            Ok(Some(op)) if task.status == TaskStatus::Pending => {
                task.status = TaskStatus::Running;
                task.op = Some(op);
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                hub.ingest.running.lock().expect("the running lock").remove(&key);
                task.status = TaskStatus::Skipped;
            }
            Err(e) => {
                hub.ingest.running.lock().expect("the running lock").remove(&key);
                task.status = TaskStatus::Failed;
                task.error = Some(format!("starting {} on {}: {}", task.extractor, task.node, e.message));
            }
        }
        save_task(hub, &mut task)?;
        let job = load(hub, id, job_id)?;
        let wait = (!task.status.finished()).then_some(WAIT_TASK);
        return Ok(step(job, Some(task), wait));
    }
    let Some(op) = task.op else {
        return Err(HubError::internal(format!("task {task_id} runs no operation")));
    };
    let info = operation(&mut d, op)?;
    if !info.status.finished() {
        hub.ingest.running.lock().expect("the running lock").entry(key).or_insert_with(|| hub.supervisor.hold(&store.id));
        return Ok(step(job, Some(task), Some(WAIT_TASK)));
    }
    let _g = hub.ingest.lock();
    let mut task = load_task(hub, id, job_id, task_id)?;
    if !task.status.finished() {
        conclude(&mut task, info);
        save_task(hub, &mut task)?;
    }
    hub.ingest.running.lock().expect("the running lock").remove(&key);
    Ok(step(load(hub, id, job_id)?, Some(task), None))
}

/// A task's state from its finished operation, with what its claims got.
fn conclude(task: &mut Task, info: OpInfo) {
    let report = match (info.status, info.result.map(|r| *r)) {
        (OpStatus::Done, Some(Reply::Report(r))) => r,
        (OpStatus::Done, _) => {
            task.status = TaskStatus::Done;
            return;
        }
        (status, _) => {
            task.status = TaskStatus::Failed;
            task.error = Some(info.error.map(|e| e.message).unwrap_or_else(|| format!("operation {} was {}", info.id, status.name())));
            return;
        }
    };
    for o in &report.outcomes {
        *task.claims.entry(name(&o.status)).or_default() += 1;
        if matches!(o.status, Status::Committed | Status::CommittedWithChanges) {
            if let Some(c) = &o.claim {
                *task.relations.entry(c.relation.clone()).or_default() += 1;
            }
        }
    }
    if !report.retracted.is_empty() {
        *task.claims.entry("retracted".into()).or_default() += report.retracted.len() as u64;
    }
    let refused: Vec<_> = report.outcomes.iter().filter(|o| o.status == Status::Refused).collect();
    if task.phase == JobPhase::Link && !refused.is_empty() {
        let first = refused[0];
        task.status = TaskStatus::Failed;
        task.error = Some(format!(
            "{} claims were refused, so the node is linked again next time; the first, by {}: {}",
            refused.len(),
            first.law.as_deref().unwrap_or("a law"),
            first.why.join("; ")
        ));
    } else {
        task.status = TaskStatus::Done;
    }
}

pub fn done_task(hub: &Arc<Hub>, who: &Identity, id: &str, job_id: &str, task_id: &str) -> HubResult<IngestStep> {
    let _g = hub.ingest.lock();
    let mut job = load(hub, id, job_id)?;
    hub.require_driver(who, &job)?;
    let mut task = load_task(hub, id, job_id, task_id)?;
    if !task.status.finished() {
        return Err(HubError::conflict(format!("task {task_id} is {}: start it until it finishes", name(&task.status))));
    }
    if !task.counted {
        task.counted = true;
        let counts: &mut TaskCounts = job.tasks.entry(name(&task.phase)).or_default();
        match task.status {
            TaskStatus::Done => counts.done += 1,
            TaskStatus::Skipped => counts.skipped += 1,
            _ => counts.failed += 1,
        }
        for (k, n) in &task.claims {
            *job.claims.entry(k.clone()).or_default() += n;
        }
        for (k, n) in &task.relations {
            *job.relations.entry(k.clone()).or_default() += n;
        }
        if task.status == TaskStatus::Failed && job.status == JobStatus::Running {
            fail(&mut job, format!("{} on {}: {}", task.extractor, task.node, task.error.as_deref().unwrap_or("failed")));
        }
        save_task(hub, &mut task)?;
        let mut tasks = hub.registry.tasks(id, job_id)?;
        settle(hub, &mut job, &mut tasks)?;
    }
    Ok(step(job, Some(task), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tarball(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut b = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (path, bytes, mode) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(bytes.len() as u64);
            h.set_mode(*mode);
            h.set_entry_type(tar::EntryType::Regular);
            b.append_data(&mut h, path, *bytes).unwrap();
        }
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        b.append_link(&mut link, "escape", "/etc/passwd").unwrap();
        b.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn a_tree_is_its_files_less_what_the_rules_leave_out() {
        let bytes = tarball(&[
            ("src/a.ts", b"export const a = 1;\n", 0o644),
            ("bin/run", b"#!/bin/sh\n", 0o755),
            ("package-lock.json", b"{}", 0o644),
            ("node_modules/x/index.js", b"x", 0o644),
            ("docs/logo.png", b"png", 0o644),
            ("generated/out.ts", b"x", 0o644),
            (".taggartignore", b"generated/\n", 0o644),
        ]);
        let dir = tempfile::tempdir().unwrap();
        unpack(&bytes, dir.path()).unwrap();
        assert!(!dir.path().join("escape").exists(), "links are left out");
        let pack = tree(dir.path()).unwrap();
        let mut names = Vec::new();
        for e in tar::Archive::new(pack.as_slice()).entries().unwrap() {
            let e = e.unwrap();
            names.push((e.path().unwrap().display().to_string(), e.header().mode().unwrap()));
        }
        assert_eq!(names, [(".taggartignore".to_string(), 0o644), ("bin/run".into(), 0o755), ("src/a.ts".into(), 0o644)]);

        let again = tempfile::tempdir().unwrap();
        unpack(&bytes, again.path()).unwrap();
        assert_eq!(tree(again.path()).unwrap(), pack, "the same tarball packs to the same bytes");
    }

    #[test]
    fn requests_are_checked() {
        let ok = IngestRequest {
            node: "repo:egress-guard".into(),
            rev: "ABCDEF1234567".into(),
            repo: "rfsmart/egress-guard".into(),
            git_ref: "refs/heads/main".into(),
            committed_at: 1_800_000_000,
            sha256: "A".repeat(64),
            size: 10,
        };
        let r = check(ok.clone()).unwrap();
        assert_eq!((r.rev.as_str(), r.sha256.as_str()), ("abcdef1234567", "a".repeat(64).as_str()));
        for bad in [
            IngestRequest { node: "repo:a/b".into(), ..ok.clone() },
            IngestRequest { node: "app:a".into(), ..ok.clone() },
            IngestRequest { node: "repo:".into(), ..ok.clone() },
            IngestRequest { rev: "main".into(), ..ok.clone() },
            IngestRequest { sha256: "00".into(), ..ok.clone() },
            IngestRequest { size: 0, ..ok.clone() },
            IngestRequest { committed_at: 0, ..ok.clone() },
        ] {
            assert!(check(bad.clone()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn queue_ids_are_what_sqs_takes() {
        assert_eq!(sqs_id("ai-platform/repo:core"), "ai-platform/repo:core");
        let long = format!("s/{}", "x".repeat(200));
        assert_eq!(sqs_id(&long).len(), 64);
        assert_eq!(sqs_id("a b").len(), 64);
    }
}
