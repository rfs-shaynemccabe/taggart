//! The daemon's core: one store and its engine, answering `taggart/1`
//! requests one at a time. The socket server and the in-process transport
//! both drive it.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use taggart_engine::ops::OpStatus;
use taggart_engine::{Engine, EngineError, ReadView, RunReport, SubmitOutcome};
use taggart_host::Host;
use taggart_lawbuild::{BuiltLaws, BuiltSource};
use taggart_model::{Claim, ClaimId, Modality, Term, Verdict, Write, STORE_SCOPE, SYSTEM_PRINCIPAL};
use taggart_ports::{Backend, BlobPort, EmbedPort, FactPort, LogPort, LogRecord, ProposalId, Seq, Stores};
use taggart_runner::{LawResolver, Registry, Resolver, Sources, WasiHost};
use taggart_sqlite::{Sqlite, SqliteOptions};
use taggart_wire::{
    self as wire, Candidate, ClaimInput, ClaimRef, Class, Error, ErrorCode, Hello, Note, NoteKind, Outcome, Page, Paged, Reply,
    Request, Response, Status, View,
};

use crate::convert;
use crate::paging::{self, Cursor};
use crate::echo::{Echo, EchoLog};

/// How the daemon boots: `taggartd`'s flags, which the REPL shares.
#[derive(Clone, Debug)]
pub struct Options {
    pub owner: String,
    pub genesis: bool,
    /// What `file://` specifiers are relative to.
    pub root: PathBuf,
    /// The law and package registry; the workspace's when `None`.
    pub registry: Option<String>,
    /// Embed with bge-small, for embedding checks and early cutoff.
    pub embed: bool,
    /// Use what an earlier build left under `target/`.
    pub prebuilt: bool,
    /// How many refreshes a producer runs at once; the runner's default when `None`.
    pub refresh_concurrency: Option<usize>,
    /// The store's file, reopened if it exists; in memory when `None`.
    pub store: Option<PathBuf>,
    /// Upgrade a store that runs another kernel to the shipped one.
    pub upgrade_kernel: bool,
}

impl Options {
    pub fn new(root: PathBuf) -> Options {
        Options {
            owner: "user:owner".into(),
            genesis: true,
            root,
            registry: None,
            embed: false,
            prebuilt: false,
            refresh_concurrency: None,
            store: None,
            upgrade_kernel: false,
        }
    }

    /// Takes a boot flag and its value from `it`. Paths are relative to
    /// `base`. Returns whether `arg` was one.
    pub fn take_flag(&mut self, arg: &str, it: &mut dyn Iterator<Item = String>, base: &Path) -> Result<bool, String> {
        let mut value = |flag: &str| it.next().ok_or_else(|| format!("{flag} needs a value"));
        match arg {
            "--owner" => self.owner = value(arg)?,
            "--no-genesis" => self.genesis = false,
            "--root" => self.root = base.join(value(arg)?),
            "--registry" => self.registry = Some(value(arg)?),
            "--embed" => self.embed = true,
            "--prebuilt" => self.prebuilt = true,
            "--store" => self.store = Some(base.join(value(arg)?)),
            "--upgrade-kernel" => self.upgrade_kernel = true,
            "--refresh-concurrency" => {
                let n = value(arg)?;
                let n = n.parse::<usize>().ok().filter(|n| *n > 0).ok_or_else(|| format!("--refresh-concurrency takes a positive number, not {n}"))?;
                self.refresh_concurrency = Some(n);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The flags that boot a daemon like this.
    pub fn flags(&self) -> Vec<OsString> {
        let mut f: Vec<OsString> = vec!["--owner".into(), self.owner.clone().into(), "--root".into(), self.root.clone().into()];
        if !self.genesis {
            f.push("--no-genesis".into());
        }
        if let Some(r) = &self.registry {
            f.extend(["--registry".into(), r.into()]);
        }
        if self.embed {
            f.push("--embed".into());
        }
        if self.prebuilt {
            f.push("--prebuilt".into());
        }
        if let Some(n) = self.refresh_concurrency {
            f.extend(["--refresh-concurrency".into(), n.to_string().into()]);
        }
        if let Some(s) = &self.store {
            f.extend(["--store".into(), s.clone().into()]);
        }
        if self.upgrade_kernel {
            f.push("--upgrade-kernel".into());
        }
        f
    }

    pub fn boot(&self) -> wire::Boot {
        wire::Boot {
            owner: self.owner.clone(),
            genesis: self.genesis,
            root: self.root.display().to_string(),
            registry: self.registry.clone(),
            embed: self.embed,
            prebuilt: self.prebuilt,
            refresh_concurrency: self.refresh_concurrency,
        }
    }
}

/// Why a daemon did not boot.
#[derive(Debug)]
pub enum BootError {
    /// Another process holds the store's lock.
    Locked(String),
    Failed(String),
}

impl std::fmt::Display for BootError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BootError::Locked(s) | BootError::Failed(s) => f.write_str(s),
        }
    }
}

impl From<String> for BootError {
    fn from(s: String) -> BootError {
        BootError::Failed(s)
    }
}

/// One connection's session: who it writes as, what it may call, and the
/// chunks it has put.
#[derive(Clone, Debug)]
pub struct ConnState {
    pub principal: String,
    hello_principal: String,
    pub tier: Class,
    pub ready: bool,
    chunks: HashMap<String, Vec<u8>>,
}

impl Default for ConnState {
    fn default() -> ConnState {
        ConnState { principal: String::new(), hello_principal: String::new(), tier: Class::Read, ready: false, chunks: HashMap::new() }
    }
}

/// The most bytes one connection's chunks hold at once.
pub const MAX_CHUNKED: usize = 1 << 30;

/// What a connection's requests are answered as, wherever they go.
#[derive(Clone, Debug)]
pub(crate) struct ConnInfo {
    pub principal: String,
    pub tier: Class,
    pub ready: bool,
}

impl ConnState {
    /// The session a reader answers a connection's read in.
    pub(crate) fn reading(info: &ConnInfo) -> ConnState {
        ConnState { principal: info.principal.clone(), tier: info.tier, ready: info.ready, ..ConnState::default() }
    }

    pub(crate) fn info(&self) -> ConnInfo {
        ConnInfo { principal: self.principal.clone(), tier: self.tier, ready: self.ready }
    }

    fn put_chunk(&mut self, bytes: Vec<u8>) -> Result<(String, u64), Error> {
        let sha = taggart_model::sha256_hex(&bytes);
        let size = bytes.len() as u64;
        let held: usize = self.chunks.values().map(Vec::len).sum();
        if !self.chunks.contains_key(&sha) && held + bytes.len() > MAX_CHUNKED {
            return Err(Error::bad_request(format!("this connection already holds {held} bytes of chunks, and holds at most {MAX_CHUNKED}"))
                .hint("record the content the chunks so far make up, which releases them, then put the rest"));
        }
        self.chunks.insert(sha.clone(), bytes);
        Ok((sha, size))
    }

    /// The bytes of `content`, its chunks joined in order.
    fn bytes(&self, content: &wire::Content) -> Result<Vec<u8>, Error> {
        let wire::Content::Chunks(shas) = content else { return content.bytes().map_err(Error::bad_request) };
        let mut out = Vec::new();
        for sha in shas {
            let chunk = self.chunks.get(sha).ok_or_else(|| {
                Error::not_found(format!("this connection holds no chunk {sha}"))
                    .hint("put it with `put_chunk`; chunks last only as long as the connection they were put on")
            })?;
            out.extend_from_slice(chunk);
        }
        Ok(out)
    }

    /// Lets go of the chunks `content` names, once it is recorded.
    fn release(&mut self, content: &wire::Content) {
        if let wire::Content::Chunks(shas) = content {
            for sha in shas {
                self.chunks.remove(sha);
            }
        }
    }
}

