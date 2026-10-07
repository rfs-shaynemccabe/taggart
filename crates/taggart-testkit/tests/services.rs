//! dialect/services and dialect/services-ext, written from ARCHITECTURE.md and
//! kernel@1 alone.
//!
//! 1. Five services.
//! 2. A parent (`svc:storefront`) with two children (`svc:storefront-web`,
//!    `svc:storefront-api`); access rolls up from child to parent, and a child
//!    that reaches what its parent must not is flagged.
//! 3. A hard boundary: `svc:storefront MUST-NOT ACCESSES svc:ledger`.
//! 4. dialect/services-ext adds CONTAINS, CALLS, and READS-FROM, which reach 2
//!    and 3 only through rules.

use taggart_testkit::taggart_model::Modality;
use taggart_testkit::{fixture, Harness, OWNER};
use Modality::{Empirical, Must, MustNot, Observed};

const TRACER: &str = "agent:tracer";
const SERVICES: [&str; 5] = [
    "svc:storefront",
    "svc:storefront-web",
    "svc:storefront-api",
    "svc:catalog",
    "svc:ledger",
];

fn install(h: &mut Harness, label: &str, file: &str) {
    let outs = h.install(label, &fixture(file));
    assert!(outs.iter().all(|o| o.is_committed()), "{outs:#?}");
    assert!(
        outs.iter().all(|o| o.claim().is_some_and(|c| c.tags.is_empty())),
        "a kernel claim was demoted: {outs:#?}"
    );
    assert!(h.engine.warnings().is_empty(), "{:#?}", h.engine.warnings());
}

fn services() -> Harness {
    let mut h = Harness::genesis();
    install(&mut h, "dialect/services", "dialect-services.tg");
    let o = h.say_one(OWNER, &format!("{TRACER} MUST IS Agent"));
    assert!(o.is_committed(), "{o:?}");
    h
}

fn services_ext() -> Harness {
    let mut h = services();
    install(&mut h, "dialect/services-ext", "dialect-services-ext.tg");
    h
}

/// Records a new revision of `node` and runs `extractor` over it; every
/// emitted claim must be admitted as-is.
fn extract(h: &mut Harness, extractor: &str, node: &str, content: &str) {
    h.commit(node, content);
    let report = h.extract(extractor, node);
    assert!(
        report
            .outcomes
            .iter()
            .all(|o| o.is_committed() && o.claim().is_some_and(|c| c.tags.is_empty())),
        "{report:#?}"
    );
}

/// An agent's empirical report, admitted under its grant (not demoted).
fn agent_says(h: &mut Harness, text: &str) {
    let o = h.say_one(TRACER, text);
    assert!(o.is_committed() && o.claim().is_some_and(|c| c.tags.is_empty()), "{o:?}");
}

/// Live, visible verdicts that `subject` violates the ledger boundary, by class.
fn violations(h: &Harness, subject: &str) -> Vec<Modality> {
    let norm = h.id_of("svc:storefront MUST-NOT ACCESSES svc:ledger");
    let mut out: Vec<Modality> = h
        .engine
        .about_claim(subject, "VIOLATES", &norm)
        .into_iter()
        .filter(|r| r.belief.live && r.projection.visible)
        .map(|r| r.key.modality)
        .collect();
    out.sort_by_key(|m| format!("{m:?}"));
    out
}

fn sources(h: &Harness, s: &str, m: Modality, r: &str, o: &str) -> Vec<String> {
    h.get(s, m, r, o)
        .unwrap_or_else(|| panic!("{s} {m:?} {r} {o} does not hold"))
        .belief
        .sources
        .iter()
        .map(|x| x.to_string())
        .collect()
}

// ------------------------------------------------------------ 1. services

#[test]
fn dialect_declares_five_services_rules_and_the_boundary() {
    let h = services();
    for s in SERVICES {
        assert!(h.holds(s, Must, "IS", "Service"), "{s} is not a Service");
    }
    let rules = h.engine.rules();
    for r in ["rule/rollup-access", "rule/boundary-breach"] {
        assert!(rules.iter().any(|x| x == r), "{r} not active: {rules:?}");
    }
    assert!(h.holds("svc:storefront", MustNot, "ACCESSES", "svc:ledger"));
}

