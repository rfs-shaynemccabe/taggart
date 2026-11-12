//! The review surface end to end: an agent's norm outside its authority waits
//! as `#suggested` until an owner promotes it, by writing it, or dismisses it
//! with `DISMISSES`, which `law/dismissal` allows only an owner.

use taggart_testkit::taggart_model::ClaimId;
use taggart_testkit::taggart_model::Modality::Must;
use taggart_testkit::Harness;

/// `group:web` owns `path:web/`, which holds `mod:checkout`, and `path:db/`
/// holds `mod:ledger`; `user:alice` is a member of `group:web`, and
/// `agent:bob` has a suggestion about each module.
fn reviewed() -> (Harness, ClaimId, ClaimId) {
    let mut h = Harness::code();
    h.declare(
        "Directory MUST IS Type
Directory MUST EXTENDS Scope
path:web/ MUST IS Directory
path:db/ MUST IS Directory
group:web MUST IS Principal
user:alice MUST IS Principal
user:alice MUST PART-OF group:web
user:mallory MUST IS Principal
group:web MUST OWNS path:web/
mod:checkout MUST IS Module
mod:checkout MUST PART-OF path:web/
mod:ledger MUST IS Module
mod:ledger MUST PART-OF path:db/",
    );
    let web = h.say_one("agent:bob", "mod:checkout MUST REQUIRES cap:x");
    assert!(web.claim().is_some_and(|c| c.has_tag("suggested")), "{web:?}");
    let db = h.say_one("agent:bob", "mod:ledger MUST REQUIRES cap:y");
    assert!(db.claim().is_some_and(|c| c.has_tag("suggested")), "{db:?}");
    let (web, db) = (web.id().unwrap().clone(), db.id().unwrap().clone());
    (h, web, db)
}

fn ids(h: &Harness, scope: Option<&str>) -> Vec<ClaimId> {
    h.engine.suggested(scope).into_iter().map(|r| r.id).collect()
}

fn dismissal(principal: &str, id: &ClaimId) -> String {
    format!("{principal} MUST DISMISSES $sha256:{}", id.0)
}

#[test]
fn suggestions_are_listed_whole_or_by_scope() {
    let (h, web, db) = reviewed();
    let mut all = vec![web.clone(), db.clone()];
    all.sort();
    let mut listed = ids(&h, None);
    listed.sort();
    assert_eq!(listed, all);
    assert_eq!(ids(&h, Some("store")).len(), 2, "`store` is every claim");
    assert_eq!(ids(&h, Some("path:web/")), vec![web.clone()]);
    assert_eq!(ids(&h, Some("path:db/")), vec![db]);
    assert!(h.engine.suggestion_reasons(&web).iter().any(|w| w.contains("agent:bob does not own mod:checkout")));
}

#[test]
fn an_owner_dismisses_a_suggestion() {
    let (mut h, web, db) = reviewed();
    let o = h.say_one("user:alice", &dismissal("user:alice", &web));
    assert!(o.is_committed(), "{o:?}");
    assert!(h.engine.is_dismissed(&web));
    assert_eq!(ids(&h, None), vec![db]);
    assert!(h.get("mod:checkout", Must, "REQUIRES", "cap:x").is_none(), "a dismissed suggestion is not promoted");
}

#[test]
fn only_an_owner_dismisses() {
    let (mut h, web, db) = reviewed();
    for (writer, about) in [("user:mallory", "user:mallory"), ("agent:bob", "agent:bob"), ("user:alice", "user:alice")] {
        let target = if writer == "user:alice" { &db } else { &web };
        let o = h.say_one(writer, &dismissal(about, target));
        assert!(!o.is_committed() && o.law() == Some("law/dismissal"), "{writer}: {o:?}");
        assert!(o.why().iter().any(|w| w.contains(&format!("{writer} does not own"))), "{writer}: {o:?}");
    }
    let o = h.say_one("user:mallory", &dismissal("user:alice", &web));
    assert!(!o.is_committed() && o.law() == Some("law/dismissal"), "{o:?}");
    assert!(o.why().iter().any(|w| w.contains("may dismiss only as itself")), "{o:?}");
    assert_eq!(ids(&h, None).len(), 2);
}

#[test]
fn only_a_suggestion_is_dismissed() {
    let (mut h, _, _) = reviewed();
    assert!(h.say_one("user:alice", "mod:checkout MUST REQUIRES cap:z").is_committed());
    let bound = h.id_of("mod:checkout MUST REQUIRES cap:z");
    let o = h.say_one("user:alice", &dismissal("user:alice", &bound));
    assert!(!o.is_committed() && o.law() == Some("law/dismissal"), "{o:?}");
    assert!(o.why().iter().any(|w| w.contains("not a live #suggested claim")), "{o:?}");
}

#[test]
fn an_owner_writing_a_suggestion_promotes_it() {
    let (mut h, web, db) = reviewed();
    let o = h.say_one("user:alice", "mod:checkout MUST REQUIRES cap:x");
    assert!(o.is_committed() && !o.claim().unwrap().has_tag("suggested"), "{o:?}");
    assert_eq!(o.id(), Some(&web), "the owner asserts the same claim");
    assert!(h.holds("mod:checkout", Must, "REQUIRES", "cap:x"));
    assert!(!h.engine.is_suggestion(&web));
    assert_eq!(ids(&h, None), vec![db]);
}
