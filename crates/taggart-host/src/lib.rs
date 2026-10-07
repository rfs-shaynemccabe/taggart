//! The wasmtime component host for law packages (ARCHITECTURE D12, D14, `grammar/host`).
//!
//! Loading a package:
//! - checks the sha256 fingerprint over the exact bytes;
//! - allows only the `taggart:law` imports (`types` and `query`), so a law has
//!   no clock, network, filesystem, or randomness;
//! - refuses a component built against another `taggart:law` version (the ABI);
//! - caches compiled code by (fingerprint, wasmtime compatibility hash).
//!
//! Each call gets a fresh instance with a fuel budget and a memory cap, NaNs
//! are canonicalized, and `query` is limited to the shapes the law declares in
//! `HAS reads`. The shapes it actually read are recorded. A trap, fuel
//! exhaustion, or an undeclared read fails that call only (N12).
//!
//! Instances come from a pool of slots reserved once per host: a slot is
//! reset to the package's initial state between calls, so nothing a call
//! leaves behind reaches the next one. The exception is the computing hooks
//! that run on every write (`key`, `support`, `visibility`, `rank`,
//! `confidence`): each package keeps one instance for them between calls,
//! with fuel, reads, and provider set afresh per call, and drops it when a
//! call fails.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};
use taggart_model::io::*;
use taggart_model::query::{Answer, Query};
use taggart_model::{ClaimId, Modality, Verdict};
use wasmtime::component::{Component, HasSelf, Instance, InstancePre, Linker};
use wasmtime::{Config, Engine, PoolingAllocationConfig, Store, StoreLimits, StoreLimitsBuilder, Trap};

pub use taggart_model::wit::{Failure, ABI};

#[doc(hidden)]
pub mod wit {
    wasmtime::component::bindgen!({
        path: "../../wit",
        world: "law-package",
        imports: { default: trappable },
    });
}

taggart_model::wit_conversions!(crate::wit::taggart::law::types);

use wit_conv as conv;

/// The version suffix of every `taggart:law` interface a package may use.
const ABI_VERSION: &str = "@1.0.0";

/// The imports a law package may have.
pub const ALLOWED_IMPORTS: [&str; 2] = ["taggart:law/types@1.0.0", "taggart:law/query@1.0.0"];

/// Default fuel per call. Roughly one unit per wasm instruction.
pub const DEFAULT_FUEL: u64 = 50_000_000;

const MEMORY_LIMIT: usize = 64 << 20;

/// The most law calls in flight at once on one host. Calls nest (a query
/// can run another law) and test binaries share a host across threads.
const POOL: u32 = 128;

/// What one call's instance may hold. A package that needs more fails to
/// load rather than at its first call.
const CORE_INSTANCES: u32 = 4;
const TABLES: u32 = 4;
const TABLE_ELEMENTS: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    #[error("fingerprint mismatch: pinned sha256:{expected}, artifact is sha256:{actual}")]
    FingerprintMismatch { expected: String, actual: String },
    #[error("law packages may import only the taggart:law interfaces; this one imports `{0}`")]
    ForbiddenImport(String),
    #[error("the package was built against `{0}`; this host implements {ABI}")]
    AbiMismatch(String),
    #[error("not a valid law package: {0}")]
    Invalid(String),
}

/// Why a call failed. Every variant rejects the one write being evaluated.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LawError {
    #[error("the law ran out of fuel")]
    OutOfFuel,
    #[error("the law trapped: {0}")]
    Trap(String),
    #[error("the law queried `{0}`, which it does not declare in HAS reads")]
    UndeclaredQuery(String),
    #[error("query `{shape}` failed: {message}")]
    QueryFailed { shape: String, message: String },
    #[error("the law returned an invalid value: {0}")]
    BadOutput(String),
    #[error("{0}")]
    Failure(Failure),
}

/// One `query` a law made.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Read {
    pub shape: String,
    pub bindings: Vec<String>,
}

/// The engine answers a law's queries.
pub trait QueryProvider {
    fn answer(&mut self, query: &Query) -> Result<Answer, String>;
}

