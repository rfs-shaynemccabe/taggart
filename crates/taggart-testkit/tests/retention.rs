//! Retention pins, replay, and the react hook (ARCHITECTURE D7, D13, D14).

use std::collections::BTreeMap;

use taggart_engine::{Delivery, Engine, SubmitOutcome};
use taggart_model::{Claim, ClaimId, Modality, Term, Write};
use taggart_ports::{Backend, BlobPort, FactPort, LogPort, ProjectionPort, SupportKind};
use taggart_testkit::{claim, Harness, TestProducer, OWNER};

const CLUSTER: &str = "Cluster MUST IS Type\nrule/cluster MUST IS Rule\n  HAS rule: `?a PROVIDES ?c => Cluster[?c] IS Cluster`\n";
const FINGERPRINT: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

fn producer_decl() -> String {
    format!(
        "producer:summarizer MUST IS Producer
  HAS hook: react
  HAS matches: `writes using PROVIDES`
  HAS implementation: `@acme/summarizer@1.0.0#summarize@sha256:{FINGERPRINT}`
  HAS config: `blob:sha256:cd34`
REQUIRES MUST ASSERTED-BY producer:summarizer @modality:empirical
"
    )
}

/// The owner's pin on a rule-minted node, which claim text cannot name.
fn pin_cluster() -> Claim {
    let mut pin = claim("user:owner MUST PINS cap:x");
    pin.object = Term::node("Cluster[cap:x]");
    pin
}

fn pin(h: &mut Harness) -> SubmitOutcome {
    h.engine.submit(Write::new(pin_cluster(), OWNER))
}

fn cluster_id(h: &Harness) -> ClaimId {
    h.get("Cluster[cap:x]", Modality::Observed, "IS", "Cluster").expect("the cluster").id
}

fn clustered() -> Harness {
    let mut h = Harness::code();
    h.install("dialect/cluster", CLUSTER);
    assert!(h.say_one(OWNER, "user:owner MUST IS Human").is_committed());
    h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    assert!(h.holds("Cluster[cap:x]", Modality::Observed, "IS", "Cluster"));
    h
}

#[test]
fn a_pinned_node_outlives_its_inputs_and_is_degraded() {
    let mut h = clustered();
    let pinned = pin(&mut h);
    assert!(pinned.is_committed(), "{pinned:?}");
    assert!(h.engine.degraded().is_empty(), "its inputs still hold it");

    h.observe("mod:a", "mod:a IS Module");
    assert!(h.holds("Cluster[cap:x]", Modality::Observed, "IS", "Cluster"), "the pin keeps it");
    assert_eq!(h.engine.degraded(), vec!["Cluster[cap:x]".to_string()]);

    let unpin = h.engine.submit(Write::new(pin_cluster(), OWNER).retraction());
    assert!(unpin.is_committed(), "{unpin:?}");
    assert!(!h.holds("Cluster[cap:x]", Modality::Observed, "IS", "Cluster"), "nothing holds it now");
    assert!(h.engine.degraded().is_empty());
}

#[test]
fn an_unpinned_node_dissolves_with_its_inputs() {
    let mut h = clustered();
    h.observe("mod:a", "mod:a IS Module");
    assert!(!h.holds("Cluster[cap:x]", Modality::Observed, "IS", "Cluster"));
}

#[test]
fn a_pin_revives_a_node_whose_inputs_return() {
    let mut h = clustered();
    assert!(pin(&mut h).is_committed());
    h.observe("mod:a", "mod:a IS Module");
    h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    assert!(h.engine.degraded().is_empty(), "its inputs hold it again");
    let cluster = cluster_id(&h);
    let pins = h.engine.stores().facts.supports(&cluster).into_iter().filter(|s| s.kind == SupportKind::Pin).count();
    assert_eq!(pins, 1);
}