/// How many `request_key` responses the daemon remembers.
const REMEMBERED: usize = 1024;

/// Sources run under `options`' limits.
fn sources(resolver: Resolver, wasi: Arc<WasiHost>, options: &Options) -> Sources {
    let mut s = Sources::new(resolver, wasi);
    if let Some(n) = options.refresh_concurrency {
        s.limits.producer_concurrency = n.max(1);
    }
    s
}

type Embedder = Arc<dyn EmbedPort + Send + Sync>;

/// `--embed`'s embedder: bge-small, or with `TAGGARTD_EMBEDDER=hash` the
/// word-hashing one the tests use, which needs no model.
fn embedder() -> Result<Embedder, String> {
    if std::env::var("TAGGARTD_EMBEDDER").is_ok_and(|v| v == "hash") {
        return Ok(Arc::new(taggart_ports::memory::HashEmbedder::default()));
    }
    model_embedder()
}

#[cfg(feature = "embed")]
fn model_embedder() -> Result<Embedder, String> {
    let bge = taggart_embed::Bge::cached().map_err(|e| format!("loading the embedding model: {e:#}"))?;
    Ok(Arc::new(bge))
}

#[cfg(not(feature = "embed"))]
fn model_embedder() -> Result<Embedder, String> {
    Err("--embed needs taggart built with `--features embed`".into())
}

/// Every `{{package}}` and `{{source-kind}}` placeholder in `text`, stamped
/// with its fingerprint.
pub fn stamp(text: &str, built: &[BuiltLaws], sources: &[BuiltSource]) -> String {
    taggart_lawbuild::stamp_sources(&taggart_lawbuild::stamp(text, built), sources)
}

/// Takes the store's lock, which makes this process its one writer.
fn lock(store: &Path) -> Result<File, BootError> {
    let path = wire::paths::lock(store);
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| BootError::Failed(format!("{}: {e}", path.display())))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(BootError::Locked(format!(
            "{} is open in another taggartd or taggart (its lock {} is held)",
            store.display(),
            path.display()
        ))),
        Err(std::fs::TryLockError::Error(e)) => Err(BootError::Failed(format!("{}: {e}", path.display()))),
    }
}

/// Opens the store: boots the shipped kernel from laws vendored through
/// `laws` into a new one, or reopens the file `options.store` names.
fn open(built: &[BuiltLaws], laws: &LawResolver, host: &Arc<Host>, options: &Options, embedder: Option<&Embedder>) -> Result<Engine<Sqlite>, String> {
    let stores = match &options.store {
        Some(path) => Sqlite::open_path(path, SqliteOptions::default()).map_err(|e| format!("{}: {e}", path.display()))?,
        None => Sqlite::open(),
    };
    open_in(stores, built, laws, host, options, embedder)
}

fn open_in(
    stores: Stores<Sqlite>,
    built: &[BuiltLaws],
    laws: &LawResolver,
    host: &Arc<Host>,
    options: &Options,
    embedder: Option<&Embedder>,
) -> Result<Engine<Sqlite>, String> {
    let kernel = stamp(taggart_kernel::kernel_text(), built, &[]);
    let vendored = laws.vendor(&kernel);
    if !vendored.ok() {
        return Err(format!("vendoring {}: {}", taggart_kernel::LABEL, vendored.why()));
    }
    let reopened = stores.log.head() > 0;
    let source = Box::new(laws.source());
    let opened = if options.upgrade_kernel {
        Engine::open_upgrading(stores, host.clone(), source, taggart_kernel::LABEL, &kernel).map(|(engine, upgrade)| {
            if let Some(u) = upgrade {
                println!("taggartd: {u}");
            }
            engine
        })
    } else {
        Engine::open(stores, host.clone(), source, taggart_kernel::LABEL, &kernel)
    };
    let mut engine = opened.map_err(|e| match e {
        EngineError::KernelChanged { .. } => format!("reopening the store failed: {e}; --upgrade-kernel upgrades it"),
        _ if reopened => format!("reopening the store failed: {e}"),
        _ => format!("bootstrap failed: {e}"),
    })?;
    if let Some(e) = embedder {
        engine.set_embedder(e.clone());
    }
    if options.genesis && !reopened {
        let o = genesis(&mut engine, &options.owner);
        if let SubmitOutcome::Rejected { law, why, .. } | SubmitOutcome::Held { law, why, .. } = &o {
            return Err(format!("genesis for {}: refused by {law}: {}", options.owner, why.join("; ")));
        }
        if let SubmitOutcome::Blocked { law, .. } = &o {
            return Err(format!("genesis for {}: blocked on {law}", options.owner));
        }
    }
    Ok(engine)
}

fn genesis(engine: &mut Engine<Sqlite>, owner: &str) -> SubmitOutcome {
    let mut claim = Claim::new(Term::node(owner), Modality::Must, "OWNS", Term::node(STORE_SCOPE));
    claim.set_context("kernel-root", &engine.root().hash);
    engine.submit(Write::new(claim, SYSTEM_PRINCIPAL))
}

fn is_hex(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_hexdigit())
}

fn fingerprint(fp: &str) -> &str {
    &fp[..fp.len().min(12)]
}

fn why_suffix(why: &[String]) -> String {
    if why.is_empty() {
        String::new()
    } else {
        format!(": {}", why.join("; "))
    }
}

/// Edit distance, for "did you mean".
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

mod ops;

pub(crate) use ops::Activity;

pub struct Service {
    built: Vec<BuiltLaws>,
    built_sources: Vec<BuiltSource>,
    host: Arc<Host>,
    wasi: Arc<WasiHost>,
    /// Vendors law pins into the cache the engine reads them from.
    laws: LawResolver,
    sources: Sources,
    options: Options,
    engine: Engine<Sqlite>,
    embedder: Option<Embedder>,
    /// The last `rN` recorded for each node.
    revisions: BTreeMap<String, usize>,
    echoes: BTreeMap<String, EchoLog>,
    /// Open connections, for `reset`.
    pub connections: usize,
    /// The highest tier a connection is granted.
    pub max_tier: Class,
    remembered: HashMap<(String, String), Response>,
    remembered_order: VecDeque<(String, String)>,
    /// Set by `shutdown`.
    pub shutdown: bool,
    /// The view the current read answered in, when it took one.
    answered: Option<wire::EffectiveView>,
    /// A reader beside the writer: it answers reads only, and leaves the
    /// sources to the writer.
    reader: bool,
    /// The operations the writer is running.
    ops: ops::Ops,
    _lock: Option<File>,
}

/// What a reader boots from: the writer's configuration, which crosses
/// threads where its engine cannot.
#[derive(Clone)]
pub(crate) struct Seed {
    built: Vec<BuiltLaws>,
    built_sources: Vec<BuiltSource>,
    host: Arc<Host>,
    wasi: Arc<WasiHost>,
    laws: LawResolver,
    resolver: Resolver,
    options: Options,
    embedder: Option<Embedder>,
}

