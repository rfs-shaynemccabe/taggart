//! Reopening a store (D10).
//!
//! The ports hold the store: the log, facts, liveness, jobs, and blobs. The
//! engine's working state beside them is rebuilt on open where the store
//! determines it (hooks, laws, rules, freshness) and kept in [`StatePort`]
//! where it does not: firings, derivation depths, source runs, confront
//! outcomes and continuity copies (including ones never admitted), writes
//! held or blocked, calls, rate counters, and the logical clock. Keyed state
//! is written per changed key and small state as a snapshot, both when the
//! engine syncs, which is when its outermost settle returns.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::Serialize;
use taggart_host::{entry, Host};
use taggart_model::io::{ParseInput, ParseOutput};
use taggart_model::{codec, sha256_hex, Claim, ClaimId, Rule};
use taggart_ports::{Backend, FactPort, LogKind, LogPort, LogRecord, QueuePort, StatePort, Stores};

use crate::confront::Triple;
use crate::root::Root;
use crate::{schema, Engine, EngineError, LawSource};

pub(crate) const FIRED: &str = "fired";
pub(crate) const DEPTH: &str = "depth";
pub(crate) const RUNS: &str = "runs";
pub(crate) const CONFRONTS: &str = "confronts";
pub(crate) const EXPLANATIONS: &str = "explanations";
pub(crate) const CONTINUED: &str = "continued";
pub(crate) const CONTINUES_FROM: &str = "continues-from";
const META: &str = "meta";
const KERNEL: &str = "kernel";
/// The small state, kept in `META` whole.
const SNAPSHOT: [&str; 7] = ["now", "next-proposal", "held", "blocked", "calls", "reviews", "loads"];

fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    codec::encode(value)
}

fn decode<T: DeserializeOwned>(table: &str, key: &str, bytes: &[u8]) -> Result<T, EngineError> {
    codec::decode(bytes).map_err(|e| EngineError::Law(format!("stored state {table}/{key} does not decode: {e}")))
}

/// A firing's key: its rule, then its premises.
pub(crate) fn fired_key(label: &str, ids: &[ClaimId]) -> String {
    let ids: Vec<&str> = ids.iter().map(|i| i.as_str()).collect();
    format!("{label}\u{0}{}", ids.join(","))
}

fn parse_fired(key: &str) -> Option<(String, Vec<ClaimId>)> {
    let (label, ids) = key.split_once('\u{0}')?;
    let ids = if ids.is_empty() { Vec::new() } else { ids.split(',').map(|i| ClaimId(i.to_string())).collect() };
    Some((label.to_string(), ids))
}

pub(crate) fn run_key(source: &str, node: &str) -> String {
    format!("{source}\u{0}{node}")
}

pub(crate) fn triple_key(t: &Triple) -> String {
    format!("{}\u{0}{}\u{0}{}", t.subject, t.relation, t.object)
}

