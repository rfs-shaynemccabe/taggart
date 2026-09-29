//! dialect/summaries end to end: a TypeScript tree through `extractor:lsp`
//! and `extractor:cluster`, recipes that derive a summary and findings per
//! module and a domain per cohesive cluster, and `producer:inference` (the
//! real artifact) refreshing them against a stand-in Inference-Server.

use std::path::Path;
use std::sync::Once;

use taggart_testkit::inference::{inputs, MockInference};
use taggart_testkit::taggart_engine::SubmitOutcome;
use taggart_testkit::taggart_model::Modality::Empirical;
use taggart_testkit::taggart_runner::Sources;
use taggart_testkit::{built_source, fixture, fixtures_dir, sources, Harness};

fn token() {
    static SET: Once = Once::new();
    SET.call_once(|| std::env::set_var("TAGGART_INFERENCE_TOKEN", "test-jwt"));
}

fn install(h: &mut Harness, label: &str, text: &str) {
    let refused: Vec<SubmitOutcome> = h.install(label, text).into_iter().filter(|o| !o.is_committed()).collect();
    assert!(refused.is_empty(), "{label}: {refused:#?}");
}

/// Both kernels and dialect/summaries, `extractor:lsp` re-pinned to the built
/// artifact, `producer:inference` pointed at `mock`, and the sources synced.
fn harness(mock: &MockInference, name: &str) -> (Harness, Sources) {
    token();
    let mut h = Harness::dialect();
    h.install_kernel("kernel/cluster");
    h.install_kernel("kernel/generative");
    install(&mut h, "dialect/lsp", &format!("extractor:lsp MUST HAS implementation: `{}`", built_source("lsp-process").specifier()));
    install(&mut h, "dialect/summaries", &fixture("dialect-summaries.tg"));
    install(&mut h, "dialect/mock", &format!("producer:inference MUST HAS config: `{}`", mock.config()));
    let mut s = sources(name);
    s.sync(&mut h.engine);
    let status = s.status().into_iter().find(|st| st.name == "producer:inference").unwrap();
    assert!(status.fingerprint.is_some(), "{status:?}");
    (h, s)
}

fn snapshot(h: &mut Harness, rev: &str, parents: &[&str], dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    h.engine.record_revision("app:shop", rev, parents, &tree).unwrap();
}

fn extract(h: &mut Harness, s: &mut Sources, extractors: &[&str]) {
    for e in extractors {
        let report = s.extract(&mut h.engine, e, "app:shop", None).unwrap();
        let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
        assert!(report.refused.is_none() && refused.is_empty(), "{e}: {report:#?}");
    }
}

/// Runs jobs until nothing is pending for the producer.
fn settle(h: &mut Harness) {
    for _ in 0..10 {
        if h.engine.pending_stale("producer:inference").is_empty() {
            return;
        }
        h.engine.run_jobs();
    }
    panic!("still pending: {:?}\n{:#?}", h.engine.pending_stale("producer:inference"), h.engine.warnings());
}

const MODULES: [&str; 6] = ["auth/password", "auth/session", "auth/token", "billing/invoice", "billing/payments", "billing/tax"];

