//! kernel/cluster end to end: the plug-in kernel installed over dialect/code,
//! `extractor:lsp` and `extractor:cluster` (the real artifact, with its
//! bundled model) reading the same source tree, and cluster identities kept
//! across rebuilds by Jaccard continuity.

use std::path::Path;

use taggart_testkit::taggart_engine::{Row, SubmitOutcome};
use taggart_testkit::taggart_model::Modality::{Empirical, Must, Observed};
use taggart_testkit::taggart_ports::FactPort;
use taggart_testkit::taggart_runner::Sources;
use taggart_testkit::{built_source, fixtures_dir, sources, Harness};

/// dialect/code and kernel/cluster, with `extractor:lsp` re-pinned to the
/// built artifact.
fn harness() -> Harness {
    let mut h = Harness::dialect();
    h.install_kernel("kernel/cluster");
    let repin = format!("extractor:lsp MUST HAS implementation: `{}`", built_source("lsp-process").specifier());
    let refused: Vec<SubmitOutcome> = h.install("dialect/lsp", &repin).into_iter().filter(|o| !o.is_committed()).collect();
    assert!(refused.is_empty(), "{refused:#?}");
    h
}

fn snapshot(h: &mut Harness, node: &str, rev: &str, parents: &[&str], dir: &Path) {
    let tree = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    h.engine.record_revision(node, rev, parents, &tree).unwrap();
}

/// Runs both extractors over the node's head revision.
fn extract(h: &mut Harness, s: &mut Sources, node: &str) {
    for extractor in ["extractor:lsp", "extractor:cluster"] {
        let report = s.extract(&mut h.engine, extractor, node, None).unwrap();
        let refused: Vec<&SubmitOutcome> = report.outcomes.iter().filter(|o| !o.is_committed()).collect();
        assert!(report.refused.is_none() && refused.is_empty(), "{extractor}: {report:#?}");
    }
}

/// One variable of each row of a pattern.
fn column(h: &Harness, pattern: &str, var: &str) -> Vec<String> {
    let rows: Vec<Row> = h.engine.query(pattern).unwrap();
    let mut out: Vec<String> = rows.iter().map(|r| r.bindings[var].clone()).collect();
    out.sort();
    out
}

/// Each live cluster and its members, sorted.
fn clusters(h: &Harness) -> Vec<(String, Vec<String>)> {
    column(h, "?k LIKELY IS Cluster", "k").into_iter().map(|k| (k.clone(), column(h, &format!("?m LIKELY IN {k}"), "m"))).collect()
}

#[test]
fn the_kernel_installs_with_its_law() {
    let h = harness();
    assert!(h.holds("kernel/cluster", Must, "IS", "Kernel"));
    let law = h.engine.laws().into_iter().find(|l| l.label == "law/cluster-writes").expect("law/cluster-writes");
    assert!(law.error.is_none() && law.fingerprint.is_some(), "{law:?}");
}

#[test]
fn two_domains_become_two_clusters() {
    let mut h = harness();
    let mut s = sources("e2e-cluster");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:shop", "r1", &[], &fixtures_dir().join("ts-domains"));
    extract(&mut h, &mut s, "app:shop");

    let found = clusters(&h);
    assert_eq!(found.len(), 2, "{found:?}");
    for (k, members) in &found {
        assert_eq!(members.len(), 3, "{found:?}");
        let domain = k.split('/').nth(1).unwrap();
        assert!(members.iter().all(|m| m.split('/').nth(1) == Some(domain)), "{found:?}");
        assert!(members.contains(&k.replacen("cluster:", "mod:", 1)), "a cluster is named by its medoid: {found:?}");
        assert_eq!(column(&h, &format!("{k} LIKELY HAS cohesion: ?c"), "c").len(), 1, "{k}");
    }
    assert!(h.holds("mod:src/billing/tax", Observed, "IS", "Module"), "extractor:lsp read the same tree");
    assert!(!column(&h, "?a LIKELY SIMILAR-TO ?b", "a").is_empty());
    assert!(h.get("mod:src/billing/tax", Observed, "IN", &found[0].0).is_none(), "cluster claims are never observed");
}

/// dialect/code and kernel/cluster, with modules `mod:a` to `mod:f`, for the
/// mock extractor: each revision's content is what `extractor:cluster`
/// finds in it.
fn mock() -> Harness {
    let mut h = Harness::dialect();
    h.install_kernel("kernel/cluster");
    h.declare(&["a", "b", "c", "d", "e", "f"].map(|m| format!("mod:{m} MUST IS Module")).join("\n"));
    h.declare("user:owner MUST IS Human");
    h
}

fn cluster_of(k: &str, members: &[&str]) -> String {
    let mut lines = vec![format!("cluster:{k} LIKELY IS Cluster")];
    lines.extend(members.iter().map(|m| format!("mod:{m} LIKELY IN cluster:{k}")));
    lines.join("\n")
}

