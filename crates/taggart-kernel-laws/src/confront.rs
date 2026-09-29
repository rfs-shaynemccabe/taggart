//! `confront` hook: `law/confront`, the table of what overlapping claims mean.
//!
//! - observed x observed: agreement, or `CONTRADICTS` when they disagree, a
//!   contradiction to re-verify (usually a scope or SHA mismatch);
//! - observed x normative: `SATISFIES` or `VIOLATES` the norm;
//! - empirical x normative: `LIKELY SATISFIES` or `LIKELY VIOLATES`. Evidence
//!   against the norm also `LIKELY CHALLENGES` it, for its authority to review;
//! - observed x empirical: `CONFIRMS` or `REFUTES` the empirical claim. A
//!   closed-world absence refutes, except a claim resting on runtime evidence:
//!   a static read that misses a call does not show the call never happens
//!   (I15);
//! - normative x normative: `CONFLICTS-WITH` when one requires what the other
//!   forbids, escalated to the owner of the lowest common scope.
//!
//! A verdict is about the fact's subject: under an inherited norm, that is the
//! instance or part the norm reached.

use taggart_law_sdk::{error, query, Failure};
use taggart_model::io::{ConfrontInput, ConfrontOutput, Outcome, Side};
use taggart_model::{Class, Modality, Term, STORE_SCOPE};

pub fn confront(ConfrontInput { cell, left, right }: ConfrontInput) -> Result<ConfrontOutput, Failure> {
    let class = |s: &Side| s.claim.modality.class();
    let mut outcomes = Vec::new();
    match (class(&left), class(&right)) {
        (Class::Observed, Class::Observed) => {
            if holds(&left) != holds(&right) {
                outcomes.push(Outcome {
                    subject: Term::claim_id(left.id.as_str()),
                    modality: Modality::Observed,
                    relation: "CONTRADICTS".into(),
                    object: Term::claim_id(right.id.as_str()),
                    why: vec![format!(
                        "{} and {} are both observed and disagree: re-verify them (usually a scope or SHA mismatch)",
                        shown(&left),
                        shown(&right)
                    )],
                });
            }
        }
        (fact @ (Class::Observed | Class::Empirical), Class::Normative) => {
            outcomes.extend(against_norm(&left, &right, fact));
        }
        (Class::Observed, Class::Empirical) => {
            if !(left.absence && right.anchor.as_deref() == Some("runtime")) {
                let agree = holds(&left) == holds(&right);
                outcomes.push(Outcome {
                    subject: left.claim.subject.clone(),
                    modality: Modality::Observed,
                    relation: if agree { "CONFIRMS" } else { "REFUTES" }.into(),
                    object: Term::claim_id(right.id.as_str()),
                    why: vec![format!(
                        "{} is observed; the empirical claim {}",
                        shown(&left),
                        if agree { "agrees" } else { "disagrees" }
                    )],
                });
            }
        }
        (Class::Normative, Class::Normative) => {
            let (a, b) = (polarity(&left), polarity(&right));
            let strong = |s: &Side| matches!(s.claim.modality, Modality::Must | Modality::MustNot);
            if a != b && strong(&left) && strong(&right) {
                outcomes.push(Outcome {
                    subject: Term::claim_id(left.id.as_str()),
                    modality: Modality::Observed,
                    relation: "CONFLICTS-WITH".into(),
                    object: Term::claim_id(right.id.as_str()),
                    why: vec![
                        format!(
                            "{} and {} cannot both hold",
                            left.claim.pattern().canonical(),
                            right.claim.pattern().canonical()
                        ),
                        escalation(&left.claim.subject_id(), &right.claim.subject_id()),
                    ],
                });
            }
        }
        (l, r) => {
            return Err(Failure::InvalidInput(format!("no confront meaning for {} x {}", l.name(), r.name())));
        }
    }
    for o in &outcomes {
        if !cell.outcomes.contains(&o.relation) {
            return Err(error(format!("cell for {} does not list outcome {}", cell.relation, o.relation)));
        }
    }
    Ok(ConfrontOutput { outcomes })
}

/// Norm conflicts escalate to the owner of the lowest common scope of the two
/// norms (README 8.6), found by walking `PART-OF` up from each.
fn escalation(a: &str, b: &str) -> String {
    let up = |n: &str| std::iter::once(n.to_string()).chain(query::ancestors(n, "PART-OF")).collect::<Vec<_>>();
    let theirs = up(b);
    let scope = up(a).into_iter().find(|s| theirs.contains(s)).unwrap_or_else(|| STORE_SCOPE.to_string());
    match query::owners(&scope).first() {
        Some(o) => format!("escalated to {}, who owns {}, the lowest scope both norms are about", o.principal, o.scope),
        None => format!("{scope} has no owner to escalate to"),
    }
}

/// The fact side says the triple holds.
fn holds(s: &Side) -> bool {
    !s.absence && !s.claim.negated
}

fn shown(s: &Side) -> String {
    let c = &s.claim;
    let mut text = c.pattern().canonical();
    if c.negated {
        text = format!("NOT {text}");
    }
    if s.absence {
        text = format!("the absence of {text}");
    }
    text
}

/// True when the norm requires the claim to hold (`MUST`, `SHOULD`, `MAY`).
fn polarity(s: &Side) -> bool {
    let positive = matches!(s.claim.modality, Modality::Must | Modality::Should | Modality::May);
    positive != s.claim.negated
}

fn against_norm(fact: &Side, norm: &Side, class: Class) -> Vec<Outcome> {
    let holds = holds(fact);
    let required = polarity(norm);
    // A permission is satisfied by use and not violated by disuse.
    if norm.claim.modality == Modality::May && !holds {
        return Vec::new();
    }
    let satisfied = holds == required;
    let modality = if class == Class::Observed { Modality::Observed } else { Modality::Empirical };
    let seen = if fact.absence {
        format!("{} was not observed on the current revision", fact.claim.pattern().canonical())
    } else {
        format!("{} is {}", fact.claim.pattern().canonical(), class.name())
    };
    let norm_text = format!("the norm is {}", norm.claim.pattern().canonical());
    let mut out = vec![Outcome {
        subject: fact.claim.subject.clone(),
        modality,
        relation: if satisfied { "SATISFIES" } else { "VIOLATES" }.into(),
        object: Term::claim_id(norm.id.as_str()),
        why: vec![seen.clone(), norm_text.clone()],
    }];
    if class == Class::Empirical && !satisfied {
        out.push(Outcome {
            subject: Term::claim_id(fact.id.as_str()),
            modality: Modality::Empirical,
            relation: "CHALLENGES".into(),
            object: Term::claim_id(norm.id.as_str()),
            why: vec![seen, norm_text, "empirical evidence against a norm is a challenge for its authority".into()],
        });
    }
    out
}