impl Service {
    /// Takes the store's lock, builds and publishes the law packages and
    /// the test sources (or, with `prebuilt`, uses what an earlier build
    /// left), and boots or reopens the store.
    pub fn boot(options: Options) -> Result<Service, BootError> {
        let lock = options.store.as_deref().map(lock).transpose()?;
        let (built, built_sources) = if options.prebuilt {
            taggart_lawbuild::prebuilt().map_err(|e| format!("reading the prebuilt laws and sources: {e:#}"))?
        } else {
            let built = taggart_lawbuild::build_all().map_err(|e| format!("building law packages: {e:#}"))?;
            (built, taggart_lawbuild::build_sources().map_err(|e| format!("building sources: {e:#}"))?)
        };
        let registry = match &options.registry {
            Some(url) => match url.strip_prefix("file://") {
                Some(dir) => Registry::dir(&options.root.join(dir)),
                None => Registry::new(url.as_str()),
            },
            None if options.prebuilt => Registry::dir(&taggart_lawbuild::registry_dir()),
            None => Registry::dir(&taggart_lawbuild::publish_laws(&built).map_err(|e| format!("publishing laws: {e:#}"))?),
        };
        let target = taggart_lawbuild::workspace_root().join("target");
        let host = Arc::new(Host::new().map_err(|e| format!("creating the law host: {e}"))?.with_cache_dir(target.join("law-cache")));
        let wasi = Arc::new(WasiHost::new().map_err(|e| format!("creating the WASI host: {e}"))?);
        let laws = LawResolver::new(registry.clone(), target.join("source-cache"));
        let sources = sources(Resolver::new(target.join("source-cache"), &options.root, registry), wasi.clone(), &options);
        let embedder = if options.embed { Some(embedder()?) } else { None };
        let engine = open(&built, &laws, &host, &options, embedder.as_ref())?;
        let mut service = Service {
            built,
            built_sources,
            host,
            wasi,
            laws,
            sources,
            options,
            engine,
            embedder,
            revisions: BTreeMap::new(),
            echoes: BTreeMap::new(),
            connections: 0,
            max_tier: Class::Operator,
            remembered: HashMap::new(),
            remembered_order: VecDeque::new(),
            shutdown: false,
            answered: None,
            reader: false,
            ops: ops::Ops::default(),
            _lock: lock,
        };
        service.sources.sync(&mut service.engine);
        service.resume_ops();
        Ok(service)
    }

    /// What a reader of this store boots from; `None` for a store in memory,
    /// which only its writer can read.
    pub(crate) fn seed(&self) -> Option<Seed> {
        self.options.store.as_ref()?;
        Some(Seed {
            built: self.built.clone(),
            built_sources: self.built_sources.clone(),
            host: self.host.clone(),
            wasi: self.wasi.clone(),
            laws: self.laws.clone(),
            resolver: self.sources.resolver.clone(),
            options: self.options.clone(),
            embedder: self.embedder.clone(),
        })
    }

    /// A reader over the store `seed`'s writer holds, and the head of the
    /// snapshot it opened at. Its read transaction stays open until
    /// [`Service::end_read`].
    pub(crate) fn boot_reader(seed: Seed) -> Result<(Service, Seq), String> {
        let path = seed.options.store.clone().ok_or("a store in memory has no readers")?;
        let stores = Sqlite::open_reader(&path, SqliteOptions::default())?;
        let at = Sqlite::begin_read(&stores);
        let kernel = stamp(taggart_kernel::kernel_text(), &seed.built, &[]);
        let source = Box::new(seed.laws.source());
        let mut engine = Engine::open_reader(stores, seed.host.clone(), source, taggart_kernel::LABEL, &kernel)
            .map_err(|e| format!("opening a reader: {e}"))?;
        if let Some(e) = &seed.embedder {
            engine.set_embedder(e.clone());
        }
        let service = Service {
            sources: sources(seed.resolver, seed.wasi.clone(), &seed.options),
            built: seed.built,
            built_sources: seed.built_sources,
            host: seed.host,
            wasi: seed.wasi,
            laws: seed.laws,
            options: seed.options,
            engine,
            embedder: seed.embedder,
            revisions: BTreeMap::new(),
            echoes: BTreeMap::new(),
            connections: 0,
            max_tier: Class::Operator,
            remembered: HashMap::new(),
            remembered_order: VecDeque::new(),
            shutdown: false,
            answered: None,
            reader: true,
            ops: ops::Ops::default(),
            _lock: None,
        };
        Ok((service, at))
    }

    /// Commits what the last command wrote, which publishes it to readers.
    pub(crate) fn commit(&mut self) {
        self.engine.sync();
    }

    /// Lets go of the store's write lock while the writer waits for work;
    /// see [`Sqlite::release`]. Only after a commit.
    pub(crate) fn release(&self) {
        Sqlite::release(self.engine.stores());
    }

    /// Takes the write lock again before the writer works.
    pub(crate) fn resume(&self) {
        Sqlite::resume(self.engine.stores());
    }

    /// Calls `hook` after each commit; see [`Sqlite::on_commit`].
    pub(crate) fn on_commit(&self, hook: taggart_sqlite::CommitHook) {
        Sqlite::on_commit(self.engine.stores(), hook);
    }

    /// A reader's next snapshot: the latest commit. Returns its head.
    pub(crate) fn begin_read(&self) -> Seq {
        Sqlite::begin_read(self.engine.stores())
    }

    pub(crate) fn end_read(&self) {
        Sqlite::end_read(self.engine.stores());
    }

    /// Brings a reader to the snapshot [`Service::begin_read`] began, given
    /// the claims written since it last caught up (`None`: any may have been).
    pub(crate) fn catch_up(&mut self, touched: Option<&[ClaimId]>) -> Result<(), String> {
        self.engine.catch_up(|stores| Sqlite::refresh(stores, touched), touched).map_err(|e| e.to_string())
    }

    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Lets go of the operations' workers and commits what the store has
    /// not yet. Running operations carry on at the next boot.
    pub fn close(&mut self) {
        self.stop_ops();
        self.engine.sync();
    }

    fn stamp(&self, text: &str) -> String {
        stamp(text, &self.built, &self.built_sources)
    }

    fn stamped(&self, text: &str, stamp: bool) -> String {
        if stamp {
            self.stamp(text)
        } else {
            text.to_string()
        }
    }

    pub(crate) fn head(&self) -> Seq {
        self.engine.stores().log.head()
    }

    /// Answers one request on a connection.
    pub fn handle(&mut self, conn: &mut ConnState, id: u64, request: Request) -> Response {
        if !conn.ready {
            return match request {
                Request::Hello(h) => self.hello(conn, id, h),
                other => Response::err(
                    id,
                    Error::new(ErrorCode::Protocol, format!("`hello` must come first, not `{}`", other.op()))
                        .hint("send `hello` with the protocol, your principal, and the tier you need"),
                ),
            };
        }
        if let Request::Hello(_) = request {
            return Response::err(id, Error::new(ErrorCode::Protocol, "this connection has already said hello"));
        }
        let class = request.class();
        if class > conn.tier {
            return Response::err(
                id,
                Error::new(
                    ErrorCode::Forbidden,
                    format!("`{}` is a {} operation, and this connection is {}", request.op(), class.name(), conn.tier.name()),
                )
                .hint("this operation is not available to you; ask the store's operator"),
            );
        }
        let key = request.request_key().map(|k| (conn.principal.clone(), k.to_string()));
        if let Some(r) = key.as_ref().and_then(|k| self.remembered.get(k)) {
            let mut r = r.clone();
            r.id = id;
            r.replayed = true;
            return r;
        }
        let started = self.head();
        let warned = self.engine.warnings().len();
        self.answered = None;
        let result = self.exec(conn, request, started);
        let view = (class == Class::Read)
            .then(|| self.answered.take().unwrap_or(wire::EffectiveView { branch: None, as_of: None, head: self.head() }));
        let synced = self.engine.warnings().len();
        if !self.reader {
            self.sources.sync(&mut self.engine);
        }
        let response = match result {
            Ok(reply) => {
                let mut r = Response::ok(id, reply);
                r.view = view;
                r.notes = self.notes(warned, synced);
                r
            }
            Err(e) => Response::err(id, e),
        };
        if let (Some(k), None) = (key, &response.error) {
            self.remember(k, response.clone());
        }
        response
    }

    fn remember(&mut self, key: (String, String), response: Response) {
        if self.remembered.insert(key.clone(), response).is_none() {
            self.remembered_order.push_back(key);
        }
        while self.remembered_order.len() > REMEMBERED {
            if let Some(old) = self.remembered_order.pop_front() {
                self.remembered.remove(&old);
            }
        }
    }