#[test]
fn a_pin_carries_to_a_continuation_durably_over_an_observed_link() {
    let mut h = Harness::code();
    h.declare("mod:old MUST IS Module\nmod:new MUST IS Module\nuser:owner MUST IS Human\nextractor:lsp MUST EMITS CONTINUES-AS");
    assert!(h.say_one(OWNER, "user:owner MUST PINS mod:old").is_committed());
    h.observe("mod:old", "mod:old IS Module\nmod:old CONTINUES-AS mod:new");
    assert!(h.holds("mod:old", Modality::Observed, "CONTINUES-AS", "mod:new"), "{:#?}", h.engine.warnings());
    assert!(h.holds("user:owner", Modality::Must, "PINS", "mod:new"), "{:#?}", h.engine.warnings());
    let existence = h.id_of("mod:new MUST IS Module");
    let carried = h.get("user:owner", Modality::Must, "PINS", "mod:new").unwrap().id;
    let held = h.engine.stores().facts.supports(&existence).into_iter().any(|s| s.kind == SupportKind::Pin && s.because == vec![carried.clone()]);
    assert!(held, "the carried pin keeps the continuation alive");

    h.observe("mod:old", "mod:old IS Module");
    assert!(!h.holds("user:owner", Modality::Must, "PINS", "mod:new"), "it rests on the continuity claim");
}

#[test]
fn over_an_empirical_link_a_carried_pin_is_a_lease() {
    let mut h = Harness::code();
    h.declare("mod:old MUST IS Module\nmod:new MUST IS Module\nuser:alice MUST IS Human\nuser:owner MUST IS Human");
    h.declare("CONTINUES-AS MUST ASSERTED-BY user:alice @modality:empirical");
    assert!(h.say_one(OWNER, "user:owner MUST PINS mod:old").is_committed());
    assert!(h.say_one("user:alice", "mod:old LIKELY CONTINUES-AS mod:new @ 50%").is_committed());
    let lease = h.get("user:owner", Modality::Empirical, "PINS", "mod:new");
    let lease = lease.unwrap_or_else(|| panic!("no lease: {:#?}", h.engine.warnings()));
    assert_eq!(lease.belief.confidence, 500);
    assert!(!h.holds("user:owner", Modality::Must, "PINS", "mod:new"), "not durable");
}

#[test]
fn retention_keeps_what_live_claims_rest_on_and_evicts_the_rest() {
    let mut h = Harness::code();
    h.install("dialect/producer", &producer_decl());
    for (rev, parents, text) in [("r1", vec![], "one"), ("r2", vec!["r1"], "two"), ("r3", vec!["r2"], "three")] {
        h.engine.record_revision("doc:a", rev, &parents, text.as_bytes()).unwrap();
    }
    h.engine
        .record_produced("sum:a", "r1", &[], b"summary of one", "producer:summarizer", FINGERPRINT, &[("doc:a", "r1")])
        .unwrap();
    let hash = |h: &Harness, rev: &str| h.engine.stores().log.revision("doc:a", rev).unwrap().revision.content_hash;

    let swept = h.engine.retain();
    let evicted: Vec<String> = swept.evicted.iter().map(|p| p.to_string()).collect();
    assert_eq!(evicted, vec!["doc:a@r2".to_string()], "{swept:#?}");
    assert!(h.engine.stores().blobs.has(&hash(&h, "r1")), "the summary read it");
    assert!(h.engine.stores().blobs.has(&hash(&h, "r3")), "the head");
    assert!(!h.engine.stores().blobs.has(&hash(&h, "r2")));
    assert!(h.engine.stores().log.revision("doc:a", "r2").is_some(), "the record and its hash stay");
    assert!(h.engine.retain().evicted.is_empty(), "a second sweep has nothing left to evict");
}

