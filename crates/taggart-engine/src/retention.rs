//! Retention (ARCHITECTURE D14, D7).
//!
//! A live `X PINS Y` keeps Y's existence claim alive on its own
//! (`law/existence`): a human pin is `MUST`, an agent pin a `LIKELY` lease,
//! a rule pin derived. A node that only its pins keep alive is degraded: its
//! inputs have dissolved.
//!
//! Revision content is retained by reachability. Each node's head, each
//! branch ref's heads, and every revision a live claim rests on (the anchor
//! or valid-time point of each source's latest assertion, or a revision the
//! claim names with `@rev:`/`@sha:`) are kept, with the revisions a kept
//! produced revision read. Liveness already follows supports from base
//! facts, axioms, and live pins, so this is reachability from them. The rest
//! is evicted, keeping the hash and the log record. Law artifacts are pinned
//! by the commits they admitted and are never evicted.

use taggart_model::io::RevPoint;
use taggart_model::ClaimId;
use taggart_ports::{Backend, FactPort, ProjectionPort, SupportKind};

use crate::Engine;

pub(crate) const PINS: &str = "PINS";
/// The blob pin retention holds on the content of kept revisions.
pub(crate) const RETAIN: &str = "retain";

/// What a retention sweep kept and evicted, by revision.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Retention {
    pub kept: Vec<RevPoint>,
    pub evicted: Vec<RevPoint>,
}

impl<B: Backend> Engine<B> {
    /// The `pinned` query: live, unnegated `PINS` claims on a node that are
    /// not `#suggested`.
    pub(crate) fn pinned(&self, node: &str) -> Vec<ClaimId> {
        self.stores
            .facts
            .with_object(node, PINS)
            .into_iter()
            .filter(|id| self.stores.projection.is_live(id))
            .filter(|id| {
                self.stores.facts.claim(id).is_some_and(|s| {
                    s.key.relation == PINS
                        && s.claim.object_id() == node
                        && !s.claim.negated
                        && !s.claim.modality.is_negative()
                        && !s.claim.has_tag("suggested")
                })
            })
            .collect()
    }

    /// Nodes that only their pins keep alive: a live existence claim of the
    /// node has a pin support, and no asserted support or derivation whose
    /// premises are all live.
    pub fn degraded(&self) -> Vec<String> {
        let live = |c: &ClaimId| self.stores.projection.is_live(c);
        let mut out: Vec<String> = Vec::new();
        for id in self.stores.facts.with_relation(PINS) {
            let Some(pin) = self.stores.facts.claim(&id).filter(|_| live(&id)) else { continue };
            let node = pin.claim.object_id();
            if out.contains(&node) {
                continue;
            }
            let held_by_pin = self.stores.facts.dependents(&id).into_iter().filter(|s| s.kind == SupportKind::Pin && live(&s.claim));
            let degraded = held_by_pin.into_iter().any(|s| {
                !self.stores.facts.supports(&s.claim).iter().any(|o| match o.kind {
                    SupportKind::Asserted => true,
                    SupportKind::Derivation => o.because.iter().all(live),
                    SupportKind::Existence | SupportKind::Pin => false,
                })
            });
            if degraded {
                out.push(node);
            }
        }
        out.sort();
        out
    }

    /// Sweeps revision content: keeps what is reachable, evicts the rest.
    /// [`Engine::retain_walk`] does it in slices.
    pub fn retain(&mut self) -> Retention {
        let mut walk = self.retain_walk();
        self.retain_step(&mut walk, &crate::ops::Budget::unbounded());
        walk.out
    }
}
