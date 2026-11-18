//! Scoped authority end to end: who may write norms where, subtree scopes,
//! acyclic hierarchies, inverse views, and norms inherited down types and
//! scopes.

use taggart_testkit::taggart_engine::{EngineError, SubmitOutcome};
use taggart_testkit::taggart_model::ClaimId;
use taggart_testkit::taggart_model::Modality::{Must, MustNot, Observed};
use taggart_testkit::taggart_ports::FactPort;
use taggart_testkit::{Harness, OWNER};

/// `group:web` owns `path:web/`, which holds `mod:checkout` and `cap:x`;
/// `user:alice` is a member of `group:web`.
fn scoped() -> Harness {
    let mut h = Harness::code();
    h.declare(
        "Directory MUST IS Type
Directory MUST EXTENDS Scope
path:web/ MUST IS Directory
path:db/ MUST IS Directory
group:web MUST IS Principal
user:alice MUST IS Principal
user:alice MUST PART-OF group:web
group:web MUST OWNS path:web/
mod:checkout MUST IS Module
mod:checkout MUST PART-OF path:web/
mod:ledger MUST IS Module
cap:x MUST PART-OF path:web/",
    );
    h
}

fn refused_by(o: &SubmitOutcome, law: &str) -> bool {
    !o.is_committed() && o.law() == Some(law)
}

#[test]
fn an_owner_writes_norms_inside_its_scope_and_nowhere_else() {
    let mut h = scoped();
    let o = h.say_one("user:alice", "mod:checkout MUST REQUIRES cap:x");
    assert!(o.is_committed() && !o.claim().unwrap().has_tag("suggested"), "{o:?}");
    let o = h.say_one("user:alice", "mod:ledger MUST REQUIRES cap:x");
    assert!(refused_by(&o, "law/normative-write"), "{o:?}");
    assert!(o.why().iter().any(|w| w.contains("user:alice does not own mod:ledger")), "{o:?}");
}

#[test]
fn an_agent_without_authority_proposes_a_norm() {
    let mut h = scoped();
    let o = h.say_one("agent:bob", "mod:checkout MUST REQUIRES cap:x");
    assert!(o.claim().is_some_and(|c| c.has_tag("suggested")), "{o:?}");
    assert!(h.get("mod:checkout", Must, "REQUIRES", "cap:x").is_none());
}

#[test]
fn authority_is_checked_as_of_the_write() {
    let mut h = scoped();
    assert!(h.say_one("user:alice", "mod:checkout MUST REQUIRES cap:x").is_committed());
    assert!(h.say_one(OWNER, "group:web MUST OWNS path:web/ @ 0%").is_committed());
    let o = h.say_one("user:alice", "mod:checkout MUST REQUIRES cap:y");
    assert!(refused_by(&o, "law/normative-write"), "{o:?}");
    assert!(h.holds("mod:checkout", Must, "REQUIRES", "cap:x"), "a reorganization does not undo past decisions");
}

#[test]
fn only_the_store_owner_grants() {
    let mut h = scoped();
    let o = h.say_one("group:web", "PROVIDES MUST ASSERTED-BY agent:bob @modality:empirical");
    assert!(refused_by(&o, "law/grant-kind"), "{o:?}");
    assert!(h.say_one(OWNER, "PROVIDES MUST ASSERTED-BY agent:bob @modality:empirical").is_committed());
}

#[test]
fn a_write_that_closes_a_cycle_is_demoted() {
    let mut h = scoped();
    let o = h.say_one(OWNER, "path:web/ MUST PART-OF mod:checkout");
    assert!(o.claim().is_some_and(|c| c.has_tag("suggested")), "{o:?}");
    assert!(h.get("path:web/", Must, "PART-OF", "mod:checkout").is_none());
}

#[test]
fn a_subtree_scope_is_its_directory_node() {
    let mut h = scoped();
    assert!(h.say_one(OWNER, "path:web/** MUST-NOT REQUIRES path:db/**").is_committed());
    assert!(h.get("path:web/", MustNot, "REQUIRES", "path:db/").is_some());
    let bad = h.engine.install("dialect/globs", OWNER, "path:web/*.rs MUST IS Directory");
    assert!(matches!(bad, Err(EngineError::Parse { .. })), "{bad:?}");
}

#[test]
fn an_inverse_is_a_read_only_view() {
    let mut h = scoped();
    let parts = h.engine.find("path:web/", "HAS-PART", "mod:checkout");
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].key.relation, "PART-OF");
    let o = h.say_one(OWNER, "path:web/ MUST HAS-PART mod:ledger");
    assert!(refused_by(&o, "law/type-check"), "{o:?}");
    assert!(o.why().iter().any(|w| w.contains("read-only inverse of PART-OF")), "{o:?}");
}

#[test]
fn a_norm_on_a_type_reaches_its_instances() {
    let mut h = Harness::dialect();
    h.declare("PaymentAdapter MUST IS Type\nPaymentAdapter MUST EXTENDS Class\nIPayment MUST IS Interface");
    let norm = h.say_one(OWNER, "PaymentAdapter MUST IMPLEMENTS IPayment").id().cloned().unwrap();

    h.observe("adapter:stripe", "adapter:stripe IS PaymentAdapter");
    let v = h.engine.about_claim("adapter:stripe", "VIOLATES", &norm);
    assert_eq!(v.len(), 1, "{:#?}", h.engine.warnings());
    assert_eq!(v[0].key.modality, Observed);

    h.observe("adapter:stripe", "adapter:stripe IS PaymentAdapter\nadapter:stripe IMPLEMENTS IPayment");
    assert!(h.engine.about_claim("adapter:stripe", "VIOLATES", &norm).is_empty());
    assert_eq!(h.engine.about_claim("adapter:stripe", "SATISFIES", &norm).len(), 1);
}

