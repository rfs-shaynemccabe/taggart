//! Extractor runs on several nodes (segments of one tree): a claim another
//! node's run of the same extractor still emits is not retracted when one
//! node's run drops it, and what an abandoned run committed is retracted by
//! the next run to finish on its node, unless that run emits it again.

use taggart_testkit::taggart_model::Modality::Observed;
use taggart_testkit::{claims, Harness};

const LSP: &str = "extractor:lsp";

fn module(h: &Harness, name: &str) -> bool {
    h.holds(name, Observed, "IS", "Module")
}

fn finish(h: &mut Harness, node: &str, text: &str) {
    let rev = h.commit(node, text);
    let report = h.run(LSP, node, &rev, claims(text));
    assert!(report.outcomes.iter().all(|o| o.is_committed()), "{:#?}", report.outcomes);
}

#[test]
fn a_claim_another_segment_still_emits_stays_until_none_does() {
    let mut h = Harness::dialect();
    finish(&mut h, "seg:a", "mod:shared IS Module\nmod:a IS Module");
    finish(&mut h, "seg:b", "mod:shared IS Module\nmod:b IS Module");

    finish(&mut h, "seg:a", "mod:a IS Module");
    assert!(module(&h, "mod:shared"), "seg:b still emits it");

    finish(&mut h, "seg:b", "mod:b IS Module");
    assert!(!module(&h, "mod:shared"), "no segment emits it");
    assert!(module(&h, "mod:a") && module(&h, "mod:b"));
}

#[test]
fn a_claim_a_run_under_way_on_another_segment_emitted_stays() {
    let mut h = Harness::dialect();
    finish(&mut h, "seg:a", "mod:shared IS Module");
    let rev = h.commit("seg:b", "mod:shared IS Module");
    let fingerprint = h.engine.pinned_fingerprint(LSP).unwrap_or_default();
    let mut b = h.engine.begin_run(LSP, &fingerprint, None, "seg:b", &rev).unwrap();
    h.engine.run_batch(&mut b, claims("mod:shared IS Module"), Some("claims:1".into()));

    finish(&mut h, "seg:a", "mod:a IS Module");
    assert!(module(&h, "mod:shared"), "seg:b's run under way emitted it");
    h.engine.finish_run(b);
    assert!(module(&h, "mod:shared"));
}

#[test]
fn what_an_abandoned_run_committed_is_retracted_by_the_next_run_to_finish() {
    let mut h = Harness::dialect();
    finish(&mut h, "seg:a", "mod:a IS Module");
    let rev = h.commit("seg:a", "mod:a IS Module\nmod:partial IS Module\nmod:kept IS Module");
    let fingerprint = h.engine.pinned_fingerprint(LSP).unwrap_or_default();
    let mut run = h.engine.begin_run(LSP, &fingerprint, None, "seg:a", &rev).unwrap();
    h.engine.run_batch(&mut run, claims("mod:partial IS Module\nmod:kept IS Module"), Some("claims:2".into()));
    h.engine.abandon_run(LSP, "seg:a");
    assert!(module(&h, "mod:partial"), "abandoning retracts nothing");

    finish(&mut h, "seg:a", "mod:a IS Module\nmod:kept IS Module");
    assert!(!module(&h, "mod:partial"), "the abandoned run's residue is retracted");
    assert!(module(&h, "mod:kept") && module(&h, "mod:a"));

    finish(&mut h, "seg:a", "mod:a IS Module\nmod:kept IS Module");
    assert!(module(&h, "mod:kept"), "the residue is spent");
}

#[test]
fn a_run_resumed_at_the_same_revision_keeps_what_its_batches_emitted() {
    let mut h = Harness::dialect();
    let rev = h.commit("seg:a", "mod:one IS Module\nmod:two IS Module");
    let fingerprint = h.engine.pinned_fingerprint(LSP).unwrap_or_default();
    let mut run = h.engine.begin_run(LSP, &fingerprint, None, "seg:a", &rev).unwrap();
    h.engine.run_batch(&mut run, claims("mod:one IS Module"), Some("claims:1".into()));

    let mut resumed = h.engine.begin_run(LSP, &fingerprint, None, "seg:a", &rev).unwrap();
    assert_eq!(resumed.batches, 1, "the same run, picked up");
    h.engine.run_batch(&mut resumed, claims("mod:two IS Module"), None);
    let retracted = h.engine.finish_run(resumed);
    assert!(retracted.is_empty(), "{retracted:#?}");
    assert!(module(&h, "mod:one") && module(&h, "mod:two"));
}
