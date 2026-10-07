//! The conformance suite: the D10 requirements as generic tests.
//!
//! Every backend runs `conformance::run::<B>()` from its own test suite. Each
//! check opens a fresh store and panics with a message naming the requirement.

use taggart_model::io::RevPoint;
use taggart_model::{Claim, ClaimId, ClaimKey, KeyObject, Modality, Term, Verdict, Write};

use crate::*;

pub fn run<B: Backend>() {
    log_is_append_only_and_ordered::<B>();
    log_reads_by_kind_and_proposal::<B>();
    log_allows_one_genesis::<B>();
    log_tracks_revision_ancestry::<B>();
    log_rejects_unknown_parents::<B>();
    log_tracks_branch_refs::<B>();
    facts_key_claims_and_index_them::<B>();
    facts_find_claims_by_object_and_relation::<B>();
    facts_find_claims_by_node_and_relation::<B>();
    facts_page_by_key::<B>();
    facts_keep_a_belief_series::<B>();
    facts_link_support_both_ways::<B>();
    facts_find_claims_by_label::<B>();
    facts_find_supports_by_maker::<B>();
    projection_keeps_liveness_intervals::<B>();
    projection_follows_continuity::<B>();
    facts_and_projection_count_changes::<B>();
    facts_count_changes_per_node::<B>();
    queue_leases_retries_and_completes::<B>();
    queue_keeps_cursors::<B>();
    blobs_are_content_addressed_and_pinned::<B>();
    index_ranks_by_similarity::<B>();
    state_keeps_tables_of_keys::<B>();
}

fn id(s: &str) -> ClaimId {
    ClaimId(s.to_string())
}

fn sample(subject: &str, relation: &str, object: &str) -> (ClaimKey, Claim) {
    let claim = Claim::new(Term::node(subject), Modality::Observed, relation, Term::node(object));
    let key = ClaimKey {
        subject: subject.into(),
        relation: relation.into(),
        modality: Modality::Observed,
        object: KeyObject::Node(object.into()),
        contexts: Vec::new(),
    };
    (key, claim)
}

fn assertion(source: &str, seq: Seq, claim: &Claim, retracted: bool) -> Assertion {
    Assertion {
        source: source.into(),
        seq,
        claim: claim.clone(),
        confidence: 1000,
        negated: false,
        tags: Vec::new(),
        lineage: true,
        anchor: None,
        valid_at: None,
        retracted,
        context: None,
    }
}

fn revision(node: &str, rev: &str, parents: &[&str]) -> LogRecord {
    LogRecord::Revision(Revision {
        node: node.into(),
        rev: rev.into(),
        parents: parents.iter().map(|p| p.to_string()).collect(),
        content_hash: format!("hash-{rev}"),
        author: None,
        fingerprint: None,
        inputs: None,
    })
}

pub fn log_is_append_only_and_ordered<B: Backend>() {
    let mut s = B::open();
    assert_eq!(s.log.head(), 0, "an empty log has head 0");
    let (_, claim) = sample("a", "IS", "Module");
    let p = LogRecord::Proposal { id: ProposalId(1), write: Write::new(claim, "tester") };
    let v = LogRecord::Verdict { proposal: ProposalId(1), law: "law/x".into(), verdict: Verdict::Pass };
    assert_eq!(s.log.append(p.clone()).unwrap(), 1, "sequence numbers start at 1");
    assert_eq!(s.log.append(v.clone()).unwrap(), 2, "sequence numbers are consecutive");
    assert_eq!(s.log.head(), 2);
    assert_eq!(s.log.get(1), Some(p.clone()), "records read back unchanged");
    assert_eq!(s.log.get(0), None);
    assert_eq!(s.log.get(3), None);
    assert_eq!(s.log.since(0), vec![(1, p), (2, v.clone())], "since(0) is the whole log in order");
    assert_eq!(s.log.since(1), vec![(2, v)], "since(n) excludes n");
}

