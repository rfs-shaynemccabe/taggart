//! The Taggart engine core (ARCHITECTURE section 12, D11, D12).
//!
//! Every write is a proposal. It is logged at intake, keyed by the `key` law,
//! checked by `register` laws if it declares a rule or grant, judged by
//! `admit` laws, and committed with `commit` laws deciding its support.
//! Committed claims feed the rule evaluator and confront detection, whose
//! conclusions are writes admitted like any other. Reads go through `resolve`.
//!
//! The core runs no policy of its own: every judgment is a law in a wasm
//! component, pinned by fingerprint in the kernel text.

mod artifacts;
mod confront;
mod conformance;
mod continuity;
mod eval;
mod extract;
mod generative;
mod open;
pub mod ops;
mod pattern;
pub mod pin;
mod pipeline;
mod queries;
mod react;
mod replay;
pub mod require;
mod resolve;
mod review;
mod retention;
pub mod root;
pub mod schema;
mod search;
mod social;
mod upgrade;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use taggart_model::query::{LineageInfo, RelationInfo};

use taggart_host::{entry, Call, Entry, Host, Package, QueryProvider};
use taggart_model::io::{Cell, DeclKind, Declaration, KeyInput, KeyOutput};
use taggart_model::{Claim, ClaimId, Rule, Write};
use taggart_ports::memory::Memory;
use taggart_ports::{Assertion, Backend, Edge, EmbedPort, Effect, LogKind, LogPort, LogRecord, ProposalId, Stores, SupportKind};

pub use artifacts::{stamp, stamped_fingerprint, PendingRun, RunReport, SourceDecl, SourceKind};
pub use confront::Triple;
pub use eval::RecordedCall;
pub use extract::{ExtractHost, LeasedExtraction, Skipped};
pub use pattern::Row;
pub use pin::{law_pins, DirSource, LawPinDecl, LawSource, MemorySource, Pin};
pub use pipeline::{Check, SubmitOutcome};
pub use generative::{RefreshContract, RefreshInput, VocabularyEntry};
pub use react::{Delivery, Produced, Producer, ProducerOutput};
pub use replay::Replayed;
pub use require::{Requirement, Unmet};
pub use resolve::{ReadView, Resolved, TaintWalk, Why};
pub use retention::Retention;
pub use review::DISMISSES;
pub use root::{LeafDiff, Proof, Root};
pub use search::{chunks, Chunk, IndexReport, SearchHit, CHUNK_WORDS};
pub use social::DAY;
pub use upgrade::{KernelUpgrade, Readmission};

use crate::eval::ActiveRule;
use crate::queries::{BootQueries, Queries};
use crate::schema::{BootView, HookDef, LawDef};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    #[error("kernel text does not parse: {0}")]
    KernelParse(String),
    #[error("kernel declaration error: {0}")]
    Kernel(String),
    /// The store runs `had`, not `want` (label, text sha256);
    /// [`Engine::open_upgrading`] upgrades it.
    #[error("the store was bootstrapped from {} (kernel text sha256:{}), not {} (sha256:{})", had.0, had.1, want.0, want.1)]
    KernelChanged { had: (String, String), want: (String, String) },
    #[error("root law {law} cannot be loaded: {reason}")]
    KernelLaw { law: String, reason: String },
    #[error("no law serves hook {hook}{}", part.as_ref().map(|p| format!(" part {p}")).unwrap_or_default())]
    NoLaw { hook: String, part: Option<String> },
    #[error("{0}")]
    Law(String),
    #[error("text does not parse at {line}:{col}: {message}")]
    Parse { message: String, line: u32, col: u32 },
    #[error("storage: {0}")]
    Port(#[from] taggart_ports::PortError),
    #[error("the law root differs: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Root(Vec<LeafDiff>),
    #[error("root law {law} requires `{requires}`: {why}")]
    Requirement { law: String, requires: String, why: String },
}

/// A law as the engine holds it: its declaration and, once resolved, its package.
#[derive(Clone)]
pub(crate) struct LoadedLaw {
    pub def: LawDef,
    pub package: Option<Package>,
    pub error: Option<String>,
    /// The error is an artifact or suite that is not available yet.
    pub missing: bool,
}

