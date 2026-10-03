//! `extractor:lsp-csharp` end to end: a tree with an SDK-style project, a
//! legacy project and a stray file, read by the real artifact (the pinned
//! csharp-ls on the host's .NET SDK). Each test skips, saying so, when
//! `dotnet` 10 or later is not on `PATH`.

use std::path::Path;
use std::process::Command;

use taggart_testkit::taggart_engine::SubmitOutcome;
use taggart_testkit::taggart_model::Modality::Observed;
use taggart_testkit::{fixtures_dir, sources, Harness};

/// Whether the host has a .NET SDK csharp-ls runs on.
fn dotnet() -> bool {
    let sdks = Command::new("dotnet").arg("--list-sdks").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let ok = sdks.lines().filter_map(|l| l.split('.').next()?.trim().parse::<u32>().ok()).any(|major| major >= 10);
    if !ok {
        eprintln!("skipped: extractor:lsp-csharp needs dotnet 10 or later on PATH");
    }
    ok
}

fn snapshot(h: &mut Harness, node: &str, rev: &str, dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    h.engine.record_revision(node, rev, &[], &tree).unwrap();
}

#[test]
fn without_the_sdk_extraction_is_a_health_warning_naming_it() {
    if Command::new("dotnet").arg("--list-sdks").output().is_ok_and(|o| o.status.success() && !o.stdout.is_empty()) {
        return;
    }
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-csharp-missing");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:cs", "r1", &fixtures_dir().join("cs-shop"));
    let e = s.extract(&mut h.engine, "extractor:lsp-csharp", "app:cs", None).unwrap_err();
    assert!(e.contains("`dotnet` (10 or later) must be on PATH"), "{e}");
    assert!(h.engine.warnings().iter().any(|w| w.starts_with("health:") && w.contains("dotnet")), "{:#?}", h.engine.warnings());
}

#[test]
fn a_csharp_tree_is_read_as_its_projects_and_a_catch_all() {
    if !dotnet() {
        return;
    }
    let mut h = Harness::dialect();
    let mut s = sources("e2e-lsp-csharp");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:cs", "r1", &fixtures_dir().join("cs-shop"));
    let report = s.extract(&mut h.engine, "extractor:lsp-csharp", "app:cs", None).unwrap();
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{report:#?}");

    let m = |p: &str| format!("mod:app:cs/{p}");
    let (ledger, cart, report_cs, invoice) = (m("src/Shop/Billing/Ledger.cs"), m("src/Shop/Checkout/Cart.cs"), m("tools/Report.cs"), m("legacy/Invoice.cs"));
    for module in [&ledger, &cart, &report_cs, &invoice] {
        assert!(h.holds(module, Observed, "IS", "Module"), "{module}");
    }
    assert!(h.get(&m("src/Shop/obj/Debug/Shop.AssemblyInfo.cs"), Observed, "IS", "Module").is_none(), "obj/ is never read");
    let interface = "interface:app:cs/src/Shop/Billing/Ledger.cs#ILedger";
    assert!(h.holds(interface, Observed, "IS", "Interface"));
    assert!(h.holds("class:app:cs/src/Shop/Checkout/Cart.cs#Cart", Observed, "IS", "Class"), "a record");
    assert!(h.holds("class:app:cs/src/Shop/Billing/Ledger.cs#MemoryLedger", Observed, "IMPLEMENTS", interface));
    assert!(h.holds("class:app:cs/legacy/Invoice.cs#Invoice", Observed, "IMPLEMENTS", interface), "a legacy project's file, in the catch-all");
    assert!(h.get("class:app:cs/src/Shop/Billing/Ledger.cs#AuditTrail", Observed, "IS", "Class").is_none(), "inside an inactive #if");
    assert!(h.holds(&cart, Observed, "DEPENDS-ON", &ledger));
    assert!(h.holds(&report_cs, Observed, "DEPENDS-ON", &ledger), "a stray file sees the SDK project's types");

    let project = |s: &str, r: &str, o: &str| h.get(s, Observed, r, o).unwrap().claim.context("project").map(str::to_string);
    assert_eq!(project(&cart, "IS", "Module").as_deref(), Some("src/Shop/Shop.csproj"));
    assert_eq!(project(&report_cs, "IS", "Module").as_deref(), Some("catch-all"));
}
