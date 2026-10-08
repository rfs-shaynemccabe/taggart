//! Test fixtures for the Taggart engine: the shipped kernel and the fixture
//! dialects with stamped law pins, mock artifact nodes, and a mock extractor.
//!
//! A mock node's revision content is claim text; the mock extractor "reads"
//! a revision by parsing that text, so a scenario states exactly what an
//! extractor would find in each revision.
//!
//! Harnesses run on [`Store`]: the memory backend, or SQLite in memory with
//! the `sqlite` feature. [`Harness::sqlite`] runs one on a SQLite file that
//! [`Harness::reopen`] closes and opens again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use taggart_engine::{Delivery, Engine, LawSource, MemorySource, Producer, ProducerOutput, Resolved, RunReport, SubmitOutcome};
use taggart_host::Host;
use taggart_lawbuild::{BuiltLaws, BuiltSource};
use taggart_model::{Claim, ClaimId, Modality, Term, Write, STORE_SCOPE, SYSTEM_PRINCIPAL};
use taggart_ports::memory::HashEmbedder;
use taggart_ports::{Backend, BlobPort, LogPort, Stores};
use taggart_runner::{LawResolver, Registry, Resolver, Sources, WasiHost};
use taggart_sqlite::{Sqlite, SqliteOptions};

pub mod confluence;
pub mod inference;

pub use taggart_engine;
pub use taggart_model;
pub use taggart_ports;
pub use taggart_runner;
pub use taggart_sqlite;

/// The backend harnesses run on.
#[cfg(not(feature = "sqlite"))]
pub type Store = taggart_ports::memory::Memory;
/// The backend harnesses run on.
#[cfg(feature = "sqlite")]
pub type Store = Sqlite;

/// The store owner in every scenario.
pub const OWNER: &str = "user:owner";
pub const KERNEL: &str = taggart_kernel::LABEL;
pub const DIALECT: &str = "dialect/code";
pub const CAPABILITIES: &str = "cap:x MUST IS Capability\ncap:y MUST IS Capability\ncap:z MUST IS Capability";

/// Built law packages, once per test process (or once per `cargo xtask test`).
pub fn built() -> &'static [BuiltLaws] {
    static BUILT: OnceLock<Vec<BuiltLaws>> = OnceLock::new();
    BUILT.get_or_init(|| taggart_lawbuild::laws_for_tests().expect("building law packages"))
}

pub fn package(name: &str) -> &'static BuiltLaws {
    built().iter().find(|b| b.name == name).unwrap_or_else(|| panic!("no law package {name}"))
}

/// One host for the process, with compiled code cached on disk across runs.
pub fn host() -> Arc<Host> {
    static HOST: OnceLock<Arc<Host>> = OnceLock::new();
    HOST.get_or_init(|| {
        let dir = taggart_lawbuild::workspace_root().join("target/law-cache");
        Arc::new(Host::new().expect("creating the law host").with_cache_dir(dir))
    })
    .clone()
}

/// The workspace's `file://` registry, with every built law package
/// published into it.
pub fn registry() -> Registry {
    Registry::dir(&taggart_lawbuild::registry_for_tests(built()).expect("publishing the law packages"))
}

/// A law resolver over the workspace registry, with a fresh cache.
pub fn law_resolver(name: &str) -> LawResolver {
    LawResolver::new(registry(), taggart_runner::scratch(name).join("cache"))
}

static BUILT_SOURCES: OnceLock<Vec<BuiltSource>> = OnceLock::new();
/// The fingerprints the last build recorded, if text was stamped with them.
static RECORDED_SOURCES: OnceLock<Vec<BuiltSource>> = OnceLock::new();

