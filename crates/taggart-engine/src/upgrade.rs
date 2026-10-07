//! Law and kernel upgrades. A new pin judges writes from the point it
//! activates; what was committed before stays as it was. A re-admission
//! sweep re-judges committed writes under one law and marks each that would
//! now fail.
//!
//! A kernel upgrade replaces the root kernel a store runs. The new kernel's
//! laws must load as they would at bootstrap, and its key law must key the
//! old kernel's claims as the store holds them. Its claims are committed as
//! axioms, and the old kernel's claims it no longer makes are retracted for
//! the old kernel, each as a logged commit. Under a new label every kernel
//! claim is re-keyed, since `@kernel` forms keys: the supports and rule
//! firings that rested on an old claim move to the same claim under the new
//! label, so nothing that depended on it closes. The laws the new kernel
//! adds or re-pins become active, and each admit law among them re-judges
//! what was committed before it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use taggart_host::{entry, Host};
use taggart_model::io::{AdmitInput, KeyInput, KeyOutput};
use taggart_model::{sha256_hex, Claim, ClaimId, Verdict, Write};
use taggart_ports::{
    Assertion, Backend, Edge, Effect, FactPort, LawArtifact, LogPort, LogRecord, ProjectionPort, Seq, Stores, SupportKind,
};

use crate::queries::BootQueries;
use crate::{Engine, EngineError, LawSource, LoadedLaw};

/// What a kernel upgrade did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KernelUpgrade {
    /// The kernel the store ran: its label and the sha256 of its text.
    pub from: (String, String),
    /// The kernel it runs now.
    pub to: (String, String),
    /// Kernel claims the new kernel committed.
    pub asserted: Vec<ClaimId>,
    /// Claims of the old kernel retracted for it.
    pub retracted: Vec<ClaimId>,
    /// Supports and rule firings moved from an old kernel claim to the same
    /// claim under the new label.
    pub moved: usize,
    /// Laws the new kernel added or re-pinned.
    pub laws: Vec<String>,
    /// What the admit laws among them marked.
    pub readmitted: Vec<Readmission>,
}

impl fmt::Display for KernelUpgrade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let short = |h: &str| h.get(..12).unwrap_or(h).to_string();
        write!(
            f,
            "upgraded {} (sha256:{}) to {} (sha256:{}): {} kernel claims committed, {} retracted, {} supports moved, \
             {} laws added or re-pinned, {} writes marked",
            self.from.0,
            short(&self.from.1),
            self.to.0,
            short(&self.to.1),
            self.asserted.len(),
            self.retracted.len(),
            self.moved,
            self.laws.len(),
            self.readmitted.len()
        )
    }
}

/// One write a sweep marked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readmission {
    pub id: ClaimId,
    pub source: String,
    pub verdict: Verdict,
    /// Retracted for its source, rather than marked.
    pub retracted: bool,
}

impl<B: Backend> Engine<B> {
    /// Re-judges each live claim's latest assertion by each source under
    /// admit law `label`, as the source wrote it. One the law would now
    /// reject, hold, or cap is marked `#suggested`, or with `retract` is
    /// retracted for that source; a demotion adds its tag. Each mark is a
    /// logged commit naming the law. Axioms and derivations are not
    /// re-judged: rules re-derive from what stays usable.
    pub fn readmit(&mut self, label: &str, retract: bool) -> Result<Vec<Readmission>, EngineError> {
        let out = self.sweep(label, retract)?;
        self.settle();
        Ok(out)
    }

    fn sweep(&mut self, label: &str, retract: bool) -> Result<Vec<Readmission>, EngineError> {
        let live = self.stores.projection.live();
        self.sweep_over(label, retract, &live)
    }