pub fn log_reads_by_kind_and_proposal<B: Backend>() {
    let mut s = B::open();
    let (_, claim) = sample("a", "IS", "Module");
    let p1 = LogRecord::Proposal { id: ProposalId(1), write: Write::new(claim.clone(), "tester") };
    let r = revision("mod:a", "r1", &[]);
    let p2 = LogRecord::Proposal { id: ProposalId(2), write: Write::new(claim, "tester") };
    let v1 = LogRecord::Verdict { proposal: ProposalId(1), law: "law/x".into(), verdict: Verdict::Pass };
    let c1 = LogRecord::Commit { proposal: ProposalId(1), claim: id("a"), laws: Vec::new(), effect: None };
    for record in [&p1, &r, &p2, &v1, &c1] {
        s.log.append(record.clone()).unwrap();
    }
    assert_eq!(s.log.of_kind(LogKind::Proposal), vec![(1, p1.clone()), (3, p2.clone())], "of_kind keeps one kind, in order");
    assert_eq!(s.log.of_kind(LogKind::Revision), vec![(2, r)]);
    assert_eq!(s.log.of_kind(LogKind::Laws), vec![]);
    assert_eq!(s.log.between(1, 3), vec![(2, revision("mod:a", "r1", &[])), (3, p2.clone())], "between(a, b) is (a, b]");
    assert_eq!(s.log.between(4, 99), vec![(5, c1.clone())]);
    assert_eq!(s.log.between(3, 3), vec![]);
    assert_eq!(s.log.for_proposal(ProposalId(1)), vec![(1, p1), (4, v1), (5, c1)], "a proposal's intake, verdicts and commit");
    assert_eq!(s.log.for_proposal(ProposalId(2)), vec![(3, p2)]);
    assert_eq!(s.log.for_proposal(ProposalId(9)), vec![]);
}

pub fn log_allows_one_genesis<B: Backend>() {
    let mut s = B::open();
    assert_eq!(s.log.genesis(), None);
    s.log.append(LogRecord::Genesis { claim: id("g"), writer: "system:principal".into() }).unwrap();
    assert_eq!(s.log.genesis(), Some(id("g")));
    let again = s.log.append(LogRecord::Genesis { claim: id("h"), writer: "x".into() });
    assert_eq!(again, Err(PortError::DuplicateGenesis), "a second genesis is refused (D4)");
    assert_eq!(s.log.head(), 1, "a refused record is not appended");
}

pub fn log_tracks_revision_ancestry<B: Backend>() {
    let mut s = B::open();
    s.log.append(revision("mod:a", "r1", &[])).unwrap();
    s.log.append(revision("mod:a", "r2", &["r1"])).unwrap();
    s.log.append(revision("mod:a", "r3", &["r1"])).unwrap();
    s.log.append(revision("mod:a", "r4", &["r2", "r3"])).unwrap();
    assert_eq!(s.log.revision("mod:a", "r1").unwrap().generation, 1);
    assert_eq!(s.log.revision("mod:a", "r4").unwrap().generation, 3, "generation is 1 + max parent");
    assert_eq!(s.log.head_revision("mod:a").unwrap().revision.rev, "r4");
    assert!(s.log.is_ancestor("mod:a", "r1", "r4"));
    assert!(s.log.is_ancestor("mod:a", "r3", "r4"));
    assert!(s.log.is_ancestor("mod:a", "r4", "r4"), "a revision is its own ancestor");
    assert!(!s.log.is_ancestor("mod:a", "r2", "r3"), "siblings are not ancestors");
    assert!(!s.log.is_ancestor("mod:a", "r4", "r1"));
    assert!(!s.log.is_ancestor("mod:b", "r1", "r4"), "ancestry is per node");
    let dup = s.log.append(revision("mod:a", "r2", &["r1"]));
    assert!(matches!(dup, Err(PortError::DuplicateRevision { .. })));
}

pub fn log_rejects_unknown_parents<B: Backend>() {
    let mut s = B::open();
    let r = s.log.append(revision("mod:a", "r2", &["r1"]));
    assert!(matches!(r, Err(PortError::UnknownParent { .. })), "parents must be recorded first");
}