/// A provider for laws that declare no reads.
pub struct NoQueries;

impl QueryProvider for NoQueries {
    fn answer(&mut self, query: &Query) -> Result<Answer, String> {
        Err(format!("no store state is available to `{}`", query.shape()))
    }
}

/// What to call and under which limits.
#[derive(Debug, Clone)]
pub struct Call<'a> {
    /// The law's `#export` name.
    pub law: &'a str,
    /// The shapes in the law's `HAS reads`.
    pub reads: &'a [String],
    pub fuel: u64,
}

impl<'a> Call<'a> {
    pub fn new(law: &'a str) -> Call<'a> {
        Call { law, reads: &[], fuel: DEFAULT_FUEL }
    }

    pub fn reads(mut self, reads: &'a [String]) -> Call<'a> {
        self.reads = reads;
        self
    }

    pub fn fuel(mut self, fuel: u64) -> Call<'a> {
        self.fuel = fuel;
        self
    }
}

/// The result of one call, with its recorded read set.
#[derive(Debug, Clone)]
pub struct Outcome<T> {
    pub result: Result<T, LawError>,
    pub reads: Vec<Read>,
    pub fuel_used: u64,
}

type Raw<T> = wasmtime::Result<Result<T, Failure>>;

/// One entry point of the law boundary: a hook, or a part of a computing hook.
pub trait Entry {
    /// The hook this entry serves.
    const HOOK: &'static str;
    /// Whether calls share the package's kept instance.
    const REUSE: bool = false;
    type Input: Serialize + DeserializeOwned + Clone;
    type Output;

    #[doc(hidden)]
    fn call(exports: &Exports, instance: &Instance, store: &mut Store<CallState>, law: &str, input: &Self::Input) -> Raw<Self::Output>;
}

/// Where each `taggart:law` export interface is in a package, found once at
/// load. A call looks up and type-checks only the interface it uses.
#[doc(hidden)]
pub struct Exports {
    parse: wit::exports::taggart::law::parse::GuestIndices,
    key: wit::exports::taggart::law::key::GuestIndices,
    register: wit::exports::taggart::law::register::GuestIndices,
    fire: wit::exports::taggart::law::fire::GuestIndices,
    confront: wit::exports::taggart::law::confront::GuestIndices,
    admit: wit::exports::taggart::law::admit::GuestIndices,
    commit: wit::exports::taggart::law::commit::GuestIndices,
    replay: wit::exports::taggart::law::replay::GuestIndices,
    resolve: wit::exports::taggart::law::resolve::GuestIndices,
}

impl Exports {
    fn new(pre: &InstancePre<CallState>) -> wasmtime::Result<Exports> {
        use wit::exports::taggart::law::*;
        Ok(Exports {
            parse: parse::GuestIndices::new(pre)?,
            key: key::GuestIndices::new(pre)?,
            register: register::GuestIndices::new(pre)?,
            fire: fire::GuestIndices::new(pre)?,
            confront: confront::GuestIndices::new(pre)?,
            admit: admit::GuestIndices::new(pre)?,
            commit: commit::GuestIndices::new(pre)?,
            replay: replay::GuestIndices::new(pre)?,
            resolve: resolve::GuestIndices::new(pre)?,
        })
    }
}

fn failed<T>(r: wasmtime::Result<Result<T, wit::taggart::law::types::Failure>>) -> Raw<T> {
    r.map(|r| r.map_err(conv::from_failure))
}

fn converted<T, U>(r: Raw<T>, f: impl FnOnce(T) -> Result<U, String>) -> Raw<U> {
    r.and_then(|r| match r {
        Ok(v) => f(v).map(Ok).map_err(|e| wasmtime::Error::new(BadOutput(e))),
        Err(e) => Ok(Err(e)),
    })
}

/// The entry points, one per hook and computing part.
pub mod entry {
    use super::*;

