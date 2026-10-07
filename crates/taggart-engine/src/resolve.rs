//! Reads: the `resolve` hook, lookups, and explanations.

use std::collections::{BTreeMap, HashSet};

use taggart_host::entry;
use taggart_model::io::{AssertionView, Belief, Projection, ResolveInput, RevPoint, ViewFilter};
use taggart_model::query::FreshnessInfo;
use taggart_model::{Claim, ClaimId, ClaimKey, KeyObject, Modality, Term, Verdict};
use taggart_ports::{Assertion, Backend, FactPort, LawArtifact, LawUse, LogPort, LogRecord, ProjectionPort, Seq, StoredClaim, Support, SupportKind};

use crate::schema;
use crate::Engine;

/// Each source's tool on its latest assertion in `series`, if that is live.
fn stamps(series: &[Assertion]) -> Vec<(String, String)> {
    let mut latest: BTreeMap<&str, &Assertion> = BTreeMap::new();
    for a in series {
        latest.insert(&a.source, a);
    }
    (latest.into_iter())
        .filter(|(_, a)| !a.retracted && a.confidence > 0)
        .filter_map(|(s, a)| Some((s.to_string(), a.context.as_ref()?.tool.clone()?)))
        .collect()
}

/// [`Engine::taint`]'s breadth-first walk, which can stop and go on.
#[derive(Clone, Debug, Default)]
pub struct TaintWalk {
    /// The claims found, in the order [`Engine::taint`] lists them.
    pub found: Vec<ClaimId>,
    /// The next found claim whose dependents are still to be read.
    next: usize,
    seen: HashSet<ClaimId>,
}