    /// The warnings raised since `warned` (those after `synced` came from
    /// syncing the sources), then what the echo producers were delivered.
    fn notes(&mut self, warned: usize, synced: usize) -> Vec<Note> {
        let mut notes: Vec<Note> = (self.engine.warnings().iter().enumerate().skip(warned))
            .map(|(i, w)| Note { kind: if i < synced { NoteKind::Warning } else { NoteKind::Health }, text: w.clone() })
            .collect();
        for log in self.echoes.values() {
            notes.extend(log.lock().unwrap().drain(..).map(|text| Note { kind: NoteKind::Echo, text }));
        }
        notes
    }

    fn hello(&mut self, conn: &mut ConnState, id: u64, h: Hello) -> Response {
        if h.protocol != wire::PROTOCOL {
            return Response::err(
                id,
                Error::new(ErrorCode::Protocol, format!("this daemon speaks {}, not {}", wire::PROTOCOL, h.protocol))
                    .hint("use a client and a taggartd of the same version"),
            );
        }
        conn.principal = h.principal.clone();
        conn.hello_principal = h.principal;
        conn.tier = h.tier.min(self.max_tier);
        conn.ready = true;
        Response::ok(id, Reply::Welcome(self.welcome(conn)))
    }

    pub fn welcome(&self, conn: &ConnState) -> wire::Welcome {
        wire::Welcome {
            protocol: wire::PROTOCOL.into(),
            daemon: format!("taggartd {}", env!("CARGO_PKG_VERSION")),
            pid: std::process::id(),
            tier: conn.tier,
            principal: conn.principal.clone(),
            store: self.options.store.as_ref().map(|p| p.display().to_string()),
            kernel: taggart_kernel::LABEL.into(),
            law_root: self.engine.root().hash,
            head: self.head(),
            boot: self.options.boot(),
        }
    }