    macro_rules! entry {
        ($name:ident, $hook:literal, $input:ty, $output:ty, $iface:ident, |$guest:ident, $store:ident, $law:ident, $inp:ident| $body:expr) => {
            entry!($name, $hook, false, $input, $output, $iface, |$guest, $store, $law, $inp| $body);
        };
        ($name:ident, $hook:literal, $reuse:literal, $input:ty, $output:ty, $iface:ident, |$guest:ident, $store:ident, $law:ident, $inp:ident| $body:expr) => {
            pub struct $name;

            impl Entry for $name {
                const HOOK: &'static str = $hook;
                const REUSE: bool = $reuse;
                type Input = $input;
                type Output = $output;

                fn call(exports: &Exports, instance: &Instance, $store: &mut Store<CallState>, $law: &str, $inp: &$input) -> Raw<$output> {
                    let $guest = exports.$iface.load(&mut *$store, instance)?;
                    $body
                }
            }
        };
    }

    entry!(Parse, "parse", ParseInput, ParseOutput, parse, |g, s, law, i| converted(
        failed(g.call_evaluate(s, law, &conv::to_parse_input(i))),
        conv::from_parse_output
    ));
    entry!(Key, "key", true, KeyInput, KeyOutput, key, |g, s, law, i| converted(
        failed(g.call_evaluate(s, law, &conv::to_key_input(i))),
        |o| Ok(conv::from_key_output(o))
    ));
    entry!(Register, "register", Declaration, Verdict, register, |g, s, law, i| converted(
        failed(g.call_evaluate(s, law, &conv::to_declaration(i))),
        conv::from_register_verdict
    ));
    entry!(Rank, "fire", true, FireInput, Modality, fire, |g, s, law, i| converted(
        failed(g.call_rank(s, law, &conv::to_fire_input(i))),
        |m| Ok(conv::from_modality(m))
    ));
    entry!(Confidence, "fire", true, FireInput, taggart_model::Confidence, fire, |g, s, law, i| failed(
        g.call_confidence(s, law, &conv::to_fire_input(i))
    ));
    entry!(Confront, "confront", ConfrontInput, ConfrontOutput, confront, |g, s, law, i| converted(
        failed(g.call_evaluate(s, law, &conv::to_confront_input(i))),
        conv::from_confront_output
    ));
    entry!(Admit, "admit", AdmitInput, Verdict, admit, |g, s, law, i| converted(
        failed(g.call_evaluate(s, law, &conv::to_admit_input(i))),
        conv::from_admit_verdict
    ));
    entry!(Support, "commit", true, CommitInput, Existence, commit, |g, s, law, i| converted(
        failed(g.call_support(s, law, &conv::to_commit_input(i))),
        |o| Ok(conv::from_existence(o))
    ));
    entry!(Visibility, "commit", true, CommitInput, ValidTime, commit, |g, s, law, i| converted(
        failed(g.call_visibility(s, law, &conv::to_commit_input(i))),
        |o| Ok(conv::from_valid_time(o))
    ));
    entry!(Replay, "replay", ReplayInput, ReplayCheck, replay, |g, s, law, i| converted(
        failed(g.call_evaluate(s, law, &conv::to_replay_input(i))),
        |o| Ok(conv::from_replay_check(o))
    ));
    entry!(Belief, "resolve", ResolveInput, taggart_model::io::Belief, resolve, |g, s, law, i| converted(
        failed(g.call_rank(s, law, &conv::to_resolve_input(i))),
        |o| Ok(conv::from_belief(o))
    ));
    entry!(Projection, "resolve", ResolveInput, taggart_model::io::Projection, resolve, |g, s, law, i| converted(
        failed(g.call_project(s, law, &conv::to_resolve_input(i))),
        |o| Ok(conv::from_projection(o))
    ));
    entry!(Freshness, "resolve", FreshnessInput, FreshnessOutput, resolve, |g, s, law, i| converted(
        failed(g.call_freshness(s, law, &conv::to_freshness_input(i))),
        |o| Ok(conv::from_freshness_output(o))
    ));
}

pub struct Host {
    engine: Engine,
    linker: Linker<CallState>,
    compatibility: u64,
    cache: Mutex<HashMap<String, Component>>,
    cache_dir: Option<PathBuf>,
}

impl Host {
    pub fn new() -> Result<Host, LoadError> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.consume_fuel(true);
        config.cranelift_nan_canonicalization(true);
        config.relaxed_simd_deterministic(true);
        let mut pool = PoolingAllocationConfig::new();
        pool.total_component_instances(POOL)
            .total_core_instances(POOL * CORE_INSTANCES)
            .max_core_instances_per_component(CORE_INSTANCES)
            .total_memories(POOL)
            .max_memories_per_module(1)
            .total_tables(POOL * TABLES)
            .max_tables_per_module(TABLES)
            .table_elements(TABLE_ELEMENTS)
            .max_memory_size(MEMORY_LIMIT);
        config.allocation_strategy(pool);
        let engine = Engine::new(&config).map_err(|e| LoadError::Invalid(e.to_string()))?;