fn point(node: &str, rev: &str) -> RevPoint {
    RevPoint { node: node.into(), rev: rev.into() }
}

pub fn log_tracks_branch_refs<B: Backend>() {
    let mut s = B::open();
    s.log.append(revision("mod:a", "r1", &[])).unwrap();
    s.log.append(revision("mod:b", "b1", &[])).unwrap();
    assert_eq!(s.log.ref_heads("main", None), None, "an unset ref has no heads");
    let first = s.log.set_ref("main", vec![point("mod:a", "r1")]).unwrap();
    assert!(matches!(s.log.get(first), Some(LogRecord::Ref { .. })), "a ref move is a log record");
    s.log.append(revision("mod:a", "r2", &["r1"])).unwrap();
    s.log.set_ref("main", vec![point("mod:b", "b1")]).unwrap();
    s.log.set_ref("main", vec![point("mod:a", "r2")]).unwrap();
    assert_eq!(
        s.log.ref_heads("main", None),
        Some(vec![point("mod:a", "r2"), point("mod:b", "b1")]),
        "a ref move updates the nodes it lists and keeps the others"
    );
    assert_eq!(s.log.ref_heads("main", Some(first)), Some(vec![point("mod:a", "r1")]), "refs read as of a sequence number");
    assert_eq!(s.log.ref_heads("main", Some(first - 1)), None, "before its first move a ref does not exist");
    let bad = s.log.set_ref("main", vec![point("mod:a", "r9")]);
    assert!(matches!(bad, Err(PortError::UnknownRevision { .. })), "a ref names recorded revisions only");
    assert_eq!(s.log.ref_heads("dev", None), None, "refs are independent");
}

pub fn facts_key_claims_and_index_them<B: Backend>() {
    let mut s = B::open();
    let (k1, c1) = sample("mod:a", "REQUIRES", "cap:x");
    let (k2, c2) = sample("mod:b", "PROVIDES", "cap:x");
    assert!(s.facts.upsert_claim(&id("1"), &k1, &c1, 5), "a new id is reported new");
    assert!(s.facts.upsert_claim(&id("2"), &k2, &c2, 6));
    let mut c1b = c1.clone();
    c1b.confidence = Some(500);
    assert!(!s.facts.upsert_claim(&id("1"), &k1, &c1b, 9), "an existing id is updated in place");
    let stored = s.facts.claim(&id("1")).unwrap();
    assert_eq!(stored.first_seq, 5, "first_seq is kept");
    assert_eq!(stored.claim, c1b, "the claim text is the latest");
    assert_eq!(s.facts.claims(), vec![id("1"), id("2")]);
    assert_eq!(s.facts.with_relation("REQUIRES"), vec![id("1")]);
    assert_eq!(s.facts.about("cap:x"), vec![id("1"), id("2")], "node objects are indexed");
    assert_eq!(s.facts.about("mod:b"), vec![id("2")], "subjects are indexed");
    assert!(s.facts.with_subject("cap:x").is_empty(), "objects are not subjects");
    assert_eq!(s.facts.with_subject("mod:a"), vec![id("1")], "an update in place is not indexed again");
    let (k3, c3) = sample("mod:a", "PROVIDES", "cap:y");
    assert!(s.facts.upsert_claim(&id("3"), &k3, &c3, 10));
    assert_eq!(s.facts.with_subject("mod:a"), vec![id("1"), id("3")], "in first-seen order");
    assert!(s.facts.claim(&id("4")).is_none());
}

