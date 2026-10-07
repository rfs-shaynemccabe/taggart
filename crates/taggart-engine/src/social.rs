//! The social layer (ARCHITECTURE 8.4, 8.5): who answers for a claim's sources,
//! the review budget each principal draws on, and the holds `law/review`
//! places when it runs out.

use std::collections::BTreeMap;

use taggart_model::io::KeyOutput;
use taggart_model::query::SourceAssertion;
use taggart_model::{ClaimId, Write, STORE_SCOPE};
use taggart_ports::{Backend, FactPort, ProjectionPort};

use crate::schema;
use crate::{Engine, Held, SubmitOutcome};

/// Clock ticks in one review day.
pub const DAY: u64 = 86_400;

/// The law whose holds [`Engine::run_jobs`] releases.
const REVIEW_LAW: &str = "law/review";

impl<B: Backend> Engine<B> {
    /// A claim reference as an id: `$sha256:<id>`, a live claim's `$label`,
    /// or a bare id.
    pub(crate) fn claim_of(&self, node: &str) -> Option<ClaimId> {
        if let Some(hex) = node.strip_prefix("$sha256:") {
            return Some(ClaimId(hex.to_string()));
        }
        match node.strip_prefix('$') {
            Some(label) => self.stores.facts.labeled(label).into_iter().find(|id| self.stores.projection.is_live(id)),
            None => Some(ClaimId(node.to_string())),
        }
    }

    /// Each source's latest assertion of a claim, if it is live: not
    /// retracted and above 0%.
    pub(crate) fn source_assertions(&self, claim: &str) -> Vec<SourceAssertion> {
        let Some(id) = self.claim_of(claim) else { return Vec::new() };
        let view = self.view();
        let mut latest: BTreeMap<String, taggart_ports::Assertion> = BTreeMap::new();
        for a in self.stores.facts.series(&id) {
            latest.insert(a.source.clone(), a);
        }
        latest
            .into_values()
            .filter(|a| !a.retracted && a.confidence > 0)
            .map(|a| SourceAssertion {
                principal: schema::source_info(&view, &a.source).principal,
                source: a.source,
                negated: a.negated,
                confidence: a.confidence,
                context: a.context,
            })
            .collect()
    }

    /// The principal a source's review items are charged to: whoever
    /// answers for it, or the source itself.
    pub(crate) fn accountable(&self, source: &str) -> String {
        schema::source_info(&self.view(), source).principal.unwrap_or_else(|| source.to_string())
    }

    /// Who raised the evidence behind a challenge: the principal of the
    /// fact's most confident source.
    fn challenger(&self, fact: &str) -> Option<String> {
        let mut said = self.source_assertions(fact);
        said.sort_by(|a, b| b.confidence.cmp(&a.confidence).then_with(|| a.source.cmp(&b.source)));
        let top = said.into_iter().next()?;
        Some(top.principal.unwrap_or(top.source))
    }

    /// The scope a review item about `node` is budgeted in: the nearest
    /// scope with an owner, `store` otherwise. A claim reference is about
    /// its claim's subject.
    pub(crate) fn review_scope(&self, node: &str) -> String {
        let node = match node.starts_with('$') {
            true => self
                .claim_of(node)
                .and_then(|id| self.stores.facts.claim(&id))
                .map(|s| s.key.subject)
                .unwrap_or_else(|| node.to_string()),
            false => node.to_string(),
        };
        schema::owners(&self.view(), &node).into_iter().next().map(|o| o.scope).unwrap_or_else(|| STORE_SCOPE.to_string())
    }

    /// Review items the principal raised about `node`'s scope today.
    pub(crate) fn review_load(&self, principal: &str, node: &str) -> u32 {
        let scope = self.review_scope(node);
        self.reviews.get(&(self.now / DAY, principal.to_string(), scope)).copied().unwrap_or(0)
    }

    /// A committed write that an authority must review, and who and where
    /// it is charged: a `#suggested` write from a source (not a rule's or
    /// the engine's conclusion), or a challenge, charged to its challenger.
    fn review_charge(&self, write: &Write, key: &KeyOutput) -> Option<(String, String)> {
        if write.retract {
            return None;
        }
        let subject = &key.key.subject;
        if key.key.relation == "CHALLENGES" {
            return Some((self.challenger(subject)?, self.review_scope(subject)));
        }
        if write.derivation.is_some() || !write.claim.has_tag("suggested") {
            return None;
        }
        Some((self.accountable(&write.source), self.review_scope(subject)))
    }

    /// Counts a committed review item against its principal's budget.
    pub(crate) fn charge_review(&mut self, write: &Write, key: &KeyOutput) {
        if let Some((principal, scope)) = self.review_charge(write, key) {
            *self.reviews.entry((self.now / DAY, principal, scope)).or_default() += 1;
        }
    }

    /// Writes `law/review` holds in a queue, ranked: most confident first,
    /// then in intake order.
    pub fn review_queue(&self, queue: &str) -> Vec<&Held> {
        let mut out: Vec<&Held> = self.held.iter().filter(|h| h.law == REVIEW_LAW && h.queue == queue).collect();
        out.sort_by_key(|h| (std::cmp::Reverse(h.write.claim.confidence.unwrap_or(taggart_model::FULL_CONFIDENCE)), h.proposal));
        out
    }

    /// Re-admits every write `law/review` holds, in rank order. Those still
    /// over budget or below the evidence bar are held again; a released
    /// challenge becomes its confront outcome.
    pub(crate) fn release_reviews(&mut self) -> Vec<SubmitOutcome> {
        let (mut held, kept): (Vec<Held>, Vec<Held>) = std::mem::take(&mut self.held).into_iter().partition(|h| h.law == REVIEW_LAW);
        self.held = kept;
        held.sort_by_key(|h| (std::cmp::Reverse(h.write.claim.confidence.unwrap_or(taggart_model::FULL_CONFIDENCE)), h.proposal));
        let mut out = Vec::new();
        self.depth += 1;
        for h in held {
            let outcome = self.process(h.proposal, h.write.clone());
            if let SubmitOutcome::Committed { id, .. } = &outcome {
                self.adopt(&h.write, id);
            }
            out.push(outcome);
        }
        self.depth -= 1;
        out
    }

    /// The number of live sources behind a claim.
    pub(crate) fn live_sources(&self, id: &ClaimId) -> usize {
        self.source_assertions(&id.0).len()
    }
}