    fn exec(&mut self, conn: &mut ConnState, request: Request, started: Seq) -> Result<Reply, Error> {
        let principal = conn.principal.clone();
        Ok(match request {
            Request::Hello(_) => unreachable!("hello is answered before"),
            Request::SetPrincipal { principal } => {
                conn.principal = principal;
                Reply::Done
            }
            Request::Shutdown => {
                self.shutdown = true;
                Reply::Done
            }
            Request::Reset => {
                self.reset()?;
                conn.principal = conn.hello_principal.clone();
                Reply::Done
            }
            Request::Write { claims, stamp, .. } => {
                let mut parsed = Vec::new();
                for c in &claims {
                    parsed.extend(self.claim_input(c, stamp)?);
                }
                let hints = self.relation_hints(&parsed);
                let outcomes: Vec<_> = parsed
                    .into_iter()
                    .map(|c| {
                        let o = self.engine.submit(Write::new(c.clone(), principal.clone()));
                        (o, Some(c))
                    })
                    .collect();
                Reply::Outcomes(self.outcomes(started, outcomes, hints))
            }
            Request::Retract { id, claim, expect, stamp, .. } => {
                let claim = match (id, claim) {
                    (Some(id), None) => {
                        self.full_id(&id)?;
                        let stored = self.engine.stores().facts.claim(&id).ok_or_else(|| Error::not_found(format!("no claim {}", id.0)))?.claim;
                        if let Some(e) = expect {
                            let e = self.single(&ClaimInput::Text(e), stamp)?;
                            let same = |c: &Claim| (c.subject_id(), c.modality, c.relation.clone(), c.object_id());
                            if same(&e) != same(&stored) {
                                return Err(Error::bad_request(format!(
                                    "claim {} is `{}`, not `{}`",
                                    crate::short(&id),
                                    taggart_syntax::print::claim(&stored),
                                    taggart_syntax::print::claim(&e)
                                ))
                                .hint("nothing was retracted; read the claim again (`lookup` or `why`) and retract the one you mean"));
                            }
                        }
                        stored
                    }
                    (None, Some(c)) => {
                        let claim = self.single(&c, stamp)?;
                        let live = (self.engine.find_all(&claim.subject_id(), &claim.relation, &claim.object_id(), true).into_iter())
                            .any(|r| r.key.modality == claim.modality && r.key.contexts.iter().all(|kv| claim.contexts.contains(kv)));
                        if !live {
                            let text = taggart_syntax::print::claim(&claim);
                            return Err(Error::not_found(format!("no live claim `{text}` to retract")).hint(
                                "nothing was retracted; `find` or `lookup` the claim you mean, then retract it by its id with `expect`",
                            ));
                        }
                        claim
                    }
                    _ => return Err(Error::bad_request("`retract` takes an `id` or a `claim`, not both or neither")),
                };
                let o = self.engine.submit(Write::new(claim.clone(), principal).retraction());
                Reply::Outcomes(self.outcomes(started, vec![(o, Some(claim))], Vec::new()))
            }
            Request::Refresh { node, basis, content, .. } => {
                let info = self.engine.freshness(&node).ok_or_else(|| Error::not_found(format!("{node} is not derived by any recipe")))?;
                if info.basis != basis {
                    return Err(Error::new(
                        ErrorCode::Stale,
                        format!("{node} is advertised at basis {}, not {}", fingerprint(&info.basis), fingerprint(&basis)),
                    )
                    .hint(
                        "its inputs moved on since that basis: read `freshness` for the current contract and recompute the content \
                         from it; content computed from the old basis will not make the node fresh",
                    ));
                }
                let bytes = conn.bytes(&content)?;
                let outcomes = self.engine.refresh(&principal, &node, &basis, &bytes).map_err(|e| Error::engine(e.to_string()))?;
                conn.release(&content);
                Reply::Outcomes(self.outcomes(started, outcomes.into_iter().map(|o| (o, None)).collect(), Vec::new()))
            }
            Request::Settle { session, scope } => {
                let o = self.engine.settle_scope(&session, &scope).map_err(|e| Error::engine(e.to_string()))?;
                Reply::Outcomes(self.outcomes(started, vec![(o, None)], Vec::new()))
            }
            Request::RunJobs => self.start_run_jobs(conn, started)?,
            Request::Install { label, text, stamp } => {
                let text = self.stamped(&text, stamp);
                let laws = match self.engine.registry() {
                    Some(base) => self.laws.with_registry(Registry::new(base)),
                    None => self.laws.clone(),
                };
                let not_vendored =
                    laws.vendor(&text).failed.iter().map(|(law, why)| wire::NotVendored { law: law.clone(), why: why.to_string() }).collect();
                let outcomes = self.engine.install(&label, &principal, &text).map_err(|e| Error::engine(format!("install {label}: {e}")))?;
                let outcomes = self.outcomes(started, outcomes.into_iter().map(|o| (o, None)).collect(), Vec::new());
                Reply::Installed(wire::Installed { not_vendored, outcomes })
            }
            Request::Genesis { principal } => {
                let o = genesis(&mut self.engine, &principal);
                Reply::Outcomes(self.outcomes(started, vec![(o, None)], Vec::new()))
            }
            Request::Tick { ticks } => {
                self.engine.advance_clock(ticks);
                Reply::Done
            }
            Request::SetRef { name, heads } => {
                let pairs: Vec<(&str, &str)> = heads.iter().map(|h| (h.node.as_str(), h.rev.as_str())).collect();
                self.engine.set_ref(&name, &pairs).map_err(|e| Error::engine(e.to_string()))?;
                Reply::Done
            }
            Request::Retain => self.start_retain(conn)?,
            Request::Replay => self.start_replay(conn)?,
            Request::Reindex => self.start_reindex(conn)?,
            Request::Operations { page } => self.operations(&page)?,
            Request::Operation { id } => self.operation(id)?,
            Request::Pause { id } => self.control(conn, id, OpStatus::Paused)?,
            Request::Resume { id } => self.control(conn, id, OpStatus::Running)?,
            Request::Cancel { id } => self.control(conn, id, OpStatus::Cancelled)?,
            Request::PutChunk { content } => {
                let (sha256, size) = conn.put_chunk(conn.bytes(&content)?)?;
                Reply::Chunk { sha256, size }
            }
            Request::RecordRevision { node, rev, content, stamp } => {
                let mut bytes = conn.bytes(&content)?;
                if stamp {
                    if let Ok(text) = std::str::from_utf8(&bytes) {
                        bytes = self.stamp(text).into_bytes();
                    }
                }
                let (rev, unchanged) = self.record(&node, rev, &bytes)?;
                conn.release(&content);
                Reply::Recorded(wire::Recorded { node, rev, unchanged })
            }
            Request::Extract { extractor, node } => self.start_extract(conn, extractor, node, started)?,
            Request::Emit { extractor, node } => {
                let head = self.engine.stores().log.head_revision(&node).ok_or_else(|| Error::not_found(format!("{node} has no revision")))?;
                let rev = head.revision.rev.clone();
                let bytes = (self.engine.stores().blobs.get(&head.revision.content_hash))
                    .ok_or_else(|| Error::not_found(format!("{node}@{rev} has no content; it was evicted")))?;
                let text = String::from_utf8(bytes).map_err(|_| Error::bad_request(format!("{node}@{rev} is not text")))?;
                let emitted = self.parse(&text)?;
                let fingerprint = self.engine.pinned_fingerprint(&extractor).unwrap_or_default();
                let report = self.engine.run_extractor(&extractor, &fingerprint, &node, &rev, emitted.clone());
                self.report(started, extractor, node, rev, report, Some(&emitted))?
            }
            Request::AttachEcho { producer, fingerprint, template } => {
                let log = EchoLog::default();
                let echo = Echo::new(&producer, template, log.clone());
                self.engine.attach_producer(&producer, &fingerprint, Box::new(echo)).map_err(Error::engine)?;
                self.echoes.insert(producer, log);
                Reply::Done
            }
            Request::Detach { producer } => {
                let detached = self.engine.detach_producer(&producer).is_some();
                self.echoes.remove(&producer);
                Reply::Detached { detached }
            }
            Request::Find { view, subject, relation, object, page } => {
                let before = paging::cursor(&page, "find")?;
                let (rv, at) = self.read_view(&view, before.as_ref().map(|c| c.as_of));
                let after = before.as_ref().map(Cursor::number).transpose()?.flatten();
                let (found, more) = self.engine.find_after_in(&rv, &subject, &relation, &object, true, after, paging::limit(&page));
                let items = found.iter().map(|(k, r)| (*k, convert::resolved(r))).collect();
                Reply::Claims(paging::keyed("find", at, before.as_ref(), items, more))
            }
            Request::Get { view, subject, modality, relation, object } => {
                let m = Modality::from_name(&modality).or_else(|| Modality::from_keyword(&modality)).ok_or_else(|| {
                    Error::bad_request(format!("`{modality}` is not a modality"))
                        .hint("use a keyword such as MUST, SHOULD, MAY, LIKELY, or a name such as observed")
                })?;
                let rv = self.read_view(&view, None).0;
                Reply::Claim(self.engine.get_in(&rv, &subject, m, &relation, &object).as_ref().map(convert::resolved))
            }
            Request::About { view, node, page } => {
                let before = paging::cursor(&page, "about")?;
                let (rv, at) = self.read_view(&view, before.as_ref().map(|c| c.as_of));
                let after = before.as_ref().map(Cursor::number).transpose()?.flatten();
                let (found, more) = self.engine.about_after_in(&rv, &node, after, paging::limit(&page));
                let items = found.iter().map(|(k, r)| (*k, convert::resolved(r))).collect();
                Reply::Claims(paging::keyed("about", at, before.as_ref(), items, more))
            }
            Request::Why { claim, stamp } => {
                let id = self.lookup(&claim, stamp)?;
                let w = self.engine.why(&id);
                let mut texts = BTreeMap::new();
                for s in &w.supports {
                    for b in &s.because {
                        if let Some(t) = self.claim_text(b) {
                            texts.insert(b.clone(), t);
                        }
                    }
                }
                Reply::Why(wire::Why {
                    text: self.text_of(&id),
                    id,
                    supports: (w.supports.iter())
                        .map(|s| wire::Support { kind: convert::support_kind(s.kind), via: s.via.clone(), because: s.because.clone() })
                        .collect(),
                    verdicts: w.verdicts.iter().map(|(law, verdict)| wire::Judged { law: law.clone(), verdict: verdict.clone() }).collect(),
                    explanation: w.explanation.clone(),
                    laws: w.laws.iter().map(|l| wire::LawUse { law: l.law.clone(), fingerprint: l.fingerprint.clone() }).collect(),
                    texts,
                    stamps: w.stamps.iter().cloned().collect(),
                })
            }
            Request::Query { pattern, stamp, page } => Reply::Matches(self.query_page(&self.stamped(&pattern, stamp), &page)?),
            Request::Lookup { view, claim, stamp } => {
                let rv = self.read_view(&view, None).0;
                let id = self.lookup_in(&rv, &claim, stamp)?;
                let stored = self.engine.stores().facts.claim(&id).ok_or_else(|| Error::not_found(format!("no claim {}", id.0)))?;
                Reply::Found(wire::Found { text: taggart_syntax::print::claim(&stored.claim), claim: stored.claim, id })
            }
            Request::Rules { page } => Reply::Lines(paging::listing("rules", self.head(), &page, self.engine.rules(), |_, l| l.clone())?),
            Request::Laws => Reply::Laws(self.engine.laws().into_iter().map(convert::law_status).collect()),
            Request::Warnings { page } => Reply::Lines(paging::listing("warnings", self.head(), &page, self.engine.warnings().to_vec(), |i, _| i.to_string())?),
            Request::Held { page } => {
                let held = self.engine.held().iter().map(convert::held).collect();
                Reply::Held(paging::listing("held", self.head(), &page, held, |_, h| h.proposal.to_string())?)
            }
            Request::Blocked => Reply::Blocked(
                self.engine.blocked().into_iter().map(|(p, law)| wire::BlockedProposal { proposal: p.0, law }).collect(),
            ),
            Request::ReviewQueue { queue, page } => {
                let held = self.engine.review_queue(&queue).into_iter().map(convert::held).collect();
                Reply::Held(paging::listing("review_queue", self.head(), &page, held, |_, h| h.proposal.to_string())?)
            }
            Request::Suggested { scope, page } => {
                let found = self.engine.suggested(scope.as_deref());
                let listed = paging::listing("suggested", self.head(), &page, found, |_, r| r.id.0.clone())?;
                let items = (listed.items.iter())
                    .map(|r| wire::Suggestion { resolved: convert::resolved(r), demoted: self.engine.suggestion_reasons(&r.id) })
                    .collect();
                Reply::Suggestions(Paged { items, total: listed.total, next_cursor: listed.next_cursor, complete: listed.complete })
            }
            Request::Closure { page } => {
                Reply::Lines(paging::listing("closure", self.head(), &page, self.engine.closure_findings().to_vec(), |i, _| i.to_string())?)
            }
            Request::Taint { source, page } => Reply::Claims(self.taint_page(&source, &page)?),
            Request::Degraded => Reply::Lines(Paged::all(self.engine.degraded())),
            Request::Calls { page } => {
                let calls = self.engine.calls().iter().map(convert::call).collect();
                Reply::Calls(paging::listing("calls", self.head(), &page, calls, |i, _| i.to_string())?)
            }
            Request::Sources => Reply::Sources(self.sources.status().iter().map(convert::source).collect()),
            Request::Root { label: None } => {
                let root = self.engine.root();
                Reply::Root(wire::RootInfo { hash: root.hash.clone(), chain: self.engine.roots().len(), leaves: root.leaves.iter().map(convert::leaf).collect() })
            }
            Request::Root { label: Some(label) } => {
                let root = self.engine.root();
                let (Some(leaf), Some(proof)) = (root.leaf(&label), root.proof(&label)) else {
                    return Err(Error::not_found(format!("{label} is not in the law root")));
                };
                let verified = taggart_engine::root::verify(&root.hash, leaf, &proof);
                Reply::Proof(wire::LawProof {
                    label: label.clone(),
                    root: root.hash.clone(),
                    index: proof.index,
                    size: proof.size,
                    leaf: convert::leaf(leaf),
                    path: proof.hex(),
                    verified,
                })
            }
            Request::ResolvePin { package, export, range } => {
                let pinning = (self.engine.laws().into_iter())
                    .map(|l| l.label)
                    .find(|l| self.engine.law_pin(l).is_some_and(|p| p.package == package && p.export == export));
                let (laws, engine) = (&self.laws, &mut self.engine);
                let pin = match &pinning {
                    Some(label) => laws.resolve_where(&package, &export, &range, |p| engine.check_upgrade(label, p)),
                    None => laws.resolve(&package, &export, &range),
                }
                .map_err(|e| Error::new(ErrorCode::Refused, e.to_string()))?;
                Reply::Pin(wire::PinInfo { accepted_by: pinning, pin: pin.to_string() })
            }
            Request::Log { tail, page } => {
                let before = paging::cursor(&page, "log")?;
                let at = before.as_ref().map_or_else(|| self.head(), |c| c.as_of);
                let offset = before.as_ref().map(Cursor::number).transpose()?.flatten().unwrap_or(0) as usize;
                // Sequence numbers run from 1 to the head without gaps, so a
                // page is read by its bounds rather than by reading the log.
                let first = tail.map_or(0, |t| at.saturating_sub(t as Seq));
                let total = (at - first) as usize;
                let limit = paging::limit(&page);
                let from = first + offset.min(total) as Seq;
                let upto = (from + limit as Seq).min(at);
                let text_of = |id: &ClaimId| self.text_of(id);
                let items = self.engine.stores().log.between(from, upto).into_iter().map(|(seq, r)| convert::log_entry(seq, r, &text_of)).collect();
                let next_cursor = (offset + limit < total).then(|| {
                    let served = offset + limit;
                    Cursor { op: "log".into(), as_of: at, key: Some(served.to_string()), served, scan: None }.encode()
                });
                Reply::Log(Paged { items, total, next_cursor, complete: true })
            }
            Request::Deliveries { producer, page } => {
                let items = self.engine.pending_deliveries(&producer).iter().map(convert::delivery).collect();
                Reply::Deliveries(paging::listing("deliveries", self.head(), &page, items, |_, d| d.seq.to_string())?)
            }
            Request::Freshness { node } => {
                let freshness = self.engine.freshness(&node).ok_or_else(|| Error::not_found(format!("{node} is not derived by any recipe")))?;
                let contract = self.engine.contract(&principal, &node).map(convert::contract);
                Reply::Freshness { freshness, contract }
            }
            Request::LastRun { extractor, node } => Reply::LastRun {
                head: self.engine.stores().log.head_revision(&node).map(|r| r.revision.rev),
                rev: self.engine.last_run(&extractor, &node).map(|(rev, _)| rev),
            },
            Request::Stale { page } => {
                let before = paging::cursor(&page, "stale")?;
                let (found, more) = self.engine.stale_after(before.as_ref().and_then(|c| c.key.as_deref()), paging::limit(&page));
                let items = found.into_iter().map(|f| (f.node.clone(), f)).collect();
                Reply::Stale(paging::keyed("stale", self.head(), before.as_ref(), items, more))
            }
            Request::Head => Reply::Head { seq: self.head() },
            Request::Search { text, k, types } => {
                let k = k.unwrap_or(10).clamp(1, 100);
                let hits = self.engine.search(&text, k, &types).map_err(|e| {
                    Error::bad_request(e).hint("search reads what kernel/search indexed: a taggartd started with --embed, after `run_jobs` or `reindex`")
                })?;
                Reply::Hits(hits.into_iter().map(convert::hit).collect())
            }
            Request::Check { text, principal: whom, stamp } => {
                let parsed = self.parse_spanned(&self.stamped(&text, stamp))?;
                let whom = whom.unwrap_or_else(|| principal.clone());
                let claims: Vec<Claim> = parsed.iter().map(|p| p.claim.clone()).collect();
                let mut hints = self.relation_hints(&claims).into_iter();
                let checked = parsed
                    .into_iter()
                    .map(|p| {
                        let check = self.engine.check(Write::new(p.claim.clone(), whom.clone()));
                        let judged = if check.outcome.is_committed() { check.judged } else { Vec::new() };
                        let outcome = outcome(check.outcome, Some(p.claim), judged, hints.next().unwrap_or_default());
                        wire::Checked { span: p.span, outcome }
                    })
                    .collect();
                Reply::Checked(checked)
            }
        })
    }