pub fn facts_find_claims_by_object_and_relation<B: Backend>() {
    let mut s = B::open();
    let mut claims = [
        sample("mod:a", "REQUIRES", "cap:x"),
        sample("mod:b", "PROVIDES", "cap:x"),
        sample("cap:x", "REQUIRES", "cap:x"),
        sample("mod:c", "REQUIRES", "cap:x"),
        sample("mod:d", "REQUIRES", "cap:x"),
    ];
    claims[3].0.object = KeyObject::Value("cap:x".into());
    for (n, (k, c)) in claims.iter().enumerate() {
        s.facts.upsert_claim(&id(&(n + 1).to_string()), k, c, n as Seq + 1);
    }
    let (k1, c1) = &claims[0];
    s.facts.upsert_claim(&id("1"), k1, c1, 9);
    assert_eq!(
        s.facts.with_object("cap:x", "REQUIRES"),
        vec![id("1"), id("3"), id("5")],
        "node objects on the relation, in first-seen order, including a subject's own; not values, not updates"
    );
    assert_eq!(s.facts.with_object("cap:x", "PROVIDES"), vec![id("2")]);
    assert!(s.facts.with_object("mod:a", "REQUIRES").is_empty(), "subjects are not objects");
    assert!(s.facts.with_object("cap:y", "REQUIRES").is_empty());
}

pub fn facts_find_claims_by_node_and_relation<B: Backend>() {
    let mut s = B::open();
    let mut claims = [
        sample("mod:a", "REQUIRES", "cap:x"),
        sample("mod:a", "PROVIDES", "cap:y"),
        sample("mod:b", "REQUIRES", "mod:a"),
        sample("mod:a", "REQUIRES", "mod:a"),
        sample("mod:c", "REQUIRES", "mod:a"),
        sample("mod:a", "REQUIRES", "cap:z"),
    ];
    claims[4].0.object = KeyObject::Value("mod:a".into());
    for (n, (k, c)) in claims.iter().enumerate() {
        s.facts.upsert_claim(&id(&(n + 1).to_string()), k, c, n as Seq + 1);
    }
    let (k1, c1) = &claims[0];
    s.facts.upsert_claim(&id("1"), k1, c1, 9);
    assert_eq!(s.facts.with_subject_relation("mod:a", "REQUIRES"), vec![id("1"), id("4"), id("6")], "subjects on the relation, in first-seen order; not updates");
    assert_eq!(s.facts.with_subject_relation("mod:a", "PROVIDES"), vec![id("2")]);
    assert!(s.facts.with_subject_relation("cap:x", "REQUIRES").is_empty(), "objects are not subjects");
    assert_eq!(
        s.facts.about_relation("mod:a", "REQUIRES"),
        vec![id("1"), id("3"), id("4"), id("6")],
        "as subject or node object, once each, in first-seen order; not values"
    );
    assert_eq!(s.facts.about_relation("cap:y", "PROVIDES"), vec![id("2")]);
    assert!(s.facts.about_relation("mod:a", "IMPLEMENTS").is_empty());
    let (k7, c7) = sample("mod:d", "REQUIRES", "mod:a");
    s.facts.upsert_claim(&id("7"), &k7, &c7, 10);
    assert_eq!(s.facts.about_relation("mod:a", "REQUIRES").last(), Some(&id("7")), "a new claim joins a lookup already made");
    assert_eq!(s.facts.with_subject_relation("mod:d", "REQUIRES"), vec![id("7")]);
    assert_eq!(s.facts.with_triple("mod:a", "REQUIRES", "cap:x"), vec![id("1")], "not updates");
    assert_eq!(s.facts.with_triple("mod:a", "REQUIRES", "mod:a"), vec![id("4")], "a subject's own");
    assert!(s.facts.with_triple("mod:c", "REQUIRES", "mod:a").is_empty(), "not values");
    assert!(s.facts.with_triple("cap:x", "REQUIRES", "mod:a").is_empty());
    let mut k8 = k7.clone();
    k8.modality = Modality::Must;
    s.facts.upsert_claim(&id("8"), &k8, &c7, 11);
    assert_eq!(s.facts.with_triple("mod:d", "REQUIRES", "mod:a"), vec![id("7"), id("8")], "at any modality, in first-seen order");
}