#[test]
fn a_tree_is_summarized_folded_into_domains_and_analyzed() {
    let mock = MockInference::start();
    let (mut h, mut s) = harness(&mock, "e2e-summaries");
    snapshot(&mut h, "r1", &[], &fixtures_dir().join("ts-domains"));
    extract(&mut h, &mut s, &["extractor:lsp", "extractor:cluster"]);
    settle(&mut h);

    for m in MODULES {
        for node in [format!("Summary[mod:src/{m}]"), format!("Findings[mod:src/{m}]")] {
            let f = h.engine.freshness(&node).unwrap_or_else(|| panic!("{node} is not derived"));
            assert_eq!(f.state, "fresh", "{f:?}\n{:#?}", h.engine.warnings());
            assert_eq!(f.refreshed.map(|r| r.source), Some("producer:inference".to_string()));
        }
    }
    for k in ["cluster:src/auth/token", "cluster:src/billing/invoice"] {
        let f = h.engine.freshness(&format!("Domain[{k}]")).expect("a domain per cohesive cluster");
        assert_eq!((f.state.as_str(), f.inputs.len()), ("fresh", 3), "{f:?}");
        assert!(f.verification_due, "rule/domain-identification pins its inputs");
    }
    assert!(h.holds("mod:src/billing/invoice", Empirical, "USES", "pattern:repository"), "a finding: {:#?}", h.engine.warnings());

    let requests = mock.requests();
    assert_eq!(requests.len(), 6 + 6 + 2, "a summary and findings per module, and a domain per cluster");
    let prompt = std::fs::read_to_string(fixtures_dir().join("../../taggart-generative-laws/prompts/taggart-claims.md")).unwrap();
    let findings: Vec<_> = requests.iter().filter(|r| r["customizations"]["extensions"]["outputConfig"]["name"] == "Findings").collect();
    assert_eq!(findings.len(), 6);
    for r in findings {
        assert_eq!(r["customizations"]["extensions"]["additionalSystemMessages"][0], prompt.as_str(), "the pinned prompt, verbatim");
    }

    // One edited file: its summary and findings, then its domain.
    let tree = taggart_testkit::taggart_runner::scratch("e2e-summaries").join("tree");
    let _ = std::fs::remove_dir_all(&tree);
    taggart_testkit::taggart_runner::pack::copy_dir(&fixtures_dir().join("ts-domains"), &tree).unwrap();
    let tax = tree.join("src/billing/tax.ts");
    std::fs::write(&tax, std::fs::read_to_string(&tax).unwrap() + "\nexport const EXEMPT_REGIONS = [\"DE\", \"FR\"];\n").unwrap();
    snapshot(&mut h, "r2", &["r1"], &tree);
    extract(&mut h, &mut s, &["extractor:lsp"]);
    let stale: Vec<String> = h.engine.stale_nodes().into_iter().map(|f| f.node).collect();
    assert_eq!(stale, ["Findings[mod:src/billing/tax]", "Summary[mod:src/billing/tax]"], "only what reads the edited file");
    settle(&mut h);

    let again: Vec<Vec<String>> = mock.requests()[requests.len()..].iter().map(|r| inputs(r).into_iter().map(|(n, _)| n).collect()).collect();
    assert_eq!(again.len(), 3, "{again:?}");
    assert!(again.iter().any(|i| i.len() == 3 && i.contains(&"Summary[mod:src/billing/tax]".to_string())), "the domain folds the new summary: {again:?}");
    assert!(h.engine.stale_nodes().is_empty(), "{:?}", h.engine.stale_nodes());
}

#[test]
fn refreshes_run_at_once_across_the_producer_pool() {
    let mock = MockInference::slow(std::time::Duration::from_millis(150));
    let (mut h, mut s) = harness(&mock, "e2e-summaries-pool");
    assert_eq!(s.limits.producer_concurrency, 4);
    snapshot(&mut h, "r1", &[], &fixtures_dir().join("ts-domains"));
    extract(&mut h, &mut s, &["extractor:lsp"]);
    assert_eq!(h.engine.pending_stale("producer:inference").len(), 12);
    settle(&mut h);
    assert_eq!(mock.requests().len(), 12, "a summary and findings per module");
    let most = mock.most_in_flight();
    assert!((2..=4).contains(&most), "up to four refreshes at once, one per process: {most}");
    assert!(h.engine.stale_nodes().is_empty(), "{:?}\n{:#?}", h.engine.stale_nodes(), h.engine.warnings());
}

#[test]
fn an_unreachable_server_leaves_the_events_queued() {
    let mock = MockInference::start();
    let (mut h, mut s) = harness(&mock, "e2e-summaries-down");
    install(&mut h, "dialect/down", "producer:inference MUST HAS config: `{\"url\": \"http://127.0.0.1:9\"}`");
    s.sync(&mut h.engine);
    snapshot(&mut h, "r1", &[], &fixtures_dir().join("ts-domains"));
    extract(&mut h, &mut s, &["extractor:lsp"]);
    let pending = h.engine.pending_stale("producer:inference").len();
    assert_eq!(pending, 12);
    h.engine.run_jobs();
    assert_eq!(h.engine.pending_stale("producer:inference").len(), pending, "a failed refresh stays queued");
    assert!(h.engine.stale_nodes().iter().all(|f| f.state == "missing"));
    assert!(mock.requests().is_empty());
}
