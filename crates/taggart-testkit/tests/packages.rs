//! npm packages across repositories, with dialect/packages and the real
//! artifacts: a library and an app that uses it, each read in segments as
//! the hub's ingest path reads a commit. The app's modules depend on the
//! library's modules that declare what they import, and the app's manifest,
//! whose range is a release line behind, is a StaleRange.

use std::path::Path;

use taggart_lsp_extractor::segment;
use taggart_testkit::taggart_engine::{RunReport, SubmitOutcome};
use taggart_testkit::taggart_model::Modality::Observed;
use taggart_testkit::taggart_runner::Sources;
use taggart_testkit::{fixture, fixtures_dir, sources, Harness};

fn record(h: &mut Harness, node: &str, dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    h.engine.record_revision(node, "r1", &[], &tree).unwrap();
}

fn committed(report: Result<RunReport, String>, what: &str) {
    let report = report.unwrap_or_else(|e| panic!("{what}: {e}"));
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{what}: {report:#?}");
}

/// Reads `repo`'s head in segments, as the hub does.
fn ingest(h: &mut Harness, s: &mut Sources, repo: &str) {
    committed(s.extract(&mut h.engine, "extractor:segment", repo, None), "the cut");
    let cut: Vec<String> = h.engine.query("?s IS Segment").unwrap().into_iter().map(|r| r.bindings["s"].clone()).filter(|n| n.contains(&format!(":{repo}/"))).collect();
    assert!(!cut.is_empty(), "{repo} has no segments");
    for prefix in ["seg:", "link:"] {
        for node in cut.iter().filter(|n| n.starts_with(prefix)) {
            committed(s.extract(&mut h.engine, &segment::extractor(node, repo).unwrap(), node, None), node);
        }
    }
}

#[test]
fn an_app_depends_on_the_library_modules_that_declare_what_it_imports() {
    let mut h = Harness::dialect();
    for (label, file) in [("dialect/ingest", "dialect-ingest.tg"), ("dialect/packages", "dialect-packages.tg")] {
        let refused: Vec<SubmitOutcome> = h.install(label, &fixture(file)).into_iter().filter(|o| !o.is_committed()).collect();
        assert!(refused.is_empty(), "{label}: {refused:#?}");
    }
    let mut s = sources("e2e-packages");
    s.sync(&mut h.engine);
    record(&mut h, "repo:logger", &fixtures_dir().join("ts-logger"));
    record(&mut h, "repo:app", &fixtures_dir().join("ts-app"));
    ingest(&mut h, &mut s, "repo:logger");
    ingest(&mut h, &mut s, "repo:app");

    let lib = |p: &str| format!("mod:repo:logger/src/{p}");
    let app = |p: &str| format!("mod:repo:app/src/{p}");
    let cap = |n: &str| format!("cap:pkg:npm/@acme/logger#{n}");
    assert!(h.holds(&lib("logger.ts"), Observed, "PROVIDES", &cap("createLogger")), "through export *");
    assert!(h.holds(&lib("middleware.ts"), Observed, "PROVIDES", &cap("middleware")), "renamed as it is re-exported");
    assert!(h.holds(&lib("levels.ts"), Observed, "PROVIDES", &cap("Level")), "an import the entry exports again");
    assert!(h.holds(&lib("sinks/console.ts"), Observed, "PROVIDES", &cap("sinks")), "a namespace export is its module");
    assert!(h.holds(&lib("index.ts"), Observed, "PROVIDES", &cap("default")));
    assert!(h.holds(&app("server.ts"), Observed, "REQUIRES", &cap("createLogger")));
    assert!(h.holds(&app("server.ts"), Observed, "REQUIRES", "pkg:npm/zod"));
    assert!(h.holds(&app("server.ts"), Observed, "REQUIRES", "cap:pkg:npm/zod#z"));
    assert!(!h.holds(&app("server.ts"), Observed, "REQUIRES", "pkg:npm/fs"), "a node: module is no package");
    assert!(h.holds(&app("routes.ts"), Observed, "REQUIRES", &cap("Level")), "a destructured require");

    assert!(h.holds(&app("server.ts"), Observed, "DEPENDS-ON", &lib("logger.ts")), "rule/satisfaction across repositories");
    assert!(h.holds(&app("server.ts"), Observed, "DEPENDS-ON", &lib("middleware.ts")));
    assert!(h.holds(&app("routes.ts"), Observed, "DEPENDS-ON", &lib("levels.ts")));
    assert!(h.holds("doc:repo:app/package.json", Observed, "DEPENDS-ON", "doc:repo:logger/package.json"), "the manifests, as before");

    assert!(h.holds("doc:repo:logger/package.json", Observed, "RELEASES", "pkg:npm/@acme/logger@0.15"));
    assert!(h.holds("pkg:npm/@acme/logger@0.15", Observed, "RELEASE-OF", "pkg:npm/@acme/logger"));
    assert!(h.holds("doc:repo:app/package.json", Observed, "TAKES", "pkg:npm/@acme/logger@0.14"));
    assert!(h.holds("doc:repo:app/package.json", Observed, "TAKES", "pkg:npm/zod@3"));
    let stale: Vec<String> = h.engine.query("?f IS StaleRange").unwrap().into_iter().map(|r| r.bindings["f"].clone()).collect();
    assert_eq!(stale.len(), 1, "only the app's range for the library is a line behind: {stale:#?}");
    assert!(stale[0].contains("doc:repo:app/package.json") && stale[0].contains("pkg:npm/@acme/logger@0.15"), "{stale:#?}");
}