/// Walks `page` two at a time; the claims, and their keys rising.
fn walk(page: impl Fn(Option<u64>, usize) -> Vec<(u64, ClaimId)>) -> Vec<ClaimId> {
    let (mut out, mut after) = (Vec::new(), None);
    loop {
        let got = page(after, 2);
        for (k, id) in &got {
            assert!(after.is_none_or(|a| *k > a), "keys rise from page to page");
            after = Some(*k);
            out.push(id.clone());
        }
        if got.len() < 2 {
            return out;
        }
    }
}

pub fn facts_page_by_key<B: Backend>() {
    let mut s = B::open();
    let claims = [
        sample("mod:a", "REQUIRES", "cap:x"),
        sample("mod:a", "PROVIDES", "cap:y"),
        sample("mod:b", "REQUIRES", "mod:a"),
        sample("mod:a", "REQUIRES", "mod:a"),
        sample("mod:c", "PROVIDES", "cap:x"),
        sample("mod:a", "REQUIRES", "cap:z"),
        sample("mod:a", "REQUIRES", "cap:w"),
    ];
    for (n, (k, c)) in claims.iter().enumerate() {
        s.facts.upsert_claim(&id(&(n + 1).to_string()), k, c, n as Seq + 1);
    }
    assert_eq!(walk(|a, l| s.facts.about_after("mod:a", a, l)), s.facts.about("mod:a"), "pages of about, in its order");
    assert_eq!(walk(|a, l| s.facts.with_subject_relation_after("mod:a", "REQUIRES", a, l)), s.facts.with_subject_relation("mod:a", "REQUIRES"));
    assert_eq!(walk(|a, l| s.facts.with_relation_after("PROVIDES", a, l)), s.facts.with_relation("PROVIDES"));
    assert!(s.facts.about_after("mod:z", None, 5).is_empty());

    let first = s.facts.with_subject_relation_after("mod:a", "REQUIRES", None, 2);
    let last = first.last().unwrap().0;
    let (k1, c1) = &claims[0];
    s.facts.upsert_claim(&id("1"), k1, c1, 20);
    let (k8, c8) = sample("mod:a", "REQUIRES", "cap:v");
    s.facts.upsert_claim(&id("8"), &k8, &c8, 21);
    let rest: Vec<ClaimId> = s.facts.with_subject_relation_after("mod:a", "REQUIRES", Some(last), 10).into_iter().map(|(_, id)| id).collect();
    assert_eq!(rest, vec![id("6"), id("7"), id("8")], "a later page starts where the last ended: an update keeps its key, a new claim comes last");
}

pub fn facts_keep_a_belief_series<B: Backend>() {
    let mut s = B::open();
    let (k, c) = sample("mod:a", "REQUIRES", "cap:x");
    let unknown = s.facts.assert(&id("1"), assertion("lsp", 1, &c, false));
    assert_eq!(unknown, Err(PortError::UnknownClaim(id("1"))), "assertions need a stored claim");
    s.facts.upsert_claim(&id("1"), &k, &c, 1);
    s.facts.assert(&id("1"), assertion("lsp", 1, &c, false)).unwrap();
    s.facts.assert(&id("1"), assertion("agent", 2, &c, false)).unwrap();
    s.facts.assert(&id("1"), assertion("lsp", 3, &c, true)).unwrap();
    let series = s.facts.series(&id("1"));
    assert_eq!(series.len(), 3, "the series is append-only");
    assert_eq!(series.iter().map(|a| a.seq).collect::<Vec<_>>(), vec![1, 2, 3], "in append order");
    assert!(series[2].retracted);
}

