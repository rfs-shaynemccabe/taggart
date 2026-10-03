//! `extractor:lsp-rust` end to end: a two-crate Cargo workspace read by
//! the real artifact (the pinned rust-analyzer behind `taggart-lsp
//! --language rust`), over a `rust-project.json` the extractor writes, so
//! nothing runs cargo or reaches the network.

use std::path::Path;

use taggart_testkit::taggart_engine::SubmitOutcome;
use taggart_testkit::taggart_model::sha256_hex;
use taggart_testkit::taggart_model::Modality::Observed;
use taggart_testkit::{built_source, fixtures_dir, sources, Harness};

fn snapshot(h: &mut Harness, node: &str, rev: &str, dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    h.engine.record_revision(node, rev, &[], &tree).unwrap();
}

#[test]
fn a_cargo_workspace_is_read_through_rust_analyzer() {
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-rust");
    s.sync(&mut h.engine);
    let status = s.status().into_iter().find(|st| st.name == "extractor:lsp-rust").unwrap();
    assert_eq!(status.fingerprint.as_deref(), Some(built_source("lsp-rust-process").fingerprint.as_str()), "{status:?}");

    snapshot(&mut h, "app:rs", "r1", &fixtures_dir().join("rs-shop"));
    let report = s.extract(&mut h.engine, "extractor:lsp-rust", "app:rs", None).unwrap();
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{report:#?}");

    let m = |p: &str| format!("mod:app:rs/crates/{p}");
    let (lib, memory, main, cart) = (m("ledger/src/lib.rs"), m("ledger/src/memory.rs"), m("checkout/src/main.rs"), m("checkout/src/cart.rs"));
    for module in [&lib, &memory, &main, &cart] {
        assert!(h.holds(module, Observed, "IS", "Module"), "{module}");
    }
    assert!(h.holds("interface:app:rs/crates/ledger/src/lib.rs#Ledger", Observed, "IS", "Interface"), "a trait");
    assert!(h.holds("class:app:rs/crates/ledger/src/lib.rs#Entry", Observed, "IS", "Class"), "a struct");
    assert!(
        h.holds("class:app:rs/crates/ledger/src/memory.rs#MemoryLedger", Observed, "IMPLEMENTS", "interface:app:rs/crates/ledger/src/lib.rs#Ledger"),
        "an impl block, followed to its type"
    );
    assert!(h.get(&lib, Observed, "PROVIDES", "cap:app:rs/crates/ledger/src/lib.rs#audit").is_none(), "a private fn is no capability");
    assert!(h.holds(&main, Observed, "DEPENDS-ON", &memory), "across crates, through the path dependency");
    assert!(h.holds(&main, Observed, "DEPENDS-ON", &lib));
    assert!(h.holds(&main, Observed, "DEPENDS-ON", &cart), "within a crate");
    assert!(h.holds(&memory, Observed, "DEPENDS-ON", &lib));

    let text = std::fs::read(fixtures_dir().join("rs-shop/crates/ledger/src/memory.rs")).unwrap();
    let span = h
        .get("class:app:rs/crates/ledger/src/memory.rs#MemoryLedger", Observed, "IMPLEMENTS", "interface:app:rs/crates/ledger/src/lib.rs#Ledger")
        .unwrap()
        .claim
        .context("src")
        .map(str::to_string);
    assert_eq!(span, Some(format!("{memory}@f{}#L7-L7", &sha256_hex(&text)[..12])), "the impl block");
}