/// The test sources, built once per test process (or once per `cargo xtask test`).
pub fn built_sources() -> &'static [BuiltSource] {
    let built = BUILT_SOURCES.get_or_init(|| taggart_lawbuild::sources_for_tests().expect("building the test sources"));
    if let Some(recorded) = RECORDED_SOURCES.get() {
        let stale: Vec<&str> = recorded
            .iter()
            .filter(|r| built.iter().any(|b| b.name == r.name && b.fingerprint != r.fingerprint))
            .map(|r| r.name.as_str())
            .collect();
        assert!(stale.is_empty(), "{stale:?} changed since target/sources/built.json was written, and this test stamped the old pins; it is rewritten now, so run the test again");
    }
    built
}

/// What source placeholders are stamped with: the sources built in this
/// process, else the fingerprints the last build recorded, so a test that
/// only names a source does not build them all.
fn source_pins() -> &'static [BuiltSource] {
    if let Some(built) = BUILT_SOURCES.get() {
        return built;
    }
    match taggart_lawbuild::prebuilt() {
        Ok((_, recorded)) => RECORDED_SOURCES.get_or_init(|| recorded),
        Err(_) => built_sources(),
    }
}

pub fn built_source(name: &str) -> &'static BuiltSource {
    built_sources().iter().find(|s| s.name == name).unwrap_or_else(|| panic!("no test source {name}"))
}

/// A source supervisor whose `file://` specifiers are relative to the
/// workspace, with a fresh cache, over the test sources as built now.
pub fn sources(name: &str) -> Sources {
    built_sources();
    static WASI: OnceLock<Arc<WasiHost>> = OnceLock::new();
    let wasi = WASI.get_or_init(|| Arc::new(WasiHost::new().expect("creating the WASI host"))).clone();
    let cache = taggart_runner::scratch(name).join("cache");
    Sources::new(Resolver::new(cache, taggart_lawbuild::workspace_root(), registry()), wasi)
}

pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// Stamps `{{package}}` placeholders with built fingerprints, and
/// `{{claim-text-process}}` and the like with the test sources'.
pub fn stamp(text: &str) -> String {
    let out = taggart_lawbuild::stamp(text, built());
    let names_source = out.contains("-process}}") || out.contains("-wasi}}");
    if names_source {
        taggart_lawbuild::stamp_sources(&out, source_pins())
    } else {
        out
    }
}

/// The shipped `kernel@1` bundle, stamped.
pub fn kernel_text() -> String {
    stamp(taggart_kernel::kernel_text())
}