/// A root kernel's hooks and laws, by name.
pub(crate) type RootLaws = (BTreeMap<String, HookDef>, BTreeMap<String, LoadedLaw>);

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Blocked {
    pub proposal: ProposalId,
    pub write: Write,
    pub key: Option<ClaimId>,
    pub law: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Held {
    pub proposal: ProposalId,
    pub write: Write,
    pub law: String,
    pub queue: String,
    pub why: Vec<String>,
}

/// A declared law as [`Engine::laws`] reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LawStatus {
    pub label: String,
    pub hook: String,
    pub fingerprint: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct ExtractorRun {
    pub rev: String,
    pub emitted: BTreeSet<ClaimId>,
}

pub struct Engine<B: Backend = Memory> {
    pub(crate) stores: Stores<B>,
    pub(crate) host: Arc<Host>,
    pub(crate) source: Box<dyn LawSource>,
    pub(crate) kernel: String,
    /// The root kernel's text, which conformance fixtures boot from.
    pub(crate) kernel_text: String,
    /// Run conformance suites when laws load. Off inside a fixture store.
    pub(crate) conformance: bool,
    /// The root kernel booted alone, forked for each conformance case.
    pub(crate) fixture_base: Option<Box<Engine<Memory>>>,
    pub(crate) hooks: BTreeMap<String, HookDef>,
    pub(crate) laws: BTreeMap<String, LoadedLaw>,
    pub(crate) packages: HashMap<String, Package>,
    pub(crate) retrying: BTreeSet<String>,
    pub(crate) cells: Vec<Cell>,
    pub(crate) rules: BTreeMap<String, ActiveRule>,
    pub(crate) pending_rules: BTreeMap<String, Rule>,
    pub(crate) fired: BTreeSet<(String, Vec<ClaimId>)>,
    pub(crate) derivation_depth: HashMap<ClaimId, u32>,
    pub(crate) calls: Vec<RecordedCall>,
    pub(crate) blocked: Vec<Blocked>,
    pub(crate) held: Vec<Held>,
    pub(crate) runs: BTreeMap<(String, String), ExtractorRun>,
    /// The runs that emitted each claim, as `runs` has them.
    pub(crate) emitters: HashMap<ClaimId, BTreeSet<(String, String)>>,
    pub(crate) confronts: BTreeMap<Triple, Vec<confront::Entry>>,
    pub(crate) explanations: HashMap<ClaimId, Vec<String>>,
    pub(crate) delta: VecDeque<ClaimId>,
    pub(crate) reeval: BTreeSet<String>,
    /// Claims that opened or closed under a rule's `UNLESS` relation, by rule.
    pub(crate) unless_delta: VecDeque<(String, ClaimId)>,
    pub(crate) changed: BTreeSet<ClaimId>,
    pub(crate) touched: BTreeSet<Triple>,
    pub(crate) activation_pending: bool,
    pub(crate) depth: usize,
    pub(crate) settling: bool,
    pub(crate) next_proposal: u64,
    pub(crate) now: u64,
    pub(crate) warnings: Vec<String>,
    /// `lineage(node, rev)` answers, valid while the log head is the recorded seq.
    pub(crate) lineage_memo: RefCell<HashMap<(String, String), (taggart_ports::Seq, LineageInfo)>>,
    /// `schema::types` and `schema::relation_info` answers at the live view,
    /// valid while the facts and projection generations are the recorded ones.
    pub(crate) schema_memo: RefCell<eval::SchemaMemo>,
    /// `schema::laws` answers at the live view, each valid while what it read
    /// is unchanged.
    pub(crate) law_memo: RefCell<eval::LawMemo>,
    /// What each declared extractor runs on, valid while the facts and
    /// projection generations are the recorded ones.
    pub(crate) extract_memo: RefCell<Option<((u64, u64), Vec<extract::Declared>)>>,
    /// The claims of the install in progress, keyed or not.
    pub(crate) batch: Option<Vec<Claim>>,
    /// Nodes whose declaration the install in progress refused: law and why.
    pub(crate) refused_nodes: BTreeMap<String, (String, Vec<String>)>,
    /// Nodes whose declaration the install in progress demoted: the tag.
    pub(crate) demoted_nodes: BTreeMap<String, String>,
    /// What `law/closure` found in the root kernel at bootstrap.
    pub(crate) closure: Vec<String>,
    /// Review items committed per (day, principal, scope).
    pub(crate) reviews: BTreeMap<(u64, String, String), u32>,
    /// Nodes that have ever had a `CONTINUES-AS` claim.
    pub(crate) continues_from: BTreeSet<String>,
    /// Nodes whose continuity copies need recomputing.
    pub(crate) continuing: BTreeSet<String>,
    /// The copies `engine:continuity` wrote, by the node they were copied from.
    pub(crate) continued: BTreeMap<String, Vec<continuity::Copied>>,
    /// Declared producers bound to an effect hook.
    pub(crate) bindings: Vec<react::Binding>,
    /// The producers attached to this process, by name.
    pub(crate) producers: BTreeMap<String, Box<dyn Producer>>,
    /// Each law root this store has recorded, oldest first.
    pub(crate) roots: Vec<Root>,
    /// Embeds revision content for refresh checks and early cutoff.
    pub(crate) embedder: Option<Arc<dyn EmbedPort + Send + Sync>>,
    /// kernel/generative's caches.
    pub(crate) gen: generative::State,
    /// Working-state entries changed since the last sync, by table and key
    /// (a durable backend only).
    pub(crate) dirty: BTreeSet<(&'static str, String)>,
    /// A digest of each snapshot entry as last synced.
    pub(crate) persisted: HashMap<&'static str, u64>,
    /// A reader beside the store's writer ([`Engine::open_reader`]): it
    /// writes nothing, not even the blobs and jobs loading a law writes.
    pub(crate) read_only: bool,
}

impl<B: Backend> Engine<B> {
    /// Bootstraps a store from a root kernel's text.
    ///
    /// The core parses the kernel natively, resolves and loads its law pins,
    /// keys each kernel claim with the kernel's own key law, and stores the
    /// claims as axioms. Every later write goes through the full pipeline.
    ///
    /// Each root law must pass its conformance suite, or bootstrap fails.
    pub fn bootstrap(host: Arc<Host>, source: Box<dyn LawSource>, kernel: &str, text: &str) -> Result<Self, EngineError> {
        Self::bootstrap_in(B::open(), host, source, kernel, text)
    }

    /// Bootstraps as [`Engine::bootstrap`] does, into `stores`, which must be
    /// empty.
    pub fn bootstrap_in(
        stores: Stores<B>,
        host: Arc<Host>,
        source: Box<dyn LawSource>,
        kernel: &str,
        text: &str,
    ) -> Result<Self, EngineError> {
        let mut engine = Self::boot(stores, host, source, kernel, text, HashMap::new(), true)?;
        engine.stamp_kernel();
        engine.sync();
        Ok(engine)
    }

    /// Bootstraps as [`Engine::bootstrap`] does, for a store whose log
    /// recorded `expected` as its law root: a kernel whose laws differ from
    /// it does not boot, and the error names each law that differs.
    pub fn bootstrap_expecting(
        host: Arc<Host>,
        source: Box<dyn LawSource>,
        kernel: &str,
        text: &str,
        expected: &Root,
    ) -> Result<Self, EngineError> {
        let engine = Self::bootstrap(host, source, kernel, text)?;
        let diff = expected.diff(&engine.root());
        if diff.is_empty() {
            Ok(engine)
        } else {
            Err(EngineError::Root(diff))
        }
    }

    /// The kernel's claims as parsed from its text, stamped with its label.
    pub(crate) fn kernel_claims(kernel: &str, text: &str) -> Result<Vec<Claim>, EngineError> {
        let parsed = taggart_syntax::parse_claims(text).map_err(|e| EngineError::KernelParse(e.to_string()))?;
        Ok(parsed
            .into_iter()
            .map(|p| {
                let mut c = p.claim;
                c.set_context("kernel", kernel);
                c
            })
            .collect())
    }

    pub(crate) fn boot(
        stores: Stores<B>,
        host: Arc<Host>,
        source: Box<dyn LawSource>,
        kernel: &str,
        text: &str,
        packages: HashMap<String, Package>,
        conformance: bool,
    ) -> Result<Self, EngineError> {
        let claims = Self::kernel_claims(kernel, text)?;
        let mut engine = Self::empty(stores, host, source, kernel, text, packages, conformance);

        (engine.hooks, engine.laws) = engine.root_laws(kernel, &claims)?;
        for claim in &claims {
            let key: KeyOutput = engine
                .computing_with::<entry::Key>(Some("key"), &KeyInput { claim: claim.clone() }, &mut BootQueries(&claims))
                .map_err(EngineError::Law)?;
            engine.store_axiom(claim.clone(), key)?;
        }
        engine.activate();
        engine.settle();
        engine.closure = engine.check_closure(&claims);
        Ok(engine)
    }

    /// A root kernel's hooks and laws, from its claims: each law must
    /// resolve, pass its conformance suite, and meet its requirements.
    pub(crate) fn root_laws(
        &mut self,
        kernel: &str,
        claims: &[Claim],
    ) -> Result<RootLaws, EngineError> {
        let view = BootView(claims);
        let hooks = schema::hooks(&view, kernel).map_err(EngineError::Kernel)?;
        schema::check_hook_order(&hooks).map_err(EngineError::Kernel)?;
        let mut fetched = Vec::new();
        for def in schema::laws(&view).map_err(EngineError::Kernel)? {
            let law = self.fetch_law(def);
            if let Some(reason) = &law.error {
                return Err(EngineError::KernelLaw { law: law.def.label.clone(), reason: reason.clone() });
            }
            fetched.push(law);
        }
        let mut laws = BTreeMap::new();
        for mut law in fetched {
            self.verify(&mut law);
            if let Some(reason) = &law.error {
                return Err(EngineError::KernelLaw { law: law.def.label.clone(), reason: reason.clone() });
            }
            laws.insert(law.def.label.clone(), law);
        }
        if self.conformance {
            for law in laws.values() {
                self.own_requirements(law, &laws)
                    .map_err(|u| EngineError::Requirement { law: u.law, requires: u.requires, why: u.why })?;
            }
        }
        Ok((hooks, laws))
    }

    /// An engine over `stores` with nothing loaded.
    pub(crate) fn empty(
        stores: Stores<B>,
        host: Arc<Host>,
        source: Box<dyn LawSource>,
        kernel: &str,
        text: &str,
        packages: HashMap<String, Package>,
        conformance: bool,
    ) -> Self {
        Engine {
            stores,
            host,
            source,
            kernel: kernel.to_string(),
            kernel_text: text.to_string(),
            conformance,
            fixture_base: None,
            hooks: BTreeMap::new(),
            laws: BTreeMap::new(),
            packages,
            retrying: BTreeSet::new(),
            cells: Vec::new(),
            rules: BTreeMap::new(),
            pending_rules: BTreeMap::new(),
            fired: BTreeSet::new(),
            derivation_depth: HashMap::new(),
            calls: Vec::new(),
            blocked: Vec::new(),
            held: Vec::new(),
            runs: BTreeMap::new(),
            emitters: HashMap::new(),
            confronts: BTreeMap::new(),
            explanations: HashMap::new(),
            delta: VecDeque::new(),
            reeval: BTreeSet::new(),
            unless_delta: VecDeque::new(),
            changed: BTreeSet::new(),
            touched: BTreeSet::new(),
            activation_pending: false,
            depth: 0,
            settling: false,
            next_proposal: 0,
            now: 0,
            warnings: Vec::new(),
            lineage_memo: RefCell::default(),
            schema_memo: RefCell::default(),
            law_memo: RefCell::default(),
            extract_memo: RefCell::default(),
            batch: None,
            refused_nodes: BTreeMap::new(),
            demoted_nodes: BTreeMap::new(),
            closure: Vec::new(),
            reviews: BTreeMap::new(),
            continues_from: BTreeSet::new(),
            continuing: BTreeSet::new(),
            continued: BTreeMap::new(),
            bindings: Vec::new(),
            producers: BTreeMap::new(),
            roots: Vec::new(),
            embedder: None,
            gen: generative::State::default(),
            dirty: BTreeSet::new(),
            persisted: HashMap::new(),
            read_only: false,
        }
    }

    /// `law/closure` over a bundle's claims: what it flags, if anything.
    pub(crate) fn check_closure(&self, claims: &[Claim]) -> Vec<String> {
        let Some(law) = self.laws.get("law/closure").filter(|l| l.package.is_some()) else { return Vec::new() };
        let decl = Declaration {
            writer: taggart_model::SYSTEM_PRINCIPAL.into(),
            kernel: self.kernel.clone(),
            kind: DeclKind::Bundle { claims: claims.to_vec() },
        };
        match self.judge::<entry::Register>(law, &decl, 0) {
            taggart_model::Verdict::Reject { why } => why,
            _ => Vec::new(),
        }
    }

    fn store_axiom(&mut self, claim: Claim, key: KeyOutput) -> Result<(), EngineError> {
        let proposal = self.new_proposal();
        let write = Write::new(claim.clone(), self.kernel.clone());
        self.stores.log.append(LogRecord::Proposal { id: proposal, write })?;
        let assertion = Assertion {
            source: self.kernel.clone(),
            seq: self.stores.log.head() + 1,
            confidence: claim.confidence.unwrap_or(taggart_model::FULL_CONFIDENCE),
            negated: claim.negated,
            tags: claim.tags.clone(),
            lineage: true,
            anchor: None,
            valid_at: None,
            retracted: false,
            context: None,
            claim: claim.clone(),
        };
        let edge = Edge { claim: key.id.clone(), kind: SupportKind::Asserted, via: self.kernel.clone(), because: Vec::new() };
        let effect = Effect {
            key: key.key.clone(),
            stores: true,
            assertion: assertion.clone(),
            superseded: Vec::new(),
            removed: Vec::new(),
            added: vec![edge],
        };
        let commit = LogRecord::Commit { proposal, claim: key.id.clone(), laws: Vec::new(), effect: Some(Box::new(effect)) };
        let seq = self.stores.log.append(commit)?;
        use taggart_ports::{FactPort, ProjectionPort};
        self.stores.facts.upsert_claim(&key.id, &key.key, &claim, seq);
        self.stores.facts.assert(&key.id, assertion)?;
        self.stores.facts.add_support(&key.id, SupportKind::Asserted, &self.kernel.clone(), &[]);
        if !self.stores.projection.is_live(&key.id) {
            self.stores.projection.open(&key.id, seq)?;
        }
        Ok(())
    }

    pub(crate) fn new_proposal(&mut self) -> ProposalId {
        self.next_proposal += 1;
        ProposalId(self.next_proposal)
    }

    /// Re-reads hooks, laws, confront cells, and rules from live declarations.
    pub(crate) fn activate(&mut self) {
        let view = self.view();
        let hooks = schema::hooks(&view, &self.kernel).and_then(|h| schema::check_hook_order(&h).map(|_| h));
        let defs = schema::laws(&view);
        drop(view);
        match hooks {
            Ok(h) => self.hooks = h,
            Err(e) => self.warnings.push(format!("hooks: {e}")),
        }
        let defs = match defs {
            Ok(d) => d,
            Err(e) => {
                self.warnings.push(format!("laws: {e}"));
                return;
            }
        };
        let declared: BTreeSet<String> = defs.iter().map(|d| d.label.clone()).collect();
        for def in defs {
            let same_pin = self
                .laws
                .get(&def.label)
                .is_some_and(|l| {
                    l.package.is_some() && l.def.pin.as_ref().ok() == def.pin.as_ref().ok() && l.def.conformance == def.conformance
                });
            if same_pin {
                let label = def.label.clone();
                self.laws.get_mut(&label).unwrap().def = def;
            } else {
                let law = self.load_law(def);
                self.laws.insert(law.def.label.clone(), law);
            }
        }
        self.laws.retain(|label, _| declared.contains(label));
        self.cells = self.laws.values().filter(|l| l.def.hook == "confront").flat_map(|l| l.def.cells.clone()).collect();
        self.bind_producers();
        self.record_root();

        for (label, rule) in std::mem::take(&mut self.pending_rules) {
            match self.compile_rule(&label, rule) {
                Ok(active) => {
                    self.rules.insert(label.clone(), active);
                    self.reeval.insert(label);
                }
                Err(e) => self.warnings.push(format!("{label}: {e}")),
            }
        }
    }

    /// Resolves a law: its package, then its conformance suite. An
    /// unresolved law blocks the writes it matches.
    pub(crate) fn load_law(&mut self, def: LawDef) -> LoadedLaw {
        let mut law = self.fetch_law(def);
        self.verify(&mut law);
        law
    }

    /// Resolves a law's pin: the blob store first, then the law source. A
    /// missing artifact schedules a retry.
    pub(crate) fn fetch_law(&mut self, def: LawDef) -> LoadedLaw {
        use taggart_ports::BlobPort;
        let failed = |def, error: String| LoadedLaw { def, package: None, error: Some(error), missing: false };
        let pin = match def.pin.clone() {
            Ok(p) => p,
            Err(e) => return failed(def, e),
        };
        if let Some(abi) = def.abi.as_deref().filter(|a| *a != taggart_host::ABI) {
            let error = format!("{} was built against {abi}; this host implements {}", def.label, taggart_host::ABI);
            return failed(def, error);
        }
        if let Some(pkg) = self.packages.get(&pin.fingerprint) {
            return LoadedLaw { package: Some(pkg.clone()), def, error: None, missing: false };
        }
        let Some(bytes) = self.stores.blobs.get(&pin.fingerprint).or_else(|| self.source.fetch(&pin)) else {
            let error = format!("artifact sha256:{} for {} is not available", pin.fingerprint, pin.package);
            return self.missing(def, error);
        };
        match self.host.load(&bytes, &pin.fingerprint) {
            Ok(pkg) => {
                if !self.read_only {
                    self.stores.blobs.put(bytes);
                    let _ = self.stores.blobs.pin(&pin.fingerprint, &def.label);
                }
                self.packages.insert(pin.fingerprint.clone(), pkg.clone());
                LoadedLaw { def, package: Some(pkg), error: None, missing: false }
            }
            Err(e) => failed(def, e.to_string()),
        }
    }

    /// Forgets an artifact, as a store restored without its blob would. Its
    /// pins are dropped, the blob and its loaded package go, and each law
    /// pinning it re-resolves through the law source, blocking the writes it
    /// matches until the artifact is available again.
    pub fn evict_artifact(&mut self, fingerprint: &str) -> Result<(), EngineError> {
        use taggart_ports::BlobPort;
        for (seq, r) in self.stores.log.of_kind(LogKind::Commit) {
            if let LogRecord::Commit { laws, .. } = r {
                if laws.iter().any(|l| l.fingerprint == fingerprint) {
                    self.stores.blobs.unpin(fingerprint, &format!("commit:{seq}"));
                }
            }
        }
        let pinning: Vec<String> = self
            .laws
            .values()
            .filter(|l| l.def.pin.as_ref().is_ok_and(|p| p.fingerprint == fingerprint))
            .map(|l| l.def.label.clone())
            .collect();
        for label in &pinning {
            self.stores.blobs.unpin(fingerprint, label);
        }
        self.stores.blobs.evict(fingerprint)?;
        self.packages.remove(fingerprint);
        for label in pinning {
            let def = self.laws[&label].def.clone();
            let law = self.load_law(def);
            self.laws.insert(label, law);
        }
        self.sync();
        Ok(())
    }

    /// An unresolved law whose artifact or suite may arrive later: retried.
    pub(crate) fn missing(&mut self, def: LawDef, error: String) -> LoadedLaw {
        use taggart_ports::QueuePort;
        if self.retrying.insert(def.label.clone()) && !self.read_only {
            self.stores.queue.enqueue("law-retry", def.label.clone().into_bytes(), self.now);
        }
        LoadedLaw { def, package: None, error: Some(error), missing: true }
    }

    /// The law serving a computing hook part. A law that overrides another
    /// serves only inside its scope ([`Engine::law_for_subject`]).
    pub(crate) fn law_for(&self, hook: &str, part: Option<&str>) -> Result<&LoadedLaw, EngineError> {
        self.laws
            .values()
            .filter(|l| l.def.hook == hook && l.def.part.as_deref() == part && l.def.overrides.is_empty())
            .min_by_key(|l| (l.def.stratum, l.def.label.clone()))
            .ok_or_else(|| EngineError::NoLaw { hook: hook.to_string(), part: part.map(str::to_string) })
    }

    /// The law serving a computing hook part for input about `subject`,
    /// with overrides applied.
    pub(crate) fn law_for_subject(&self, hook: &str, part: Option<&str>, subject: &str) -> Result<&LoadedLaw, EngineError> {
        self.laws
            .values()
            .filter(|l| l.def.hook == hook && l.def.part.as_deref() == part && self.applies(&l.def.label, subject))
            .min_by_key(|l| (l.def.overrides.is_empty(), l.def.stratum, l.def.label.clone()))
            .ok_or_else(|| EngineError::NoLaw { hook: hook.to_string(), part: part.map(str::to_string) })
    }

    /// Whether a law judges input about `subject`: not overridden by another
    /// law whose `@scope` holds the subject, and, if it overrides laws
    /// itself, only inside one of its scopes. A scope holds itself, its
    /// `PART-OF` descendants, and, for `store`, everything.
    pub(crate) fn applies(&self, label: &str, subject: &str) -> bool {
        let overriding: Vec<&LawDef> =
            self.laws.values().filter(|l| l.package.is_some() && !l.def.overrides.is_empty()).map(|l| &l.def).collect();
        if overriding.is_empty() {
            return true;
        }
        let mut chain = vec![subject.to_string()];
        chain.extend(schema::ancestors(&self.view(), subject, "PART-OF"));
        let own = self.laws.get(label).map(|l| &l.def);
        let in_scope = own.is_none_or(|d| d.overrides.is_empty() || d.overrides.iter().any(|(t, _)| d.overrides_for(t, &chain)));
        in_scope && !overriding.iter().any(|d| d.label != label && d.overrides_for(label, &chain))
    }

    /// Runs the law serving a computing hook part.
    pub(crate) fn computing<E: Entry>(&self, part: Option<&str>, input: &E::Input) -> Result<E::Output, String> {
        let mut q = Queries { engine: self };
        self.computing_with::<E>(part, input, &mut q)
    }

    /// Runs the law serving a computing hook part for input about `subject`.
    pub(crate) fn computing_for<E: Entry>(&self, part: Option<&str>, subject: &str, input: &E::Input) -> Result<E::Output, String> {
        let law = self.law_for_subject(E::HOOK, part, subject).map_err(|e| e.to_string())?;
        self.call::<E>(law, input).map_err(|e| format!("{}: {e}", law.def.label))
    }

    pub(crate) fn computing_with<E: Entry>(
        &self,
        part: Option<&str>,
        input: &E::Input,
        q: &mut dyn QueryProvider,
    ) -> Result<E::Output, String> {
        let law = self.law_for(E::HOOK, part).map_err(|e| e.to_string())?;
        self.call_with::<E>(law, input, q).map_err(|e| format!("{}: {e}", law.def.label))
    }

    /// Runs one named law.
    pub(crate) fn call<E: Entry>(&self, law: &LoadedLaw, input: &E::Input) -> Result<E::Output, String> {
        self.call_with::<E>(law, input, &mut Queries { engine: self })
    }

    fn call_with<E: Entry>(&self, law: &LoadedLaw, input: &E::Input, q: &mut dyn QueryProvider) -> Result<E::Output, String> {
        let (pkg, pin) = Self::resolved(law)?;
        let call = Call::new(&pin.export).reads(&law.def.reads).fuel(law.def.fuel);
        pkg.evaluate::<E>(&self.host, call, input, q).result.map_err(|e| e.to_string())
    }

    fn resolved(law: &LoadedLaw) -> Result<(&Package, &Pin), String> {
        match (&law.package, &law.def.pin) {
            (Some(pkg), Ok(pin)) => Ok((pkg, pin)),
            _ => Err(format!(
                "{} is not resolved: {}",
                law.def.label,
                law.error.as_deref().unwrap_or("no package")
            )),
        }
    }

    pub(crate) fn key(&self, claim: &Claim) -> Result<KeyOutput, String> {
        self.computing::<entry::Key>(Some("key"), &KeyInput { claim: claim.clone() })
    }

    // ------------------------------------------------------------ accessors

    /// The engine's stores, closing the engine.
    pub fn into_stores(self) -> Stores<B> {
        self.stores
    }

    pub fn stores(&self) -> &Stores<B> {
        &self.stores
    }

    pub fn kernel(&self) -> &str {
        &self.kernel
    }

    /// Every type `node` is an instance of at the head, with supertypes and
    /// `Thing`, sorted.
    pub fn types(&self, node: &str) -> Vec<String> {
        schema::types(&self.view(), node)
    }

    /// What the store declares about relation `name` at the head.
    pub fn relation_info(&self, name: &str) -> Option<RelationInfo> {
        schema::relation_info(&self.view(), name)
    }

    /// Declaration problems found while activating laws and rules.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// What `law/closure` flagged in the root kernel at bootstrap: terms
    /// declared but never read, and terms read but never declared (N12).
    pub fn closure_findings(&self) -> &[String] {
        &self.closure
    }

    pub fn held(&self) -> &[Held] {
        &self.held
    }

    /// Proposals waiting on an unresolved law, in intake order.
    pub fn blocked(&self) -> Vec<(ProposalId, String)> {
        self.blocked.iter().map(|b| (b.proposal, b.law.clone())).collect()
    }

    /// Generic call heads that fired (N13): recorded, never run by the core.
    pub fn calls(&self) -> &[RecordedCall] {
        &self.calls
    }

    /// Active rules, by label.
    pub fn rules(&self) -> Vec<String> {
        self.rules.keys().cloned().collect()
    }

    /// Whether a law is declared and resolved.
    pub fn law_resolved(&self, label: &str) -> Option<bool> {
        self.laws.get(label).map(|l| l.package.is_some())
    }

    /// What a declared law pins, if its pin parses.
    pub fn law_pin(&self, label: &str) -> Option<Pin> {
        self.laws.get(label).and_then(|l| l.def.pin.clone().ok())
    }

    /// Declared laws, by label: the hook each binds to, the fingerprint it
    /// pins, and why it is not resolved, if it is not.
    pub fn laws(&self) -> Vec<LawStatus> {
        self.laws
            .values()
            .map(|l| LawStatus {
                label: l.def.label.clone(),
                hook: l.def.hook.clone(),
                fingerprint: l.def.pin.as_ref().ok().map(|p| p.fingerprint.clone()),
                error: if l.package.is_some() { None } else { Some(l.error.clone().unwrap_or_else(|| "not loaded".into())) },
            })
            .collect()
    }

    /// The logical clock that job backoff runs on.
    pub fn advance_clock(&mut self, ticks: u64) {
        self.now += ticks;
        self.sync();
    }

    /// Hands the engine an embedder. Without one, refreshes skip the
    /// embedding check and early cutoff compares content hashes only.
    pub fn set_embedder(&mut self, embedder: Arc<dyn EmbedPort + Send + Sync>) {
        self.embedder = Some(embedder);
        self.gen.vectors.borrow_mut().clear();
        self.restructure();
        if self.gen.reseed {
            self.seed_generative();
        }
    }
}

impl Engine<Memory> {
    /// An independent copy of this store and its loaded laws, with no law
    /// source of its own.
    pub(crate) fn fork(&self) -> Engine<Memory> {
        let fork = self.detached(self.stores.clone());
        // A cloned store keeps its node generations and liveness, so every
        // cached law still checks against the same claims.
        *fork.law_memo.borrow_mut() = self.law_memo.borrow().clone();
        fork
    }
}

impl<B: Backend> Engine<B> {
    /// This engine's loaded laws and working state over other stores, with
    /// no law source and no producers attached.
    pub(crate) fn detached(&self, stores: Stores<Memory>) -> Engine<Memory> {
        Engine {
            stores,
            host: self.host.clone(),
            source: Box::new(MemorySource::default()),
            kernel: self.kernel.clone(),
            kernel_text: self.kernel_text.clone(),
            conformance: self.conformance,
            fixture_base: None,
            hooks: self.hooks.clone(),
            laws: self.laws.clone(),
            packages: self.packages.clone(),
            retrying: self.retrying.clone(),
            cells: self.cells.clone(),
            rules: self.rules.clone(),
            pending_rules: self.pending_rules.clone(),
            fired: self.fired.clone(),
            derivation_depth: self.derivation_depth.clone(),
            calls: self.calls.clone(),
            blocked: self.blocked.clone(),
            held: self.held.clone(),
            runs: self.runs.clone(),
            emitters: self.emitters.clone(),
            confronts: self.confronts.clone(),
            explanations: self.explanations.clone(),
            delta: self.delta.clone(),
            reeval: self.reeval.clone(),
            unless_delta: self.unless_delta.clone(),
            changed: self.changed.clone(),
            touched: self.touched.clone(),
            activation_pending: self.activation_pending,
            depth: self.depth,
            settling: self.settling,
            next_proposal: self.next_proposal,
            now: self.now,
            warnings: self.warnings.clone(),
            lineage_memo: RefCell::default(),
            schema_memo: RefCell::default(),
            law_memo: RefCell::default(),
            extract_memo: RefCell::default(),
            batch: None,
            refused_nodes: BTreeMap::new(),
            demoted_nodes: BTreeMap::new(),
            closure: self.closure.clone(),
            reviews: self.reviews.clone(),
            continues_from: self.continues_from.clone(),
            continuing: self.continuing.clone(),
            continued: self.continued.clone(),
            bindings: self.bindings.clone(),
            producers: BTreeMap::new(),
            roots: self.roots.clone(),
            embedder: self.embedder.clone(),
            gen: self.gen.clone(),
            dirty: BTreeSet::new(),
            persisted: HashMap::new(),
            read_only: false,
        }
    }
}

impl<B: Backend> Engine<B> {
    /// Stores more claims as kernel axioms, as bootstrap does, keyed in order.
    pub(crate) fn add_axioms(&mut self, text: &str) -> Result<(), EngineError> {
        let parsed = taggart_syntax::parse_claims(text).map_err(|e| EngineError::KernelParse(e.to_string()))?;
        for p in parsed {
            let mut claim = p.claim;
            claim.set_context("kernel", &self.kernel);
            let key = self.key(&claim).map_err(EngineError::Law)?;
            self.store_axiom(claim, key)?;
        }
        self.activate();
        self.settle();
        Ok(())
    }
}