    /// [`Engine::readmit`]'s sweep over the live claims `ids`.
    pub(crate) fn sweep_over(&mut self, label: &str, retract: bool, ids: &[ClaimId]) -> Result<Vec<Readmission>, EngineError> {
        let law = self
            .laws
            .get(label)
            .filter(|l| l.def.hook == "admit" && l.package.is_some())
            .cloned()
            .ok_or_else(|| EngineError::Law(format!("{label} is not a resolved admit law")))?;
        let mut out = Vec::new();
        for id in ids.iter().cloned() {
            let Some(stored) = self.stores.facts.claim(&id) else { continue };
            let key = KeyOutput { id: id.clone(), key: stored.key.clone() };
            let mut latest: BTreeMap<String, Assertion> = BTreeMap::new();
            for a in self.stores.facts.series(&id) {
                latest.insert(a.source.clone(), a);
            }
            let asserted: Vec<String> = self
                .stores
                .facts
                .supports(&id)
                .into_iter()
                .filter(|s| s.kind == SupportKind::Asserted)
                .map(|s| s.via)
                .collect();
            for (source, last) in latest {
                if last.retracted || source == self.kernel || !asserted.contains(&source) {
                    continue;
                }
                let mut write = Write::new(last.claim.clone(), &source);
                write.anchor = last.anchor.clone();
                if !self.matches(&law.def.matches, &write) || !self.applies(label, &key.key.subject) {
                    continue;
                }
                let input = AdmitInput { write: self.write_view(&write, &key, false) };
                let verdict = self.judge::<entry::Admit>(&law, &input, 0);
                let tag = match &verdict {
                    Verdict::Pass | Verdict::Split { .. } => continue,
                    Verdict::Demote { tag, .. } => Some(tag.clone()),
                    _ if retract => None,
                    _ => Some("suggested".to_string()),
                };
                if tag.as_ref().is_some_and(|t| last.claim.has_tag(t)) {
                    continue;
                }
                let retracted = tag.is_none();
                self.mark(&law, &key, &last, &verdict, tag).map_err(EngineError::Law)?;
                out.push(Readmission { id: id.clone(), source, verdict, retracted });
            }
        }
        Ok(out)
    }

    fn mark(&mut self, law: &LoadedLaw, key: &KeyOutput, last: &Assertion, verdict: &Verdict, tag: Option<String>) -> Result<(), String> {
        let mut claim = last.claim.clone();
        if let Some(t) = &tag {
            claim.add_tag(t);
        }
        let mut write = Write::new(claim.clone(), &last.source);
        write.anchor = last.anchor.clone();
        write.retract = tag.is_none();
        let proposal = self.new_proposal();
        let log = |e: taggart_ports::PortError| e.to_string();
        self.stores.log.append(LogRecord::Proposal { id: proposal, write }).map_err(log)?;
        let label = law.def.label.clone();
        self.stores.log.append(LogRecord::Verdict { proposal, law: label.clone(), verdict: verdict.clone() }).map_err(log)?;
        let fingerprint = law.def.pin.as_ref().map(|p| p.fingerprint.clone()).unwrap_or_default();
        let laws = vec![LawArtifact { fingerprint, labels: vec![label] }];
        let seq = self.stores.log.head() + 1;
        let effect = match tag {
            Some(_) => Effect {
                key: key.key.clone(),
                stores: true,
                assertion: Assertion { seq, tags: claim.tags.clone(), claim, ..last.clone() },
                superseded: Vec::new(),
                removed: Vec::new(),
                added: Vec::new(),
            },
            None => Effect {
                key: key.key.clone(),
                stores: false,
                assertion: Assertion { seq, confidence: 0, retracted: true, ..last.clone() },
                superseded: Vec::new(),
                removed: self
                    .stores
                    .facts
                    .supports(&key.id)
                    .iter()
                    .filter(|s| s.kind == SupportKind::Asserted && s.via == last.source)
                    .map(Edge::from)
                    .collect(),
                added: Vec::new(),
            },
        };
        let record = LogRecord::Commit { proposal, claim: key.id.clone(), laws, effect: Some(Box::new(effect.clone())) };
        self.stores.log.append(record).map_err(log)?;
        self.apply_effect(&key.id, seq, &effect).map_err(log)?;
        self.changed.insert(key.id.clone());
        if key.key.modality.is_normative() {
            self.activation_pending = true;
        }
        Ok(())
    }

