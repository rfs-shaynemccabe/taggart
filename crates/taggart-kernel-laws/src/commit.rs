//! `commit` hook: `law/existence` (part `support`), `law/valid-time` (part
//! `visibility`). `replay` hook: `law/replay`.

use taggart_law_sdk::query;
use taggart_model::io::{CommitInput, Existence, ReplayCheck, ReplayInput, RevPoint, ValidTime, WriteView};
use taggart_model::{ClaimId, Term};

/// A claim exists only while the nodes it is about do: it is supported by the
/// existence claim of its subject and of its object (D1). A norm a connector
/// wrote for a principal is also supported by that principal's `OWNS` claims
/// over the norm's scopes, so it goes dark when the authority does (D4).
///
/// A live `X PINS Y` supports Y's existence claim on its own, so Y outlives
/// its inputs (README D14). The pin does not rest on Y's existence, or the
/// two would only hold each other up.
pub fn existence(c: CommitInput) -> Existence {
    let w = &c.write;
    let pin = is_pin(w);
    let mut supports = Vec::new();
    let mut add = |e: ClaimId| {
        if e != w.id && !supports.contains(&e) {
            supports.push(e);
        }
    };
    for node in crate::admit::nodes(w) {
        if pin && node == w.claim.object.canonical() {
            continue;
        }
        if let Some(e) = query::existence(&node) {
            add(e);
        }
    }
    if !w.retract && w.claim.modality.is_normative() && query::source(&w.source).acts_for.is_some() {
        let acting_as = crate::admit::acting_as(&w.source);
        for scope in crate::admit::norm_scopes(w) {
            let owns = query::owners(&scope).into_iter().find(|o| acting_as[1..].contains(&o.principal));
            if let Some(id) = owns.and_then(|o| o.claim) {
                add(id);
            }
        }
    }
    let introduces = matches!(w.key.relation.as_str(), "IS" | "ALIAS")
        && !w.claim.negated
        && !w.claim.via_has
        && matches!(w.claim.subject, Term::Node(_) | Term::Label(_));
    let pinned_by = if introduces && !w.retract { query::pinned(&w.key.subject) } else { Vec::new() };
    let live_pin = pin && !w.retract && !w.claim.has_tag("suggested");
    let pins = if live_pin { query::existence(&w.claim.object.canonical()).into_iter().collect() } else { Vec::new() };
    Existence { supports, pinned_by, pins }
}

fn is_pin(w: &WriteView) -> bool {
    w.key.relation == "PINS"
        && !w.claim.negated
        && !w.claim.modality.is_negative()
        && matches!(w.claim.object, Term::Node(_) | Term::Label(_))
}

/// `law/replay`: replay reads recorded revisions and never re-runs a source
/// (D7), so a revision written by a non-deterministic source that pins an
/// artifact is recorded with the fingerprint of the artifact it ran, which
/// must be the pinned one, and the revisions it read. A person or an agent
/// pins no artifact; its revision is its own record.
pub fn replay(r: ReplayInput) -> ReplayCheck {
    let mut refused = Vec::new();
    let Some(author) = &r.author else { return ReplayCheck { refused } };
    let source = query::source(author);
    let pinned = source.implementation.as_deref().and_then(|s| s.rsplit_once("sha256:")).map(|(_, h)| h.to_ascii_lowercase());
    let Some(pinned) = pinned.filter(|_| !source.deterministic) else { return ReplayCheck { refused } };
    let at = format!("{}@{}", r.node, r.rev);
    match &r.fingerprint {
        None => refused.push(format!(
            "{at} was written by {author}, which is not deterministic: record the fingerprint of the artifact it ran"
        )),
        Some(f) if f.to_ascii_lowercase() != pinned => {
            refused.push(format!("{at} was written by {author} running sha256:{f}, not its pinned sha256:{pinned}"))
        }
        Some(_) => {}
    }
    if r.inputs.is_none() {
        refused.push(format!("{at} was written by {author}, which is not deterministic: record the revisions it read"));
    }
    ReplayCheck { refused }
}

/// Valid time follows ancestry on the revision DAG (D1). An assertion holds
/// from its commit and, when it is about a revision, from that point on the
/// DAG: an extractor run's anchor, or `@sha:REV` on the subject. A claim
/// asserted at A and retracted at B is visible at V when V descends from A
/// and not from B; the resolve laws apply this in branch views. A new value on
/// a functional relation supersedes the source's old value at the same point.
pub fn valid_time(c: CommitInput) -> ValidTime {
    let w = &c.write;
    let at = w.anchor.clone().or_else(|| w.claim.context("sha").map(|rev| RevPoint::new(w.key.subject.clone(), rev)));
    let supersede = !w.retract && query::relation(&w.claim.relation).is_some_and(|i| i.functional && !i.attribute);
    ValidTime { from: c.rev, at, supersede }
}