        let mut linker = Linker::new(&engine);
        wit::LawPackage::add_to_linker::<CallState, HasSelf<CallState>>(&mut linker, |s| s)
            .map_err(|e| LoadError::Invalid(e.to_string()))?;

        let mut hasher = DefaultHasher::new();
        engine.precompile_compatibility_hash().hash(&mut hasher);
        Ok(Host {
            engine,
            linker,
            compatibility: hasher.finish(),
            cache: Mutex::new(HashMap::new()),
            cache_dir: None,
        })
    }

    /// Also caches compiled code on disk, shared across processes.
    pub fn with_cache_dir(mut self, dir: impl Into<PathBuf>) -> Host {
        self.cache_dir = Some(dir.into());
        self
    }

    /// Where compiled code is cached on disk, if anywhere.
    pub fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    /// A hash of the wasmtime version and configuration that compiles and
    /// runs laws: code compiled under one runs only under the same.
    pub fn compatibility(&self) -> u64 {
        self.compatibility
    }

    /// Verifies and compiles a law package pinned at `fingerprint` (hex sha256).
    pub fn load(&self, bytes: &[u8], fingerprint: &str) -> Result<Package, LoadError> {
        let actual = hex::encode(Sha256::digest(bytes));
        let expected = fingerprint.trim_start_matches("sha256:");
        if actual != expected {
            return Err(LoadError::FingerprintMismatch { expected: expected.to_string(), actual });
        }
        let component = self.compile(bytes, &actual)?;
        let ty = component.component_type();
        for (name, _) in ty.imports(&self.engine) {
            if !ALLOWED_IMPORTS.contains(&name) {
                if name.starts_with("taggart:law/") {
                    return Err(LoadError::AbiMismatch(name.to_string()));
                }
                return Err(LoadError::ForbiddenImport(name.to_string()));
            }
        }
        for (name, _) in ty.exports(&self.engine) {
            if name.starts_with("taggart:law/") && !name.ends_with(ABI_VERSION) {
                return Err(LoadError::AbiMismatch(name.to_string()));
            }
        }
        let instance = self.linker.instantiate_pre(&component).map_err(|e| LoadError::Invalid(format!("{e:#}")))?;
        let exports = Exports::new(&instance).map_err(|e| LoadError::Invalid(format!("{e:#}")))?;
        let mut store = self.store(&Call::new(""), &mut NoQueries);
        instance.instantiate(&mut store).map_err(|e| LoadError::Invalid(format!("an instance does not fit the host: {e:#}")))?;
        drop(store);
        Ok(Package { fingerprint: actual, pre: Arc::new(Prepared { instance, exports, kept: Mutex::new(None) }) })
    }

