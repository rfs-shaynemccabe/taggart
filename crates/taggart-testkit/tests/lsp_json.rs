//! `extractor:lsp-json` end to end: a monorepo's manifests and configs,
//! read by the real artifact (`taggart-json-ls` behind `taggart-lsp
//! --language json`), with dialect/packages for the release lines.

use std::path::Path;

use taggart_testkit::taggart_engine::SubmitOutcome;
use taggart_testkit::taggart_model::Modality::Observed;
use taggart_testkit::{fixture, fixtures_dir, sources, Harness};

fn snapshot(h: &mut Harness, node: &str, rev: &str, dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    h.engine.record_revision(node, rev, &[], &tree).unwrap();
}

#[test]
fn a_monorepo_s_packages_depend_on_each_other() {
    let mut h = Harness::dialect();
    for (label, file) in [("dialect/ingest", "dialect-ingest.tg"), ("dialect/packages", "dialect-packages.tg")] {
        let refused: Vec<SubmitOutcome> = h.install(label, &fixture(file)).into_iter().filter(|o| !o.is_committed()).collect();
        assert!(refused.is_empty(), "{label}: {refused:#?}");
    }
    let mut s = sources("e2e-lsp-json");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:mono", "r1", &fixtures_dir().join("json-mono"));
    let report = s.extract(&mut h.engine, "extractor:lsp-json", "app:mono", None).unwrap();
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{report:#?}");

    let d = |p: &str| format!("doc:app:mono/{p}");
    let (web, core) = (d("packages/web/package.json"), d("packages/core/package.json"));
    assert!(h.holds(&web, Observed, "IS", "Document"));
    assert!(h.get(&d("package-lock.json"), Observed, "IS", "Document").is_none(), "a lockfile is not read");
    assert!(h.holds(&core, Observed, "PROVIDES", "pkg:npm/@mono/core"));
    assert!(h.holds(&web, Observed, "REQUIRES", "pkg:npm/@mono/core"));
    assert!(h.holds(&web, Observed, "REQUIRES", "pkg:npm/left-pad"), "a package outside the tree");
    assert!(h.holds("pkg:npm/left-pad", Observed, "IS", "Package"));
    assert!(h.holds(&web, Observed, "DEPENDS-ON", &core), "rule/satisfaction derives it from the manifests");
    assert!(h.get(&web, Observed, "DEPENDS-ON", &d("package.json")).is_none());

    assert!(h.holds(&core, Observed, "RELEASES", "pkg:npm/@mono/core@1"));
    assert!(h.holds("pkg:npm/@mono/core@1", Observed, "RELEASE-OF", "pkg:npm/@mono/core"));
    assert!(h.holds(&web, Observed, "TAKES", "pkg:npm/left-pad@1"));
    assert!(h.get(&web, Observed, "TAKES", "pkg:npm/@mono/core@1").is_none(), "a workspace range takes no line");
    assert!(h.engine.query("?f IS StaleRange").unwrap().is_empty());

    assert!(h.holds(&d("tsconfig.json"), Observed, "LINKS-TO", &d("tsconfig.base.json")), "extends");
    assert!(h.holds(&d("packages/core/tsconfig.json"), Observed, "LINKS-TO", &d("tsconfig.base.json")), "extends, without .json");
    assert!(h.holds(&d("tsconfig.json"), Observed, "LINKS-TO", &d("packages/web/tsconfig.json")), "a reference to a directory");
    assert!(h.holds(&d("packages/web/tsconfig.json"), Observed, "LINKS-TO", &d("packages/core/tsconfig.json")));
}