pub fn facts_link_support_both_ways<B: Backend>() {
    let mut s = B::open();
    let a = s.facts.add_support(&id("c"), SupportKind::Derivation, "rule/r", &[id("p"), id("q")]);
    let again = s.facts.add_support(&id("c"), SupportKind::Derivation, "rule/r", &[id("p"), id("q")]);
    assert_eq!(a, again, "an identical link is not duplicated");
    let b = s.facts.add_support(&id("c"), SupportKind::Existence, "law/existence", &[id("e")]);
    assert_ne!(a, b);
    assert_eq!(s.facts.supports(&id("c")).len(), 2);
    assert_eq!(s.facts.dependents(&id("p")).iter().map(|l| l.id).collect::<Vec<_>>(), vec![a]);
    assert_eq!(s.facts.dependents(&id("e"))[0].kind, SupportKind::Existence);
    let removed = s.facts.remove_support(a).unwrap();
    assert_eq!(removed.because, vec![id("p"), id("q")]);
    assert!(s.facts.dependents(&id("p")).is_empty(), "removal updates the reverse index");
    assert_eq!(s.facts.supports(&id("c")).len(), 1);
    assert!(s.facts.remove_support(a).is_none());
}

pub fn facts_find_claims_by_label<B: Backend>() {
    let mut s = B::open();
    let (k1, mut c1) = sample("mod:a", "REQUIRES", "cap:x");
    let (k2, mut c2) = sample("mod:b", "REQUIRES", "cap:x");
    c1.label = Some("n1".into());
    c2.label = Some("n1".into());
    s.facts.upsert_claim(&id("2"), &k2, &c2, 1);
    s.facts.upsert_claim(&id("1"), &k1, &c1, 2);
    assert_eq!(s.facts.labeled("n1"), vec![id("1"), id("2")], "labeled claims are ordered by id");
    assert!(s.facts.labeled("n2").is_empty());
    c1.label = Some("n2".into());
    s.facts.upsert_claim(&id("1"), &k1, &c1, 3);
    assert_eq!(s.facts.labeled("n1"), vec![id("2")], "a relabeled claim leaves its old label");
    assert_eq!(s.facts.labeled("n2"), vec![id("1")]);
}

pub fn facts_find_supports_by_maker<B: Backend>() {
    let mut s = B::open();
    let a = s.facts.add_support(&id("c"), SupportKind::Derivation, "rule/r", &[id("p")]);
    let b = s.facts.add_support(&id("d"), SupportKind::Derivation, "rule/r", &[id("q"), id("p")]);
    s.facts.add_support(&id("d"), SupportKind::Derivation, "rule/s", &[id("q")]);
    s.facts.add_support(&id("e"), SupportKind::Asserted, "rule/r", &[]);
    let found = s.facts.supports_via(SupportKind::Derivation, "rule/r");
    assert_eq!(found.iter().map(|l| l.id).collect::<Vec<_>>(), vec![a, b], "by kind and maker, oldest first");
    assert_eq!(found[1].because, vec![id("q"), id("p")], "premises keep their order");
    s.facts.remove_support(a);
    assert_eq!(s.facts.supports_via(SupportKind::Derivation, "rule/r").len(), 1);
}

pub fn projection_keeps_liveness_intervals<B: Backend>() {
    let mut s = B::open();
    let c = id("c");
    assert!(!s.projection.is_live(&c));
    s.projection.open(&c, 2).unwrap();
    assert_eq!(s.projection.open(&c, 3), Err(PortError::AlreadyLive(c.clone())));
    s.projection.close(&c, 5).unwrap();
    assert_eq!(s.projection.close(&c, 6), Err(PortError::NotLive(c.clone())));
    s.projection.open(&c, 8).unwrap();
    assert_eq!(s.projection.intervals(&c), vec![(2, Some(5)), (8, None)]);
    assert!(s.projection.is_live(&c));
    assert!(!s.projection.live_at(&c, 1));
    assert!(s.projection.live_at(&c, 2), "intervals include their start");
    assert!(!s.projection.live_at(&c, 5), "and exclude their end");
    assert!(s.projection.live_at(&c, 100));
    s.projection.open(&id("a"), 9).unwrap();
    assert_eq!(s.projection.live(), vec![id("a"), c], "live ids are ordered by id");
}