fn digest(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn split<const N: usize>(key: &str) -> Option<[String; N]> {
    let parts: Vec<String> = key.split('\u{0}').map(str::to_string).collect();
    parts.try_into().ok()
}

impl<B: Backend> Engine<B> {
    /// Notes a working-state entry to write at the next sync.
    pub(crate) fn persist(&mut self, table: &'static str, key: String) {
        if B::DURABLE {
            self.dirty.insert((table, key));
        }
    }

    /// Makes the store durable up to now: the changed working state, then
    /// everything written since the last sync, together.
    pub fn sync(&mut self) {
        if B::DURABLE {
            self.flush();
            self.snapshot();
        }
        if let Err(e) = B::sync(&mut self.stores) {
            self.warnings.push(format!("sync: {e}"));
        }
    }

    fn flush(&mut self) {
        for (table, key) in std::mem::take(&mut self.dirty) {
            let value = self.entry(table, &key);
            self.stores.state.put(table, &key, value);
        }
    }

    /// A working-state entry's current value; `None` if it is gone.
    fn entry(&self, table: &str, key: &str) -> Option<Vec<u8>> {
        match table {
            FIRED => self.fired.contains(&parse_fired(key)?).then(Vec::new),
            DEPTH => self.derivation_depth.get(&ClaimId(key.to_string())).map(encode),
            RUNS => {
                let [source, node] = split::<2>(key)?;
                self.runs.get(&(source, node)).map(encode)
            }
            CONFRONTS => {
                let [subject, relation, object] = split::<3>(key)?;
                self.confronts.get(&Triple { subject, relation, object }).map(encode)
            }
            EXPLANATIONS => self.explanations.get(&ClaimId(key.to_string())).map(encode),
            CONTINUED => self.continued.get(key).map(encode),
            CONTINUES_FROM => self.continues_from.contains(key).then(Vec::new),
            _ => None,
        }
    }

    /// Writes each small piece of state that changed since the last sync.
    fn snapshot(&mut self) {
        let values = [
            encode(&self.now),
            encode(&self.next_proposal),
            encode(&self.held),
            encode(&self.blocked),
            encode(&self.calls),
            encode(&self.reviews),
            encode(&self.gen.loads),
        ];
        for (key, bytes) in SNAPSHOT.into_iter().zip(values) {
            let d = digest(&bytes);
            if self.persisted.get(key) != Some(&d) {
                self.stores.state.put(META, key, Some(bytes));
                self.persisted.insert(key, d);
            }
        }
    }

    /// Records which kernel the store was bootstrapped from.
    pub(crate) fn stamp_kernel(&mut self) {
        let stamp = encode(&(self.kernel.clone(), sha256_hex(self.kernel_text.as_bytes())));
        self.stores.state.put(META, KERNEL, Some(stamp));
    }

    /// Opens a store: bootstraps it if it is empty, and otherwise reopens it
    /// where it was last synced. The kernel must be the one the store runs.
    /// Reopening writes nothing to the log.
    pub fn open(
        stores: Stores<B>,
        host: Arc<Host>,
        source: Box<dyn LawSource>,
        kernel: &str,
        text: &str,
    ) -> Result<Self, EngineError> {
        if stores.log.head() == 0 {
            return Self::bootstrap_in(stores, host, source, kernel, text);
        }
        let had = Self::stamped(&stores)?;
        let want = (kernel.to_string(), sha256_hex(text.as_bytes()));
        if had != want {
            return Err(EngineError::KernelChanged { had, want });
        }
        Self::reopen(stores, host, source, kernel, text)
    }

    /// Opens a store to read beside the process that writes it: its laws,
    /// hooks, rules and working state as the writer last synced them. A
    /// reader writes nothing and settles nothing; [`Engine::catch_up`]
    /// brings it to the writer's later commits.
    pub fn open_reader(
        stores: Stores<B>,
        host: Arc<Host>,
        source: Box<dyn LawSource>,
        kernel: &str,
        text: &str,
    ) -> Result<Self, EngineError> {
        let had = Self::stamped(&stores)?;
        let want = (kernel.to_string(), sha256_hex(text.as_bytes()));
        if had != want {
            return Err(EngineError::KernelChanged { had, want });
        }
        let mut e = Self::reopening(stores, host, source, kernel, text)?;
        e.read_only = true;
        e.activate();
        e.compile_rules()?;
        e.activate();
        e.restore_reading()?;
        e.settled();
        e.seed_generative();
        let claims = Self::kernel_claims(&e.kernel, &e.kernel_text)?;
        e.closure = e.check_closure(&claims);
        Ok(e)
    }

    /// Catches a reader up with what its writer committed since: `refresh`
    /// moves its stores to the new snapshot, and `touched` names the claims
    /// that changed (`None`: any may have). Their explanations are read
    /// again, a changed rule declaration is compiled, and a normative
    /// change activates laws, hooks and rules as the writer did.
    pub fn catch_up(&mut self, refresh: impl FnOnce(&mut Stores<B>), touched: Option<&[ClaimId]>) -> Result<(), EngineError> {
        refresh(&mut self.stores);
        let Some(touched) = touched else {
            self.explanations.clear();
            for (key, v) in self.stores.state.load(EXPLANATIONS) {
                self.explanations.insert(ClaimId(key.clone()), decode(EXPLANATIONS, &key, &v)?);
            }
            *self.law_memo.borrow_mut() = Default::default();
            *self.schema_memo.borrow_mut() = Default::default();
            *self.extract_memo.borrow_mut() = None;
            self.restructure();
            self.compile_rules()?;
            self.activate();
            self.settled();
            return Ok(());
        };
        if touched.is_empty() {
            return Ok(());
        }
        let mut activate = false;
        for id in touched {
            match self.stores.state.get(EXPLANATIONS, id.as_str()) {
                Some(v) => {
                    self.explanations.insert(id.clone(), decode(EXPLANATIONS, id.as_str(), &v)?);
                }
                None => {
                    self.explanations.remove(id);
                }
            }
            let Some(s) = self.stores.facts.claim(id) else { continue };
            activate |= s.key.modality.is_normative();
            if s.key.relation == "rule" && s.claim.via_has {
                if let Some(rule) = self.rule_of(&s.claim)? {
                    self.pending_rules.insert(s.claim.subject_id(), rule);
                }
            }
        }
        *self.extract_memo.borrow_mut() = None;
        self.restructure();
        if activate {
            self.activate();
        }
        self.settled();
        Ok(())
    }

    /// Forgets the work a settle would do next, which a reader never runs.
    fn settled(&mut self) {
        self.reeval.clear();
        self.unless_delta.clear();
        self.delta.clear();
        self.changed.clear();
        self.touched.clear();
        self.continuing.clear();
        self.activation_pending = false;
    }

    /// The kernel the store runs: its label and the sha256 of its text.
    pub(crate) fn stamped(stores: &Stores<B>) -> Result<(String, String), EngineError> {
        match stores.state.get(META, KERNEL) {
            Some(bytes) => decode(META, KERNEL, &bytes),
            None => Err(EngineError::Kernel("the store records no kernel, so it cannot be reopened".into())),
        }
    }

    /// Reopens a store that holds a log, with `kernel` as its root kernel.
    pub(crate) fn reopen(
        stores: Stores<B>,
        host: Arc<Host>,
        source: Box<dyn LawSource>,
        kernel: &str,
        text: &str,
    ) -> Result<Self, EngineError> {
        let mut e = Self::reopening(stores, host, source, kernel, text)?;
        e.resume()?;
        Ok(e)
    }

    /// An engine over a store that holds a log, with its law roots read
    /// and verified and nothing activated.
    pub(crate) fn reopening(
        stores: Stores<B>,
        host: Arc<Host>,
        source: Box<dyn LawSource>,
        kernel: &str,
        text: &str,
    ) -> Result<Self, EngineError> {
        let mut e = Self::empty(stores, host, source, kernel, text, HashMap::new(), true);
        let laws: Vec<LogRecord> = e.stores.log.of_kind(LogKind::Laws).into_iter().map(|(_, r)| r).collect();
        e.roots = laws
            .iter()
            .filter_map(|r| match r {
                LogRecord::Laws { leaves, .. } => Some(Root::new(leaves.clone())),
                _ => None,
            })
            .collect();
        let differs = e.verify_roots(&laws);
        if !differs.is_empty() {
            return Err(EngineError::Law(differs.join("; ")));
        }
        Ok(e)
    }

    /// Brings a [`Engine::reopening`] engine back to where the store was
    /// last synced.
    pub(crate) fn resume(&mut self) -> Result<(), EngineError> {
        self.retrying = self
            .stores
            .queue
            .pending()
            .into_iter()
            .filter(|j| j.kind == "law-retry")
            .map(|j| String::from_utf8_lossy(&j.payload).into_owned())
            .collect();
        self.activate();
        self.compile_rules()?;
        self.activate();
        self.restore()?;
        self.settled();
        self.seed_generative();
        let claims = Self::kernel_claims(&self.kernel, &self.kernel_text)?;
        self.closure = self.check_closure(&claims);
        self.settle();
        Ok(())
    }

    /// Parses each stored rule declaration into `pending_rules`, oldest
    /// first, as register did when each was written. Registered rules stay
    /// registered, live or not.
    fn compile_rules(&mut self) -> Result<(), EngineError> {
        for id in self.stores.facts.with_relation("rule") {
            let Some(s) = self.stores.facts.claim(&id) else { continue };
            let c = s.claim;
            if !c.via_has {
                continue;
            }
            if let Some(rule) = self.rule_of(&c)? {
                self.pending_rules.insert(c.subject_id(), rule);
            }
        }
        Ok(())
    }

    /// The rule a `HAS rule:` declaration states, if its text is a rule.
    pub(crate) fn rule_of(&self, c: &Claim) -> Result<Option<Rule>, EngineError> {
        let text = schema::text(&c.object);
        let parsed: ParseOutput = self
            .computing::<entry::Parse>(Some("rule-text"), &ParseInput { part: "rule-text".into(), text })
            .map_err(EngineError::Law)?;
        Ok(match parsed {
            ParseOutput::Rule(rule) => Some(rule),
            _ => None,
        })
    }

    /// Reads the working state the last sync wrote.
    fn restore(&mut self) -> Result<(), EngineError> {
        self.fired.extend(self.stores.state.load(FIRED).iter().filter_map(|(key, _)| parse_fired(key)));
        for (key, v) in self.stores.state.load(DEPTH) {
            self.derivation_depth.insert(ClaimId(key.clone()), decode(DEPTH, &key, &v)?);
        }
        for (key, v) in self.stores.state.load(RUNS) {
            let Some([source, node]) = split::<2>(&key) else { continue };
            let run: crate::ExtractorRun = decode(RUNS, &key, &v)?;
            for id in &run.emitted {
                self.emitters.entry(id.clone()).or_default().insert((source.clone(), node.clone()));
            }
            self.runs.insert((source, node), run);
        }
        for (key, v) in self.stores.state.load(CONFRONTS) {
            let Some([subject, relation, object]) = split::<3>(&key) else { continue };
            self.confronts.insert(Triple { subject, relation, object }, decode(CONFRONTS, &key, &v)?);
        }
        for (key, v) in self.stores.state.load(CONTINUED) {
            self.continued.insert(key.clone(), decode(CONTINUED, &key, &v)?);
        }
        for (key, _) in self.stores.state.load(CONTINUES_FROM) {
            self.continues_from.insert(key);
        }
        self.restore_reading()
    }

    /// The working state reads use: explanations and the snapshot. Firings,
    /// depths, runs, confronts and continuity copies only steer writes.
    fn restore_reading(&mut self) -> Result<(), EngineError> {
        for (key, v) in self.stores.state.load(EXPLANATIONS) {
            self.explanations.insert(ClaimId(key.clone()), decode(EXPLANATIONS, &key, &v)?);
        }
        for (key, v) in self.stores.state.load(META) {
            let Some(name) = SNAPSHOT.into_iter().find(|k| *k == key) else { continue };
            match name {
                "now" => self.now = decode(META, name, &v)?,
                "next-proposal" => self.next_proposal = decode(META, name, &v)?,
                "held" => self.held = decode(META, name, &v)?,
                "blocked" => self.blocked = decode(META, name, &v)?,
                "calls" => self.calls = decode(META, name, &v)?,
                "reviews" => self.reviews = decode(META, name, &v)?,
                _ => self.gen.loads = decode(META, name, &v)?,
            }
            self.persisted.insert(name, digest(&v));
        }
        Ok(())
    }
}