// ------------------------------------------------------------ 2. hierarchy

#[test]
fn child_access_rolls_up_to_parent_and_retracts_with_the_hierarchy() {
    let mut h = services();
    let manifest = "svc:storefront-api CHILD-OF svc:storefront\n\
                    svc:storefront-web CHILD-OF svc:storefront\n\
                    svc:storefront-api ACCESSES svc:catalog";
    extract(&mut h, "extractor:manifest", "manifest:storefront", manifest);

    assert_eq!(
        sources(&h, "svc:storefront", Observed, "ACCESSES", "svc:catalog"),
        ["rule/rollup-access"]
    );
    // storefront-web accesses nothing, so it contributes nothing.
    assert!(!h.holds("svc:storefront-web", Observed, "ACCESSES", "svc:catalog"));
    // catalog is not behind the boundary.
    assert!(violations(&h, "svc:storefront").is_empty());

    // The manifest stops listing storefront-api as a child: the rollup goes,
    // the child's own access stays.
    let manifest = "svc:storefront-web CHILD-OF svc:storefront\n\
                    svc:storefront-api ACCESSES svc:catalog";
    extract(&mut h, "extractor:manifest", "manifest:storefront", manifest);
    assert!(!h.holds("svc:storefront-api", Observed, "CHILD-OF", "svc:storefront"));
    assert!(!h.holds("svc:storefront", Observed, "ACCESSES", "svc:catalog"));
    assert!(h.holds("svc:storefront-api", Observed, "ACCESSES", "svc:catalog"));
}

#[test]
fn rollup_is_transitive_through_grandchildren() {
    let mut h = services();
    let o = h.say_one(OWNER, "svc:storefront-cache MUST IS Service");
    assert!(o.is_committed(), "{o:?}");
    let manifest = "svc:storefront-api CHILD-OF svc:storefront\n\
                    svc:storefront-cache CHILD-OF svc:storefront-api\n\
                    svc:storefront-cache ACCESSES svc:catalog";
    extract(&mut h, "extractor:manifest", "manifest:storefront", manifest);
    assert!(h.holds("svc:storefront-api", Observed, "ACCESSES", "svc:catalog"));
    assert!(h.holds("svc:storefront", Observed, "ACCESSES", "svc:catalog"));
}

#[test]
fn rollup_of_empirical_access_stays_empirical() {
    let mut h = services();
    extract(
        &mut h,
        "extractor:manifest",
        "manifest:storefront",
        "svc:storefront-web CHILD-OF svc:storefront",
    );
    agent_says(&mut h, "svc:storefront-web LIKELY ACCESSES svc:catalog");

    assert!(h.holds("svc:storefront", Empirical, "ACCESSES", "svc:catalog"));
    assert!(!h.holds("svc:storefront", Observed, "ACCESSES", "svc:catalog"));
}

// ------------------------------------------------------------ 3. boundary

#[test]
fn observed_access_across_the_boundary_is_an_observed_violation() {
    let mut h = services();
    extract(
        &mut h,
        "extractor:manifest",
        "manifest:storefront",
        "svc:storefront ACCESSES svc:ledger",
    );
    assert_eq!(violations(&h, "svc:storefront"), [Observed]);

    // The manifest drops the access: closed-world retraction takes the
    // verdict with it.
    extract(&mut h, "extractor:manifest", "manifest:storefront", "");
    assert!(!h.holds("svc:storefront", Observed, "ACCESSES", "svc:ledger"));
    assert!(violations(&h, "svc:storefront").is_empty());
}

#[test]
fn empirical_access_across_the_boundary_is_an_empirical_violation() {
    let mut h = services();
    agent_says(&mut h, "svc:storefront LIKELY ACCESSES svc:ledger");
    assert_eq!(violations(&h, "svc:storefront"), [Empirical]);
}