pub fn projection_follows_continuity<B: Backend>() {
    let mut s = B::open();
    s.projection.set_continuity(&id("old"), &id("mid"));
    s.projection.set_continuity(&id("mid"), &id("new"));
    assert_eq!(s.projection.current_id(&id("old")), id("new"), "continuity chains are followed");
    assert_eq!(s.projection.current_id(&id("other")), id("other"));
    s.projection.set_continuity(&id("new"), &id("old"));
    let _ = s.projection.current_id(&id("old")); // must terminate on a cycle
}

pub fn facts_and_projection_count_changes<B: Backend>() {
    let mut s = B::open();
    let other = B::open();
    let (f, p) = (s.facts.generation(), s.projection.generation());
    assert_ne!(f, other.facts.generation(), "two stores never share a facts generation");
    assert_ne!(p, other.projection.generation(), "two stores never share a projection generation");
    let (k, c) = sample("mod:a", "REQUIRES", "cap:x");
    s.facts.upsert_claim(&id("1"), &k, &c, 1);
    let added = s.facts.generation();
    assert_ne!(added, f, "a new claim changes the facts generation");
    let _ = (s.facts.claim(&id("1")), s.facts.claims(), s.facts.with_subject("mod:a"), s.facts.about("cap:x"));
    assert_eq!(s.facts.generation(), added, "reads change nothing");
    let mut updated = c.clone();
    updated.confidence = Some(500);
    s.facts.upsert_claim(&id("1"), &k, &updated, 2);
    assert_ne!(s.facts.generation(), added, "an update in place changes it");
    s.projection.open(&id("1"), 1).unwrap();
    let opened = s.projection.generation();
    assert_ne!(opened, p, "opening changes the projection generation");
    let _ = (s.projection.is_live(&id("1")), s.projection.live(), s.projection.intervals(&id("1")));
    assert_eq!(s.projection.generation(), opened, "reads change nothing");
    assert!(s.projection.open(&id("1"), 2).is_err());
    assert_eq!(s.projection.generation(), opened, "a refused open changes nothing");
    s.projection.close(&id("1"), 3).unwrap();
    let closed = s.projection.generation();
    assert_ne!(closed, opened, "closing changes it");
    s.projection.set_continuity(&id("1"), &id("2"));
    assert_ne!(s.projection.generation(), closed, "continuity changes it");
}

pub fn facts_count_changes_per_node<B: Backend>() {
    let mut s = B::open();
    assert_eq!(s.facts.node_generation("mod:a"), 0, "a node nothing has touched");
    let (k, c) = sample("mod:a", "REQUIRES", "cap:x");
    s.facts.upsert_claim(&id("1"), &k, &c, 1);
    let (a, x) = (s.facts.node_generation("mod:a"), s.facts.node_generation("cap:x"));
    assert!(a != 0 && x != 0, "a new claim changes its subject's and its object's generation");
    assert_eq!(s.facts.node_generation("REQUIRES"), 0, "but not its relation's");
    let (k2, c2) = sample("mod:b", "REQUIRES", "cap:y");
    s.facts.upsert_claim(&id("2"), &k2, &c2, 2);
    assert_eq!((s.facts.node_generation("mod:a"), s.facts.node_generation("cap:x")), (a, x), "another node's claim changes neither");
    let _ = (s.facts.claim(&id("1")), s.facts.with_subject("mod:a"), s.facts.about("cap:x"));
    assert_eq!(s.facts.node_generation("mod:a"), a, "reads change nothing");
    let mut updated = c.clone();
    updated.confidence = Some(500);
    s.facts.upsert_claim(&id("1"), &k, &updated, 3);
    assert!(s.facts.node_generation("mod:a") != a && s.facts.node_generation("cap:x") != x, "an update in place changes both");
}

