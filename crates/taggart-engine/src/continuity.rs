//! Identity continuity and settlement (ARCHITECTURE 8.5).
//!
//! `A CONTINUES-AS B` says B is A under a new identity (a rename, a move).
//! `engine:continuity` copies what the open world says about A onto B:
//! `A CONTINUES-AS B, A ?m ?r ?o => B ?m ?r ?o`. The copy's confidence is the
//! product of the two claims', and its class the higher of their epistemic
//! classes; a norm stays a norm, at full strength, and `law/continuity-norms`
//! decides whether it holds on B. Extractor claims are not copied (the
//! extractor re-emits them on B), nor are confront outcomes (confront
//! re-derives them). A pin on A is carried to B too; it stays durable only
//! when the continuity claim is observed, and is a `LIKELY` lease otherwise.
//! Each copy is supported by both claims, so retracting either withdraws it.
//!
//! `engine:settlement` writes `session SETTLED scope @rev:head`: the session
//! has settled the scope as of its head revision.

use std::collections::{BTreeMap, BTreeSet};

use taggart_model::{Claim, ClaimId, Confidence, Derivation, KeyObject, Modality, Term, Write, FULL_CONFIDENCE};
use taggart_ports::{Backend, FactPort, LogPort, ProjectionPort, StoredClaim};

use crate::retention::PINS;
use crate::schema;
use crate::{Engine, EngineError, SubmitOutcome};

pub(crate) const CONTINUES_AS: &str = "CONTINUES-AS";
pub(crate) const CONTINUITY: &str = "engine:continuity";
const SETTLEMENT: &str = "engine:settlement";
/// kernel/cluster's cluster type and membership relation.
const CLUSTER: &str = "Cluster";
const MEMBER_OF: &str = "IN";
/// The member overlap at which a rebuilt cluster keeps its identity.
pub(crate) const JACCARD: f64 = 0.5;

/// A claim `engine:continuity` wrote onto a continuation, and what it rests on.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Copied {
    claim: Claim,
    derivation: Derivation,
    id: Option<ClaimId>,
}

impl<B: Backend> Engine<B> {
    /// Queues `node` for continuity when a claim about it opens or closes and
    /// it continues as something.
    pub(crate) fn note_continuity(&mut self, id: &ClaimId) {
        let Some(s) = self.stores.facts.claim(id) else { return };
        if s.key.relation == CONTINUES_AS && self.continues_from.insert(s.key.subject.clone()) {
            self.persist(crate::open::CONTINUES_FROM, s.key.subject.clone());
        }
        let pinned = (s.key.relation == PINS).then(|| s.claim.object_id());
        for node in std::iter::once(s.key.subject).chain(pinned) {
            if self.continues_from.contains(&node) {
                self.continuing.insert(node);
            }
        }
    }

    /// The highest confidence among a claim's live sources.
    fn belief_confidence(&self, id: &ClaimId) -> Confidence {
        self.source_assertions(&id.0).iter().map(|a| a.confidence).max().unwrap_or(0)
    }

    /// Every live source of the claim is an extractor.
    fn extractor_only(&self, id: &ClaimId) -> bool {
        let view = self.view();
        let said = self.source_assertions(&id.0);
        !said.is_empty() && said.iter().all(|a| schema::types(&view, &a.source).iter().any(|t| t == "Extractor"))
    }

