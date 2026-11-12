//! The review surface: `#suggested` claims waiting on an owner, and
//! `law/dismissal`, the core law that judges `X MUST DISMISSES $claim`.

use std::collections::BTreeSet;

use taggart_model::io::KeyOutput;
use taggart_model::{ClaimId, KeyObject, Modality, Verdict, Write, STORE_SCOPE, SYSTEM_PRINCIPAL};
use taggart_ports::{Backend, FactPort, ProjectionPort};

use crate::resolve::Resolved;
use crate::schema;
use crate::Engine;

/// The relation an owner declines a suggestion with.
pub const DISMISSES: &str = "DISMISSES";

const SUGGESTED: &str = "suggested";

impl<B: Backend> Engine<B> {
    /// `law/dismissal`: `X MUST DISMISSES $C` is written by X itself (or
    /// whoever X acts for), about a live `#suggested` claim C, and X owns a
    /// scope containing C's subject. Anything else is refused, with why.
    pub(crate) fn dismissal_check(&self, write: &Write, key: &KeyOutput) -> Option<Vec<String>> {
        if key.key.relation != DISMISSES || write.retract || write.source == SYSTEM_PRINCIPAL {
            return None;
        }
        let KeyObject::Node(target) = &key.key.object else {
            return Some(vec!["DISMISSES names a claim: write `X MUST DISMISSES $sha256:<id>`".into()]);
        };
        let acting_as = self.acting_as(&write.source);
        if !acting_as.contains(&key.key.subject) {
            return Some(vec![format!("{} may dismiss only as itself, not as {}", write.source, key.key.subject)]);
        }
        let Some(id) = target.starts_with('$').then(|| self.claim_of(target)).flatten() else {
            return Some(vec![format!("{target} is not a claim reference")]);
        };
        let Some(stored) = self.stores.facts.claim(&id) else {
            return Some(vec![format!("{target} names no stored claim")]);
        };
        if !self.is_suggestion(&id) {
            return Some(vec![format!("{target} is not a live #suggested claim; only suggestions are dismissed")]);
        }
        let view = self.view();
        if schema::owners(&view, &stored.key.subject).iter().any(|o| acting_as.contains(&o.principal)) {
            return None;
        }
        Some(vec![format!(
            "{} does not own {} or a scope containing it, so it cannot dismiss suggestions about it",
            write.source, stored.key.subject
        )])
    }

    /// Who a source acts as: itself, the groups it is `PART-OF`, and, for a
    /// connector, the principal it acts for and that principal's groups.
    fn acting_as(&self, source: &str) -> Vec<String> {
        let view = self.view();
        let mut out = vec![source.to_string()];
        out.extend(schema::ancestors(&view, source, "PART-OF"));
        if let Some(p) = schema::source_info(&view, source).acts_for {
            out.extend(schema::ancestors(&view, &p, "PART-OF"));
            out.insert(1, p);
        }
        out
    }

    /// Whether a claim is live and `#suggested` as `law/projection` sees it
    /// at the head: no live source asserts it without the tag.
    pub fn is_suggestion(&self, id: &ClaimId) -> bool {
        self.resolve(id, true).is_some_and(|r| r.belief.live && r.projection.tags.iter().any(|t| t == SUGGESTED))
    }

    /// Whether an owner has dismissed a claim: a live `X MUST DISMISSES $C`.
    pub fn is_dismissed(&self, id: &ClaimId) -> bool {
        let reference = format!("$sha256:{}", id.0);
        self.stores.facts.with_object(&reference, DISMISSES).into_iter().any(|d| {
            self.stores.projection.is_live(&d)
                && self.stores.facts.claim(&d).is_some_and(|s| s.claim.modality == Modality::Must && !s.claim.negated)
        })
    }

    /// The live `#suggested` claims no owner has dismissed, most confident
    /// first, then by id. With a scope, only those whose subject, or node
    /// object, is the scope or `PART-OF` it; `store` is every claim.
    pub fn suggested(&self, scope: Option<&str>) -> Vec<Resolved> {
        let scope = scope.filter(|s| *s != STORE_SCOPE);
        let mut out: Vec<Resolved> = self
            .stores
            .projection
            .live()
            .into_iter()
            .filter(|id| self.stores.facts.series(id).iter().any(|a| a.tags.iter().any(|t| t == SUGGESTED)))
            .filter_map(|id| self.resolve(&id, true))
            .filter(|r| r.belief.live && r.projection.tags.iter().any(|t| t == SUGGESTED))
            .filter(|r| scope.is_none_or(|s| self.in_scope(r, s)))
            .filter(|r| !self.is_dismissed(&r.id))
            .collect();
        out.sort_by(|a, b| b.belief.confidence.cmp(&a.belief.confidence).then_with(|| a.id.cmp(&b.id)));
        out
    }

    /// Why a claim was demoted to `#suggested`: each demoting verdict's reasons.
    pub fn suggestion_reasons(&self, id: &ClaimId) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (_, verdict) in self.why(id).verdicts {
            if let Verdict::Demote { tag, why } = verdict {
                if tag == SUGGESTED {
                    for w in why {
                        if !out.contains(&w) {
                            out.push(w);
                        }
                    }
                }
            }
        }
        out
    }

    /// Whether a claim is about `scope`: its subject (a claim reference's
    /// subject, for a claim about a claim) or its node object is the scope or
    /// is `PART-OF` it.
    fn in_scope(&self, r: &Resolved, scope: &str) -> bool {
        let view = self.view();
        let mut nodes = BTreeSet::new();
        let subject = match r.key.subject.starts_with('$') {
            true => self.claim_of(&r.key.subject).and_then(|id| self.stores.facts.claim(&id)).map(|s| s.key.subject),
            false => Some(r.key.subject.clone()),
        };
        nodes.extend(subject);
        if let KeyObject::Node(o) = &r.key.object {
            if !o.starts_with('$') {
                nodes.insert(o.clone());
            }
        }
        nodes.iter().any(|n| n == scope || schema::ancestors(&view, n, "PART-OF").iter().any(|a| a == scope))
    }
}