    fn compile(&self, bytes: &[u8], fingerprint: &str) -> Result<Component, LoadError> {
        let key = format!("{fingerprint}-{:016x}", self.compatibility);
        if let Some(c) = self.cache.lock().unwrap().get(&key) {
            return Ok(c.clone());
        }
        let cached_file = self.cache_dir.as_ref().map(|d| d.join(format!("{key}.cwasm")));
        if let Some(path) = cached_file.as_ref().filter(|p| p.exists()) {
            // SAFETY: the cache directory holds only files this host serialized,
            // keyed by the engine's compatibility hash.
            if let Ok(c) = unsafe { Component::deserialize_file(&self.engine, path) } {
                self.cache.lock().unwrap().insert(key, c.clone());
                return Ok(c);
            }
        }
        let component = Component::new(&self.engine, bytes).map_err(|e| LoadError::Invalid(format!("{e:#}")))?;
        if let Some(path) = cached_file {
            if let Ok(serialized) = component.serialize() {
                let _ = std::fs::create_dir_all(path.parent().unwrap());
                let tmp = path.with_extension(format!("tmp{}", std::process::id()));
                if std::fs::write(&tmp, serialized).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
        self.cache.lock().unwrap().insert(key, component.clone());
        Ok(component)
    }

    fn store(&self, call: &Call<'_>, provider: &mut dyn QueryProvider) -> Store<CallState> {
        let state = CallState {
            provider: ProviderPtr::NONE,
            allowed: Vec::new(),
            reads: Vec::new(),
            limits: StoreLimitsBuilder::new().memory_size(MEMORY_LIMIT).instances(4).build(),
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        arm(&mut store, call, provider);
        store
    }
}

/// Readies a store for one call: its provider, allowed reads, and fuel.
fn arm(store: &mut Store<CallState>, call: &Call<'_>, provider: &mut dyn QueryProvider) {
    // SAFETY: the pointer is cleared, or the store dropped, before
    // `provider`'s borrow ends (see `Package::evaluate`).
    let provider: *mut (dyn QueryProvider + 'static) = unsafe { std::mem::transmute(provider) };
    let state = store.data_mut();
    state.provider = ProviderPtr(provider);
    state.allowed = call.reads.to_vec();
    state.reads.clear();
    store.set_fuel(call.fuel).expect("fuel is enabled");
}

/// A verified, compiled law package.
#[derive(Clone)]
pub struct Package {
    fingerprint: String,
    pre: Arc<Prepared>,
}

struct Prepared {
    instance: InstancePre<CallState>,
    exports: Exports,
    /// The instance the [`Entry::REUSE`] entries share, while no call holds it.
    kept: Mutex<Option<(Store<CallState>, Instance)>>,
}

impl Package {
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Runs one law at one entry point.
    pub fn evaluate<E: Entry>(&self, host: &Host, call: Call<'_>, input: &E::Input, q: &mut dyn QueryProvider) -> Outcome<E::Output> {
        let kept = if E::REUSE { self.pre.kept.lock().unwrap().take() } else { None };
        let (mut store, instance) = match kept {
            Some((mut store, instance)) => {
                arm(&mut store, &call, q);
                (store, Ok(instance))
            }
            None => {
                let mut store = host.store(&call, q);
                let instance = self.pre.instance.instantiate(&mut store);
                if E::REUSE {
                    // The budget counts from after instantiating, as it does
                    // on a kept instance, so a call fits it either way or neither.
                    store.set_fuel(call.fuel).expect("fuel is enabled");
                }
                (store, instance)
            }
        };
        let result = instance.and_then(|instance| {
            let out = E::call(&self.pre.exports, &instance, &mut store, call.law, input)?;
            Ok((out, instance))
        });
        let fuel_used = call.fuel.saturating_sub(store.get_fuel().unwrap_or(0));
        let reads = std::mem::take(&mut store.data_mut().reads);
        store.data_mut().provider = ProviderPtr::NONE;
        let result = match result {
            Ok((out, instance)) => {
                if E::REUSE {
                    self.pre.kept.lock().unwrap().get_or_insert((store, instance));
                }
                Ok(out)
            }
            Err(e) => Err(e),
        };
        let result = match result {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(failure)) => Err(LawError::Failure(failure)),
            Err(e) => Err(classify(e)),
        };
        Outcome { result, reads, fuel_used }
    }
}

fn classify(e: wasmtime::Error) -> LawError {
    if let Some(u) = e.downcast_ref::<Undeclared>() {
        return LawError::UndeclaredQuery(u.0.clone());
    }
    if let Some(q) = e.downcast_ref::<QueryError>() {
        return LawError::QueryFailed { shape: q.shape.clone(), message: q.message.clone() };
    }
    if let Some(b) = e.downcast_ref::<BadOutput>() {
        return LawError::BadOutput(b.0.clone());
    }
    if e.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel) {
        return LawError::OutOfFuel;
    }
    LawError::Trap(format!("{e:#}"))
}

#[derive(Debug)]
struct Undeclared(String);

impl std::fmt::Display for Undeclared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "undeclared query shape `{}`", self.0)
    }
}

