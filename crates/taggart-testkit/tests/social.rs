//! The social layer (ARCHITECTURE 8.4, 8.5): independence partitions, review
//! budgets and holds, identity continuity, and settlement.

use taggart_engine::DAY;
use taggart_model::{ClaimId, Modality, Write, WriteContext};
use taggart_testkit::{claim, Harness, OWNER};

fn corroborations(h: &Harness, by: &str, id: &ClaimId) -> usize {
    h.engine.about_claim(by, "CORROBORATES", id).len()
}

fn context(rules: &str, model: &str) -> WriteContext {
    WriteContext { rules: vec![rules.into()], model: Some(model.into()), ..WriteContext::default() }
}

#[test]
fn an_independent_source_corroborates_an_empirical_claim() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    assert!(h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:x").is_committed());
    assert!(h.say_one("agent:eve", "mod:a LIKELY REQUIRES cap:x").is_committed());
    let id = h.id_of("mod:a LIKELY REQUIRES cap:x");
    assert_eq!(corroborations(&h, "agent:eve", &id), 1, "{:#?}", h.engine.warnings());
    assert_eq!(corroborations(&h, "agent:bob", &id), 0, "the leading partition does not corroborate itself");
}

#[test]
fn agents_that_answer_to_one_human_are_one_partition() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module\nuser:alice MUST IS Human");
    h.declare("agent:bob MUST HAS principal: user:alice\nagent:eve MUST HAS principal: user:alice");
    assert!(h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:x").is_committed());
    assert!(h.say_one("agent:eve", "mod:a LIKELY REQUIRES cap:x").is_committed());
    let id = h.id_of("mod:a LIKELY REQUIRES cap:x");
    assert_eq!(corroborations(&h, "agent:eve", &id) + corroborations(&h, "user:alice", &id), 0);
}

#[test]
fn writes_under_near_identical_contexts_are_one_partition() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module\nmod:b MUST IS Module");
    let same = context("review every change to the billing module", "m1");
    for (agent, text) in [("agent:bob", "mod:a LIKELY REQUIRES cap:x"), ("agent:eve", "mod:a LIKELY REQUIRES cap:x")] {
        assert!(h.engine.submit(Write::new(claim(text), agent).under(same.clone())).is_committed());
    }
    let a = h.id_of("mod:a LIKELY REQUIRES cap:x");
    assert_eq!(corroborations(&h, "agent:eve", &a), 0);

    let other = context("summarise the release notes for customers", "m2");
    assert!(h.engine.submit(Write::new(claim("mod:b LIKELY REQUIRES cap:x"), "agent:bob").under(same)).is_committed());
    assert!(h.engine.submit(Write::new(claim("mod:b LIKELY REQUIRES cap:x"), "agent:eve").under(other)).is_committed());
    let b = h.id_of("mod:b LIKELY REQUIRES cap:x");
    assert_eq!(corroborations(&h, "agent:eve", &b), 1, "{:#?}", h.engine.warnings());
}

#[test]
fn the_write_context_is_recorded_in_provenance() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    let ctx = context("review every change", "m1");
    assert!(h.engine.submit(Write::new(claim("mod:a LIKELY REQUIRES cap:x"), "agent:bob").under(ctx.clone())).is_committed());
    let id = h.id_of("mod:a LIKELY REQUIRES cap:x");
    let series = taggart_ports::FactPort::series(&h.engine.stores().facts, &id);
    assert_eq!(series.last().and_then(|a| a.context.clone()), Some(ctx));
}

#[test]
fn a_lone_challenge_is_held_until_independent_evidence_arrives() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    assert!(h.say_one(OWNER, "mod:a MUST REQUIRES cap:x").is_committed());
    let norm = h.id_of("mod:a MUST REQUIRES cap:x");
    assert!(h.say_one("agent:bob", "mod:a NOT LIKELY REQUIRES cap:x").is_committed());
    let evidence = format!("$sha256:{}", h.id_of("mod:a LIKELY REQUIRES cap:x").0);
    assert!(h.engine.about_claim(&evidence, "CHALLENGES", &norm).is_empty());
    assert_eq!(h.engine.review_queue("review:agent:bob").len(), 1, "{:#?}", h.engine.held());

    assert!(h.say_one("agent:eve", "mod:a NOT LIKELY REQUIRES cap:x").is_committed());
    assert_eq!(h.engine.about_claim(&evidence, "CHALLENGES", &norm).len(), 1, "{:#?}", h.engine.warnings());
    assert!(h.engine.review_queue("review:agent:bob").is_empty());
}