    /// Deletes the store and boots a new one in its place.
    fn reset(&mut self) -> Result<(), Error> {
        if self.connections > 1 {
            return Err(Error::new(ErrorCode::Busy, format!("{} other connections are open", self.connections - 1))
                .hint("reset only when this is the store's one client")
                .retryable());
        }
        self.stop_ops();
        self.ops = ops::Ops::default();
        if let Some(path) = self.options.store.clone() {
            let scratch = open_in(Sqlite::open(), &self.built, &self.laws, &self.host, &self.options, self.embedder.as_ref()).map_err(Error::engine)?;
            drop(std::mem::replace(&mut self.engine, scratch));
            Sqlite::remove(&path).map_err(|e| Error::engine(format!("{}: {e}", path.display())))?;
        }
        self.engine = open(&self.built, &self.laws, &self.host, &self.options, self.embedder.as_ref()).map_err(Error::engine)?;
        self.sources = sources(self.sources.resolver.clone(), self.wasi.clone(), &self.options);
        self.revisions.clear();
        self.echoes.clear();
        self.remembered.clear();
        self.remembered_order.clear();
        Ok(())
    }

    /// A page of a query's rows. The rows are found once, on the first
    /// page, and kept for the pages after it.
    fn query_page(&self, pattern: &str, page: &Page) -> Result<Paged<wire::QueryRow>, Error> {
        let before = paging::cursor(page, "query")?;
        let scan = paging::resume(before.as_ref(), "query", pattern, self.head(), || {
            let rows = self.engine.query(pattern).map_err(Error::bad_request)?;
            Ok(paging::Body::Rows(rows.into_iter().map(|r| wire::QueryRow { bindings: r.bindings, claims: r.claims }).collect()))
        })?;
        let paging::Body::Rows(rows) = &scan.body else { unreachable!("a query scan holds rows") };
        let start = before.as_ref().map(Cursor::number).transpose()?.flatten().unwrap_or(0) as usize;
        let start = start.min(rows.len());
        let end = (start + paging::limit(page)).min(rows.len());
        let next_cursor = (end < rows.len()).then(|| {
            let id = before.as_ref().and_then(|c| c.scan.clone()).filter(|id| paging::kept(id).is_some()).unwrap_or_else(|| paging::keep(scan.clone()));
            Cursor { op: "query".into(), as_of: scan.as_of, key: Some(end.to_string()), served: end, scan: Some(id) }.encode()
        });
        Ok(Paged { items: rows[start..end].to_vec(), total: rows.len(), next_cursor, complete: true })
    }

