//! The rule evaluator: chaining, cascades, rederivation, UNLESS, heads, fire laws.

use taggart_testkit::taggart_model::{Modality, Term};
use taggart_testkit::taggart_ports::{FactPort, SupportKind};
use taggart_testkit::Harness;

use Modality::{Empirical, Observed};

#[test]
fn rules_registered_later_see_existing_claims() {
    let mut h = Harness::genesis();
    let dialect = taggart_testkit::fixture("dialect-code.tg");
    let without_rules = &dialect[..dialect.find("rule/satisfaction MUST IS Rule").unwrap()];
    h.install("dialect/code", without_rules);
    h.declare(taggart_testkit::CAPABILITIES);
    assert!(h.engine.rules().is_empty());
    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x");
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    assert!(!h.holds("mod:a", Observed, "DEPENDS-ON", "mod:b"));
    h.install("dialect/late", "rule/late MUST IS Rule\n  HAS rule: `?a REQUIRES ?c, ?b PROVIDES ?c => ?a DEPENDS-ON ?b`\n");
    assert!(h.holds("mod:a", Observed, "DEPENDS-ON", "mod:b"), "{:#?}", h.engine.warnings());
}

#[test]
fn chaining_is_incremental_in_either_order() {
    let mut h = Harness::code();
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x");
    let d = h.get("mod:a", Observed, "DEPENDS-ON", "mod:b").expect("DEPENDS-ON");
    assert_eq!(d.belief.sources, vec!["rule/satisfaction".to_string()]);
}

#[test]
fn a_claim_with_two_derivations_survives_losing_one() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x\nmod:a REQUIRES cap:y");
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x\nmod:b PROVIDES cap:y");
    let dep = h.id_of("mod:a DEPENDS-ON mod:b");
    let derivations = |h: &Harness| {
        h.engine.stores().facts.supports(&dep).iter().filter(|s| s.kind == SupportKind::Derivation).count()
    };
    assert_eq!(derivations(&h), 2);

    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:y");
    assert!(h.holds("mod:a", Observed, "DEPENDS-ON", "mod:b"), "rederived from cap:y");

    h.observe("mod:b", "mod:b IS Module");
    assert!(!h.holds("mod:a", Observed, "DEPENDS-ON", "mod:b"));
    assert!(!h.engine.is_live(&dep));
}

#[test]
fn a_premise_that_returns_revives_its_conclusion() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x");
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    let dep = h.id_of("mod:a DEPENDS-ON mod:b");
    h.observe("mod:b", "mod:b IS Module");
    assert!(!h.engine.is_live(&dep));
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    assert!(h.engine.is_live(&dep));
}

#[test]
fn head_modality_is_the_weakest_premise() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module");
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:x");
    assert!(h.holds("mod:a", Empirical, "DEPENDS-ON", "mod:b"));
    assert!(!h.holds("mod:a", Observed, "DEPENDS-ON", "mod:b"));
}

#[test]
fn rule_confidence_multiplies_through() {
    let mut h = Harness::code();
    h.install(
        "dialect/weak",
        "store MUST HAS rule-depth: 2\nrule/weak MUST IS Rule\n  HAS confidence: 0.8\n  HAS rule: `?a REQUIRES ?c, ?b PROVIDES ?c => ?b LIKELY PROVIDES ?c`\n",
    );
    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x");
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    let weak = h.get("mod:b", Empirical, "PROVIDES", "cap:x").expect("weak conclusion");
    assert_eq!(weak.belief.confidence, 800);
}

#[test]
fn unless_suppresses_and_releases() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module");
    h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:y");
    let finding = "Finding(rule/hidden-dependency:mod:a,cap:y)";
    assert!(h.holds(finding, Empirical, "IS", "HiddenDependency"));

    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:y");
    assert!(!h.holds(finding, Empirical, "IS", "HiddenDependency"), "suppressed by UNLESS");

    h.observe("mod:a", "mod:a IS Module");
    assert!(h.holds(finding, Empirical, "IS", "HiddenDependency"), "released when the observation goes");
}