pub fn queue_leases_retries_and_completes<B: Backend>() {
    let mut s = B::open();
    let a = s.queue.enqueue("law-retry", b"a".to_vec(), 0);
    let b = s.queue.enqueue("extract", b"b".to_vec(), 10);
    assert_eq!(s.queue.lease(Some("extract"), 5), None, "jobs wait for not_before");
    let job = s.queue.lease(None, 5).unwrap();
    assert_eq!(job.id, a, "the oldest ready job is leased first");
    assert_eq!(s.queue.lease(Some("law-retry"), 5), None, "a leased job is not leased twice");
    s.queue.retry(a, 20).unwrap();
    assert_eq!(s.queue.lease(None, 10).unwrap().id, b);
    s.queue.complete(b).unwrap();
    assert_eq!(s.queue.complete(b), Err(PortError::UnknownJob(b.0)), "completion is once");
    assert_eq!(s.queue.lease(None, 19), None, "a retried job backs off");
    let again = s.queue.lease(None, 20).unwrap();
    assert_eq!((again.id, again.attempts), (a, 1), "retries count attempts");
    assert_eq!(s.queue.pending().len(), 1);
    s.queue.complete(a).unwrap();
    assert!(s.queue.pending().is_empty());
    assert_eq!(s.queue.retry(a, 0), Err(PortError::UnknownJob(a.0)));
}

pub fn queue_keeps_cursors<B: Backend>() {
    let mut s = B::open();
    assert_eq!(s.queue.cursor("rule/r"), None);
    s.queue.set_cursor("rule/r", 7);
    s.queue.set_cursor("rule/r", 9);
    assert_eq!(s.queue.cursor("rule/r"), Some(9));
}

pub fn blobs_are_content_addressed_and_pinned<B: Backend>() {
    let mut s = B::open();
    let h = s.blobs.put(b"law bytes".to_vec());
    assert_eq!(h, taggart_model::sha256_hex(b"law bytes"), "blobs are keyed by sha256");
    assert_eq!(s.blobs.put(b"law bytes".to_vec()), h, "putting twice is idempotent");
    assert_eq!(s.blobs.get(&h).unwrap(), b"law bytes");
    s.blobs.pin(&h, "commit:1").unwrap();
    assert!(matches!(s.blobs.evict(&h), Err(PortError::Pinned { .. })), "pinned blobs are never evicted (D11)");
    s.blobs.unpin(&h, "commit:1");
    s.blobs.evict(&h).unwrap();
    assert!(!s.blobs.has(&h), "eviction drops the bytes");
    assert_eq!(s.blobs.get(&h), None);
    assert!(matches!(s.blobs.pin("nope", "x"), Err(PortError::UnknownBlob(_))));
    s.blobs.put(b"law bytes".to_vec());
    assert!(s.blobs.has(&h), "an evicted blob can be restored by content");
}

pub fn index_ranks_by_similarity<B: Backend>() {
    let mut s = B::open();
    s.index.upsert("m1", "a", vec![1.0, 0.0]);
    s.index.upsert("m1", "b", vec![0.7, 0.7]);
    s.index.upsert("m1", "c", vec![0.0, 1.0]);
    s.index.upsert("m2", "d", vec![1.0, 0.0]);
    let near = s.index.nearest("m1", &[1.0, 0.1], 2);
    assert_eq!(near.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);
    s.index.remove("m1", "a");
    assert_eq!(s.index.nearest("m1", &[1.0, 0.0], 1)[0].0, "b", "vectors are per model version");
}

pub fn state_keeps_tables_of_keys<B: Backend>() {
    let mut s = B::open();
    assert!(s.state.load("held").is_empty());
    s.state.put("held", "b", Some(b"2".to_vec()));
    s.state.put("held", "a", Some(b"1".to_vec()));
    s.state.put("runs", "a", Some(b"x".to_vec()));
    s.state.put("held", "a", Some(b"3".to_vec()));
    assert_eq!(s.state.load("held"), vec![("a".into(), b"3".to_vec()), ("b".into(), b"2".to_vec())], "ordered by key, latest value");
    assert_eq!(s.state.get("runs", "a"), Some(b"x".to_vec()), "tables are independent");
    s.state.put("held", "a", None);
    assert_eq!(s.state.get("held", "a"), None, "a key can be removed");
    s.state.put("held", "zz", None);
    assert_eq!(s.state.load("held").len(), 1);
}