    /// A page of a taint closure. The walk goes only as far as the page
    /// needs, and is kept for the pages after it; until it ends, `total`
    /// counts what it has found.
    fn taint_page(&self, selector: &str, page: &Page) -> Result<Paged<wire::Resolved>, Error> {
        let before = paging::cursor(page, "taint")?;
        let scan = paging::resume(before.as_ref(), "taint", selector, self.head(), || {
            Ok(paging::Body::Taint(Mutex::new(self.engine.taint_walk(selector))))
        })?;
        let paging::Body::Taint(walk) = &scan.body else { unreachable!("a taint scan holds a walk") };
        let mut walk = walk.lock().unwrap();
        let view = match &before {
            Some(c) => ReadView::as_of(c.as_of),
            None => ReadView::default(),
        };
        let want = paging::limit(page);
        let mut at = before.as_ref().map(Cursor::number).transpose()?.flatten().unwrap_or(0) as usize;
        let mut items = Vec::new();
        let mut more = false;
        loop {
            if at >= walk.found.len() {
                self.engine.taint_more(&mut walk, at + want.max(64));
                if at >= walk.found.len() {
                    break;
                }
            }
            if let Some(r) = self.engine.resolve_in(&view, &walk.found[at], true) {
                if items.len() == want {
                    more = true;
                    break;
                }
                items.push(convert::resolved(&r));
            }
            at += 1;
        }
        let served = before.as_ref().map_or(0, |c| c.served) + items.len();
        let next_cursor = more.then(|| {
            let id = before.as_ref().and_then(|c| c.scan.clone()).filter(|id| paging::kept(id).is_some()).unwrap_or_else(|| paging::keep(scan.clone()));
            Cursor { op: "taint".into(), as_of: scan.as_of, key: Some(at.to_string()), served, scan: Some(id) }.encode()
        });
        let complete = walk.done();
        let total = if complete { served + walk.found.len().saturating_sub(at) } else { served + usize::from(more) };
        Ok(Paged { items, total, next_cursor, complete })
    }

    /// The engine's view for `view`; a later page reads as of `pinned`,
    /// where the first page did. Returns the view and the position later
    /// pages read at. Records the view as the one the read answered in.
    fn read_view(&mut self, view: &View, pinned: Option<Seq>) -> (ReadView, Seq) {
        let as_of = view.as_of.or(pinned);
        let rv = ReadView { branch: view.branch.clone(), as_of };
        self.answered = Some(wire::EffectiveView { branch: rv.branch.clone(), as_of: rv.as_of, head: self.head() });
        (rv, as_of.unwrap_or_else(|| self.head()))
    }

    fn claim_text(&self, id: &ClaimId) -> Option<String> {
        self.engine.stores().facts.claim(id).map(|s| taggart_syntax::print::claim(&s.claim))
    }

    /// A claim's text, or its short id when it is not stored.
    fn text_of(&self, id: &ClaimId) -> String {
        self.claim_text(id).unwrap_or_else(|| format!("[{}]", crate::short(id)))
    }

    fn candidates(&self, ids: &[ClaimId]) -> Vec<Candidate> {
        ids.iter().map(|id| Candidate { id: id.clone(), text: self.text_of(id) }).collect()
    }

    fn full_id(&self, id: &ClaimId) -> Result<(), Error> {
        if id.0.len() == 64 && is_hex(&id.0) {
            return Ok(());
        }
        Err(Error::bad_request(format!("`{}` is not a full claim id", id.0))
            .hint("writes take the full 64-character id; `lookup` finds it from a prefix or the claim's text"))
    }

    fn parse(&self, text: &str) -> Result<Vec<Claim>, Error> {
        Ok(self.parse_spanned(text)?.into_iter().map(|p| p.claim).collect())
    }

    fn parse_spanned(&self, text: &str) -> Result<Vec<taggart_model::io::ParsedClaim>, Error> {
        taggart_syntax::parse_claims(text).map_err(|e| {
            Error::bad_request(e.to_string()).hint(format!(
                "line {}, column {}: {}. Claim text is `SUBJECT MODALITY RELATION OBJECT`, one claim a line, such as \
                 `mod:a MUST REQUIRES cap:x`; or send the claim's parts as an object",
                e.span.line, e.span.col, e.message
            ))
        })
    }

    /// The claims a claim input names.
    fn claim_input(&self, input: &ClaimInput, stamp: bool) -> Result<Vec<Claim>, Error> {
        match input {
            ClaimInput::Text(t) => self.parse(&self.stamped(t, stamp)),
            ClaimInput::Structured(s) => {
                let m = Modality::from_keyword(&s.modality).or_else(|| Modality::from_name(&s.modality)).ok_or_else(|| {
                    Error::bad_request(format!("`{}` is not a modality", s.modality))
                        .hint("use a keyword such as MUST, SHOULD, MAY, LIKELY, or a name such as observed")
                })?;
                let keyword = m.keyword().map(|k| format!(" {k}")).unwrap_or_default();
                let text = self.stamped(&format!("{}{keyword} {} {}", s.subject, s.relation, s.object), stamp);
                let mut cs = self.parse(&text)?;
                if cs.len() != 1 {
                    return Err(Error::bad_request(format!("`{text}` is {} claims, not one", cs.len())));
                }
                let mut c = cs.remove(0);
                c.modality = m;
                for (k, v) in &s.context {
                    c.set_context(k, v);
                }
                Ok(vec![c])
            }
        }
    }

    fn single(&self, input: &ClaimInput, stamp: bool) -> Result<Claim, Error> {
        let mut cs = self.claim_input(input, stamp)?;
        match cs.len() {
            1 => Ok(cs.remove(0)),
            n => {
                let text = match input {
                    ClaimInput::Text(t) => t.clone(),
                    ClaimInput::Structured(s) => format!("{} {} {} {}", s.subject, s.modality, s.relation, s.object),
                };
                Err(Error::bad_request(format!("`{text}` is {n} claims, not one")))
            }
        }
    }

    /// The one claim a reference names, at the head.
    fn lookup(&self, r: &ClaimRef, stamp: bool) -> Result<ClaimId, Error> {
        self.lookup_in(&ReadView::default(), r, stamp)
    }

    /// The one claim a reference names: a stored claim by its id or a
    /// prefix, or by its text a claim live in `view`.
    fn lookup_in(&self, view: &ReadView, r: &ClaimRef, stamp: bool) -> Result<ClaimId, Error> {
        match r {
            ClaimRef::Id(id) => {
                self.full_id(id)?;
                if self.engine.stores().facts.claim(id).is_none() {
                    return Err(Error::not_found(format!("no claim {}", id.0)));
                }
                Ok(id.clone())
            }
            ClaimRef::Prefix(p) => {
                let p = p.trim();
                if p.len() < 4 || !is_hex(p) {
                    return Err(Error::bad_request(format!("`{p}` is not an id prefix")).hint("a prefix is at least 4 hex characters"));
                }
                let p = p.to_ascii_lowercase();
                let hits: Vec<ClaimId> = self.engine.stores().facts.claims().into_iter().filter(|id| id.as_str().starts_with(&p)).collect();
                match hits.len() {
                    1 => Ok(hits[0].clone()),
                    0 => Err(Error::not_found(format!("no claim starts with {p}"))),
                    n => Err(Error::new(ErrorCode::Ambiguous, format!("{n} claims start with {p}"))
                        .hint("use one of the candidates' full ids")
                        .candidates(self.candidates(&hits))),
                }
            }
            ClaimRef::Text(t) => {
                let c = self.single(&ClaimInput::Text(t.trim().to_string()), stamp)?;
                let hits: Vec<ClaimId> = (self.engine.find_all_in(view, &c.subject_id(), &c.relation, &c.object_id(), true).into_iter())
                    .filter(|found| found.key.modality == c.modality)
                    .map(|found| found.id)
                    .collect();
                match hits.len() {
                    1 => Ok(hits[0].clone()),
                    0 => Err(Error::not_found(format!("no live claim `{}`", t.trim()))),
                    n => Err(Error::new(ErrorCode::Ambiguous, format!("`{}` matches {n} live claims", t.trim()))
                        .hint("use one of the candidates' full ids")
                        .candidates(self.candidates(&hits))),
                }
            }
        }
    }