    fn copies(&self, a: &str) -> Vec<Copied> {
        let live: Vec<(ClaimId, StoredClaim)> = self
            .stores
            .facts
            .about(a)
            .into_iter()
            .filter(|id| self.stores.projection.is_live(id))
            .filter_map(|id| self.stores.facts.claim(&id).map(|s| (id, s)))
            .filter(|(_, s)| !s.claim.has_tag("suggested"))
            .collect();
        let (about, pins): (Vec<_>, Vec<_>) = live.into_iter().partition(|(_, s)| s.key.subject == a);
        let pins: Vec<_> =
            pins.into_iter().filter(|(_, s)| s.key.relation == PINS && !s.claim.negated && s.claim.object_id() == a).collect();
        let mut out = Vec::new();
        for (cid, c) in &about {
            let KeyObject::Node(b) = &c.key.object else { continue };
            let link = c.key.relation == CONTINUES_AS
                && !c.claim.via_has
                && !c.claim.negated
                && matches!(c.key.modality, Modality::Observed | Modality::Empirical);
            if !link {
                continue;
            }
            let link_confidence = self.belief_confidence(cid);
            for (xid, x) in &about {
                let outcome = self.cells.iter().any(|cell| cell.outcomes.contains(&x.key.relation));
                if x.key.relation == CONTINUES_AS || outcome || self.extractor_only(xid) {
                    continue;
                }
                let mut claim = x.claim.clone();
                claim.subject = Term::node(b);
                claim.label = None;
                claim.confidence = None;
                let norm = x.key.modality.is_normative();
                if !norm {
                    let empirical = c.key.modality == Modality::Empirical || x.key.modality == Modality::Empirical;
                    claim.modality = if empirical { Modality::Empirical } else { Modality::Observed };
                    let confidence = (link_confidence as u64 * self.belief_confidence(xid) as u64 / FULL_CONFIDENCE as u64) as Confidence;
                    if confidence < FULL_CONFIDENCE {
                        claim.confidence = Some(confidence);
                    }
                }
                out.push(Copied {
                    claim,
                    derivation: Derivation { via: CONTINUITY.into(), because: vec![cid.clone(), xid.clone()] },
                    id: None,
                });
            }
            for (pid, p) in &pins {
                let mut claim = p.claim.clone();
                claim.object = Term::node(b);
                claim.label = None;
                claim.confidence = None;
                if c.key.modality == Modality::Empirical {
                    claim.modality = Modality::Empirical;
                    let confidence = (link_confidence as u64 * self.belief_confidence(pid) as u64 / FULL_CONFIDENCE as u64) as Confidence;
                    if confidence < FULL_CONFIDENCE {
                        claim.confidence = Some(confidence);
                    }
                }
                out.push(Copied {
                    claim,
                    derivation: Derivation { via: CONTINUITY.into(), because: vec![cid.clone(), pid.clone()] },
                    id: None,
                });
            }
        }
        out
    }

    /// Recomputes what `node`'s continuations carry, and diffs it against
    /// the copies already written.
    pub(crate) fn continue_node(&mut self, node: &str) {
        let fresh = self.copies(node);
        let old = self.continued.remove(node).unwrap_or_default();
        self.persist(crate::open::CONTINUED, node.to_string());
        let same = |a: &Copied, b: &Copied| a.claim == b.claim && a.derivation == b.derivation;
        let mut kept: Vec<Copied> = Vec::new();
        for e in &old {
            if fresh.iter().any(|f| same(f, e)) {
                kept.push(e.clone());
            } else if let Some(id) = &e.id {
                self.withdraw(id, &e.derivation);
            }
        }
        for mut f in fresh {
            if kept.iter().any(|k| same(k, &f)) {
                continue;
            }
            let write = Write {
                claim: f.claim.clone(),
                source: CONTINUITY.into(),
                anchor: None,
                retract: false,
                derivation: Some(f.derivation.clone()),
                context: None,
            };
            match self.propose(write) {
                SubmitOutcome::Committed { id, .. } => f.id = Some(id),
                other => self.warnings.push(format!(
                    "continuity copy {} was not admitted: {}",
                    f.claim.pattern().canonical(),
                    other.why().join("; ")
                )),
            }
            kept.push(f);
        }
        if !kept.is_empty() {
            self.continued.insert(node.to_string(), kept);
        }
    }

