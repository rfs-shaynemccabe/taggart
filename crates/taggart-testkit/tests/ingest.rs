//! A repository's commits read in segments through the store, with
//! dialect/ingest and the real artifacts, as the hub's ingest path runs
//! them: the cut, an empty revision for each segment the cut no longer has,
//! every first pass, then every second pass. After a commit that moves a
//! file from one program to another, renames an export and deletes a
//! program, what the store holds is what one pass over that commit reports.

use std::collections::BTreeSet;
use std::path::Path;

use taggart_lsp_extractor::segment;
use taggart_testkit::taggart_runner::Sources;
use taggart_testkit::taggart_engine::{RunReport, SubmitOutcome};
use taggart_testkit::taggart_ports::LogPort;
use taggart_testkit::{fixture, fixtures_dir, sources, Harness};

const REPO: &str = "repo:shop";

fn copy(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
            copy(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn write(dir: &Path, path: &str, text: &str) {
    let p = dir.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// Two programs, `shop/` and `domains/`, and a third, `extra/`.
fn commit_a(dir: &Path) {
    for (name, fixture) in [("shop", "ts-shop"), ("domains", "ts-domains")] {
        std::fs::create_dir_all(dir.join(name)).unwrap();
        copy(&fixtures_dir().join(fixture), &dir.join(name));
    }
    write(dir, "extra/tsconfig.json", r#"{ "include": ["src"] }"#);
    write(dir, "extra/src/x.ts", "export const x = 1;\n");
}

/// The cart moves to `domains/`, `auditCount` becomes `auditTotal`, and
/// `extra/` is gone.
fn commit_b(dir: &Path) {
    let cart = dir.join("shop/src/checkout/cart.ts");
    std::fs::rename(&cart, dir.join("domains/src/cart.ts")).unwrap();
    let service = dir.join("shop/src/checkout/service.ts");
    let text = std::fs::read_to_string(&service).unwrap().replace("\"./cart\"", "\"../../../domains/src/cart\"");
    std::fs::write(&service, text).unwrap();
    let ledger = dir.join("shop/src/billing/ledger.ts");
    let text = std::fs::read_to_string(&ledger).unwrap().replace("auditCount", "auditTotal");
    std::fs::write(&ledger, text).unwrap();
    std::fs::remove_dir_all(dir.join("extra")).unwrap();
}

fn record(h: &mut Harness, rev: &str, dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    let head = h.engine.stores().log.head_revision(REPO).map(|r| r.revision.rev);
    let parents: Vec<&str> = head.iter().map(String::as_str).collect();
    h.engine.record_revision(REPO, rev, &parents, &tree).unwrap();
}

fn committed(report: Result<RunReport, String>, what: &str) {
    let report = report.unwrap_or_else(|e| panic!("{what}: {e}"));
    let refused: Vec<&SubmitOutcome> = report.outcomes.iter().chain(&report.retracted).filter(|o| !o.is_committed()).collect();
    assert!(report.refused.is_none() && refused.is_empty(), "{what}: {report:#?}");
}

fn segments(h: &Harness) -> BTreeSet<String> {
    h.engine.query("?s IS Segment").unwrap().into_iter().map(|r| r.bindings["s"].clone()).collect()
}

/// The pass that reads a segment's node, by the language its name holds.
fn pass(node: &str) -> String {
    segment::extractor(node, REPO).unwrap()
}

/// Reads the head of [`REPO`] in segments, as the hub does.
fn ingest(h: &mut Harness, s: &mut Sources) {
    let before = segments(h);
    committed(s.extract(&mut h.engine, "extractor:segment", REPO, None), "the cut");
    let now = segments(h);
    assert!(!now.is_empty());
    for gone in before.difference(&now) {
        let (rev, content) = segment::tombstone(gone, REPO).unwrap();
        let head = h.engine.stores().log.head_revision(gone).map(|r| r.revision.rev);
        let parents: Vec<&str> = head.iter().map(String::as_str).collect();
        h.engine.record_revision(gone, &rev, &parents, &content).unwrap();
    }
    let all: BTreeSet<&String> = before.iter().chain(&now).collect();
    for prefix in ["seg:", "link:"] {
        for node in all.iter().filter(|n| n.starts_with(prefix)) {
            committed(s.extract(&mut h.engine, &pass(node), node, None), node);
        }
    }
}

/// The claims about the repository's nodes the store holds.
fn live(h: &Harness) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for relation in ["IS", "REQUIRES", "PROVIDES", "IMPLEMENTS", "LINKS-TO"] {
        for row in h.engine.query(&format!("?s {relation} ?o")).unwrap() {
            let (s, o) = (&row.bindings["s"], &row.bindings["o"]);
            if (s.contains(&format!(":{REPO}/")) || s.starts_with("pkg:")) && o != "Segment" {
                out.insert(format!("{s} {relation} {o}"));
            }
        }
    }
    out
}

#[test]
fn a_repository_read_in_segments_holds_what_one_pass_over_its_head_reports() {
    let dir = tempfile::tempdir().unwrap();
    commit_a(dir.path());

    let mut h = Harness::dialect();
    let refused: Vec<SubmitOutcome> = h.install("dialect/ingest", &fixture("dialect-ingest.tg")).into_iter().filter(|o| !o.is_committed()).collect();
    assert!(refused.is_empty(), "dialect/ingest: {refused:#?}");
    let mut s = sources("e2e-ingest");
    s.sync(&mut h.engine);

    record(&mut h, "a", dir.path());
    ingest(&mut h, &mut s);
    let first = segments(&h);
    assert!(first.iter().any(|n| n.starts_with("seg:repo:shop/ts/extra")), "{first:#?}");
    assert!(first.iter().any(|n| n.starts_with("seg:repo:shop/json/")), "{first:#?}");
    let holds = |h: &Harness, claim: &str| live(h).contains(claim);
    assert!(holds(&h, "mod:repo:shop/shop/src/checkout/service.ts REQUIRES cap:repo:shop/shop/src/billing/ledger.ts#Ledger"));
    assert!(holds(&h, "class:repo:shop/shop/src/checkout/service.ts#Checkout IMPLEMENTS interface:repo:shop/shop/src/checkout/service.ts#PaymentService"));

    commit_b(dir.path());
    record(&mut h, "b", dir.path());
    ingest(&mut h, &mut s);
    assert!(!segments(&h).iter().any(|n| n.contains("/extra")), "the deleted program's segments are gone");

    let mut single = Harness::dialect();
    let mut one = sources("e2e-ingest-single");
    one.sync(&mut single.engine);
    record(&mut single, "b", dir.path());
    committed(one.extract(&mut single.engine, "extractor:lsp", REPO, None), "extractor:lsp");
    committed(one.extract(&mut single.engine, "extractor:lsp-json", REPO, None), "extractor:lsp-json");

    let (got, want) = (live(&h), live(&single));
    let missing: Vec<&String> = want.difference(&got).collect();
    let extra: Vec<&String> = got.difference(&want).collect();
    assert!(missing.is_empty() && extra.is_empty(), "missing {missing:#?}\nextra {extra:#?}");
    assert!(holds(&h, "mod:repo:shop/domains/src/cart.ts IS Module"));
    assert!(!holds(&h, "mod:repo:shop/shop/src/checkout/cart.ts IS Module"), "the moved file's old node is retracted");
    assert!(!holds(&h, "cap:repo:shop/shop/src/billing/ledger.ts#auditCount IS Capability"), "the renamed export's old capability is retracted");
    assert!(holds(&h, "cap:repo:shop/shop/src/billing/ledger.ts#auditTotal IS Capability"));
}
