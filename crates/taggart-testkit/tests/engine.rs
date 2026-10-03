//! Engine core: bootstrap, genesis, installs, the admit pipeline, and blocking.

use taggart_testkit::taggart_engine::SourceKind;
use taggart_testkit::taggart_model::{Modality, Write};
use taggart_testkit::taggart_ports::{LogPort, ProjectionPort};
use taggart_testkit::{claim, Harness, OWNER};

use Modality::Observed;

#[test]
fn bootstrap_stores_the_kernel_as_axioms() {
    let h = Harness::kernel();
    assert!(h.engine.warnings().is_empty(), "{:#?}", h.engine.warnings());
    assert!(h.holds("Attribute", Modality::Must, "EXTENDS", "Relation"));
    assert_eq!(h.engine.law_resolved("law/claim-key"), Some(true));
    assert!(h.engine.stores().projection.live().len() > 100);
}

#[test]
fn nothing_but_genesis_before_genesis() {
    let mut h = Harness::kernel();
    let early = h.say_one(OWNER, "mod:a MUST IS Module");
    assert_eq!(early.law(), Some("law/genesis"), "{early:?}");

    let h = Harness::genesis();
    assert!(h.holds(OWNER, Modality::Must, "OWNS", "store"));
    assert!(h.engine.stores().log.genesis().is_some());
}

#[test]
fn second_genesis_is_rejected() {
    let mut h = Harness::genesis();
    let again = h.say_one("system:principal", "user:mallory MUST OWNS store");
    assert_eq!(again.law(), Some("law/genesis"), "{again:?}");
    let usurp = h.say_one("user:mallory", "user:mallory MUST OWNS store");
    assert_eq!(usurp.law(), Some("law/genesis"), "{usurp:?}");
}

#[test]
fn dialect_installs_rules_and_grants() {
    let h = Harness::dialect();
    assert_eq!(h.engine.rules(), vec!["rule/hidden-dependency".to_string(), "rule/satisfaction".to_string()]);
    assert!(h.holds("REQUIRES", Modality::Must, "ASSERTED-BY", "Agent"));
}

#[test]
fn aliases_key_as_their_target() {
    let mut h = Harness::code();
    h.commit("mod:a", "mod:a IS Module");
    h.extract("extractor:lsp", "mod:a");
    let a = h.say_one("agent:bob", "mod:a LIKELY NEEDS cap:x");
    assert!(a.is_committed(), "{a:?}");
    let b = h.say_one("agent:eve", "mod:a LIKELY REQUIRES cap:x");
    assert_eq!(a.id(), b.id());
}

#[test]
fn type_check_rejects_wrong_domain() {
    let mut h = Harness::code();
    let bad = h.say_one(OWNER, "cap:x MUST REQUIRES cap:y");
    assert_eq!(bad.law(), Some("law/type-check"), "{bad:?}");
    h.declare("mod:a MUST IS Module\nmod:b MUST IS Module");
    let undeclared = h.say_one(OWNER, "mod:a MUST FROBS mod:b");
    assert_eq!(undeclared.law(), Some("law/type-check"), "{undeclared:?}");
}

#[test]
fn unanchored_observations_are_capped_to_empirical() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    let w = h.say_one("extractor:lsp", "mod:a REQUIRES cap:x");
    assert_eq!(w.claim().map(|c| c.modality), Some(Modality::Empirical), "{w:?}");
    assert!(h.holds("mod:a", Modality::Empirical, "REQUIRES", "cap:x"));
}

#[test]
fn an_agent_cannot_be_granted_observation() {
    let mut h = Harness::code();
    let grant = h.say_one(OWNER, "REQUIRES MUST ASSERTED-BY agent:bob @modality:observed");
    assert_eq!(grant.law(), Some("law/grant-admissibility"), "{grant:?}");
    let empirical = h.say_one(OWNER, "REQUIRES MUST ASSERTED-BY agent:bob @modality:empirical");
    assert!(empirical.is_committed(), "{empirical:?}");
}