#[test]
fn no_violation_when_the_boundary_is_respected() {
    let mut h = services();
    let manifest = "svc:storefront ACCESSES svc:catalog\n\
                    svc:catalog ACCESSES svc:ledger\n\
                    svc:ledger ACCESSES svc:storefront";
    extract(&mut h, "extractor:manifest", "manifest:all", manifest);
    for s in SERVICES {
        assert!(violations(&h, s).is_empty(), "{s} violates");
        assert!(!h.holds(s, Observed, "CROSSES-BOUNDARY", "svc:ledger"));
    }
}

#[test]
fn unauthorized_writers_cannot_trip_or_redraw_the_boundary() {
    let mut h = services();

    // An agent cannot assert an observed access: a bare verb is rejected.
    let o = h.say_one(TRACER, "svc:storefront ACCESSES svc:ledger");
    assert_eq!(o.law(), Some("law/admits"), "{o:?}");
    assert!(h.get("svc:storefront", Empirical, "ACCESSES", "svc:ledger").is_none());
    assert!(violations(&h, "svc:storefront").is_empty());

    // An agent with no grant at all is demoted to a #suggested claim, which
    // is not a belief and meets no norm.
    let o = h.say_one("agent:stranger", "svc:storefront LIKELY ACCESSES svc:ledger");
    let c = o.claim().expect("demoted, not rejected");
    assert_eq!(c.tags, ["suggested"]);
    assert!(h.get("svc:storefront", Empirical, "ACCESSES", "svc:ledger").is_none());
    assert!(violations(&h, "svc:storefront").is_empty());

    // An extractor owns no scope, so its artifacts cannot declare boundaries.
    h.commit("manifest:rogue", "svc:catalog MUST-NOT ACCESSES svc:storefront");
    let report = h.extract("extractor:manifest", "manifest:rogue");
    assert_eq!(report.outcomes.len(), 1);
    assert_eq!(report.outcomes[0].law(), Some("law/normative-write"), "{report:#?}");
    assert!(!h.holds("svc:catalog", MustNot, "ACCESSES", "svc:storefront"));
}

// ------------------------------------------------------------ 2 + 3 together

#[test]
fn child_crossing_the_boundary_violates_at_the_parent_and_is_flagged_at_the_child() {
    let mut h = services();
    let manifest = "svc:storefront-api CHILD-OF svc:storefront\n\
                    svc:storefront-api ACCESSES svc:ledger";
    extract(&mut h, "extractor:manifest", "manifest:storefront", manifest);

    assert_eq!(violations(&h, "svc:storefront"), [Observed]);
    // The norm is about the parent, so the verdict is too; the child gets
    // the hierarchy rule's flag.
    assert!(violations(&h, "svc:storefront-api").is_empty());
    assert_eq!(
        sources(&h, "svc:storefront-api", Observed, "CROSSES-BOUNDARY", "svc:ledger"),
        ["rule/boundary-breach"]
    );

    // storefront-api is no longer a child: nothing to attribute or flag.
    extract(
        &mut h,
        "extractor:manifest",
        "manifest:storefront",
        "svc:storefront-api ACCESSES svc:ledger",
    );
    assert!(violations(&h, "svc:storefront").is_empty());
    assert!(!h.holds("svc:storefront-api", Observed, "CROSSES-BOUNDARY", "svc:ledger"));
    assert!(h.holds("svc:storefront-api", Observed, "ACCESSES", "svc:ledger"));
}

// ------------------------------------------------------------ 4. second kernel

#[test]
fn ext_installs_on_top_of_services() {
    let h = services_ext();
    let rules = h.engine.rules();
    for r in ["rule/contains-child", "rule/calls-access", "rule/reads-access"] {
        assert!(rules.iter().any(|x| x == r), "{r} not active: {rules:?}");
    }
}

#[test]
fn ext_relations_map_onto_hierarchy_and_access() {
    let mut h = services_ext();
    let topology = "svc:storefront CONTAINS svc:storefront-web\n\
                    svc:catalog CALLS svc:ledger\n\
                    svc:storefront-web READS-FROM svc:catalog";
    extract(&mut h, "extractor:topology", "topology:all", topology);

    assert_eq!(
        sources(&h, "svc:storefront-web", Observed, "CHILD-OF", "svc:storefront"),
        ["rule/contains-child"]
    );
    assert_eq!(
        sources(&h, "svc:catalog", Observed, "ACCESSES", "svc:ledger"),
        ["rule/calls-access"]
    );
    assert_eq!(
        sources(&h, "svc:storefront-web", Observed, "ACCESSES", "svc:catalog"),
        ["rule/reads-access"]
    );
    // ...and dialect/services' rollup applies to the derived hierarchy.
    assert!(h.holds("svc:storefront", Observed, "ACCESSES", "svc:catalog"));
    for s in SERVICES {
        assert!(violations(&h, s).is_empty(), "{s} violates");
    }
}

