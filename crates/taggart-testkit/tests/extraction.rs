//! Extraction on each new revision (section 5.4): what recording a revision
//! queues, the order queued extractors run in, what is skipped when an
//! extractor they run after fails, the queue across a reopen, and the
//! version and fingerprint each extractor write records.

use std::cell::RefCell;

use taggart_testkit::taggart_engine::{Engine, RunReport, SubmitOutcome};
use taggart_testkit::taggart_ports::Backend;
use taggart_testkit::taggart_runner::{pack, scratch};
use taggart_testkit::{claims, fixtures_dir, Harness};

const LSP: [&str; 4] = ["extractor:lsp", "extractor:lsp-csharp", "extractor:lsp-json", "extractor:lsp-rust"];

fn tree<B: Backend>(h: &mut Harness<B>, node: &str, rev: &str, parents: &[&str]) {
    let tree = pack::pack(&fixtures_dir().join("ts-domains")).unwrap();
    h.engine.record_revision(node, rev, parents, &tree).unwrap();
}

/// Runs an extractor as the artifact it pins, reporting nothing.
fn nothing<B: Backend>(e: &mut Engine<B>, extractor: &str, node: &str, rev: &str) -> RunReport {
    let fingerprint = e.pinned_fingerprint(extractor).unwrap_or_default();
    e.run_extractor(extractor, &fingerprint, node, rev, Vec::new())
}

fn queued<B: Backend>(h: &Harness<B>) -> Vec<String> {
    h.engine.pending_extractions().into_iter().map(|(x, _, _)| x).collect()
}

#[test]
fn a_tree_queues_each_extractor_that_reads_trees_cluster_after_the_lsp_extractors() {
    let mut h = Harness::dialect();
    h.install_kernel("kernel/cluster");
    tree(&mut h, "app:shop", "r1", &[]);
    let mut expected: Vec<&str> = LSP.to_vec();
    expected.push("extractor:cluster");
    assert_eq!(queued(&h), expected);

    h.commit("mod:a", "mod:a IS Module");
    assert_eq!(queued(&h).len(), expected.len(), "a revision that is not a tree matches no input");
}

#[test]
fn when_an_extractor_fails_those_after_it_are_skipped_with_one_warning() {
    let mut h = Harness::dialect();
    h.install_kernel("kernel/cluster");
    tree(&mut h, "app:shop", "r1", &[]);
    let ran = RefCell::new(Vec::new());
    let outcomes: Vec<SubmitOutcome> = h.engine.run_jobs_with(&mut |e, x, n, r| {
        ran.borrow_mut().push(x.to_string());
        match x {
            "extractor:lsp" => Err(format!("{x} failed on {n}@{r}: tsc answered 0 of 6 requests")),
            _ => Ok(nothing(e, x, n, r)),
        }
    });
    assert_eq!(*ran.borrow(), LSP, "cluster does not run");
    assert!(outcomes.iter().all(|o| o.is_committed()), "nothing is refused: {outcomes:#?}");
    assert_eq!(
        h.engine.warnings(),
        [
            "health: extractor:lsp failed on app:shop@r1: tsc answered 0 of 6 requests".to_string(),
            "health: extractor:cluster did not run on app:shop@r1: extractor:lsp, which it runs after, did not complete a run there".to_string(),
        ]
    );
    assert!(queued(&h).is_empty());
}

#[test]
fn only_the_head_revision_runs_and_each_runs_once() {
    let mut h = Harness::dialect();
    tree(&mut h, "app:shop", "r1", &[]);
    tree(&mut h, "app:shop", "r2", &["r1"]);
    let ran = RefCell::new(Vec::new());
    h.engine.run_jobs_with(&mut |e, x, n, r| {
        ran.borrow_mut().push(format!("{x} {r}"));
        Ok(nothing(e, x, n, r))
    });
    assert_eq!(*ran.borrow(), LSP.map(|x| format!("{x} r2")), "r1 is no longer the head");
    h.engine.run_jobs_with(&mut |_, x, _, _| panic!("{x} ran again"));
}

#[test]
fn the_queue_survives_a_reopen() {
    let path = scratch("extraction-reopen").join("store.db");
    let mut h = Harness::sqlite(&path).with_genesis().with_dialect();
    tree(&mut h, "app:shop", "r1", &[]);
    let before = h.engine.pending_extractions();
    assert_eq!(before.len(), LSP.len());

    let mut h = h.reopen();
    assert_eq!(h.engine.pending_extractions(), before);
    let ran = RefCell::new(0);
    h.engine.run_jobs_with(&mut |e, x, n, r| {
        *ran.borrow_mut() += 1;
        Ok(nothing(e, x, n, r))
    });
    assert_eq!(*ran.borrow(), LSP.len());

    let mut h = h.reopen();
    assert!(h.engine.pending_extractions().is_empty());
    h.engine.run_jobs_with(&mut |_, x, _, _| panic!("{x} ran again after a reopen"));
}

#[test]
fn an_extractor_write_records_its_version_and_fingerprint_and_taint_selects_by_them() {
    let mut h = Harness::code();
    h.commit("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x");
    let fp = h.engine.pinned_fingerprint("extractor:lsp").unwrap();
    let run = |h: &mut Harness, version: &str| {
        let report = h.engine.run_extractor_as("extractor:lsp", &fp, Some(version), "mod:a", "r1", claims("mod:a IS Module\nmod:a REQUIRES cap:x"));
        assert!(report.outcomes.iter().all(|o| o.is_committed()), "{report:#?}");
        report.outcomes.iter().map(|o| o.id().unwrap().clone()).collect::<Vec<_>>()
    };
    let ids = run(&mut h, "1.2.0");
    let stamped = vec![("extractor:lsp".to_string(), format!("1.2.0@sha256:{fp}"))];
    for id in &ids {
        assert_eq!(h.engine.why(id).stamps, stamped);
        assert_eq!(h.engine.resolve(id, true).unwrap().stamps, stamped);
    }

    let tainted = h.engine.taint(&format!("extractor:lsp@sha256:{}", &fp[..8]));
    assert!(ids.iter().all(|id| tainted.contains(id)), "{tainted:?}");
    let other = if fp.starts_with('0') { "1111" } else { "0000" };
    assert!(h.engine.taint(&format!("extractor:lsp@sha256:{other}")).is_empty());

    assert_eq!(run(&mut h, "1.3.0"), ids, "an upgrade continues each claim's belief series");
    assert_eq!(h.engine.why(&ids[0]).stamps, vec![("extractor:lsp".to_string(), format!("1.3.0@sha256:{fp}"))]);
}