#[test]
fn non_owners_cannot_register_rules() {
    let mut h = Harness::dialect();
    let out = h.engine.submit(Write::new(
        claim("rule/sneaky MUST HAS rule: `?a PROVIDES ?c => ?a DEPENDS-ON ?a`"),
        "agent:eve",
    ));
    assert_eq!(out.law(), Some("law/rule-authority"), "{out:?}");
}

#[test]
fn unstratified_rules_are_rejected() {
    let mut h = Harness::dialect();
    let out = h.install(
        "dialect/loop",
        "store MUST HAS rule-depth: 4\nrule/loop MUST IS Rule\n  HAS rule: `?a PROVIDES ?c UNLESS ?a DEPENDS-ON ?b => ?a DEPENDS-ON ?a`\nrule/back MUST IS Rule\n  HAS rule: `?a DEPENDS-ON ?b => ?a PROVIDES ?b`\n",
    );
    let refused: Vec<_> = out.iter().filter(|o| !o.is_committed()).collect();
    assert_eq!(refused.len(), 1, "{out:#?}");
    assert_eq!(refused[0].law(), Some("law/chain"));
    assert!(refused[0].why().iter().any(|w| w.contains("not stratified")), "{out:#?}");
}

#[test]
fn recursive_rules_need_a_depth_limit() {
    let mut h = Harness::dialect();
    let rule = "rule/back MUST IS Rule\n  HAS rule: `?a DEPENDS-ON ?b => ?a PROVIDES ?b`\n";
    let out = h.install("dialect/loop", rule);
    let refused: Vec<_> = out.iter().filter(|o| !o.is_committed()).collect();
    assert_eq!(refused.len(), 1, "{out:#?}");
    assert_eq!(refused[0].law(), Some("law/chain"));
    assert!(refused[0].why().iter().any(|w| w.contains("rule-depth")), "{out:#?}");

    let out = h.install("dialect/loop", &format!("store MUST HAS rule-depth: 4\n{rule}"));
    assert!(out.iter().all(|o| o.is_committed()), "{out:#?}");
    assert!(h.engine.rules().contains(&"rule/back".to_string()));
}

#[test]
fn recursion_stops_at_the_depth_limit() {
    let mut h = Harness::dialect();
    h.install(
        "dialect/chain",
        "Step MUST IS Type\nNEXT MUST IS Relation\nstore MUST HAS rule-depth: 3\nrule/next MUST IS Rule\n  HAS rule: `?a NEXT ?b => Step[?a] IS Step, Step[?a] NEXT ?a`\n",
    );
    h.install("dialect/grant", "NEXT MUST ASSERTED-BY extractor:lsp @modality:observed");
    h.observe("s:0", "s:0 IS Step\ns:0 NEXT s:0");
    let depth = |n: usize| {
        let mut node = "s:0".to_string();
        for _ in 0..n {
            node = format!("Step[{node}]");
        }
        node
    };
    assert!(h.holds(&depth(3), Observed, "NEXT", &depth(2)), "{:#?}", h.engine.warnings());
    assert!(!h.holds(&depth(4), Observed, "NEXT", &depth(3)));
    assert!(h.engine.warnings().iter().any(|w| w.contains("depth limit")), "{:#?}", h.engine.warnings());
}

#[test]
fn bare_claims_without_a_grant_are_rejected() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module");
    let bare = h.say_one("agent:eve", "mod:a PROVIDES cap:x");
    assert_eq!(bare.law(), Some("law/admits"), "{bare:?}");
    assert!(bare.why().iter().any(|w| w.contains("bare verb means observed")), "{bare:?}");
    let hedged = h.say_one("agent:eve", "mod:a LIKELY PROVIDES cap:x");
    assert!(hedged.claim().is_some_and(|c| c.has_tag("suggested")), "{hedged:?}");
}

#[test]
fn rule_text_that_does_not_parse_is_rejected() {
    let mut h = Harness::dialect();
    let out = h.say_one(OWNER, "rule/broken MUST HAS rule: `?a PROVIDES ?c`");
    assert_eq!(out.law(), Some("grammar/rule"), "{out:?}");
}