#[test]
fn a_negative_norm_on_scopes_reaches_both_ends() {
    let mut h = scoped();
    h.declare("cap:sql MUST IS Capability\ncap:sql MUST PART-OF path:db/");
    let norm = h.say_one(OWNER, "path:web/** MUST-NOT REQUIRES path:db/**").id().cloned().unwrap();

    h.observe("mod:checkout", "mod:checkout IS Module\nmod:checkout REQUIRES cap:sql");
    let v = h.engine.about_claim("mod:checkout", "VIOLATES", &norm);
    assert_eq!(v.len(), 1, "{:#?}", h.engine.warnings());

    // Moving the module out of the scope withdraws the verdict.
    assert!(h.say_one(OWNER, "mod:checkout MUST PART-OF path:web/ @ 0%").is_committed());
    assert!(h.engine.about_claim("mod:checkout", "VIOLATES", &norm).is_empty());
}

#[test]
fn a_positive_norm_on_a_scope_reaches_its_parts_only_on_the_subject() {
    let mut h = scoped();
    let norm = h.say_one(OWNER, "path:web/** MUST REQUIRES cap:y").id().cloned().unwrap();
    h.observe("mod:checkout", "mod:checkout IS Module");
    assert_eq!(h.engine.about_claim("mod:checkout", "VIOLATES", &norm).len(), 1, "{:#?}", h.engine.warnings());
    h.observe("mod:ledger", "mod:ledger IS Module");
    assert!(h.engine.about_claim("mod:ledger", "VIOLATES", &norm).is_empty(), "mod:ledger is not under path:web/");
}

#[test]
fn a_norm_on_the_instance_overrides_the_one_it_inherits() {
    let mut h = scoped();
    let rule = h.say_one(OWNER, "Module MUST-NOT REQUIRES cap:x").id().cloned().unwrap();
    h.observe("mod:checkout", "mod:checkout IS Module\nmod:checkout REQUIRES cap:x");
    h.observe("mod:ledger", "mod:ledger IS Module\nmod:ledger REQUIRES cap:x");
    assert_eq!(h.engine.about_claim("mod:checkout", "VIOLATES", &rule).len(), 1, "{:#?}", h.engine.warnings());

    let exception = h.say_one(OWNER, "mod:checkout MAY REQUIRES cap:x").id().cloned().unwrap();
    assert!(h.engine.about_claim("mod:checkout", "VIOLATES", &rule).is_empty(), "the exception shadows the type's norm");
    assert_eq!(h.engine.about_claim("mod:checkout", "SATISFIES", &exception).len(), 1);
    assert_eq!(h.engine.about_claim("mod:ledger", "VIOLATES", &rule).len(), 1, "other instances still inherit it");

    assert!(h.say_one(OWNER, "mod:checkout MAY REQUIRES cap:x @ 0%").is_committed());
    assert_eq!(h.engine.about_claim("mod:checkout", "VIOLATES", &rule).len(), 1, "withdrawing the exception restores the verdict");
}

#[test]
fn the_nearest_scope_s_norm_decides() {
    let mut h = scoped();
    h.declare("path:/ MUST IS Directory\npath:web/ MUST PART-OF path:/\ncap:z MUST IS Capability");
    let broad = h.say_one(OWNER, "path:/** MUST-NOT REQUIRES cap:z").id().cloned().unwrap();
    let narrow = h.say_one(OWNER, "path:web/** MAY REQUIRES cap:z").id().cloned().unwrap();
    h.observe("mod:checkout", "mod:checkout IS Module\nmod:checkout REQUIRES cap:z");
    assert!(h.engine.about_claim("mod:checkout", "VIOLATES", &broad).is_empty(), "{:#?}", h.engine.warnings());
    assert_eq!(h.engine.about_claim("mod:checkout", "SATISFIES", &narrow).len(), 1, "{:#?}", h.engine.warnings());
}

#[test]
fn a_norm_conflict_escalates_to_the_owner_of_the_lowest_common_scope() {
    let mut h = scoped();
    assert!(h.say_one("user:alice", "mod:checkout MUST REQUIRES cap:x").is_committed());
    assert!(h.say_one("group:web", "mod:checkout MUST-NOT REQUIRES cap:x").is_committed());
    let conflicts: Vec<ClaimId> = h
        .engine
        .stores()
        .facts
        .with_relation("CONFLICTS-WITH")
        .into_iter()
        .filter(|id| h.engine.is_live(id))
        .filter(|id| h.engine.stores().facts.claim(id).is_some_and(|s| s.key.subject.starts_with("$sha256:")))
        .collect();
    assert_eq!(conflicts.len(), 1, "{:#?}", h.engine.warnings());
    let why = h.engine.why(&conflicts[0]);
    assert!(why.explanation.iter().any(|w| w.contains("escalated to group:web")), "{why:#?}");
}
