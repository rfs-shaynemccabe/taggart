//! The wasmtime component host for law packages (README D12, D14, `grammar/host`).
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
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap};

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
    type Input: Serialize + DeserializeOwned + Clone;
    type Output;

    #[doc(hidden)]
    fn call(pkg: &wit::LawPackage, store: &mut Store<CallState>, law: &str, input: &Self::Input) -> Raw<Self::Output>;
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
        ($name:ident, $hook:literal, $input:ty, $output:ty, |$pkg:ident, $store:ident, $law:ident, $inp:ident| $body:expr) => {
            pub struct $name;

            impl Entry for $name {
                const HOOK: &'static str = $hook;
                type Input = $input;
                type Output = $output;

                fn call($pkg: &wit::LawPackage, $store: &mut Store<CallState>, $law: &str, $inp: &$input) -> Raw<$output> {
                    $body
                }
            }
        };
    }

    entry!(Parse, "parse", ParseInput, ParseOutput, |p, s, law, i| converted(
        failed(p.taggart_law_parse().call_evaluate(s, law, &conv::to_parse_input(i))),
        conv::from_parse_output
    ));
    entry!(Key, "key", KeyInput, KeyOutput, |p, s, law, i| converted(
        failed(p.taggart_law_key().call_evaluate(s, law, &conv::to_key_input(i))),
        |o| Ok(conv::from_key_output(o))
    ));
    entry!(Register, "register", Declaration, Verdict, |p, s, law, i| converted(
        failed(p.taggart_law_register().call_evaluate(s, law, &conv::to_declaration(i))),
        conv::from_register_verdict
    ));
    entry!(Rank, "fire", FireInput, Modality, |p, s, law, i| converted(
        failed(p.taggart_law_fire().call_rank(s, law, &conv::to_fire_input(i))),
        |m| Ok(conv::from_modality(m))
    ));
    entry!(Confidence, "fire", FireInput, taggart_model::Confidence, |p, s, law, i| failed(
        p.taggart_law_fire().call_confidence(s, law, &conv::to_fire_input(i))
    ));
    entry!(Confront, "confront", ConfrontInput, ConfrontOutput, |p, s, law, i| converted(
        failed(p.taggart_law_confront().call_evaluate(s, law, &conv::to_confront_input(i))),
        conv::from_confront_output
    ));
    entry!(Admit, "admit", AdmitInput, Verdict, |p, s, law, i| converted(
        failed(p.taggart_law_admit().call_evaluate(s, law, &conv::to_admit_input(i))),
        conv::from_admit_verdict
    ));
    entry!(Support, "commit", CommitInput, Existence, |p, s, law, i| converted(
        failed(p.taggart_law_commit().call_support(s, law, &conv::to_commit_input(i))),
        |o| Ok(conv::from_existence(o))
    ));
    entry!(Visibility, "commit", CommitInput, ValidTime, |p, s, law, i| converted(
        failed(p.taggart_law_commit().call_visibility(s, law, &conv::to_commit_input(i))),
        |o| Ok(conv::from_valid_time(o))
    ));
    entry!(Replay, "replay", ReplayInput, ReplayCheck, |p, s, law, i| converted(
        failed(p.taggart_law_replay().call_evaluate(s, law, &conv::to_replay_input(i))),
        |o| Ok(conv::from_replay_check(o))
    ));
    entry!(Belief, "resolve", ResolveInput, taggart_model::io::Belief, |p, s, law, i| converted(
        failed(p.taggart_law_resolve().call_rank(s, law, &conv::to_resolve_input(i))),
        |o| Ok(conv::from_belief(o))
    ));
    entry!(Projection, "resolve", ResolveInput, taggart_model::io::Projection, |p, s, law, i| converted(
        failed(p.taggart_law_resolve().call_project(s, law, &conv::to_resolve_input(i))),
        |o| Ok(conv::from_projection(o))
    ));
    entry!(Freshness, "resolve", FreshnessInput, FreshnessOutput, |p, s, law, i| converted(
        failed(p.taggart_law_resolve().call_freshness(s, law, &conv::to_freshness_input(i))),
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
        let pre = self.linker.instantiate_pre(&component).map_err(|e| LoadError::Invalid(format!("{e:#}")))?;
        let pre = wit::LawPackagePre::new(pre).map_err(|e| LoadError::Invalid(format!("{e:#}")))?;
        Ok(Package { fingerprint: actual, pre: Arc::new(pre) })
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
        // SAFETY: the store, and with it this pointer, is dropped before
        // `provider`'s borrow ends (see `Package::invoke`).
        let provider: *mut (dyn QueryProvider + 'static) = unsafe { std::mem::transmute(provider) };
        let state = CallState {
            provider: ProviderPtr(provider),
            allowed: call.reads.to_vec(),
            reads: Vec::new(),
            limits: StoreLimitsBuilder::new().memory_size(MEMORY_LIMIT).instances(4).build(),
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_fuel(call.fuel).expect("fuel is enabled");
        store
    }
}

/// A verified, compiled law package.
#[derive(Clone)]
pub struct Package {
    fingerprint: String,
    pre: Arc<wit::LawPackagePre<CallState>>,
}

impl Package {
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Runs one law at one entry point.
    pub fn evaluate<E: Entry>(&self, host: &Host, call: Call<'_>, input: &E::Input, q: &mut dyn QueryProvider) -> Outcome<E::Output> {
        let mut store = host.store(&call, q);
        let result = match self.pre.instantiate(&mut store) {
            Ok(instance) => E::call(&instance, &mut store, call.law, input),
            Err(e) => Err(e),
        };
        let fuel_used = call.fuel.saturating_sub(store.get_fuel().unwrap_or(0));
        let reads = std::mem::take(&mut store.data_mut().reads);
        drop(store);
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

// SAFETY: a store lives on one thread for the duration of one call.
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