#[test]
fn retention_keeps_the_revision_an_observation_is_anchored_to() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    h.commit("mod:a", "mod:a IS Module");
    let swept = h.engine.retain();
    let kept: Vec<String> = swept.kept.iter().map(|p| p.to_string()).collect();
    assert_eq!(kept, vec!["mod:a@r1".to_string(), "mod:a@r2".to_string()], "r1 until an extractor reads r2");
    h.extract("extractor:lsp", "mod:a");
    let evicted: Vec<String> = h.engine.retain().evicted.iter().map(|p| p.to_string()).collect();
    assert_eq!(evicted, vec!["mod:a@r1".to_string()]);
}

#[test]
fn a_produced_revision_records_what_it_ran_and_read() {
    let mut h = Harness::code();
    h.install("dialect/producer", &producer_decl());
    h.engine.record_revision("doc:a", "r1", &[], b"one").unwrap();
    let unrecorded = h.engine.record_revision_by("sum:a", "r1", &[], b"s", Some("producer:summarizer"));
    assert!(unrecorded.as_ref().is_err_and(|e| e.to_string().contains("record the fingerprint")), "{unrecorded:?}");
    let swapped = h.engine.record_produced("sum:a", "r1", &[], b"s", "producer:summarizer", "ffff", &[("doc:a", "r1")]);
    assert!(swapped.as_ref().is_err_and(|e| e.to_string().contains("not its pinned")), "{swapped:?}");
    let unread = h.engine.record_produced("sum:a", "r1", &[], b"s", "producer:summarizer", FINGERPRINT, &[("doc:a", "r9")]);
    assert!(unread.as_ref().is_err_and(|e| e.to_string().contains("not recorded")), "{unread:?}");
    h.engine.record_produced("sum:a", "r1", &[], b"s", "producer:summarizer", FINGERPRINT, &[("doc:a", "r1")]).unwrap();
    let info = h.engine.stores().log.revision("sum:a", "r1").unwrap().revision;
    assert_eq!(info.fingerprint.as_deref(), Some(FINGERPRINT));
    let attached = h.engine.attach_producer("producer:summarizer", &FINGERPRINT.to_uppercase(), Box::new(TestProducer::new(|_| vec![])));
    assert!(attached.is_ok(), "{attached:?}");
    assert_eq!(info.inputs.map(|i| i.len()), Some(1));
}

/// Everything replay must reproduce about one claim.
fn state<B: Backend>(e: &Engine<B>, id: &ClaimId) -> String {
    let mut supports: Vec<_> = e.stores().facts.supports(id).into_iter().map(|s| (s.kind, s.via, s.because)).collect();
    supports.sort();
    format!("{:?}", (e.stores().facts.claim(id), e.stores().facts.series(id), supports, e.stores().projection.intervals(id)))
}

#[test]
fn replay_rebuilds_the_store_from_the_log_alone() {
    let mut h = clustered();
    h.observe("mod:b", "mod:b IS Module\nmod:b REQUIRES cap:x");
    assert!(pin(&mut h).is_committed());
    h.say_one("agent:bob", "mod:b LIKELY REQUIRES cap:y");
    h.observe("mod:b", "mod:b IS Module\nmod:b REQUIRES cap:x\nmod:b REQUIRES cap:y");
    h.say_one(OWNER, "mod:a MUST HAS gloss: \"first\"");
    h.say_one(OWNER, "mod:a MUST HAS gloss: \"second\"");
    h.observe("mod:a", "mod:a IS Module");
    h.engine.submit(Write::new(claim("mod:b LIKELY REQUIRES cap:y"), "agent:bob").retraction());

    let replayed = h.engine.replay().expect("replay");
    assert!(replayed.unreplayable.is_empty(), "{:?}", replayed.unreplayable);
    let mismatches = replayed.mismatches(&h.engine);
    let r = &replayed.engine;
    let differ: BTreeMap<String, String> = h
        .engine
        .stores()
        .facts
        .claims()
        .iter()
        .filter(|id| state(r, id) != state(&h.engine, id))
        .map(|id| (id.0.clone(), format!("{}\nvs {}", state(r, id), state(&h.engine, id))))
        .collect();
    assert!(mismatches.is_empty(), "{mismatches:#?}\n{differ:#?}");
    assert_eq!(r.degraded(), h.engine.degraded());
    let cluster = cluster_id(&h);
    assert_eq!(r.resolve(&cluster, false), h.engine.resolve(&cluster, false));
}

