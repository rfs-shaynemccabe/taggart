//! Reads: the `resolve` hook, lookups, and explanations.

use taggart_host::entry;
use taggart_model::io::{AssertionView, Belief, Projection, ResolveInput, RevPoint, ViewFilter};
use taggart_model::query::FreshnessInfo;
use taggart_model::{Claim, ClaimId, ClaimKey, KeyObject, Modality, Term, Verdict};
use taggart_ports::{Backend, FactPort, LawUse, LogPort, LogRecord, ProjectionPort, Seq, Support};

use crate::schema;
use crate::Engine;

/// The view a read is made in: a branch ref, a point in the log, or both.
/// The default is the head of the whole log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadView {
    pub branch: Option<String>,
    pub as_of: Option<Seq>,
}

impl ReadView {
    pub fn branch(name: impl Into<String>) -> ReadView {
        ReadView { branch: Some(name.into()), as_of: None }
    }

    pub fn as_of(seq: Seq) -> ReadView {
        ReadView { branch: None, as_of: Some(seq) }
    }

    pub fn at(mut self, seq: Seq) -> ReadView {
        self.as_of = Some(seq);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub id: ClaimId,
    pub key: ClaimKey,
    pub claim: Claim,
    pub belief: Belief,
    pub projection: Projection,
    /// The subject's freshness, if a recipe derives it (kernel/generative).
    pub freshness: Option<FreshnessInfo>,
}

/// Why a claim is what it is: its supports, the verdicts on the proposals
/// that committed it, and any explanation its deriving law gave.
#[derive(Clone, Debug, PartialEq)]
pub struct Why {
    pub supports: Vec<Support>,
    pub verdicts: Vec<(String, Verdict)>,
    pub explanation: Vec<String>,
    /// The laws that admitted each commit of the claim.
    pub laws: Vec<LawUse>,
}

impl<B: Backend> Engine<B> {
    /// A live claim through `law/belief` and `law/projection`, at the head.
    pub fn resolve(&self, id: &ClaimId, show_suggested: bool) -> Option<Resolved> {
        self.resolve_in(&ReadView::default(), id, show_suggested)
    }

    /// A claim in a view. Support and liveness are kept for the whole log;
    /// the view filters on top of them. A claim must be live at `as_of` (or
    /// the head), except that a branch view re-judges claims about revisions
    /// by ancestry, so a retraction on another branch does not hide them.
    pub fn resolve_in(&self, view: &ReadView, id: &ClaimId, show_suggested: bool) -> Option<Resolved> {
        let series = self.stores.facts.series(id);
        let live = match view.as_of {
            None => self.stores.projection.is_live(id),
            Some(t) => self.stores.projection.live_at(id, t),
        };
        let on_dag = view.branch.is_some() && series.iter().any(|a| a.valid_at.is_some());
        if !live && !on_dag {
            return None;
        }
        let stored = self.stores.facts.claim(id)?;
        let heads: Option<Vec<RevPoint>> =
            view.branch.as_ref().map(|b| self.stores.log.ref_heads(b, view.as_of).unwrap_or_default());
        let series = series
            .into_iter()
            .map(|a| AssertionView {
                source: a.source,
                confidence: if a.retracted { 0 } else { a.confidence },
                negated: a.negated,
                tags: a.tags,
                rev: a.seq,
                lineage: a.lineage,
                at: a.valid_at,
            })
            .collect();
        let input = ResolveInput {
            id: id.clone(),
            key: stored.key.clone(),
            series,
            show_suggested,
            view: ViewFilter { as_of: view.as_of, heads },
        };
        let subject = stored.key.subject.clone();
        let belief: Belief = self.computing_for::<entry::Belief>(Some("rank"), &subject, &input).ok()?;
        let projection: Projection = self.computing_for::<entry::Projection>(Some("projection"), &subject, &input).ok()?;
        let freshness = self.freshness(&subject);
        Some(Resolved { id: id.clone(), key: stored.key, claim: stored.claim, belief, projection, freshness })
    }

