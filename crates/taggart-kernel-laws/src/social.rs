//! The social laws (README 8.4, 8.5): independence, review, and continuity.
//!
//! - `law/independence` (confront, `* empirical x empirical`): sources that
//!   answer to one principal, or wrote under near-identical contexts, are one
//!   partition. Each partition independent of the leading one
//!   `LIKELY CORROBORATES` the claim or `LIKELY CONTRADICTS` it; agreement
//!   inside a partition counts once.
//! - `law/review` (admit): a review item is held, never dropped, when its
//!   principal's daily budget for the scope is spent; a challenge reaches an
//!   authority only with the evidence to warrant it.
//! - `law/continuity-norms` (admit): a norm `engine:continuity` copies onto a
//!   continuation holds there only if its author owns the continuation.

use taggart_law_sdk::{error, query, Failure};
use taggart_model::independence::{partitions, Partition};
use taggart_model::io::{AdmitInput, ConfrontInput, ConfrontOutput, Outcome};
use taggart_model::query::SourceAssertion;
use taggart_model::{ClaimId, Confidence, Modality, Term, Verdict};

use crate::admit::acting_as;
use crate::resolve::{band_high, percent};

const CONTINUITY: &str = "engine:continuity";

/// `policy/default-resolution HAS partition-merge-similarity:`, in permille.
fn merge_similarity() -> Confidence {
    query::policy("partition-merge-similarity").and_then(|v| percent(&v)).unwrap_or(950)
}

fn number(attribute: &str, default: u32) -> u32 {
    query::policy(attribute).and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

fn members(p: &Partition) -> String {
    format!("{} ({})", p.label, p.sources.join(", "))
}

/// `law/independence`: how a claim's independent partitions bear on it, or
/// how two empirical claims on one triple bear on each other.
pub fn independence(ConfrontInput { cell, left, right }: ConfrontInput) -> Result<ConfrontOutput, Failure> {
    let relation = |agree: bool| if agree { "CORROBORATES" } else { "CONTRADICTS" };
    let mut outcomes = Vec::new();
    if left.id != right.id {
        let agree = left.claim.negated == right.claim.negated;
        outcomes.push(Outcome {
            subject: Term::claim_id(left.id.as_str()),
            modality: Modality::Empirical,
            relation: relation(agree).into(),
            object: Term::claim_id(right.id.as_str()),
            why: vec![format!(
                "two empirical claims on one triple {}",
                if agree { "agree" } else { "disagree" }
            )],
        });
    } else {
        let parts = partitions(&query::assertions(&left.id), merge_similarity());
        if let Some((lead, rest)) = parts.split_first() {
            for p in rest {
                let agree = p.negated == lead.negated;
                outcomes.push(Outcome {
                    subject: Term::node(&p.label),
                    modality: Modality::Empirical,
                    relation: relation(agree).into(),
                    object: Term::claim_id(left.id.as_str()),
                    why: vec![format!(
                        "{} is independent of {} and {}",
                        members(p),
                        members(lead),
                        if agree { "agrees" } else { "disagrees" }
                    )],
                });
            }
        }
    }
    for o in &outcomes {
        if !cell.outcomes.contains(&o.relation) {
            return Err(error(format!("cell for {} does not list outcome {}", cell.relation, o.relation)));
        }
    }
    Ok(ConfrontOutput { outcomes })
}

/// A challenge's fact, most confident source first.
fn fact_sources(subject: &str) -> Vec<SourceAssertion> {
    let fact = ClaimId(subject.strip_prefix("$sha256:").unwrap_or(subject).to_string());
    let mut said = query::assertions(&fact);
    said.sort_by(|a, b| b.confidence.cmp(&a.confidence).then_with(|| a.source.cmp(&b.source)));
    said
}

/// `law/review`: review items are a source's `#suggested` writes (not a
/// rule's or the engine's conclusions) and challenges. A challenge reaches
/// the norm's authority only when its fact is believed above the review band
/// by at least `evidence-partitions` independent partitions; otherwise it is
/// held for its challenger to strengthen. Any review item beyond its
/// principal's `review-budget` for the scope today is held, ranked, and
/// released when the budget refills.
pub fn review(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract {
        return Verdict::Pass;
    }
    let challenge = w.key.relation == "CHALLENGES";
    if !challenge && (w.derived || !w.claim.has_tag("suggested")) {
        return Verdict::Pass;
    }
    let principal = if challenge {
        let said = fact_sources(&w.key.subject);
        let Some(top) = said.first() else { return Verdict::Pass };
        let challenger = top.principal.clone().unwrap_or_else(|| top.source.clone());
        let band = query::policy("review-band").and_then(|b| band_high(&b)).unwrap_or(700);
        let needed = number("evidence-partitions", 2) as usize;
        let behind = partitions(&said, merge_similarity()).iter().filter(|p| p.negated == top.negated).count();
        if top.confidence <= band || behind < needed {
            return Verdict::Hold {
                queue: format!("review:{challenger}"),
                why: vec![format!(
                    "a challenge reaches the norm's authority above {}% with {needed} independent partitions behind it; this one has {}% from {behind}",
                    band / 10,
                    top.confidence / 10
                )],
            };
        }
        challenger
    } else {
        query::source(&w.source).principal.unwrap_or_else(|| w.source.clone())
    };
    let budget = number("review-budget", 20);
    let used = query::review_load(&principal, &w.key.subject);
    if used >= budget {
        return Verdict::Hold {
            queue: format!("review:{principal}"),
            why: vec![format!(
                "{principal} has raised {used} review items in this scope today and its budget is {budget}: held and ranked until the budget refills"
            )],
        };
    }
    Verdict::Pass
}

/// `law/continuity-norms`: `engine:continuity` lists the continuity claim,
/// then the claim it copies. A copied norm holds on the continuation only if
/// an author of the original owns a scope containing it; otherwise it is a
/// suggestion for the continuation's owner. A copied pin is not a norm over
/// the continuation but its source's act of retention, so it passes; the
/// copy is a `LIKELY` lease unless the continuity claim is observed.
pub fn continuity_norms(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract || w.source != CONTINUITY || !w.claim.modality.is_normative() || w.key.relation == "PINS" {
        return Verdict::Pass;
    }
    let Some(original) = w.because.get(1) else {
        return Verdict::reject("engine:continuity copies name the continuity claim and the claim they copy");
    };
    let owners: Vec<String> = query::owners(&w.key.subject).into_iter().map(|o| o.principal).collect();
    let authors: Vec<String> = query::assertions(original).into_iter().map(|s| s.source).collect();
    if authors.iter().any(|s| acting_as(s).iter().any(|p| owners.contains(p))) {
        return Verdict::Pass;
    }
    Verdict::Demote {
        tag: "suggested".into(),
        why: vec![format!(
            "the norm's author ({}) does not own {}: carried over as a suggestion for its owner",
            if authors.is_empty() { "unknown".to_string() } else { authors.join(", ") },
            w.key.subject
        )],
    }
}
