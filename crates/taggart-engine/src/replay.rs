//! Replay (D7, `law/replay`, frozen).
//!
//! Replay rebuilds the fact store and the projection from the log alone. Each
//! commit records what it did to the fact store (its key, stored claim,
//! assertion, superseded values, and the supports it added and removed), and
//! each support withdrawn outside a commit is logged too. Replay applies the
//! records in order and re-derives liveness from the supports, which is the
//! core's own bookkeeping. It never re-runs a source or a law: the only law
//! it calls is `law/replay`, which reports a recorded revision that the
//! record alone cannot reproduce.

use taggart_host::entry;
use taggart_model::io::ReplayInput;
use taggart_ports::memory::Memory;
use taggart_ports::{Backend, BlobPort, FactPort, LogPort, LogRecord, ProjectionPort};

use crate::{Engine, EngineError};

/// A store rebuilt from a log.
pub struct Replayed {
    pub engine: Engine<Memory>,
    /// Recorded revisions `law/replay` says the record alone cannot reproduce.
    pub unreplayable: Vec<String>,
    /// Where the log's law roots differ from the ones the store held
    /// ([`Engine::verify_roots`]).
    pub roots: Vec<String>,
}

impl<B: Backend> Engine<B> {
    /// `law/replay` on one revision: why it cannot be replayed from the
    /// record alone, if it cannot.
    pub(crate) fn replay_check(&self, input: &ReplayInput) -> Result<Vec<String>, String> {
        Ok(self.computing::<entry::Replay>(Some("replay"), input)?.refused)
    }

    /// Rebuilds this store from its log into fresh in-memory stores, with
    /// the laws already loaded. Blobs come along: revision content that was
    /// not evicted, and the law artifacts and suites.
    pub fn replay(&self) -> Result<Replayed, EngineError> {
        self.replay_until(&mut |_, _| true)
    }

    /// [`Engine::replay`], asking `go_on` before each record, with its
    /// position and the log's length, whether to go on; it stops with an
    /// error when told not to.
    pub fn replay_until(&self, go_on: &mut dyn FnMut(u64, u64) -> bool) -> Result<Replayed, EngineError> {
        let mut e = self.detached(Memory::open());
        for law in self.laws.values() {
            let pinned = law.def.pin.as_ref().ok().map(|p| p.fingerprint.clone());
            for fp in pinned.into_iter().chain(law.def.conformance.clone()) {
                if let Some(bytes) = self.stores.blobs.get(&fp) {
                    e.stores.blobs.put(bytes);
                    let _ = e.stores.blobs.pin(&fp, &law.def.label);
                }
            }
        }
        for (_, spec) in self.prompts() {
            let Some((_, hex)) = spec.rsplit_once("sha256:") else { continue };
            if let Some(bytes) = self.stores.blobs.get(&hex.to_ascii_lowercase()) {
                e.put_prompt(&bytes);
            }
        }
        let mut unreplayable = Vec::new();
        let log = self.stores.log.since(0);
        let roots = self.verify_roots(log.iter().map(|(_, r)| r));
        let length = log.len() as u64;
        for (seq, record) in log {
            if !go_on(seq, length) {
                return Err(EngineError::Law(format!("replay stopped at record {seq} of {length}")));
            }
            if let LogRecord::Revision(r) = &record {
                let check = ReplayInput {
                    node: r.node.clone(),
                    rev: r.rev.clone(),
                    author: r.author.clone(),
                    fingerprint: r.fingerprint.clone(),
                    inputs: r.inputs.clone(),
                };
                unreplayable.extend(self.replay_check(&check).map_err(EngineError::Law)?);
                if let Some(bytes) = self.stores.blobs.get(&r.content_hash) {
                    e.stores.blobs.put(bytes);
                    let _ = e.stores.blobs.pin(&r.content_hash, crate::retention::RETAIN);
                }
            }
            let at = e.stores.log.append(record.clone())?;
            if at != seq {
                return Err(EngineError::Law(format!("record {seq} replayed at {at}")));
            }
            match record {
                LogRecord::Commit { claim, laws, effect, .. } => {
                    let Some(effect) = effect else {
                        return Err(EngineError::Law(format!(
                            "commit {seq} of {claim} records no effect, so replaying it would re-run its laws"
                        )));
                    };
                    for l in &laws {
                        let _ = e.stores.blobs.pin(&l.fingerprint, &format!("commit:{seq}"));
                    }
                    e.apply_effect(&claim, seq, &effect)?;
                }
                LogRecord::Withdrawn(edge) => {
                    e.remove_edge(&edge);
                    e.recheck(&edge.claim);
                }
                _ => {}
            }
        }
        e.delta.clear();
        e.changed.clear();
        e.touched.clear();
        e.continuing.clear();
        e.activation_pending = false;
        Ok(Replayed { engine: e, unreplayable, roots })
    }
}

impl Replayed {
    /// Where the rebuilt store differs from the one it was replayed from:
    /// the log, the set of claims, and each claim's stored form, assertion
    /// series, supports, and live intervals. Empty when replay reproduced it.
    pub fn mismatches<B: Backend>(&self, original: &Engine<B>) -> Vec<String> {
        let r = &self.engine.stores;
        let o = &original.stores;
        let mut out = Vec::new();
        if r.log.since(0) != o.log.since(0) {
            out.push("the log differs".to_string());
        }
        out.extend(self.roots.iter().cloned());
        let ids = o.facts.claims();
        if r.facts.claims() != ids {
            out.push("the set of claims differs".to_string());
        }
        for id in &ids {
            let supports = |f: &dyn FactPort| {
                let mut s: Vec<_> = f.supports(id).into_iter().map(|s| (s.kind, s.via, s.because)).collect();
                s.sort();
                s
            };
            if r.facts.claim(id) != o.facts.claim(id) {
                out.push(format!("{id}: the stored claim differs"));
            }
            if r.facts.series(id) != o.facts.series(id) {
                out.push(format!("{id}: the assertion series differs"));
            }
            if supports(&r.facts) != supports(&o.facts) {
                out.push(format!("{id}: the supports differ"));
            }
            if r.projection.intervals(id) != o.projection.intervals(id) {
                out.push(format!("{id}: the live intervals differ"));
            }
        }
        out
    }
}