#[test]
fn claims_about_a_node_need_the_node() {
    let mut h = Harness::code();
    let early = h.say_one(OWNER, "mod:a MUST PROVIDES cap:x");
    assert_eq!(early.law(), Some("law/exists"), "{early:?}");
    let unknown = h.say_one(OWNER, "cap:x MUST IS Nonsense");
    assert_eq!(unknown.law(), Some("law/exists"), "an IS needs its type: {unknown:?}");

    h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    let provides = h.id_of("mod:a PROVIDES cap:x");
    let is = h.id_of("mod:a IS Module");
    let cap = h.id_of("cap:x MUST IS Capability");
    let supports = h.engine.why(&provides).supports;
    assert!(supports.iter().any(|s| s.because == vec![is.clone()]), "{supports:#?}");
    assert!(supports.iter().any(|s| s.because == vec![cap.clone()]), "the object's existence too: {supports:#?}");

    let out = h.say_one(OWNER, "cap:x MUST IS Capability @ 0%");
    assert!(out.is_committed(), "{out:?}");
    assert!(!h.engine.is_live(&cap));
    assert!(!h.engine.is_live(&provides), "claims about a node go with it");
    assert!(h.engine.is_live(&is));
}

#[test]
fn a_zero_confidence_write_is_a_retraction() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    h.say(OWNER, "mod:a MUST-NOT PROVIDES cap:x");
    let norm = h.id_of("mod:a MUST-NOT PROVIDES cap:x");
    h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    let violation = h.engine.about_claim("mod:a", "VIOLATES", &norm);
    assert_eq!(violation.len(), 1, "{:#?}", h.engine.warnings());

    let out = h.say_one(OWNER, "mod:a MUST-NOT PROVIDES cap:x @ 0%");
    assert!(out.is_committed(), "{out:?}");
    assert!(!h.engine.is_live(&norm));
    assert!(!h.engine.is_live(&violation[0].id), "the norm's verdicts are withdrawn");
}

#[test]
fn types_follow_the_store() {
    let mut h = Harness::code();
    let is_producer = |h: &Harness| h.engine.sources().iter().any(|s| s.name == "producer:x" && s.kind == SourceKind::Producer);
    assert!(h.engine.types("producer:x").is_empty());
    h.declare("Notifier MUST IS Type\nproducer:x MUST IS Notifier");
    let types = h.engine.types("producer:x");
    assert!(types.iter().any(|t| t == "Notifier") && !types.iter().any(|t| t == "Producer"), "{types:?}");
    assert!(!is_producer(&h));

    h.declare("Notifier MUST EXTENDS Producer");
    let types = h.engine.types("producer:x");
    assert!(types.iter().any(|t| t == "Producer"), "a new supertype is seen: {types:?}");
    assert!(is_producer(&h), "{:#?}", h.engine.sources());

    let out = h.say_one(OWNER, "producer:x MUST IS Notifier @ 0%");
    assert!(out.is_committed(), "{out:?}");
    assert!(h.engine.types("producer:x").is_empty(), "a retracted type is gone");
    assert!(!is_producer(&h));
}

#[test]
fn relation_info_follows_the_store() {
    let mut h = Harness::code();
    assert_eq!(h.engine.relation_info("X-REL"), None);
    h.declare("X-REL MUST IS Relation");
    let info = h.engine.relation_info("X-REL").expect("declared");
    assert!(info.declared && !info.functional && !info.deprecated, "{info:?}");

    h.declare("X-REL MUST HAS property: functional");
    assert!(h.engine.relation_info("X-REL").is_some_and(|i| i.functional), "a new property is seen");

    let out = h.install("dialect/next", "dialect/next MUST IS Dialect\ndialect/next MUST DEPRECATES X-REL");
    assert!(out.iter().all(|o| o.is_committed()), "{out:#?}");
    assert!(h.engine.relation_info("X-REL").is_some_and(|i| i.deprecated), "a deprecation is seen");

    let out = h.say_one(OWNER, "X-REL MUST HAS property: functional @ 0%");
    assert!(out.is_committed(), "{out:?}");
    assert!(h.engine.relation_info("X-REL").is_some_and(|i| !i.functional), "a retracted property is gone");
}