    /// Visible live claims on `subject RELATION object`. The relation may be an
    /// alias, or a read-only `INVERSE` view, which finds `object R subject`.
    pub fn find(&self, subject: &str, relation: &str, object: &str) -> Vec<Resolved> {
        self.find_all(subject, relation, object, false)
    }

    /// Like [`Engine::find`], in a view.
    pub fn find_in(&self, view: &ReadView, subject: &str, relation: &str, object: &str) -> Vec<Resolved> {
        self.find_all_in(view, subject, relation, object, false)
    }

    /// Like [`Engine::find`], including `#suggested` claims.
    pub fn find_all(&self, subject: &str, relation: &str, object: &str, show_suggested: bool) -> Vec<Resolved> {
        self.find_all_in(&ReadView::default(), subject, relation, object, show_suggested)
    }

    pub fn find_all_in(
        &self,
        view: &ReadView,
        subject: &str,
        relation: &str,
        object: &str,
        show_suggested: bool,
    ) -> Vec<Resolved> {
        if let Some(of) = schema::relation_info(&self.view(), relation).and_then(|i| i.inverse) {
            return self.find_all_in(view, object, &of, subject, show_suggested);
        }
        let relation = schema::canonical(&self.view(), relation);
        self.stores
            .facts
            .about(subject)
            .into_iter()
            .filter(|id| {
                self.stores.facts.claim(id).is_some_and(|s| {
                    s.key.subject == subject
                        && s.key.relation == relation
                        && match &s.key.object {
                            KeyObject::Node(o) | KeyObject::Value(o) => o == object,
                            KeyObject::Attr => s.claim.object.canonical() == object,
                        }
                })
            })
            .filter_map(|id| self.resolve_in(view, &id, show_suggested))
            .filter(|r| r.belief.live && r.projection.visible)
            .collect()
    }

    /// The one visible claim on a triple at a modality.
    pub fn get(&self, subject: &str, modality: Modality, relation: &str, object: &str) -> Option<Resolved> {
        self.get_in(&ReadView::default(), subject, modality, relation, object)
    }

    pub fn get_in(&self, view: &ReadView, subject: &str, modality: Modality, relation: &str, object: &str) -> Option<Resolved> {
        self.find_in(view, subject, relation, object).into_iter().find(|r| r.key.modality == modality)
    }

    /// Visible live claims about a subject whose object is a claim reference to `id`.
    pub fn about_claim(&self, subject: &str, relation: &str, id: &ClaimId) -> Vec<Resolved> {
        self.find(subject, relation, &Term::claim_id(id.as_str()).canonical())
    }

    pub fn why(&self, id: &ClaimId) -> Why {
        let mut proposals = Vec::new();
        let mut verdicts = Vec::new();
        let mut laws = Vec::new();
        for (_, record) in self.stores.log.since(0) {
            if let LogRecord::Commit { proposal, claim, laws: used, .. } = record {
                if &claim == id {
                    proposals.push(proposal);
                    laws.extend(used.into_iter().filter(|u| !laws.contains(u)).collect::<Vec<_>>());
                }
            }
        }
        for (_, record) in self.stores.log.since(0) {
            if let LogRecord::Verdict { proposal, law, verdict } = record {
                if proposals.contains(&proposal) {
                    verdicts.push((law, verdict));
                }
            }
        }
        Why {
            supports: self.stores.facts.supports(id),
            verdicts,
            explanation: self.explanations.get(id).cloned().unwrap_or_default(),
            laws,
        }
    }

    /// Whether a claim is live at the head.
    pub fn is_live(&self, id: &ClaimId) -> bool {
        self.stores.projection.is_live(id)
    }

    /// Whether a claim is a visible live belief in a view, `#suggested` or not.
    pub fn is_live_in(&self, view: &ReadView, id: &ClaimId) -> bool {
        self.resolve_in(view, id, true).is_some_and(|r| r.belief.live && r.projection.visible)
    }
}