impl TaintWalk {
    /// Whether every claim is found.
    pub fn done(&self) -> bool {
        self.next >= self.found.len()
    }
}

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
    /// Each source's tool on its latest live assertion, for an extractor
    /// its version and fingerprint ([`crate::stamp`]).
    pub stamps: Vec<(String, String)>,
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
    /// As [`Resolved::stamps`].
    pub stamps: Vec<(String, String)>,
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
        let stamps = stamps(&series);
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
        Some(Resolved { id: id.clone(), key: stored.key, claim: stored.claim, belief, projection, freshness, stamps })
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
            .with_subject_relation(subject, &relation)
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
        // Each assertion lands at a commit; one superseding another claim
        // lands at that claim's commit, so the commit's claim is checked.
        let mut seqs: Vec<Seq> = self.stores.facts.series(id).iter().map(|a| a.seq).collect();
        seqs.sort();
        seqs.dedup();
        for seq in seqs {
            if let Some(LogRecord::Commit { proposal, claim, laws: used, .. }) = self.stores.log.get(seq) {
                if &claim == id && !proposals.contains(&proposal) {
                    proposals.push(proposal);
                    laws.extend(LawArtifact::uses(&used).into_iter().filter(|u| !laws.contains(u)).collect::<Vec<_>>());
                }
            }
        }
        for proposal in &proposals {
            for (_, record) in self.stores.log.for_proposal(*proposal) {
                if let LogRecord::Verdict { law, verdict, .. } = record {
                    verdicts.push((law, verdict));
                }
            }
        }
        Why {
            supports: self.stores.facts.supports(id),
            verdicts,
            explanation: self.explanations.get(id).cloned().unwrap_or_default(),
            laws,
            stamps: stamps(&self.stores.facts.series(id)),
        }
    }

    /// The taint closure of `selector`, a source or `source@sha256:<fingerprint>`
    /// (a prefix will do): the claims the source asserts, and of those only the
    /// ones its latest assertion stamps with the fingerprint, then everything
    /// that rests on them, transitively. Seeds first, each in id order, then
    /// what rests on them in the order it is reached.
    pub fn taint(&self, selector: &str) -> Vec<ClaimId> {
        let mut walk = self.taint_walk(selector);
        self.taint_more(&mut walk, usize::MAX);
        walk.found
    }

    /// The start of [`Engine::taint`]'s walk: its seeds, found so far.
    pub fn taint_walk(&self, selector: &str) -> TaintWalk {
        let (source, fingerprint) = match selector.split_once("@sha256:") {
            Some((s, fp)) => (s, Some(fp)),
            None => (selector, None),
        };
        let mut seeds: Vec<ClaimId> = (self.stores.facts.supported_via(SupportKind::Asserted, source).into_iter())
            .filter(|id| {
                let Some(fp) = fingerprint else { return true };
                let latest = self.stores.facts.series(id).into_iter().rev().find(|a| a.source == source);
                latest
                    .and_then(|a| a.context)
                    .and_then(|c| c.tool)
                    .is_some_and(|t| crate::stamped_fingerprint(&t).is_some_and(|f| f.starts_with(fp)))
            })
            .collect();
        seeds.sort();
        seeds.dedup();
        let seen = seeds.iter().cloned().collect();
        TaintWalk { found: seeds, next: 0, seen }
    }

    /// Walks on until `walk` has found `until` claims or found them all.
    pub fn taint_more(&self, walk: &mut TaintWalk, until: usize) {
        while walk.found.len() < until && walk.next < walk.found.len() {
            let id = walk.found[walk.next].clone();
            walk.next += 1;
            for s in self.stores.facts.dependents(&id) {
                if walk.seen.insert(s.claim.clone()) {
                    walk.found.push(s.claim);
                }
            }
        }
    }

    /// [`Engine::find_all_in`] a page at a time: of the candidates after key
    /// `after`, the first `want` visible live claims, each with its key, and
    /// whether any is left after them. A key orders the candidates and never
    /// changes ([`FactPort::with_subject_relation_after`]).
    #[allow(clippy::too_many_arguments)]
    pub fn find_after_in(
        &self,
        view: &ReadView,
        subject: &str,
        relation: &str,
        object: &str,
        show_suggested: bool,
        after: Option<u64>,
        want: usize,
    ) -> (Vec<(u64, Resolved)>, bool) {
        if let Some(of) = schema::relation_info(&self.view(), relation).and_then(|i| i.inverse) {
            return self.find_after_in(view, object, &of, subject, show_suggested, after, want);
        }
        let relation = schema::canonical(&self.view(), relation);
        let matches = |s: &StoredClaim| {
            s.key.subject == subject
                && s.key.relation == relation
                && match &s.key.object {
                    KeyObject::Node(o) | KeyObject::Value(o) => o == object,
                    KeyObject::Attr => s.claim.object.canonical() == object,
                }
        };
        let page = |after, n| self.stores.facts.with_subject_relation_after(subject, &relation, after, n);
        self.visible_after(view, page, matches, show_suggested, after, want)
    }

    /// The claims about `node` visible and live in `view` a page at a time,
    /// as [`Engine::find_after_in`] pages them.
    pub fn about_after_in(&self, view: &ReadView, node: &str, after: Option<u64>, want: usize) -> (Vec<(u64, Resolved)>, bool) {
        let page = |after, n| self.stores.facts.about_after(node, after, n);
        self.visible_after(view, page, |_| true, true, after, want)
    }

    /// Reads keyed candidates from `page` until `want` of them that `keep`
    /// accepts resolve visible and live, and one more shows the list goes on.
    fn visible_after(
        &self,
        view: &ReadView,
        page: impl Fn(Option<u64>, usize) -> Vec<(u64, ClaimId)>,
        keep: impl Fn(&StoredClaim) -> bool,
        show_suggested: bool,
        mut after: Option<u64>,
        want: usize,
    ) -> (Vec<(u64, Resolved)>, bool) {
        let chunk = (want + 1).clamp(16, 1024);
        let mut out = Vec::new();
        loop {
            let candidates = page(after, chunk);
            let exhausted = candidates.len() < chunk;
            for (key, id) in candidates {
                after = Some(key);
                if !self.stores.facts.claim(&id).is_some_and(|s| keep(&s)) {
                    continue;
                }
                let Some(r) = self.resolve_in(view, &id, show_suggested).filter(|r| r.belief.live && r.projection.visible) else { continue };
                if out.len() == want {
                    return (out, true);
                }
                out.push((key, r));
            }
            if exhausted {
                return (out, false);
            }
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