#[test]
fn a_rebuilt_cluster_keeps_its_identity_by_jaccard() {
    let mut h = mock();
    h.commit("app:shop", &cluster_of("a", &["a", "b", "c"]));
    h.extract("extractor:cluster", "app:shop");
    let pinned = h.say_one(taggart_testkit::OWNER, "user:owner MUST PINS cluster:a");
    assert!(pinned.is_committed(), "{pinned:?}");

    // {a, b, c} and {a, b, d} share half their members.
    h.commit("app:shop", &cluster_of("b", &["a", "b", "d"]));
    h.extract("extractor:cluster", "app:shop");
    assert!(h.get("cluster:a", Empirical, "IS", "Cluster").is_none(), "the rebuild retracted cluster:a");
    let link = h.get("cluster:a", Empirical, "CONTINUES-AS", "cluster:b").expect("cluster:a continues as cluster:b");
    assert_eq!(link.belief.confidence, 500, "{link:?}");
    assert!(h.holds("user:owner", Empirical, "PINS", "cluster:b"), "the pin is carried over, as a lease");

    // {a, b, d} and {e, f} share nothing.
    h.commit("app:shop", &cluster_of("c", &["e", "f"]));
    h.extract("extractor:cluster", "app:shop");
    assert!(h.get("cluster:b", Empirical, "CONTINUES-AS", "cluster:c").is_none());
    assert!(h.engine.warnings().is_empty(), "{:#?}", h.engine.warnings());
}

#[test]
fn a_split_continues_as_the_closer_half() {
    let mut h = mock();
    h.commit("app:shop", &cluster_of("a", &["a", "b", "c", "d", "e"]));
    h.extract("extractor:cluster", "app:shop");
    assert!(h.say_one(taggart_testkit::OWNER, "user:owner MUST PINS cluster:a").is_committed());
    h.commit("app:shop", &[cluster_of("b", &["a", "b", "c"]), cluster_of("d", &["d", "e"])].join("\n"));
    h.extract("extractor:cluster", "app:shop");
    assert!(h.holds("cluster:a", Empirical, "CONTINUES-AS", "cluster:b"), "3/5 of the members stayed together");
    assert!(h.get("cluster:a", Empirical, "CONTINUES-AS", "cluster:d").is_none(), "2/5 is below the threshold");
}

#[test]
fn an_unheld_cluster_dissolves_with_its_link() {
    let mut h = mock();
    h.commit("app:shop", &cluster_of("a", &["a", "b", "c"]));
    h.extract("extractor:cluster", "app:shop");
    h.commit("app:shop", &cluster_of("b", &["a", "b", "c"]));
    h.extract("extractor:cluster", "app:shop");
    assert!(h.get("cluster:a", Empirical, "CONTINUES-AS", "cluster:b").is_none(), "nothing holds cluster:a");
    let facts = &h.engine.stores().facts;
    let links: Vec<_> = facts.with_relation("CONTINUES-AS").into_iter().filter_map(|id| facts.claim(&id)).collect();
    assert!(links.iter().any(|s| s.key.subject == "cluster:a" && s.claim.object_id() == "cluster:b"), "the log keeps the link");
    assert!(h.engine.warnings().is_empty(), "{:#?}", h.engine.warnings());
}

#[test]
fn a_real_rebuild_links_every_cluster_it_renames() {
    let mut h = harness();
    let mut s = sources("e2e-cluster-rebuild");
    s.sync(&mut h.engine);
    snapshot(&mut h, "app:shop", "r1", &[], &fixtures_dir().join("ts-domains"));
    extract(&mut h, &mut s, "app:shop");
    let before = clusters(&h);
    h.declare("user:owner MUST IS Human");
    for (k, _) in &before {
        assert!(h.say_one(taggart_testkit::OWNER, &format!("user:owner MUST PINS {k}")).is_committed());
    }

    let tree = taggart_testkit::taggart_runner::scratch("e2e-cluster-rebuild").join("tree");
    let _ = std::fs::remove_dir_all(&tree);
    taggart_testkit::taggart_runner::pack::copy_dir(&fixtures_dir().join("ts-domains"), &tree).unwrap();
    std::fs::write(
        tree.join("src/billing/refunds.ts"),
        "import { Invoice } from \"./invoice\";\n\nexport function refund(invoice: Invoice, region: string): number {\n  return -invoice.total(region);\n}\n",
    )
    .unwrap();
    snapshot(&mut h, "app:shop", "r2", &["r1"], &tree);
    extract(&mut h, &mut s, "app:shop");
    let after = clusters(&h);
    assert_eq!(after.len(), 2, "{after:?}");
    for (k, _) in before.iter().filter(|(k, _)| !after.iter().any(|(a, _)| a == k)) {
        let next = column(&h, &format!("{k} LIKELY CONTINUES-AS ?n"), "n");
        assert_eq!(next.len(), 1, "{k} was rebuilt as {after:?}, with no continuity");
        assert!(after.iter().any(|(a, _)| *a == next[0]));
    }
}
