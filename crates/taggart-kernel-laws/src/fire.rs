//! `fire` hook: `law/rank` (part `rank`) and `law/confidence` (part `confidence`).

use taggart_model::io::FireInput;
use taggart_model::{Confidence, Modality, FULL_CONFIDENCE};

/// A conclusion is no more certain than its least certain premise. It is
/// observed only when every premise is observed with lineage, the rule is
/// deterministic, and no `UNLESS` reads an open-world relation. Normative
/// premises never rank an epistemic conclusion.
///
/// A normative head is never passed through unchecked: it is no stronger than
/// the weakest normative premise, and without one it is only `LIKELY`.
pub fn rank(f: FireInput) -> Modality {
    if f.stated.is_normative() {
        let weakest = f.premises.iter().filter_map(|p| p.modality.strength()).min();
        return match (weakest, f.stated.strength()) {
            (Some(w), Some(s)) => Modality::from_strength(s.min(w), f.stated.is_negative()),
            _ => Modality::Empirical,
        };
    }
    let Some(mut rank) = f.stated.epistemic_rank() else { return f.stated };
    for p in f.premises.iter().filter(|p| !p.modality.is_normative()) {
        rank = rank.max(p.modality.epistemic_rank().unwrap_or(0));
        if !p.lineage {
            rank = rank.max(1);
        }
    }
    if f.unless_open_world || !f.rule_deterministic {
        rank = rank.max(1);
    }
    Modality::from_epistemic_rank(rank)
}

/// The product of the rule's confidence and its premises' confidences.
pub fn confidence(f: FireInput) -> Confidence {
    let full = FULL_CONFIDENCE as u64;
    let mut c = f.rule_confidence.min(FULL_CONFIDENCE) as u64;
    for p in &f.premises {
        c = c * p.confidence.min(FULL_CONFIDENCE) as u64 / full;
    }
    c as Confidence
}
