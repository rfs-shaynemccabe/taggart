//! Revisions end to end: branch refs, reads in a view, the laws a commit
//! records, and functional relations superseding old values.

use taggart_testkit::taggart_engine::ReadView;
use taggart_testkit::taggart_model::Modality::Empirical;
use taggart_testkit::taggart_ports::LogPort;
use taggart_testkit::{claims, Harness};

/// `mod:q` provides `cap:x` on `r1`; the feature revision `f1` drops it.
fn branched(h: &mut Harness) {
    h.engine.record_revision("mod:q", "r1", &[], b"").unwrap();
    let report = h.run("extractor:lsp", "mod:q", "r1", claims("mod:q IS Module\nmod:q PROVIDES cap:x"));
    assert!(report.outcomes.iter().all(|o| o.is_committed()), "{report:#?}");
    h.engine.set_ref("main", &[("mod:q", "r1")]).unwrap();
    h.engine.record_revision("mod:q", "f1", &["r1"], b"").unwrap();
    let report = h.run("extractor:lsp", "mod:q", "f1", claims("mod:q IS Module"));
    assert_eq!(report.retracted.len(), 1, "{report:#?}");
    h.engine.set_ref("feature", &[("mod:q", "f1")]).unwrap();
}

#[test]
fn a_retraction_on_a_feature_branch_leaves_main_alone() {
    let mut h = Harness::code();
    branched(&mut h);
    assert!(h.engine.find("mod:q", "PROVIDES", "cap:x").is_empty(), "the head of the log follows the latest run");
    assert_eq!(h.engine.find_in(&ReadView::branch("main"), "mod:q", "PROVIDES", "cap:x").len(), 1);
    assert!(h.engine.find_in(&ReadView::branch("feature"), "mod:q", "PROVIDES", "cap:x").is_empty());
    assert_eq!(h.engine.find_in(&ReadView::branch("feature"), "mod:q", "IS", "Module").len(), 1);
}

#[test]
fn moving_a_ref_moves_what_it_sees() {
    let mut h = Harness::code();
    branched(&mut h);
    h.engine.set_ref("main", &[("mod:q", "f1")]).unwrap();
    assert!(h.engine.find_in(&ReadView::branch("main"), "mod:q", "PROVIDES", "cap:x").is_empty());
}

#[test]
fn a_ref_to_an_unknown_revision_is_refused() {
    let mut h = Harness::code();
    assert!(h.engine.set_ref("main", &[("mod:q", "r9")]).is_err());
}

#[test]
fn a_read_as_of_an_earlier_point_sees_what_was_live_then() {
    let mut h = Harness::code();
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    let provides = h.id_of("mod:b PROVIDES cap:x");
    let before = h.engine.stores().log.head();
    h.observe("mod:b", "mod:b IS Module");
    assert!(!h.engine.is_live(&provides));
    assert!(h.engine.is_live_in(&ReadView::as_of(before), &provides));
    assert_eq!(h.engine.find_in(&ReadView::as_of(before), "mod:b", "PROVIDES", "cap:x").len(), 1);
}

#[test]
fn a_commit_records_the_laws_that_admitted_it() {
    let mut h = Harness::code();
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    let why = h.engine.why(&h.id_of("mod:b PROVIDES cap:x"));
    assert!(why.laws.iter().any(|u| u.law == "law/admits"), "{:#?}", why.laws);
    assert!(why.laws.iter().any(|u| u.law == "law/claim-key"), "{:#?}", why.laws);
    assert!(why.laws.iter().all(|u| !u.fingerprint.is_empty()), "{:#?}", why.laws);
}

const LEADS: &str = "LEADS MUST IS Relation
  HAS gloss: \"Module S is led by capability O\"
  HAS property: functional
  DOMAIN Module
  RANGE Capability
LEADS MUST ASSERTED-BY Agent @modality:empirical";

#[test]
fn a_new_value_on_a_functional_relation_supersedes_the_old() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    let out = h.install("dialect/leads", &format!("dialect/leads MUST IS Dialect\n{LEADS}"));
    assert!(out.iter().all(|o| o.is_committed()), "{out:#?}");
    assert!(h.say_one("agent:bob", "mod:a LIKELY LEADS cap:x").is_committed());
    let old = h.id_of("mod:a LIKELY LEADS cap:x");
    assert!(h.say_one("agent:bob", "mod:a LIKELY LEADS cap:y").is_committed());
    assert!(!h.engine.is_live(&old), "bob's old value is superseded");
    assert!(h.holds("mod:a", Empirical, "LEADS", "cap:y"));

    assert!(h.say_one("agent:eve", "mod:a LIKELY LEADS cap:x").is_committed());
    assert!(h.holds("mod:a", Empirical, "LEADS", "cap:y"), "eve's value does not supersede bob's");
}