fn summarizer(h: &mut Harness, producer: TestProducer) {
    h.install("dialect/producer", &producer_decl());
    h.engine.attach_producer("producer:summarizer", FINGERPRINT, Box::new(producer)).expect("attach");
}

fn requires_what_it_provides(d: &Delivery) -> Vec<taggart_model::Claim> {
    vec![claim(&format!("{} LIKELY REQUIRES {}", d.claim.subject_id(), d.claim.object_id()))]
}

#[test]
fn a_producer_gets_matching_commits_after_commit_and_its_proposals_are_admitted() {
    let mut h = Harness::code();
    let producer = TestProducer::new(requires_what_it_provides);
    let log = producer.log.clone();
    summarizer(&mut h, producer);
    h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    assert!(log.lock().unwrap().is_empty(), "delivery is asynchronous");
    assert_eq!(h.engine.pending_deliveries("producer:summarizer").len(), 1, "only the PROVIDES write matches");

    let out = h.engine.run_jobs();
    assert!(out.iter().any(|o| o.is_committed()), "{out:#?}");
    assert!(h.holds("mod:a", Modality::Empirical, "REQUIRES", "cap:x"), "{:#?}", h.engine.warnings());
    assert!(h.engine.pending_deliveries("producer:summarizer").is_empty());
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[test]
fn delivery_is_at_least_once_and_in_commit_order() {
    let mut h = Harness::code();
    let producer = TestProducer::new(requires_what_it_provides).failing(1);
    let log = producer.log.clone();
    summarizer(&mut h, producer);
    h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:y");

    assert!(h.engine.run_jobs().is_empty(), "the first delivery fails and the second waits behind it");
    assert_eq!(h.engine.pending_deliveries("producer:summarizer").len(), 2);
    h.engine.advance_clock(8);
    h.engine.run_jobs();
    let order: Vec<String> = log.lock().unwrap().iter().map(|d| d.claim.subject_id()).collect();
    assert_eq!(order, vec!["mod:a", "mod:a", "mod:b"]);
    assert!(h.holds("mod:b", Modality::Empirical, "REQUIRES", "cap:y"));
}

#[test]
fn a_producer_that_is_down_blocks_nothing() {
    let mut h = Harness::code();
    h.install("dialect/producer", &producer_decl());
    let report = h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    assert!(report.outcomes.iter().all(|o| o.is_committed()));
    assert!(h.engine.run_jobs().is_empty());
    assert_eq!(h.engine.pending_deliveries("producer:summarizer").len(), 1, "kept until it is attached");

    h.engine.attach_producer("producer:summarizer", FINGERPRINT, Box::new(TestProducer::new(requires_what_it_provides))).unwrap();
    h.engine.run_jobs();
    assert!(h.holds("mod:a", Modality::Empirical, "REQUIRES", "cap:x"));
}

#[test]
fn a_producer_runs_only_as_the_artifact_it_pins() {
    let mut h = Harness::code();
    h.install("dialect/producer", &producer_decl());
    let swapped = h.engine.attach_producer("producer:summarizer", "ffff", Box::new(TestProducer::new(|_| vec![])));
    assert!(swapped.is_err_and(|e| e.contains("not the pinned")));
    assert!(h.engine.warnings().iter().any(|w| w.starts_with("health:")));
    assert_eq!(h.engine.producer_config("producer:summarizer").as_deref(), Some("blob:sha256:cd34"));
    let stranger = h.engine.attach_producer("producer:nobody", FINGERPRINT, Box::new(TestProducer::new(|_| vec![])));
    assert!(stranger.is_err());
}