impl std::error::Error for Undeclared {}

#[derive(Debug)]
struct BadOutput(String);

impl std::fmt::Display for BadOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid law output: {}", self.0)
    }
}

impl std::error::Error for BadOutput {}

#[derive(Debug)]
struct QueryError {
    shape: String,
    message: String,
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "query `{}` failed: {}", self.shape, self.message)
    }
}

impl std::error::Error for QueryError {}

struct ProviderPtr(*mut (dyn QueryProvider + 'static));

impl ProviderPtr {
    /// No provider: a store between calls.
    const NONE: ProviderPtr = ProviderPtr(std::ptr::null_mut::<NoQueries>() as *mut (dyn QueryProvider + 'static));
}

// SAFETY: a store is used on one thread at a time, and its provider only
// during a call.
unsafe impl Send for ProviderPtr {}

#[doc(hidden)]
pub struct CallState {
    provider: ProviderPtr,
    allowed: Vec<String>,
    reads: Vec<Read>,
    limits: StoreLimits,
}

impl CallState {
    fn ask(&mut self, query: Query) -> wasmtime::Result<Answer> {
        let shape = query.shape();
        if !self.allowed.iter().any(|entry| query.allowed_by(entry)) {
            return Err(wasmtime::Error::new(Undeclared(shape.to_string())));
        }
        self.reads.push(Read { shape: shape.to_string(), bindings: query.bindings() });
        // SAFETY: see `Host::store`.
        let provider = unsafe { &mut *self.provider.0 };
        provider.answer(&query).map_err(|message| wasmtime::Error::new(QueryError { shape: shape.to_string(), message }))
    }
}

fn mismatch<T>(shape: &str) -> wasmtime::Result<T> {
    Err(wasmtime::Error::new(QueryError { shape: shape.to_string(), message: "the provider answered another shape".into() }))
}

use wit::taggart::law::types as w;

impl wit::taggart::law::types::Host for CallState {}

impl wit::taggart::law::query::Host for CallState {
    fn relation(&mut self, name: String) -> wasmtime::Result<Option<w::RelationInfo>> {
        match self.ask(Query::Relation(name))? {
            Answer::Relation(i) => Ok(i.as_ref().map(conv::to_relation_info)),
            _ => mismatch("relation"),
        }
    }

    fn types(&mut self, node: String) -> wasmtime::Result<Vec<String>> {
        match self.ask(Query::Types(node))? {
            Answer::Types(t) => Ok(t),
            _ => mismatch("types"),
        }
    }

    fn extends(&mut self, a: String, b: String) -> wasmtime::Result<bool> {
        match self.ask(Query::Extends(a, b))? {
            Answer::Extends(x) => Ok(x),
            _ => mismatch("extends"),
        }
    }

    fn grants(&mut self, relation: String) -> wasmtime::Result<Vec<w::GrantInfo>> {
        match self.ask(Query::Grants(relation))? {
            Answer::Grants(g) => Ok(g.iter().map(conv::to_grant_info).collect()),
            _ => mismatch("grants"),
        }
    }

    fn owner(&mut self) -> wasmtime::Result<Option<String>> {
        match self.ask(Query::Owner)? {
            Answer::Owner(o) => Ok(o),
            _ => mismatch("owner"),
        }
    }

    fn existence(&mut self, node: String) -> wasmtime::Result<Option<String>> {
        match self.ask(Query::Existence(node))? {
            Answer::Existence(e) => Ok(e.map(|ClaimId(id)| id)),
            _ => mismatch("existence"),
        }
    }

    fn rules(&mut self) -> wasmtime::Result<Vec<w::RuleGraph>> {
        match self.ask(Query::Rules)? {
            Answer::Rules(r) => Ok(r.iter().map(conv::to_rule_graph).collect()),
            _ => mismatch("rules"),
        }
    }

    fn depth_limit(&mut self) -> wasmtime::Result<Option<u32>> {
        match self.ask(Query::DepthLimit)? {
            Answer::DepthLimit(d) => Ok(d),
            _ => mismatch("depth-limit"),
        }
    }

    fn policy(&mut self, attribute: String) -> wasmtime::Result<Option<String>> {
        match self.ask(Query::Policy(attribute))? {
            Answer::Policy(v) => Ok(v),
            _ => mismatch("policy"),
        }
    }

    fn descends(&mut self, node: String, ancestor: String, descendant: String) -> wasmtime::Result<bool> {
        match self.ask(Query::Descends(node, ancestor, descendant))? {
            Answer::Descends(d) => Ok(d),
            _ => mismatch("descends"),
        }
    }

    fn ancestors(&mut self, node: String, along: String) -> wasmtime::Result<Vec<String>> {
        match self.ask(Query::Ancestors(node, along))? {
            Answer::Ancestors(a) => Ok(a),
            _ => mismatch("ancestors"),
        }
    }

    fn owners(&mut self, scope: String) -> wasmtime::Result<Vec<w::OwnerInfo>> {
        match self.ask(Query::Owners(scope))? {
            Answer::Owners(o) => Ok(o.iter().map(conv::to_owner_info).collect()),
            _ => mismatch("owners"),
        }
    }

    fn lineage(&mut self, node: String, rev: String) -> wasmtime::Result<w::LineageInfo> {
        match self.ask(Query::Lineage(node, rev))? {
            Answer::Lineage(l) => Ok(conv::to_lineage_info(&l)),
            _ => mismatch("lineage"),
        }
    }

    fn source(&mut self, node: String) -> wasmtime::Result<w::SourceInfo> {
        match self.ask(Query::Source(node))? {
            Answer::Source(s) => Ok(conv::to_source_info(&s)),
            _ => mismatch("source"),
        }
    }

    fn assertions(&mut self, claim: String) -> wasmtime::Result<Vec<w::SourceAssertion>> {
        match self.ask(Query::Assertions(claim))? {
            Answer::Assertions(a) => Ok(a.iter().map(conv::to_source_assertion).collect()),
            _ => mismatch("assertions"),
        }
    }

    fn review_load(&mut self, principal: String, scope: String) -> wasmtime::Result<u32> {
        match self.ask(Query::ReviewLoad(principal, scope))? {
            Answer::ReviewLoad(n) => Ok(n),
            _ => mismatch("review-load"),
        }
    }

    fn pinned(&mut self, node: String) -> wasmtime::Result<Vec<String>> {
        match self.ask(Query::Pinned(node))? {
            Answer::Pinned(ids) => Ok(ids.into_iter().map(|id| id.0).collect()),
            _ => mismatch("pinned"),
        }
    }

    fn attr(&mut self, node: String, name: String) -> wasmtime::Result<Vec<String>> {
        match self.ask(Query::Attr(node, name))? {
            Answer::Attr(values) => Ok(values),
            _ => mismatch("attributes"),
        }
    }

    fn freshness(&mut self, node: String) -> wasmtime::Result<Option<w::FreshnessInfo>> {
        match self.ask(Query::Freshness(node))? {
            Answer::Freshness(f) => Ok(f.as_ref().map(conv::to_freshness_info)),
            _ => mismatch("freshness"),
        }
    }

    fn embedding_check(&mut self, node: String, rev: String) -> wasmtime::Result<Option<w::RevisionCheck>> {
        match self.ask(Query::EmbeddingCheck(node, rev))? {
            Answer::EmbeddingCheck(c) => Ok(c.as_ref().map(conv::to_revision_check)),
            _ => mismatch("embedding-check"),
        }
    }

    fn refresh_load(&mut self, principal: String) -> wasmtime::Result<u32> {
        match self.ask(Query::RefreshLoad(principal))? {
            Answer::RefreshLoad(n) => Ok(n),
            _ => mismatch("refresh-load"),
        }
    }
}