    /// Opens a store as [`Engine::open`] does, and upgrades it if it runs
    /// another kernel (see the module docs). The upgrade becomes durable
    /// only once it is complete: if a step fails, nothing it wrote is kept
    /// and the store still runs the old kernel. `None` if there was nothing
    /// to upgrade.
    pub fn open_upgrading(
        stores: Stores<B>,
        host: Arc<Host>,
        source: Box<dyn LawSource>,
        kernel: &str,
        text: &str,
    ) -> Result<(Self, Option<KernelUpgrade>), EngineError> {
        if stores.log.head() == 0 {
            return Ok((Self::bootstrap_in(stores, host, source, kernel, text)?, None));
        }
        let had = Self::stamped(&stores)?;
        let want = (kernel.to_string(), sha256_hex(text.as_bytes()));
        if had == want {
            return Ok((Self::reopen(stores, host, source, kernel, text)?, None));
        }
        let mut engine = Self::reopening(stores, host, source, kernel, text)?;
        let upgraded = engine.upgrade_kernel(had, want, text);
        match upgraded {
            Ok(upgrade) => Ok((engine, Some(upgrade))),
            Err(e) => {
                B::abandon(engine.into_stores());
                Err(e)
            }
        }
    }

    /// Validates the new kernel against the store's law roots, so that its
    /// packages are loaded before any suite boots it as a fixture, then
    /// resumes the store under the old kernel and upgrades it.
    fn upgrade_kernel(&mut self, from: (String, String), to: (String, String), text: &str) -> Result<KernelUpgrade, EngineError> {
        let (old_label, kernel) = (from.0.clone(), to.0.clone());
        let claims = Self::kernel_claims(&kernel, text)?;
        let (_, mut laws) = self.root_laws(&kernel, &claims)?;
        self.kernel = old_label.clone();
        self.resume()?;
        let old = self.axioms(&old_label);
        std::mem::swap(&mut self.laws, &mut laws);
        let keyed = self.key_kernel(&claims, &old);
        std::mem::swap(&mut self.laws, &mut laws);
        let keys = keyed?;

        let pins = |laws: &BTreeMap<String, LoadedLaw>| -> BTreeMap<String, (Option<String>, Option<String>)> {
            laws.iter()
                .map(|(label, l)| (label.clone(), (l.def.pin.as_ref().ok().map(|p| p.fingerprint.clone()), l.def.conformance.clone())))
                .collect()
        };
        let before = pins(&self.laws);
        self.kernel = kernel.clone();
        self.kernel_text = text.to_string();
        let mut report =
            KernelUpgrade { from, to, asserted: Vec::new(), retracted: Vec::new(), moved: 0, laws: Vec::new(), readmitted: Vec::new() };

        let mut held: BTreeMap<ClaimId, Assertion> = old.into_iter().collect();
        let twins = twins(&held, &claims, &keys, &kernel);
        let last: HashMap<&ClaimId, usize> = keys.iter().enumerate().map(|(i, k)| (&k.id, i)).collect();
        for (i, (claim, key)) in claims.iter().zip(&keys).enumerate() {
            if last[&key.id] != i {
                continue;
            }
            if old_label == kernel && held.remove(&key.id).is_some_and(|a| a.claim == *claim) {
                continue;
            }
            self.commit_axiom(claim, key)?;
            if key.key.relation == "rule" && claim.via_has {
                if let Some(rule) = self.rule_of(claim)? {
                    self.pending_rules.insert(claim.subject_id(), rule);
                }
            }
            report.asserted.push(key.id.clone());
        }
        report.moved += self.move_firings(&twins);
        let doomed: BTreeSet<ClaimId> = held.keys().filter(|id| !twins.contains_key(*id)).cloned().collect();
        for (id, last) in held {
            report.moved += self.retract_axiom(&id, &last, &twins, &doomed)?;
            report.retracted.push(id);
        }

        self.activate();
        if let Some(l) = self.laws.values().find(|l| l.error.is_some() && laws.contains_key(&l.def.label)) {
            return Err(EngineError::KernelLaw { law: l.def.label.clone(), reason: l.error.clone().unwrap_or_default() });
        }
        let after = pins(&self.laws);
        report.laws = after.iter().filter(|(label, p)| before.get(*label) != Some(p)).map(|(label, _)| label.clone()).collect();
        self.settle_unsynced();
        for label in report.laws.clone() {
            if self.laws.get(&label).is_some_and(|l| l.def.hook == "admit") {
                report.readmitted.extend(self.sweep(&label, false)?);
            }
        }
        self.settle_unsynced();
        self.closure = self.check_closure(&claims);
        self.stamp_kernel();
        self.sync();
        Ok(report)
    }