    /// For each claim, a hint when its relation is not one the dialect
    /// declares but is close to one that is.
    fn relation_hints(&self, claims: &[Claim]) -> Vec<Vec<String>> {
        let mut declared: Option<BTreeSet<String>> = None;
        claims
            .iter()
            .map(|c| {
                let declared = declared.get_or_insert_with(|| {
                    ["Relation", "Attribute"]
                        .iter()
                        .flat_map(|kind| self.engine.query(&format!("?r MUST IS {kind}")).unwrap_or_default())
                        .filter_map(|row| row.bindings.get("r").cloned())
                        .collect()
                });
                if declared.is_empty() || declared.contains(&c.relation) {
                    return Vec::new();
                }
                let near: Vec<&String> = (declared.iter())
                    .filter(|d| d.eq_ignore_ascii_case(&c.relation) || (c.relation.len() >= 4 && distance(d, &c.relation) <= 2))
                    .collect();
                if near.is_empty() {
                    return Vec::new();
                }
                let near: Vec<&str> = near.iter().map(|s| s.as_str()).collect();
                vec![format!("`{}` is not a relation the dialect declares; did you mean {}?", c.relation, near.join(" or "))]
            })
            .collect()
    }

    /// The caps and demotions logged since `started`, by proposal.
    fn judged(&self, started: Seq) -> BTreeMap<ProposalId, Vec<(String, Verdict)>> {
        let mut by: BTreeMap<ProposalId, Vec<(String, Verdict)>> = BTreeMap::new();
        for (_, r) in self.engine.stores().log.since(started) {
            if let LogRecord::Verdict { proposal, law, verdict } = r {
                if verdict != Verdict::Pass {
                    by.entry(proposal).or_default().push((law, verdict));
                }
            }
        }
        by
    }

    fn outcomes(&self, started: Seq, outcomes: Vec<(SubmitOutcome, Option<Claim>)>, hints: Vec<Vec<String>>) -> Vec<Outcome> {
        let judged = self.judged(started);
        let mut hints = hints.into_iter();
        outcomes
            .into_iter()
            .map(|(o, submitted)| {
                let js = if o.is_committed() { judged.get(&o.proposal()).cloned().unwrap_or_default() } else { Vec::new() };
                outcome(o, submitted, js, hints.next().unwrap_or_default())
            })
            .collect()
    }

    /// Records the next revision of `node` (r1, r2, ...), or `rev`, with
    /// `content`, and whether it was unchanged. A `rev` that is the head
    /// with the same content is unchanged; one recorded with other content
    /// is refused, so a rev names one content. An earlier `rev` becomes the
    /// head again as `rev.N`, as `Engine::record_output` records one.
    fn record(&mut self, node: &str, rev: Option<String>, content: &[u8]) -> Result<(String, bool), Error> {
        if let Some(asked) = rev {
            let hash = taggart_model::sha256_hex(content);
            let log = &self.engine.stores().log;
            let head = log.head_revision(node).map(|h| h.revision);
            if head.as_ref().is_some_and(|h| h.rev == asked && h.content_hash == hash) {
                return Ok((asked, true));
            }
            if log.revision(node, &asked).is_some_and(|r| r.revision.content_hash != hash) {
                return Err(Error::new(ErrorCode::Refused, format!("{node}@{asked} is already recorded with other content")));
            }
            let (mut rev, mut n) = (asked.clone(), 1);
            while log.revision(node, &rev).is_some() {
                n += 1;
                rev = format!("{asked}.{n}");
            }
            let parents: Vec<&str> = head.iter().map(|h| h.rev.as_str()).collect();
            self.engine.record_revision(node, &rev, &parents, content).map_err(|e| Error::engine(e.to_string()))?;
            return Ok((rev, false));
        }
        let n = match self.revisions.get(node) {
            Some(n) => *n,
            None => (self.engine.stores().log.head_revision(node))
                .and_then(|h| h.revision.rev.strip_prefix('r')?.parse().ok())
                .unwrap_or(0),
        };
        let rev = format!("r{}", n + 1);
        let parent = format!("r{n}");
        let parents: Vec<&str> = if n == 0 { vec![] } else { vec![parent.as_str()] };
        self.engine.record_revision(node, &rev, &parents, content).map_err(|e| Error::engine(e.to_string()))?;
        self.revisions.insert(node.to_string(), n + 1);
        Ok((rev, false))
    }

    fn report(
        &self,
        started: Seq,
        extractor: String,
        node: String,
        rev: String,
        report: RunReport,
        emitted: Option<&[Claim]>,
    ) -> Result<Reply, Error> {
        if let Some(why) = &report.refused {
            return Err(Error::new(ErrorCode::Refused, format!("{extractor} was refused: {why}")));
        }
        let aligned = emitted.filter(|e| e.len() == report.outcomes.len());
        let outcomes = (report.outcomes.into_iter().enumerate())
            .map(|(i, o)| (o, aligned.and_then(|e| e.get(i)).cloned()))
            .collect();
        let outcomes = self.outcomes(started, outcomes, Vec::new());
        let retracted = self.outcomes(started, report.retracted.into_iter().map(|o| (o, None)).collect(), Vec::new());
        Ok(Reply::Report(wire::Report { extractor, node, rev, outcomes, retracted }))
    }
}

/// One write's outcome on the wire.
fn outcome(o: SubmitOutcome, submitted: Option<Claim>, judged: Vec<(String, Verdict)>, hints: Vec<String>) -> Outcome {
    let proposal = o.proposal().0;
    let mut out = Outcome {
        status: Status::Committed,
        proposal,
        id: None,
        claim: None,
        submitted,
        law: None,
        queue: None,
        why: Vec::new(),
        judged: Vec::new(),
        changes: Vec::new(),
        hints,
        next: Vec::new(),
    };
    match o {
        SubmitOutcome::Committed { id, claim, .. } => {
            for (law, v) in &judged {
                match v {
                    Verdict::Cap { modality, why } => out.changes.push(format!("capped to {} by {law}{}", modality.name(), why_suffix(why))),
                    Verdict::Demote { tag, why } => out.changes.push(format!("demoted #{tag} by {law}{}", why_suffix(why))),
                    _ => {}
                }
            }
            if !out.changes.is_empty() {
                out.status = Status::CommittedWithChanges;
            }
            out.judged = judged.into_iter().map(|(law, verdict)| wire::Judged { law, verdict }).collect();
            out.id = Some(id);
            out.claim = Some(claim);
        }
        SubmitOutcome::Rejected { law, why, .. } => {
            out.status = Status::Refused;
            out.law = Some(law);
            out.why = why;
        }
        SubmitOutcome::Held { law, queue, why, .. } => {
            out.status = Status::Held;
            out.next.push(wire::Next {
                op: "review_queue".into(),
                why: format!("it waits in {queue} for a reviewer; `held` and `review_queue` list it"),
            });
            out.law = Some(law);
            out.queue = Some(queue);
            out.why = why;
        }
        SubmitOutcome::Blocked { law, .. } => {
            out.status = Status::Blocked;
            out.next.push(wire::Next {
                op: "blocked".into(),
                why: format!("it waits on {law}, which could not be resolved; it re-enters by itself once {law} resolves, so polling before then will not help"),
            });
            out.law = Some(law);
        }
    }
    out
}