#[test]
fn ext_relations_alone_trigger_the_rollup_and_the_boundary() {
    let mut h = services_ext();
    let topology = "svc:storefront CONTAINS svc:storefront-api\n\
                    svc:storefront CONTAINS svc:storefront-web\n\
                    svc:storefront-api CALLS svc:catalog\n\
                    svc:storefront-web READS-FROM svc:ledger";
    extract(&mut h, "extractor:topology", "topology:storefront", topology);

    // CONTAINS -> CHILD-OF; CALLS / READS-FROM -> ACCESSES; rollup -> parent.
    assert!(h.holds("svc:storefront-api", Observed, "CHILD-OF", "svc:storefront"));
    assert!(h.holds("svc:storefront-web", Observed, "CHILD-OF", "svc:storefront"));
    assert!(h.holds("svc:storefront", Observed, "ACCESSES", "svc:catalog"));
    assert!(h.holds("svc:storefront", Observed, "ACCESSES", "svc:ledger"));
    assert_eq!(violations(&h, "svc:storefront"), [Observed]);
    assert!(h.holds("svc:storefront-web", Observed, "CROSSES-BOUNDARY", "svc:ledger"));

    // The topology stops listing storefront-web under storefront: the
    // boundary consequences go, the unrelated rollup through storefront-api
    // stays.
    let topology = "svc:storefront CONTAINS svc:storefront-api\n\
                    svc:storefront-api CALLS svc:catalog\n\
                    svc:storefront-web READS-FROM svc:ledger";
    extract(&mut h, "extractor:topology", "topology:storefront", topology);
    assert!(!h.holds("svc:storefront-web", Observed, "CHILD-OF", "svc:storefront"));
    assert!(!h.holds("svc:storefront", Observed, "ACCESSES", "svc:ledger"));
    assert!(violations(&h, "svc:storefront").is_empty());
    assert!(!h.holds("svc:storefront-web", Observed, "CROSSES-BOUNDARY", "svc:ledger"));
    assert!(h.holds("svc:storefront-web", Observed, "ACCESSES", "svc:ledger"));
    assert!(h.holds("svc:storefront", Observed, "ACCESSES", "svc:catalog"));
}

#[test]
fn ext_runtime_calls_give_an_empirical_violation_through_the_hierarchy() {
    let mut h = services_ext();
    extract(
        &mut h,
        "extractor:topology",
        "topology:storefront",
        "svc:storefront CONTAINS svc:storefront-api",
    );
    agent_says(&mut h, "svc:storefront-api LIKELY CALLS svc:ledger");

    assert!(h.holds("svc:storefront-api", Empirical, "ACCESSES", "svc:ledger"));
    assert_eq!(violations(&h, "svc:storefront"), [Empirical]);
    assert!(h.holds("svc:storefront-api", Empirical, "CROSSES-BOUNDARY", "svc:ledger"));
    assert!(!h.holds("svc:storefront-api", Observed, "CROSSES-BOUNDARY", "svc:ledger"));
}

#[test]
fn ext_no_violation_when_only_a_non_child_reaches_the_ledger() {
    let mut h = services_ext();
    let topology = "svc:storefront CONTAINS svc:storefront-api\n\
                    svc:storefront-api CALLS svc:catalog\n\
                    svc:catalog READS-FROM svc:ledger";
    extract(&mut h, "extractor:topology", "topology:all", topology);

    assert!(h.holds("svc:catalog", Observed, "ACCESSES", "svc:ledger"));
    assert!(!h.holds("svc:storefront", Observed, "ACCESSES", "svc:ledger"));
    for s in SERVICES {
        assert!(violations(&h, s).is_empty(), "{s} violates");
    }
}
