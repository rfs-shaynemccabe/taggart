//! Confront detection (ARCHITECTURE 7.2).
//!
//! Claims that share a triple (subject, canonical relation, object) but have
//! different keys meet in the confront cell for their two classes. A closed-world extractor that ran on the
//! subject's current revision without emitting the triple contributes an
//! observed absence. Each triple's outcomes are recomputed when one of its
//! claims changes, and diffed against the outcomes already written.
//!
//! Norms are inherited (ARCHITECTURE D6): a norm on a type reaches its instances,
//! and a norm on a scope reaches its parts. A positive norm inherits on the
//! subject only; a negative one on both ends.

use std::collections::{BTreeSet, HashSet, VecDeque};

use taggart_model::io::{Cell, ConfrontInput, ConfrontOutput, Side};
use taggart_model::{Claim, ClaimId, Derivation, KeyObject, Modality, Term, Write};
use taggart_ports::{Backend, FactPort, LogPort, ProjectionPort, StoredClaim, SupportKind};

use crate::schema::{self};
use crate::{Engine, SubmitOutcome};

/// Norms reach down these: a type's instances (`IS`) and subtypes
/// (`EXTENDS`), and a scope's parts (`PART-OF`) (ARCHITECTURE D6).
const HIERARCHY: [&str; 3] = ["IS", "EXTENDS", "PART-OF"];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Triple {
    pub subject: String,
    pub relation: String,
    pub object: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Entry {
    claim: Claim,
    derivation: Derivation,
    id: Option<ClaimId>,
    why: Vec<String>,
}

impl Entry {
    fn same(&self, other: &Entry) -> bool {
        self.claim == other.claim && self.derivation == other.derivation
    }

    /// The write proposing this outcome, as admit may have tagged it.
    fn written_as(&self, write: &Write) -> bool {
        write.derivation.as_ref() == Some(&self.derivation)
            && write.claim.relation == self.claim.relation
            && write.claim.subject == self.claim.subject
            && write.claim.object == self.claim.object
    }
}

impl<B: Backend> Engine<B> {
    fn outcome_relation(&self, relation: &str) -> bool {
        self.cells.iter().any(|c| c.outcomes.iter().any(|o| o == relation))
    }

    pub(crate) fn triple_of(&self, id: &ClaimId) -> Option<Triple> {
        let s = self.stores.facts.claim(id)?;
        let KeyObject::Node(object) = &s.key.object else { return None };
        if s.claim.via_has || self.outcome_relation(&s.key.relation) {
            return None;
        }
        Some(Triple { subject: s.key.subject.clone(), relation: s.key.relation.clone(), object: object.clone() })
    }

    pub(crate) fn confront_pass(&mut self) {
        let mut triples: BTreeSet<Triple> = std::mem::take(&mut self.touched);
        for id in std::mem::take(&mut self.changed) {
            if let Some(t) = self.triple_of(&id) {
                triples.extend(self.reached(&id, &t));
                triples.insert(t);
            }
        }
        for t in triples {
            self.recompute(&t);
        }
    }

    /// Nodes `node` is under, nearest first: its types and their supertypes,
    /// and the scopes it is part of. Only observed and `MUST` claims count.
    fn above(&self, node: &str) -> Vec<String> {
        self.walk(node, true).into_iter().map(|(n, _)| n).collect()
    }

    /// Nodes under `node`: its instances, subtypes, and parts.
    fn below(&self, node: &str) -> Vec<String> {
        self.walk(node, false).into_iter().map(|(n, _)| n).collect()
    }

    /// The nodes reached, nearest first, each with its depth: 1 for a
    /// direct type, supertype or scope.
    fn walk(&self, node: &str, up: bool) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::from([node.to_string()]);
        let mut frontier = VecDeque::from([(node.to_string(), 0)]);
        while let Some((n, depth)) = frontier.pop_front() {
            let ids: Vec<ClaimId> = if up {
                HIERARCHY.iter().flat_map(|r| self.stores.facts.with_subject_relation(&n, r)).collect()
            } else {
                HIERARCHY.iter().flat_map(|r| self.stores.facts.with_object(&n, r)).collect()
            };
            for id in ids {
                let Some(s) = self.usable(&id) else { continue };
                let established = matches!(s.key.modality, Modality::Observed | Modality::Must);
                let KeyObject::Node(o) = &s.key.object else { continue };
                if s.claim.via_has || !established || !HIERARCHY.contains(&s.key.relation.as_str()) {
                    continue;
                }
                let next = match up {
                    true if s.key.subject == n => o.clone(),
                    false if *o == n => s.key.subject.clone(),
                    _ => continue,
                };
                if seen.insert(next.clone()) {
                    out.push((next.clone(), depth + 1));
                    frontier.push_back((next, depth + 1));
                }
            }
        }
        out
    }

    /// A norm on this relation reaches down the hierarchy. Not for the
    /// hierarchy relations themselves, relations about types or relations
    /// (their norms are about the type itself, D6), or a relation with its own
    /// `inherits_down`, such as `OWNS`.
    fn inherits(&self, relation: &str) -> bool {
        if HIERARCHY.contains(&relation) {
            return false;
        }
        schema::relation_info(&self.view(), relation).is_some_and(|i| {
            !i.attribute && !i.inherits_down && !i.domain.iter().any(|d| d == "Type" || d == "Relation")
        })
    }

    /// Visible norms on `relation` about `node`, with their objects.
    fn norms_about(&self, node: &str, relation: &str) -> Vec<(ClaimId, StoredClaim, String)> {
        self.norms_among(self.stores.facts.with_subject_relation(node, relation), node, relation)
    }

    /// The visible norms on `relation` about `node` among `ids`, with their objects.
    fn norms_among(&self, ids: Vec<ClaimId>, node: &str, relation: &str) -> Vec<(ClaimId, StoredClaim, String)> {
        ids.into_iter()
            .filter_map(|id| {
                let s = self.stores.facts.claim(&id)?;
                let KeyObject::Node(o) = s.key.object.clone() else { return None };
                let norm = s.key.subject == node
                    && s.key.relation == relation
                    && s.key.modality.is_normative()
                    && !s.claim.via_has
                    && self.stores.projection.is_live(&id)
                    && !s.claim.has_tag("suggested");
                norm.then_some((id, s, o))
            })
            .collect()
    }

    /// Norms on the triple's relation that reach it from above: a positive
    /// norm on something its subject is under, about its object; a negative
    /// norm on its subject or something above it, about its object or
    /// something above it (ARCHITECTURE D6). Each comes with how far up it
    /// was written: the depth of its subject above the triple's subject, then
    /// of its object above the triple's object.
    fn inherited_norms(&self, t: &Triple) -> Vec<(ClaimId, StoredClaim, (usize, usize))> {
        if !self.inherits(&t.relation) {
            return Vec::new();
        }
        let objects: Vec<(String, usize)> = std::iter::once((t.object.clone(), 0)).chain(self.walk(&t.object, true)).collect();
        let mut out = Vec::new();
        for (a, depth) in std::iter::once((t.subject.clone(), 0)).chain(self.walk(&t.subject, true)) {
            // Of the subject's own norms only those about what its object is under reach it,
            // so they are found by triple: a busy subject has many claims on the relation.
            let norms = if a == t.subject {
                let ids = objects[1..].iter().flat_map(|(o, _)| self.stores.facts.with_triple(&a, &t.relation, o)).collect();
                self.norms_among(ids, &a, &t.relation)
            } else {
                self.norms_about(&a, &t.relation)
            };
            for (id, s, o) in norms {
                let on_triple = a == t.subject && o == t.object;
                let object_depth = objects.iter().find(|(x, _)| *x == o).map(|(_, d)| *d);
                let reaches = if s.key.modality.is_negative() { object_depth.is_some() } else { a != t.subject && o == t.object };
                if reaches && !on_triple {
                    out.push((id, s, (depth, object_depth.unwrap_or(0))));
                }
            }
        }
        out
    }

    /// Triples under a positive norm that `node` inherits: `node R O` for
    /// each norm `A MUST R O` on something `node` is under. A closed-world
    /// extractor's absence on one of them is a violation.
    pub(crate) fn norm_triples(&self, node: &str) -> Vec<Triple> {
        let mut out = Vec::new();
        for a in self.above(node) {
            let ids = self.stores.facts.with_subject(&a);
            let relations: BTreeSet<String> =
                ids.iter().filter_map(|id| self.stores.facts.claim(id)).map(|s| s.key.relation).collect();
            for relation in relations.into_iter().filter(|r| self.inherits(r)) {
                for (_, s, object) in self.norms_about(&a, &relation) {
                    if !s.key.modality.is_negative() {
                        out.push(Triple { subject: node.to_string(), relation: relation.clone(), object });
                    }
                }
            }
        }
        out
    }

    /// Triples a changed claim reaches through the hierarchy. A norm reaches
    /// the claims below its subject (and, if negative, below its object); a
    /// hierarchy claim moves its subject's subtree under or out from norms.
    /// Triples with outcomes are included, so a withdrawn reach is undone.
    fn reached(&self, id: &ClaimId, t: &Triple) -> Vec<Triple> {
        let Some(s) = self.stores.facts.claim(id) else { return Vec::new() };
        let mut out = Vec::new();
        if HIERARCHY.contains(&t.relation.as_str()) {
            for y in std::iter::once(t.subject.clone()).chain(self.below(&t.subject)) {
                out.extend(self.norm_triples(&y));
                out.extend(self.triples_about(&y, None));
                out.extend(self.confronts_about(&y));
            }
        } else if s.key.modality.is_normative() && self.inherits(&t.relation) {
            let negative = s.key.modality.is_negative();
            let mut subjects = self.below(&t.subject);
            if negative {
                subjects.push(t.subject.clone());
            }
            let objects: HashSet<String> = std::iter::once(t.object.clone()).chain(self.below(&t.object)).collect();
            let under: HashSet<&String> = subjects.iter().collect();
            let fits = |x: &Triple| {
                x.relation == t.relation
                    && under.contains(&x.subject)
                    && if negative { objects.contains(&x.object) } else { x.object == t.object }
            };
            if !negative {
                out.extend(subjects.iter().map(|x| Triple { subject: x.clone(), relation: t.relation.clone(), object: t.object.clone() }));
            }
            out.extend(self.stores.facts.with_relation(&t.relation).iter().filter_map(|c| self.triple_of(c)).filter(|x| fits(x)));
            out.extend(self.confronts.keys().filter(|x| fits(x)).cloned());
        }
        out
    }

    /// Triples with outcomes whose subject is `node`.
    fn confronts_about(&self, node: &str) -> Vec<Triple> {
        let from = Triple { subject: node.to_string(), relation: String::new(), object: String::new() };
        self.confronts.range(from..).map(|(t, _)| t).take_while(|t| t.subject == node).cloned().collect()
    }

    /// Live, non-suggested claims on a triple, then the norms it inherits,
    /// plus an observed absence if one applies. The second value holds the
    /// inherited norms' ids.
    ///
    /// A narrower norm overrides a broader one (D6): a norm on the triple
    /// itself shadows every inherited norm, and of the inherited ones only
    /// the nearest are confronted.
    fn sides(&self, t: &Triple) -> (Vec<Side>, BTreeSet<ClaimId>) {
        let mut sides: Vec<Side> = self
            .stores
            .facts
            .with_triple(&t.subject, &t.relation, &t.object)
            .into_iter()
            .filter_map(|id| {
                let s = self.stores.facts.claim(&id)?;
                let on_triple = s.key.subject == t.subject
                    && s.key.relation == t.relation
                    && s.key.object == KeyObject::Node(t.object.clone())
                    && !s.claim.via_has;
                let visible = self.stores.projection.is_live(&id) && !s.claim.has_tag("suggested");
                (on_triple && visible).then(|| self.stored_side(id, s.claim))
            })
            .collect();
        let own = sides.first().map(|s| (s.claim.subject.clone(), s.claim.object.clone(), s.claim.contexts.clone()));
        let mut inherited = BTreeSet::new();
        if !sides.iter().any(|s| s.claim.modality.is_normative()) {
            let reaching = self.inherited_norms(t);
            let nearest = reaching.iter().map(|(_, _, d)| *d).min();
            for (id, s, _) in reaching.into_iter().filter(|(_, _, d)| Some(*d) == nearest) {
                inherited.insert(id.clone());
                sides.push(self.stored_side(id, s.claim));
            }
        }
        let observed = sides.iter().any(|s| s.claim.modality == Modality::Observed);
        if !observed && !sides.is_empty() && self.absent(t) {
            let (subject, object, contexts) = own.unwrap_or_else(|| {
                let object = sides.iter().find(|s| s.claim.object_id() == t.object).map(|s| s.claim.object.clone());
                (Term::node(&t.subject), object.unwrap_or_else(|| Term::node(&t.object)), Vec::new())
            });
            let mut claim = Claim::new(subject, Modality::Observed, t.relation.clone(), object);
            claim.contexts = contexts;
            let id = self.key(&claim).map(|k| k.id).unwrap_or_else(|_| ClaimId(String::new()));
            sides.push(Side { id, claim, absence: true, lineage: true, anchor: Some("artifact".into()) });
        }
        (sides, inherited)
    }

    /// A stored claim as a side, with the anchor kind of its live sources:
    /// `runtime` if any of them reads runtime evidence.
    fn stored_side(&self, id: ClaimId, claim: Claim) -> Side {
        let view = self.view();
        let anchors: BTreeSet<String> = self
            .stores
            .facts
            .series(&id)
            .iter()
            .filter(|a| !a.retracted)
            .filter_map(|a| schema::source_info(&view, &a.source).anchor)
            .collect();
        let anchor = if anchors.contains("runtime") { Some("runtime".into()) } else { anchors.into_iter().next() };
        Side { lineage: self.claim_lineage(&id), id, claim, absence: false, anchor }
    }

    /// An extractor that emits the relation ran on the subject's current revision.
    fn absent(&self, t: &Triple) -> bool {
        let Some(head) = self.stores.log.head_revision(&t.subject) else { return false };
        let view = self.view();
        self.runs.iter().any(|((extractor, node), run)| {
            node == &t.subject && run.rev == head.revision.rev && schema::emits(&view, extractor).contains(&t.relation)
        })
    }

    /// The most specific cell for two sides, with the sides in the cell's order.
    fn cell_for<'a>(&self, t: &Triple, a: &'a Side, b: &'a Side) -> Option<(Cell, &'a Side, &'a Side)> {
        let relation = t.relation.as_str();
        let (ca, cb) = (a.claim.modality.class(), b.claim.modality.class());
        let fits = |c: &Cell| -> Option<bool> {
            if c.left == ca && c.right == cb {
                Some(false)
            } else if c.left == cb && c.right == ca {
                Some(true)
            } else {
                None
            }
        };
        let pick = |exact: bool| {
            self.cells
                .iter()
                .filter(|c| if exact { c.relation == relation } else { c.relation == "*" })
                .filter(|c| self.applies(&c.law, &t.subject))
                .find_map(|c| fits(c).map(|swap| (c.clone(), swap)))
        };
        let (cell, swap) = pick(true).or_else(|| pick(false))?;
        Some(if swap { (cell, b, a) } else { (cell, a, b) })
    }

    /// Pairs of sides that meet. An empirical claim with more than one live
    /// source also meets itself, so `law/independence` can weigh its sources.
    fn outcomes(&mut self, t: &Triple) -> Vec<Entry> {
        let (sides, inherited) = self.sides(t);
        let mut out = Vec::new();
        for i in 0..sides.len() {
            for j in i..sides.len() {
                let s = &sides[i];
                if i == j && (s.absence || s.claim.modality != Modality::Empirical || self.live_sources(&s.id) < 2) {
                    continue;
                }
                let norms = sides[i].claim.modality.is_normative() && sides[j].claim.modality.is_normative();
                if norms && (inherited.contains(&sides[i].id) || inherited.contains(&sides[j].id)) {
                    // A narrower norm overrides a broader one; it does not conflict with it.
                    continue;
                }
                let Some((cell, left, right)) = self.cell_for(t, &sides[i], &sides[j]) else { continue };
                let input = ConfrontInput { cell: cell.clone(), left: left.clone(), right: right.clone() };
                let result: Result<ConfrontOutput, String> = match self.laws.get(&cell.law) {
                    Some(law) => self.call::<taggart_host::entry::Confront>(law, &input).map_err(|e| format!("{}: {e}", cell.law)),
                    None => Err(format!("no law {}", cell.law)),
                };
                let outcome = match result {
                    Ok(o) => o,
                    Err(e) => {
                        self.warnings.push(e);
                        continue;
                    }
                };
                let mut because: Vec<ClaimId> =
                    [left, right].iter().filter(|s| !s.absence).map(|s| s.id.clone()).collect();
                because.sort();
                because.dedup();
                for o in outcome.outcomes {
                    out.push(Entry {
                        claim: Claim::new(o.subject, o.modality, o.relation, o.object),
                        derivation: Derivation { via: cell.law.clone(), because: because.clone() },
                        id: None,
                        why: o.why,
                    });
                }
            }
        }
        out
    }

    fn recompute(&mut self, t: &Triple) {
        let fresh = self.outcomes(t);
        let old = self.confronts.remove(t).unwrap_or_default();
        self.persist(crate::open::CONFRONTS, crate::open::triple_key(t));
        let mut kept = Vec::new();
        // An outcome that was never admitted (held, or refused) is proposed
        // again, so new evidence can release it.
        for e in &old {
            match &e.id {
                Some(_) if fresh.iter().any(|f| f.same(e)) => kept.push(e.clone()),
                Some(id) => self.withdraw(id, &e.derivation),
                None => self.held.retain(|h| !e.written_as(&h.write)),
            }
        }
        for mut f in fresh {
            if kept.iter().any(|k| k.same(&f)) {
                continue;
            }
            let write = Write {
                claim: f.claim.clone(),
                source: f.derivation.via.clone(),
                anchor: None,
                retract: false,
                derivation: Some(f.derivation.clone()),
                context: None,
            };
            match self.propose(write) {
                SubmitOutcome::Committed { id, .. } => {
                    self.explanations.insert(id.clone(), f.why.clone());
                    self.persist(crate::open::EXPLANATIONS, id.0.clone());
                    f.id = Some(id);
                }
                other => self.warnings.push(format!(
                    "confront outcome {} was not admitted: {}",
                    f.claim.pattern().canonical(),
                    other.why().join("; ")
                )),
            }
            kept.push(f);
        }
        if !kept.is_empty() {
            self.confronts.insert(t.clone(), kept);
        }
    }

    /// A held confront outcome was released and committed as `id`.
    pub(crate) fn adopt(&mut self, write: &Write, id: &ClaimId) {
        let mut adopted = Vec::new();
        for (t, es) in self.confronts.iter_mut() {
            for e in es.iter_mut() {
                if e.id.is_none() && e.written_as(write) {
                    e.id = Some(id.clone());
                    self.explanations.insert(id.clone(), e.why.clone());
                    adopted.push(crate::open::triple_key(t));
                }
            }
        }
        for key in adopted {
            self.persist(crate::open::CONFRONTS, key);
            self.persist(crate::open::EXPLANATIONS, id.0.clone());
        }
    }

    pub(crate) fn withdraw(&mut self, id: &ClaimId, d: &Derivation) {
        for s in self.stores.facts.supports(id) {
            if s.kind == SupportKind::Derivation && s.via == d.via && s.because == d.because {
                self.withdraw_support(&s);
            }
        }
        self.recheck(id);
    }

    /// Current confront outcomes on a triple.
    pub fn confronts(&self, t: &Triple) -> Vec<ClaimId> {
        self.confronts.get(t).map(|es| es.iter().filter_map(|e| e.id.clone()).collect()).unwrap_or_default()
    }

    /// The observed-absence check made visible, for tests and `why`.
    pub fn is_absent(&self, t: &Triple) -> bool {
        self.absent(t)
    }
}
