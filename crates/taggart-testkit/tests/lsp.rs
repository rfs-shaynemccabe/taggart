//! `extractor:lsp` end to end: a TypeScript source tree, recorded as a
//! revision, read by the real artifact (TypeScript's own language server
//! behind the `taggart-lsp` process) and committed through the pipeline.

use std::path::Path;

use taggart_testkit::taggart_engine::SubmitOutcome;
use taggart_testkit::taggart_model::io::RevPoint;
use taggart_testkit::taggart_model::sha256_hex;
use taggart_testkit::taggart_model::Modality::Observed;
use taggart_testkit::taggart_ports::{BlobPort, LogPort, LogRecord};
use taggart_testkit::{built_source, fixtures_dir, sources, Harness};

/// After dialect/code, with `extractor:lsp` re-pinned from the fixture's
/// placeholder to the built artifact.
fn harness() -> Harness {
    let mut h = Harness::dialect();
    let repin = format!("extractor:lsp MUST HAS implementation: `{}`", built_source("lsp-process").specifier());
    let refused: Vec<SubmitOutcome> = h.install("dialect/lsp", &repin).into_iter().filter(|o| !o.is_committed()).collect();
    assert!(refused.is_empty(), "{refused:#?}");
    h
}

/// Records `dir` as the next revision of `node`: its canonical pack.
fn snapshot(h: &mut Harness, node: &str, rev: &str, parents: &[&str], dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    h.engine.record_revision(node, rev, parents, &tree).unwrap();
}

#[test]
fn a_typescript_tree_is_read_through_its_language_server() {
    let mut h = harness();
    let mut s = sources("e2e-lsp");
    s.sync(&mut h.engine);
    let status = s.status().into_iter().find(|st| st.name == "extractor:lsp").unwrap();
    assert_eq!(status.fingerprint.as_deref(), Some(built_source("lsp-process").fingerprint.as_str()), "{status:?}");
    assert_eq!(status.runs_as, Some("process"));

    snapshot(&mut h, "app:shop", "r1", &[], &fixtures_dir().join("ts-shop"));
    let report = s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{report:#?}");

    for m in ["src/billing/index", "src/billing/ledger", "src/checkout/cart", "src/checkout/service"] {
        assert!(h.holds(&format!("mod:{m}"), Observed, "IS", "Module"), "{m}");
    }
    assert!(h.holds("class:src/billing/ledger#MemoryLedger", Observed, "IMPLEMENTS", "interface:src/billing/ledger#Ledger"));
    assert!(h.holds("class:src/checkout/service#Checkout", Observed, "IMPLEMENTS", "interface:src/checkout/service#PaymentService"));
    assert!(h.holds("mod:src/billing/ledger", Observed, "PROVIDES", "cap:src/billing/ledger#Ledger"));
    assert!(
        h.get("mod:src/billing/ledger", Observed, "PROVIDES", "cap:src/billing/ledger#audit").is_none(),
        "a declaration that is not exported is no capability"
    );
    assert!(
        h.holds("mod:src/checkout/service", Observed, "REQUIRES", "cap:src/billing/ledger#Ledger"),
        "an import through the barrel resolves to the declaring module"
    );
    assert!(
        h.holds("mod:src/checkout/service", Observed, "DEPENDS-ON", "mod:src/billing/ledger"),
        "rule/satisfaction derives the module dependency"
    );
    assert!(h.holds("mod:src/checkout/service", Observed, "DEPENDS-ON", "mod:src/checkout/cart"));
    assert!(h.get("mod:src/checkout/service", Observed, "DEPENDS-ON", "mod:src/billing/index").is_none());
}

#[test]
fn each_file_is_a_revision_of_its_module() {
    let mut h = harness();
    let mut s = sources("e2e-lsp-files");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:shop", "r1", &[], &fixtures_dir().join("ts-shop"));
    s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();

    let text = std::fs::read(fixtures_dir().join("ts-shop/src/billing/ledger.ts")).unwrap();
    let head = h.engine.stores().log.head_revision("mod:src/billing/ledger").expect("a revision of the module").revision;
    assert_eq!(head.rev, format!("f{}", &sha256_hex(&text)[..12]), "named by its content");
    assert_eq!(h.engine.stores().blobs.get(&head.content_hash), Some(text));
    assert_eq!(head.author.as_deref(), Some("extractor:lsp"));
    assert_eq!(head.inputs, Some(vec![RevPoint::new("app:shop", "r1")]), "it read the tree");

    let seq = h.engine.stores().log.head();
    snapshot(&mut h, "app:shop", "r2", &["r1"], &fixtures_dir().join("ts-shop"));
    s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    let revisions = h.engine.stores().log.since(seq).into_iter().filter(|(_, r)| matches!(r, LogRecord::Revision(r) if r.node.starts_with("mod:"))).count();
    assert_eq!(revisions, 0, "the same tree records no new file revisions");
}

#[test]
fn a_changed_tree_retracts_what_the_server_no_longer_finds() {
    let mut h = harness();
    let mut s = sources("e2e-lsp-change");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:shop", "r1", &[], &fixtures_dir().join("ts-shop"));
    s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    assert!(h.holds("mod:src/checkout/service", Observed, "DEPENDS-ON", "mod:src/checkout/cart"));

    let tree = taggart_testkit::taggart_runner::scratch("e2e-lsp-change").join("tree");
    let _ = std::fs::remove_dir_all(&tree);
    taggart_testkit::taggart_runner::pack::copy_dir(&fixtures_dir().join("ts-shop"), &tree).unwrap();
    let service = tree.join("src/checkout/service.ts");
    let text = std::fs::read_to_string(&service).unwrap();
    let text = text.replace("import { Cart } from \"./cart\";\n", "").replace("cart: Cart", "cart: { total(): number }");
    std::fs::write(&service, text).unwrap();
    snapshot(&mut h, "app:shop", "r2", &["r1"], &tree);

    let before = |h: &Harness, m: &str| h.engine.stores().log.head_revision(m).unwrap().revision;
    let (service, ledger) = (before(&h, "mod:src/checkout/service"), before(&h, "mod:src/billing/ledger"));
    let report = s.extract(&mut h.engine, "extractor:lsp", "app:shop", None).unwrap();
    assert!(report.retracted.iter().all(SubmitOutcome::is_committed) && !report.retracted.is_empty(), "{report:#?}");
    let changed = before(&h, "mod:src/checkout/service");
    assert_ne!(changed.rev, service.rev, "the edited file is a new revision");
    assert_eq!(changed.parents, [service.rev], "whose parent is the one before");
    assert_eq!(before(&h, "mod:src/billing/ledger"), ledger, "an unchanged file keeps its revision");
    assert!(h.get("mod:src/checkout/service", Observed, "REQUIRES", "cap:src/checkout/cart#Cart").is_none());
    assert!(h.get("mod:src/checkout/service", Observed, "DEPENDS-ON", "mod:src/checkout/cart").is_none(), "the derived dependency goes with it");
    assert!(h.holds("mod:src/checkout/service", Observed, "DEPENDS-ON", "mod:src/billing/ledger"));
}

#[test]
fn content_that_is_not_a_tree_is_a_health_warning() {
    let mut h = harness();
    let mut s = sources("e2e-lsp-text");
    s.sync(&mut h.engine);
    h.commit("mod:a", "mod:a IS Module");
    let e = s.extract(&mut h.engine, "extractor:lsp", "mod:a", None).unwrap_err();
    assert!(e.contains("not a source tree"), "{e}");
    assert!(h.engine.warnings().iter().any(|w| w.starts_with("health:") && w.contains("not a source tree")));
}