#[test]
fn review_items_beyond_the_budget_are_held_and_released_when_it_refills() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    assert!(h.say_one(OWNER, "policy/default-resolution MUST HAS review-budget: 2").is_committed());
    let outcomes = h.say("agent:bob", "mod:a LIKELY PROVIDES cap:x\nmod:a LIKELY PROVIDES cap:y\nmod:a LIKELY PROVIDES cap:z @ 60%");
    assert!(outcomes[0].is_committed() && outcomes[1].is_committed(), "{outcomes:#?}");
    assert!(outcomes[0].claim().is_some_and(|c| c.has_tag("suggested")));
    assert_eq!(outcomes[2].law(), Some("law/review"), "{:?}", outcomes[2]);
    assert_eq!(h.engine.review_queue("review:agent:bob").len(), 1);

    assert!(h.engine.run_jobs().iter().all(|o| !o.is_committed()), "the budget has not refilled");
    assert_eq!(h.engine.review_queue("review:agent:bob").len(), 1);

    h.engine.advance_clock(DAY);
    let released = h.engine.run_jobs();
    assert!(released.iter().any(|o| o.is_committed()), "{released:#?}");
    assert!(h.engine.review_queue("review:agent:bob").is_empty());
}

#[test]
fn held_review_items_are_ranked_by_confidence() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module");
    assert!(h.say_one(OWNER, "policy/default-resolution MUST HAS review-budget: 0").is_committed());
    h.say("agent:bob", "mod:a LIKELY PROVIDES cap:x @ 40%\nmod:a LIKELY PROVIDES cap:y @ 90%");
    let queue = h.engine.review_queue("review:agent:bob");
    assert_eq!(queue.len(), 2);
    assert_eq!(queue[0].write.claim.object_id(), "cap:y");
}

#[test]
fn a_continuation_carries_open_world_claims_over() {
    let mut h = Harness::code();
    h.declare("mod:old MUST IS Module\nmod:new MUST IS Module\nuser:alice MUST IS Human");
    h.declare("CONTINUES-AS MUST ASSERTED-BY user:alice @modality:empirical");
    assert!(h.say_one("agent:bob", "mod:old LIKELY REQUIRES cap:x @ 80%").is_committed());
    let link = h.say_one("user:alice", "mod:old LIKELY CONTINUES-AS mod:new @ 50%");
    assert!(link.is_committed(), "{link:?}");
    let copy = h.get("mod:new", Modality::Empirical, "REQUIRES", "cap:x");
    let copy = copy.unwrap_or_else(|| panic!("no copy: {:#?}", h.engine.warnings()));
    assert_eq!(copy.belief.confidence, 400, "the product of the two confidences");

    let retract = Write::new(claim("mod:old LIKELY CONTINUES-AS mod:new"), "user:alice").retraction();
    assert!(h.engine.submit(retract).is_committed());
    assert!(!h.holds("mod:new", Modality::Empirical, "REQUIRES", "cap:x"), "the copy rests on the continuity claim");
}

#[test]
fn a_copied_norm_holds_only_where_its_author_owns() {
    let mut h = Harness::code();
    h.declare("Package MUST IS Type\nPackage MUST EXTENDS Module, Scope");
    h.declare("mod:old MUST IS Package\nmod:new MUST IS Module\nuser:alice MUST IS Human\nuser:alice MUST OWNS mod:old");
    h.declare("CONTINUES-AS MUST ASSERTED-BY user:alice @modality:empirical");
    let norm = h.say_one("user:alice", "mod:old MUST REQUIRES cap:y");
    assert!(norm.is_committed(), "{norm:?}");
    assert!(h.say_one(OWNER, "mod:old MUST REQUIRES cap:z").is_committed());
    assert!(h.say_one("user:alice", "mod:old LIKELY CONTINUES-AS mod:new").is_committed());

    assert!(h.holds("mod:new", Modality::Must, "REQUIRES", "cap:z"), "the store's owner owns mod:new: {:#?}", h.engine.warnings());
    assert!(!h.holds("mod:new", Modality::Must, "REQUIRES", "cap:y"), "alice does not own mod:new");
    let suggested = h.engine.find_all("mod:new", "REQUIRES", "cap:y", true);
    assert!(suggested.iter().any(|r| r.claim.has_tag("suggested")), "{suggested:#?}");
}

#[test]
fn a_session_settles_a_scope_at_its_head() {
    let mut h = Harness::code();
    h.declare("mod:a MUST IS Module\nsession:s1 MUST IS Session");
    let rev = h.commit("mod:a", "");
    let out = h.engine.settle_scope("session:s1", "mod:a").unwrap();
    let settled = out.claim().unwrap_or_else(|| panic!("{out:?}"));
    assert_eq!(settled.modality, Modality::Observed);
    assert_eq!(settled.context("rev"), Some(rev.as_str()));
    assert!(h.engine.settle_scope("session:s1", "mod:nowhere").is_err());
}