    /// The live claims kernel `label` asserted, each with its last
    /// assertion by the kernel.
    fn axioms(&self, label: &str) -> Vec<(ClaimId, Assertion)> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for s in self.stores.facts.supports_via(SupportKind::Asserted, label) {
            if !seen.insert(s.claim.clone()) {
                continue;
            }
            let last = self.stores.facts.series(&s.claim).into_iter().rev().find(|a| a.source == label);
            if let Some(a) = last.filter(|a| !a.retracted) {
                out.push((s.claim, a));
            }
        }
        out
    }

    /// Keys a kernel's claims under the laws in `self.laws`, after checking
    /// that they key each claim in `old` as the store holds it.
    fn key_kernel(&self, claims: &[Claim], old: &[(ClaimId, Assertion)]) -> Result<Vec<KeyOutput>, EngineError> {
        let key = |claim: &Claim, bundle: &[Claim]| -> Result<KeyOutput, EngineError> {
            self.computing_with::<entry::Key>(Some("key"), &KeyInput { claim: claim.clone() }, &mut BootQueries(bundle))
                .map_err(EngineError::Law)
        };
        let bundle: Vec<Claim> = old.iter().map(|(_, a)| a.claim.clone()).collect();
        for (id, a) in old {
            let k = key(&a.claim, &bundle)?;
            if k.id != *id {
                return Err(EngineError::Kernel(format!(
                    "the new kernel's key law keys `{}` as {}, but the store holds it as {}",
                    a.claim.pattern().canonical(),
                    k.id.as_str(),
                    id.as_str()
                )));
            }
        }
        claims.iter().map(|c| key(c, claims)).collect()
    }

    /// Commits a kernel claim as an axiom of the kernel the store runs.
    fn commit_axiom(&mut self, claim: &Claim, key: &KeyOutput) -> Result<(), EngineError> {
        let source = self.kernel.clone();
        let asserted = self.stores.facts.supports(&key.id).iter().any(|s| s.kind == SupportKind::Asserted && s.via == source);
        let edge = Edge { claim: key.id.clone(), kind: SupportKind::Asserted, via: source.clone(), because: Vec::new() };
        let write = Write::new(claim.clone(), &source);
        self.kernel_commit(write, &key.id, |seq| Effect {
            key: key.key.clone(),
            stores: true,
            assertion: Assertion {
                source,
                seq,
                confidence: claim.confidence.unwrap_or(taggart_model::FULL_CONFIDENCE),
                negated: claim.negated,
                tags: claim.tags.clone(),
                lineage: true,
                anchor: None,
                valid_at: None,
                retracted: false,
                context: None,
                claim: claim.clone(),
            },
            superseded: Vec::new(),
            removed: Vec::new(),
            added: if asserted { Vec::new() } else { vec![edge] },
        })
    }

    /// Retracts an old kernel claim for the old kernel. If it has a twin,
    /// the supports that rest on it move there, except onto a claim that is
    /// `doomed` too. How many moved.
    fn retract_axiom(
        &mut self,
        id: &ClaimId,
        last: &Assertion,
        twins: &HashMap<ClaimId, ClaimId>,
        doomed: &BTreeSet<ClaimId>,
    ) -> Result<usize, EngineError> {
        let Some(stored) = self.stores.facts.claim(id) else { return Ok(0) };
        let twin = |c: &ClaimId| twins.get(c).cloned().unwrap_or_else(|| c.clone());
        let mut removed: Vec<Edge> =
            self.stores.facts.supports(id).iter().filter(|s| s.kind == SupportKind::Asserted && s.via == last.source).map(Edge::from).collect();
        let mut added = Vec::new();
        if twins.contains_key(id) {
            for s in self.stores.facts.dependents(id) {
                if doomed.contains(&s.claim) {
                    continue;
                }
                added.push(Edge { claim: twin(&s.claim), kind: s.kind, via: s.via.clone(), because: s.because.iter().map(twin).collect() });
                removed.push(Edge::from(&s));
            }
        }
        let moved = added.len();
        let mut write = Write::new(last.claim.clone(), &last.source);
        write.retract = true;
        self.kernel_commit(write, id, |seq| Effect {
            key: stored.key.clone(),
            stores: false,
            assertion: Assertion { seq, confidence: 0, retracted: true, ..last.clone() },
            superseded: Vec::new(),
            removed,
            added,
        })?;
        Ok(moved)
    }

    /// Re-keys each rule firing and recorded call that rests on a claim with
    /// a twin, onto the twin. How many firings moved.
    fn move_firings(&mut self, twins: &HashMap<ClaimId, ClaimId>) -> usize {
        if twins.is_empty() {
            return 0;
        }
        let twin = |c: &ClaimId| twins.get(c).cloned().unwrap_or_else(|| c.clone());
        let moving: Vec<(String, Vec<ClaimId>)> =
            self.fired.iter().filter(|(_, ids)| ids.iter().any(|i| twins.contains_key(i))).cloned().collect();
        for (label, ids) in &moving {
            self.fired.remove(&(label.clone(), ids.clone()));
            self.persist(crate::open::FIRED, crate::open::fired_key(label, ids));
            let moved: Vec<ClaimId> = ids.iter().map(twin).collect();
            self.persist(crate::open::FIRED, crate::open::fired_key(label, &moved));
            self.fired.insert((label.clone(), moved));
        }
        for call in self.calls.iter_mut().filter(|c| c.because.iter().any(|i| twins.contains_key(i))) {
            call.because = call.because.iter().map(twin).collect();
        }
        moving.len()
    }

    /// Logs a kernel's commit and applies it. `effect` gets the commit's
    /// sequence number.
    fn kernel_commit(&mut self, write: Write, id: &ClaimId, effect: impl FnOnce(Seq) -> Effect) -> Result<(), EngineError> {
        let proposal = self.new_proposal();
        self.stores.log.append(LogRecord::Proposal { id: proposal, write: write.clone() })?;
        let effect = effect(self.stores.log.head() + 1);
        let record = LogRecord::Commit { proposal, claim: id.clone(), laws: Vec::new(), effect: Some(Box::new(effect.clone())) };
        let seq = self.stores.log.append(record)?;
        self.touch_claim(&effect.key.relation, &write.claim, None);
        self.apply_effect(id, seq, &effect)?;
        if effect.key.modality.is_normative() {
            self.activation_pending = true;
        }
        if self.continues_from.contains(&effect.key.subject) {
            self.continuing.insert(effect.key.subject.clone());
        }
        Ok(())
    }
}

/// Each old kernel claim the new kernel makes under its own label, by id:
/// the id it has under the new label.
fn twins(held: &BTreeMap<ClaimId, Assertion>, claims: &[Claim], keys: &[KeyOutput], kernel: &str) -> HashMap<ClaimId, ClaimId> {
    let mut by_subject: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, c) in claims.iter().enumerate() {
        by_subject.entry(c.subject_id()).or_default().push(i);
    }
    let mut out = HashMap::new();
    for (id, a) in held {
        let mut c = a.claim.clone();
        c.set_context("kernel", kernel);
        let found = by_subject.get(&c.subject_id()).and_then(|is| is.iter().find(|i| claims[**i] == c));
        if let Some(i) = found.filter(|i| keys[**i].id != *id) {
            out.insert(id.clone(), keys[*i].id.clone());
        }
    }
    out
}