/// A fixture file, stamped.
pub fn fixture(name: &str) -> String {
    let path = fixtures_dir().join(name);
    stamp(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
}

/// Claims from text, parsed natively.
pub fn claims(text: &str) -> Vec<Claim> {
    taggart_syntax::parse_claims(text)
        .unwrap_or_else(|e| panic!("fixture text does not parse: {e}\n{text}"))
        .into_iter()
        .map(|p| p.claim)
        .collect()
}

/// One claim from text.
pub fn claim(text: &str) -> Claim {
    let mut cs = claims(text);
    assert_eq!(cs.len(), 1, "expected one claim in `{text}`");
    cs.remove(0)
}

/// A producer for tests: it answers each delivery with `respond`, after
/// failing the first `failures` deliveries, and logs every delivery it gets.
pub struct TestProducer {
    pub log: Arc<Mutex<Vec<Delivery>>>,
    failures: usize,
    respond: Box<dyn FnMut(&Delivery) -> Vec<Claim>>,
}

impl TestProducer {
    pub fn new(respond: impl FnMut(&Delivery) -> Vec<Claim> + 'static) -> TestProducer {
        TestProducer { log: Arc::default(), failures: 0, respond: Box::new(respond) }
    }

    /// Fails the first `n` deliveries, as a producer that is down would.
    pub fn failing(mut self, n: usize) -> TestProducer {
        self.failures = n;
        self
    }
}

impl Producer for TestProducer {
    fn deliver(&mut self, delivery: &Delivery) -> Result<ProducerOutput, String> {
        self.log.lock().unwrap().push(delivery.clone());
        if self.failures > 0 {
            self.failures -= 1;
            return Err("the producer is down".into());
        }
        Ok(ProducerOutput::claims((self.respond)(delivery)))
    }
}

/// A mock artifact node: its revisions, in order, with claim text as content.
#[derive(Default, Clone)]
struct MockNode {
    revisions: Vec<String>,
}

/// `system:principal user:owner MUST OWNS store @kernel-root:<root>`.
pub fn genesis_write(root: &str) -> Write {
    let mut genesis = Claim::new(Term::node(OWNER), Modality::Must, "OWNS", Term::node(STORE_SCOPE));
    genesis.set_context("kernel-root", root);
    Write::new(genesis, SYSTEM_PRINCIPAL)
}

pub struct Harness<B: Backend = Store> {
    pub engine: Engine<B>,
    /// The law source the engine resolves pins from. Removing an artifact
    /// here makes a law unresolvable until it is inserted again.
    pub source: MemorySource,
    nodes: BTreeMap<String, MockNode>,
    /// The SQLite file the store is in, for [`Harness::reopen`].
    path: Option<PathBuf>,
}

/// A law source with the kernel-laws artifact and the kernel's conformance
/// suites.
fn kernel_source() -> MemorySource {
    let source = MemorySource::default();
    source.insert(package("kernel-laws").bytes().unwrap());
    for (_, suite) in taggart_kernel::suites() {
        source.insert(suite.as_bytes().to_vec());
    }
    source
}

/// Opens `stores` from the shipped kernel with laws from `source`, then
/// attaches the test embedder.
fn opened<B: Backend>(stores: Stores<B>, source: Box<dyn LawSource>) -> Engine<B> {
    let mut engine =
        Engine::open(stores, host(), source, KERNEL, &kernel_text()).unwrap_or_else(|e| panic!("opening the store failed: {e}"));
    engine.set_embedder(Arc::new(HashEmbedder::default()));
    engine.verify_incremental(true);
    engine
}

impl Harness {
    /// A store bootstrapped from the shipped kernel, before genesis. Only the
    /// kernel-laws artifact and the kernel's conformance suites are available.
    pub fn kernel() -> Harness {
        Harness::kernel_in(Store::open(), None)
    }

    /// A store bootstrapped from the shipped kernel with laws from `source`,
    /// before genesis. [`Harness::source`] is empty and unused.
    pub fn boot(source: Box<dyn LawSource>) -> Harness {
        let engine = opened(Store::open(), source);
        Harness { engine, source: MemorySource::default(), nodes: BTreeMap::new(), path: None }
    }

    /// After genesis, with the kernel's laws vendored through `resolver`
    /// and read from its cache.
    pub fn resolved(resolver: &LawResolver) -> Harness {
        let vendored = resolver.vendor(&kernel_text());
        assert!(vendored.ok(), "vendoring the kernel: {}", vendored.why());
        Harness::boot(Box::new(resolver.source())).with_genesis()
    }

    /// After genesis: `user:owner MUST OWNS store`.
    pub fn genesis() -> Harness {
        Harness::kernel().with_genesis()
    }

    /// After genesis and the `dialect/code` fixture, installed by the owner.
    pub fn dialect() -> Harness {
        Harness::genesis().with_dialect()
    }

    /// The dialect, plus the capabilities `cap:x`, `cap:y` and `cap:z` declared
    /// by the owner, so modules can require and provide them.
    pub fn code() -> Harness {
        Harness::dialect().with_capabilities()
    }
}

impl Harness<Sqlite> {
    /// [`Harness::kernel`] on a SQLite file, reopened if it holds a store.
    pub fn sqlite(path: &Path) -> Harness<Sqlite> {
        Harness::sqlite_with(path, SqliteOptions::default())
    }

    /// [`Harness::sqlite`], opened with `options`.
    pub fn sqlite_with(path: &Path, options: SqliteOptions) -> Harness<Sqlite> {
        let stores = Sqlite::open_path(path, options).unwrap_or_else(|e| panic!("{e}"));
        Harness::kernel_in(stores, Some(path.to_path_buf()))
    }

    /// Closes the store and opens its file again, with the same law source
    /// and mock nodes.
    pub fn reopen(self) -> Harness<Sqlite> {
        let Harness { engine, source, nodes, path } = self;
        let path = path.expect("only a store in a file reopens");
        drop(engine);
        let stores = Sqlite::open_path(&path, SqliteOptions::default()).unwrap_or_else(|e| panic!("{e}"));
        Harness { engine: opened(stores, Box::new(source.clone())), source, nodes, path: Some(path) }
    }

    /// Closes the store as a crash would, losing what was written since the
    /// last sync, and opens its file again.
    pub fn crash(self) -> Harness<Sqlite> {
        let Harness { engine, source, nodes, path } = self;
        let path = path.expect("only a store in a file reopens");
        Sqlite::abandon(engine.into_stores());
        let stores = Sqlite::open_path(&path, SqliteOptions::default()).unwrap_or_else(|e| panic!("{e}"));
        Harness { engine: opened(stores, Box::new(source.clone())), source, nodes, path: Some(path) }
    }
}

impl<B: Backend> Harness<B> {
    /// [`Harness::kernel`] on `stores`, whatever the backend.
    pub fn kernel_on(stores: Stores<B>) -> Harness<B> {
        Harness::kernel_in(stores, None)
    }

    fn kernel_in(stores: Stores<B>, path: Option<PathBuf>) -> Harness<B> {
        let source = kernel_source();
        let engine = opened(stores, Box::new(source.clone()));
        Harness { engine, source, nodes: BTreeMap::new(), path }
    }

    /// Writes the genesis claim, citing the law root the store runs.
    pub fn with_genesis(mut self) -> Harness<B> {
        let outcome = self.engine.submit(genesis_write(&self.engine.root().hash));
        assert!(outcome.is_committed(), "genesis was not committed: {outcome:?}");
        self
    }

    /// Installs the `dialect/code` fixture as the owner.
    pub fn with_dialect(mut self) -> Harness<B> {
        let h = &mut self;
        let outcomes = h.install(DIALECT, &fixture("dialect-code.tg"));
        let refused: Vec<&SubmitOutcome> = outcomes.iter().filter(|o| !o.is_committed()).collect();
        assert!(refused.is_empty(), "dialect claims were refused: {refused:#?}");
        assert!(h.engine.warnings().is_empty(), "warnings: {:#?}", h.engine.warnings());
        self
    }

    /// Declares the capabilities `cap:x`, `cap:y` and `cap:z` as the owner.
    pub fn with_capabilities(mut self) -> Harness<B> {
        self.declare(CAPABILITIES);
        self
    }

    /// Makes the test-laws artifact available to the law source.
    pub fn provide_test_laws(&self) -> String {
        self.source.insert(package("test-laws").bytes().unwrap())
    }

    /// Makes a law package and the suites it ships available to the law
    /// source.
    pub fn provide(&self, name: &str) {
        self.source.insert(package(name).bytes().unwrap());
        for (_, suite) in taggart_lawbuild::package_suites(name).unwrap() {
            self.source.insert(suite.into_bytes());
        }
    }

    /// Installs a plug-in kernel (`kernel/cluster`, `kernel/generative`) as
    /// the owner, with its laws provided and the prompts it pins in the
    /// store, as `Sources::sync` puts them. Everything must be committed.
    pub fn install_kernel(&mut self, label: &str) {
        let package = format!("{}-laws", label.trim_start_matches("kernel/"));
        self.provide(&package);
        let text = taggart_lawbuild::kernel_text(label).unwrap();
        let outcomes = self.install(label, &text);
        let refused: Vec<&SubmitOutcome> = outcomes.iter().filter(|o| !o.is_committed()).collect();
        assert!(refused.is_empty(), "{label} claims were refused: {refused:#?}");
        assert!(self.engine.warnings().is_empty(), "warnings: {:#?}", self.engine.warnings());
        for (_, path) in taggart_lawbuild::prompts().unwrap() {
            self.engine.put_prompt(&std::fs::read(path).unwrap());
        }
    }

    /// Installs kernel text as the owner.
    pub fn install(&mut self, label: &str, text: &str) -> Vec<SubmitOutcome> {
        self.engine.install(label, OWNER, &stamp(text)).unwrap_or_else(|e| panic!("install {label}: {e}"))
    }

    /// Submits each claim in `text` as `source`.
    pub fn say(&mut self, source: &str, text: &str) -> Vec<SubmitOutcome> {
        claims(text).into_iter().map(|c| self.engine.submit(Write::new(c, source))).collect()
    }

    /// Declares nodes as the owner (`X MUST IS Type` lines), so claims about
    /// them can be admitted.
    pub fn declare(&mut self, text: &str) {
        for outcome in self.say(OWNER, text) {
            assert!(outcome.is_committed(), "declaration refused: {outcome:?}");
        }
    }

    /// Submits one claim as `source`.
    pub fn say_one(&mut self, source: &str, text: &str) -> SubmitOutcome {
        self.engine.submit(Write::new(claim(text), source))
    }

    /// Records a new revision of a mock node. Its content is the claim text an
    /// extractor will find in it.
    pub fn commit(&mut self, node: &str, content: &str) -> String {
        let n = self.nodes.entry(node.to_string()).or_default();
        let parent = n.revisions.len().checked_sub(1).map(|i| format!("r{}", i + 1));
        n.revisions.push(content.to_string());
        let rev = format!("r{}", n.revisions.len());
        let parents: Vec<&str> = parent.iter().map(String::as_str).collect();
        self.engine.record_revision(node, &rev, &parents, content.as_bytes()).expect("recording a revision");
        rev
    }

    /// Runs the mock extractor over the node's head revision: it reads the
    /// revision content from the blob store and reports those claims. The mock
    /// stands in for exactly the artifact the extractor pins.
    pub fn extract(&mut self, extractor: &str, node: &str) -> RunReport {
        let head = self.engine.stores().log.head_revision(node).unwrap_or_else(|| panic!("{node} has no revision"));
        let content = self.engine.stores().blobs.get(&head.revision.content_hash).expect("revision content");
        let text = String::from_utf8(content).unwrap();
        let report = self.run(extractor, node, &head.revision.rev, claims(&text));
        let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
        if !refused.is_empty() {
            eprintln!("{extractor} on {node}: refused {refused:#?}");
        }
        report
    }

    /// Runs an extractor's output for a revision, as the artifact it pins.
    pub fn run(&mut self, extractor: &str, node: &str, rev: &str, claims: Vec<Claim>) -> RunReport {
        let fingerprint = self.engine.pinned_fingerprint(extractor).unwrap_or_default();
        self.engine.run_extractor(extractor, &fingerprint, node, rev, claims)
    }

    /// Commits a revision and runs `extractor:lsp` over it.
    pub fn observe(&mut self, node: &str, content: &str) -> RunReport {
        self.commit(node, content);
        self.extract("extractor:lsp", node)
    }

    /// The visible claim `subject RELATION object` at a modality.
    pub fn get(&self, subject: &str, modality: Modality, relation: &str, object: &str) -> Option<Resolved> {
        self.engine.get(subject, modality, relation, object)
    }

    pub fn holds(&self, subject: &str, modality: Modality, relation: &str, object: &str) -> bool {
        self.get(subject, modality, relation, object).is_some()
    }

    /// The id of the claim `text` would be keyed as.
    pub fn id_of(&self, text: &str) -> ClaimId {
        let c = claim(text);
        self.engine
            .find_all(&c.subject_id(), &c.relation, &c.object_id(), true)
            .into_iter()
            .find(|r| r.key.modality == c.modality)
            .map(|r| r.id)
            .unwrap_or_else(|| panic!("no live claim `{text}`"))
    }
}