    /// Jaccard continuity (kernel/cluster). An extractor run that stops
    /// emitting cluster K1 and starts emitting K2 is a rebuild: when the
    /// Jaccard similarity of their members is at least [`JACCARD`],
    /// `engine:continuity` writes `K1 LIKELY CONTINUES-AS K2`, at that
    /// similarity, before the run retracts K1, so what the open world says
    /// about K1 carries over to K2. Each old cluster continues as its most
    /// similar new one, ties to the smaller id. Nothing happens in a store
    /// without a `Cluster` type.
    ///
    /// Like any claim about K1, the link lives while K1 exists: a cluster
    /// someone pinned stays, degraded, and its pins and claims carry over; an
    /// unheld one dissolves with its link, which stays in the log.
    pub(crate) fn cluster_continuity(&mut self, anchor: &str, previous: &BTreeSet<ClaimId>, emitted: &BTreeSet<ClaimId>) {
        let view = self.view();
        if !schema::types(&view, CLUSTER).iter().any(|t| t == "Type") {
            return;
        }
        let clusters = |ids: &mut dyn Iterator<Item = &ClaimId>| {
            let mut kinds: BTreeSet<String> = BTreeSet::new();
            let mut members: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for id in ids {
                let Some(s) = self.stores.facts.claim(id) else { continue };
                if s.claim.negated {
                    continue;
                }
                let object = s.claim.object_id();
                match s.key.relation.as_str() {
                    "IS" if object == CLUSTER || schema::extends(&view, &object, CLUSTER) => {
                        kinds.insert(s.key.subject.clone());
                    }
                    MEMBER_OF => {
                        members.entry(object).or_default().insert(s.key.subject.clone());
                    }
                    _ => {}
                }
            }
            (kinds, members)
        };
        let (was, old_members) = clusters(&mut previous.iter());
        let (now, new_members) = clusters(&mut emitted.iter());
        drop(view);
        let gone: Vec<&String> = was.difference(&now).collect();
        let born: Vec<&String> = now.difference(&was).collect();
        let empty = BTreeSet::new();
        let mut links = Vec::new();
        for k1 in gone {
            let a = old_members.get(k1).unwrap_or(&empty);
            let best = born
                .iter()
                .map(|k2| {
                    let b = new_members.get(*k2).unwrap_or(&empty);
                    let union = a.union(b).count();
                    let j = if union == 0 { 0.0 } else { a.intersection(b).count() as f64 / union as f64 };
                    (j, *k2)
                })
                .fold(None, |best: Option<(f64, &String)>, (j, k2)| match best {
                    Some((bj, _)) if bj >= j => best,
                    _ => Some((j, k2)),
                });
            if let Some((j, k2)) = best.filter(|(j, _)| *j >= JACCARD) {
                links.push((k1.clone(), k2.clone(), j));
            }
        }
        for (k1, k2, j) in links {
            let mut claim = Claim::new(Term::node(&k1), Modality::Empirical, CONTINUES_AS, Term::node(&k2));
            let confidence = (j * FULL_CONFIDENCE as f64).round() as Confidence;
            if confidence < FULL_CONFIDENCE {
                claim.confidence = Some(confidence);
            }
            let outcome = self.propose(Write::new(claim, CONTINUITY).anchored(anchor.to_string()));
            if !outcome.is_committed() {
                self.warnings.push(format!("{k1} CONTINUES-AS {k2} was not admitted: {}", outcome.why().join("; ")));
            }
        }
    }

    /// `engine:settlement` writes `session SETTLED scope @rev:head`, anchored
    /// to the scope's head revision.
    pub fn settle_scope(&mut self, session: &str, scope: &str) -> Result<SubmitOutcome, EngineError> {
        let head = self
            .stores
            .log
            .head_revision(scope)
            .ok_or_else(|| EngineError::Law(format!("{scope} has no recorded revision to settle")))?;
        let rev = head.revision.rev;
        let mut claim = Claim::new(Term::node(session), Modality::Observed, "SETTLED", Term::node(scope));
        claim.set_context("rev", &rev);
        Ok(self.submit(Write::new(claim, SETTLEMENT).anchored(format!("{scope}@{rev}"))))
    }
}
