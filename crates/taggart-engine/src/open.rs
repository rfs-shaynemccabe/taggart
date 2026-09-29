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
use taggart_model::{codec, sha256_hex, ClaimId};
use taggart_ports::{Backend, FactPort, LogPort, LogRecord, QueuePort, StatePort, Stores};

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
    /// where it was last synced. The kernel must be the one the store was
    /// bootstrapped from. Reopening writes nothing to the log.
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
        let want = (kernel.to_string(), sha256_hex(text.as_bytes()));
        match stores.state.get(META, KERNEL) {
            Some(bytes) => {
                let had: (String, String) = decode(META, KERNEL, &bytes)?;
                if had != want {
                    return Err(EngineError::Kernel(format!(
                        "the store was bootstrapped from {} (kernel text sha256:{}), not {} (sha256:{})",
                        had.0, had.1, want.0, want.1
                    )));
                }
            }
            None => return Err(EngineError::Kernel("the store records no kernel, so it cannot be reopened".into())),
        }
        let mut e = Self::empty(stores, host, source, kernel, text, HashMap::new(), true);
        let laws: Vec<LogRecord> =
            e.stores.log.since(0).into_iter().map(|(_, r)| r).filter(|r| matches!(r, LogRecord::Laws { .. })).collect();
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
        e.retrying = e
            .stores
            .queue
            .pending()
            .into_iter()
            .filter(|j| j.kind == "law-retry")
            .map(|j| String::from_utf8_lossy(&j.payload).into_owned())
            .collect();
        e.activate();
        e.compile_rules()?;
        e.activate();
        e.restore()?;
        e.reeval.clear();
        e.delta.clear();
        e.changed.clear();
        e.touched.clear();
        e.continuing.clear();
        e.activation_pending = false;
        e.seed_generative();
        let claims = Self::kernel_claims(kernel, text)?;
        e.closure = e.check_closure(&claims);
        e.settle();
        Ok(e)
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
            let text = schema::text(&c.object);
            let parsed: ParseOutput = self
                .computing::<entry::Parse>(Some("rule-text"), &ParseInput { part: "rule-text".into(), text })
                .map_err(EngineError::Law)?;
            if let ParseOutput::Rule(rule) = parsed {
                self.pending_rules.insert(c.subject_id(), rule);
            }
        }
        Ok(())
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
        for (key, v) in self.stores.state.load(EXPLANATIONS) {
            self.explanations.insert(ClaimId(key.clone()), decode(EXPLANATIONS, &key, &v)?);
        }
        for (key, v) in self.stores.state.load(CONTINUED) {
            self.continued.insert(key.clone(), decode(CONTINUED, &key, &v)?);
        }
        for (key, _) in self.stores.state.load(CONTINUES_FROM) {
            self.continues_from.insert(key);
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
