//! Retention (README D14, D7).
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

use std::collections::BTreeSet;

use taggart_model::io::RevPoint;
use taggart_model::ClaimId;
use taggart_ports::{Backend, BlobPort, FactPort, LogPort, LogRecord, ProjectionPort, Revision, SupportKind};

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
            .about(node)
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
    pub fn retain(&mut self) -> Retention {
        let revisions: Vec<Revision> = self
            .stores
            .log
            .since(0)
            .into_iter()
            .filter_map(|(_, r)| match r {
                LogRecord::Revision(r) => Some(r),
                _ => None,
            })
            .collect();
        let keep = self.reachable_revisions(&revisions);
        let kept_hashes: BTreeSet<&str> =
            revisions.iter().filter(|r| keep.contains(&RevPoint::new(&r.node, &r.rev))).map(|r| r.content_hash.as_str()).collect();
        let mut out = Retention::default();
        for r in &revisions {
            let point = RevPoint::new(&r.node, &r.rev);
            if kept_hashes.contains(r.content_hash.as_str()) {
                if self.stores.blobs.has(&r.content_hash) {
                    let _ = self.stores.blobs.pin(&r.content_hash, RETAIN);
                }
                if keep.contains(&point) {
                    out.kept.push(point);
                }
                continue;
            }
            self.stores.blobs.unpin(&r.content_hash, RETAIN);
            if self.stores.blobs.has(&r.content_hash) && self.stores.blobs.evict(&r.content_hash).is_ok() {
                out.evicted.push(point);
            }
        }
        self.sync();
        out
    }

    fn reachable_revisions(&self, revisions: &[Revision]) -> BTreeSet<RevPoint> {
        let log = &self.stores.log;
        let recorded = |p: &RevPoint| log.revision(&p.node, &p.rev).is_some();
        let mut keep = BTreeSet::new();
        let nodes: BTreeSet<&str> = revisions.iter().map(|r| r.node.as_str()).collect();
        for node in nodes {
            if let Some(h) = log.head_revision(node) {
                keep.insert(RevPoint::new(node, &h.revision.rev));
            }
        }
        let refs: BTreeSet<String> = log
            .since(0)
            .into_iter()
            .filter_map(|(_, r)| match r {
                LogRecord::Ref { name, .. } => Some(name),
                _ => None,
            })
            .collect();
        for name in refs {
            keep.extend(log.ref_heads(&name, None).unwrap_or_default());
        }
        for id in self.stores.projection.live() {
            let Some(stored) = self.stores.facts.claim(&id) else { continue };
            let series = self.stores.facts.series(&id);
            let sources: BTreeSet<&str> = series.iter().map(|a| a.source.as_str()).collect();
            for source in sources {
                let Some(a) = series.iter().rev().find(|a| a.source == source).filter(|a| !a.retracted) else { continue };
                keep.extend(a.anchor.as_deref().and_then(RevPoint::parse));
                keep.extend(a.valid_at.clone());
            }
            for context in ["rev", "sha"] {
                if let Some(rev) = stored.claim.context(context) {
                    keep.insert(RevPoint::new(&stored.key.subject, rev));
                }
            }
        }
        let mut frontier: Vec<RevPoint> = keep.iter().cloned().collect();
        while let Some(p) = frontier.pop() {
            let Some(info) = log.revision(&p.node, &p.rev) else { continue };
            for input in info.revision.inputs.unwrap_or_default() {
                if keep.insert(input.clone()) {
                    frontier.push(input);
                }
            }
        }
        keep.retain(recorded);
        keep
    }
}
