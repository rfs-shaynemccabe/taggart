//! Claim classes end to end: what rules may conclude, norms without
//! confidence, deprecated vocabulary, challenges, and policy-driven reads.

use taggart_testkit::{Harness, OWNER};

fn refused_because(outcomes: &[taggart_testkit::taggart_engine::SubmitOutcome], text: &str) -> bool {
    outcomes.iter().any(|o| !o.is_committed() && o.why().iter().any(|w| w.contains(text)))
}

#[test]
fn a_rule_that_concludes_a_norm_is_refused() {
    let mut h = Harness::code();
    let out = h.install("dialect/norms", "rule/norm MUST IS Rule\n  HAS rule: `?a PROVIDES ?c => ?a MUST REQUIRES ?c`");
    assert!(refused_because(&out, "never conclude norms"), "{out:#?}");
}

#[test]
fn a_rule_that_overstates_its_premises_is_refused() {
    let mut h = Harness::code();
    let out = h.install("dialect/sure", "rule/sure MUST IS Rule\n  HAS rule: `?a LIKELY REQUIRES ?c => ?a PROVIDES ?c`");
    assert!(refused_because(&out, "more certainly than its premise"), "{out:#?}");
}

#[test]
fn a_norm_carries_no_confidence() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    let out = h.say_one(OWNER, "mod:a MUST REQUIRES cap:x @ 70%");
    assert!(!out.is_committed() && out.why().iter().any(|w| w.contains("no confidence")), "{out:?}");
    assert!(h.say_one(OWNER, "mod:a MUST REQUIRES cap:x").is_committed());
}

#[test]
fn a_deprecated_relation_refuses_new_writes_and_keeps_old_claims() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    assert!(h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:x").is_committed());
    let out = h.install("dialect/next", "dialect/next MUST IS Dialect\ndialect/next MUST DEPRECATES REQUIRES");
    assert!(out.iter().all(|o| o.is_committed()), "{out:#?}");
    let out = h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:y");
    assert!(!out.is_committed() && out.why().iter().any(|w| w.contains("deprecated")), "{out:?}");
    assert_eq!(h.engine.find("mod:a", "REQUIRES", "cap:x").len(), 1);
}

#[test]
fn empirical_evidence_against_a_norm_challenges_it() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    assert!(h.say_one(OWNER, "mod:a MUST REQUIRES cap:x").is_committed());
    let norm = h.id_of("mod:a MUST REQUIRES cap:x");
    assert!(h.say_one("agent:bob", "mod:a NOT LIKELY REQUIRES cap:x").is_committed());
    // law/review: a challenge needs two independent partitions behind it.
    assert!(h.say_one("agent:eve", "mod:a NOT LIKELY REQUIRES cap:x").is_committed());
    let evidence = format!("$sha256:{}", h.id_of("mod:a LIKELY REQUIRES cap:x").0);
    assert_eq!(h.engine.about_claim("mod:a", "VIOLATES", &norm).len(), 1, "{:#?}", h.engine.warnings());
    assert_eq!(h.engine.about_claim(&evidence, "CHALLENGES", &norm).len(), 1, "{:#?}", h.engine.warnings());
}

#[test]
fn below_the_confidence_floor_is_not_a_belief() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    assert!(h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:x @ 20%").is_committed());
    assert!(h.engine.find("mod:a", "REQUIRES", "cap:x").is_empty());
    assert!(h.say_one("agent:eve", "mod:a LIKELY REQUIRES cap:x @ 60%").is_committed());
    let r = h.engine.find("mod:a", "REQUIRES", "cap:x");
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].belief.sources, vec!["agent:eve".to_string()]);
}