#[test]
fn unless_reaches_only_the_firings_it_matches() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module");
    h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:y");
    h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:z");
    let y = "Finding(rule/hidden-dependency:mod:a,cap:y)";
    let z = "Finding(rule/hidden-dependency:mod:a,cap:z)";
    assert!(h.holds(y, Empirical, "IS", "HiddenDependency") && h.holds(z, Empirical, "IS", "HiddenDependency"));

    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:y");
    assert!(!h.holds(y, Empirical, "IS", "HiddenDependency"), "suppressed by its own observation");
    assert!(h.holds(z, Empirical, "IS", "HiddenDependency"), "untouched by another's");

    h.observe("mod:a", "mod:a IS Module");
    assert!(h.holds(y, Empirical, "IS", "HiddenDependency") && h.holds(z, Empirical, "IS", "HiddenDependency"));
}

#[test]
fn many_unless_claims_at_once_are_evaluated_in_full() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module");
    let caps: Vec<String> = (0..70).map(|i| format!("cap:c{i}")).collect();
    let declared: Vec<String> = caps.iter().map(|c| format!("{c} MUST IS Capability")).collect();
    h.declare(&declared.join("\n"));
    for c in &caps {
        h.say_one("agent:bob", &format!("mod:a LIKELY REQUIRES {c}"));
    }
    let finding = |c: &str| format!("Finding(rule/hidden-dependency:mod:a,{c})");
    assert!(caps.iter().all(|c| h.holds(&finding(c), Empirical, "IS", "HiddenDependency")), "all found");
    let observed: String = caps.iter().map(|c| format!("\nmod:a REQUIRES {c}")).collect();
    h.observe("mod:a", &format!("mod:a IS Module{observed}"));
    assert!(caps.iter().all(|c| !h.holds(&finding(c), Empirical, "IS", "HiddenDependency")), "all suppressed");

    h.observe("mod:a", "mod:a IS Module");
    assert!(caps.iter().all(|c| h.holds(&finding(c), Empirical, "IS", "HiddenDependency")), "all released");
}

#[test]
fn shared_heads_and_generic_calls() {
    let mut h = Harness::code();
    h.install(
        "dialect/heads",
        "Cluster MUST IS Type\nrule/cluster MUST IS Rule\n  HAS rule: `?a PROVIDES ?c => Cluster[?c] IS Cluster, notify(?a, ?c)`\n",
    );
    h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    let cluster = h.get("Cluster[cap:x]", Observed, "IS", "Cluster").expect("shared node");
    let derivations =
        h.engine.stores().facts.supports(&cluster.id).iter().filter(|s| s.kind == SupportKind::Derivation).count();
    assert_eq!(derivations, 2, "one node, two derivations");
    let calls = h.engine.calls();
    assert_eq!(calls.len(), 2, "{calls:#?}");
    assert!(calls.iter().all(|c| c.name == "notify" && c.args[1] == Term::node("cap:x")));
}

#[test]
fn rules_ignore_suggested_claims() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x");
    h.observe("mod:b", "mod:b IS Module");
    let s = h.say_one("agent:eve", "mod:b LIKELY PROVIDES cap:x");
    assert!(s.claim().is_some_and(|c| c.has_tag("suggested")), "{s:?}");
    assert!(!h.holds("mod:a", Empirical, "DEPENDS-ON", "mod:b"));
    assert!(!h.holds("mod:a", Observed, "DEPENDS-ON", "mod:b"));
}

#[test]
fn heads_can_refer_to_the_claims_they_are_about() {
    let mut h = Harness::code();
    h.install(
        "dialect/refs",
        "rule/flag MUST IS Rule\n  HAS rule: `?a LIKELY REQUIRES ?c UNLESS ?a REQUIRES ?c => Flag(?a, ?c) LIKELY IS Finding, Flag(?a, ?c) LIKELY ABOUT $(?a LIKELY REQUIRES ?c)`\n",
    );
    h.observe("mod:a", "mod:a IS Module");
    h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:y");
    let guess = h.id_of("mod:a LIKELY REQUIRES cap:y");
    let flag = "Flag(rule/flag:mod:a,cap:y)";
    let about = h.engine.about_claim(flag, "ABOUT", &guess);
    assert_eq!(about.len(), 1, "{:#?}", h.engine.warnings());
    assert_eq!(about[0].claim.object, Term::claim_id(guess.as_str()));

    let mut retract = taggart_testkit::claim("mod:a LIKELY REQUIRES cap:y");
    retract.tags.clear();
    h.engine.submit(taggart_testkit::taggart_model::Write::new(retract, "agent:bob").retraction());
    assert!(!h.engine.is_live(&about[0].id), "the reference goes with its claim");
}
