//! Kernel hygiene (N10, N12): installs, overrides, shapes, closure, and law
//! upgrades.

use taggart_testkit::taggart_engine::SubmitOutcome;
use taggart_testkit::taggart_model::Modality::Empirical;
use taggart_testkit::Harness;

fn law(label: &str, export: &str, extra: &str) -> String {
    format!(
        "{label} MUST IS Law
  HAS hook: admit
  HAS stratum: 2
  HAS implementation: `@rfsmart/taggart-test-laws@0.1.0#{export}@sha256:{{{{test-laws}}}}`
{extra}"
    )
}

fn refused_by<'a>(out: &'a [SubmitOutcome], law: &str) -> &'a SubmitOutcome {
    let first = out.first().expect("something was proposed");
    assert_eq!(first.law(), Some(law), "{out:#?}");
    assert!(out.iter().all(|o| !o.is_committed()), "the rest of what the install says is refused too: {out:#?}");
    first
}

#[test]
fn the_shipped_bundle_is_closed() {
    let h = Harness::kernel();
    assert!(h.engine.closure_findings().is_empty(), "law/closure: {:#?}", h.engine.closure_findings());
}

#[test]
fn an_override_replaces_a_law_inside_its_scope() {
    let mut h = Harness::code();
    h.provide_test_laws();
    let out = h.install("dialect/lenient", &law("law/lenient", "law/test-pass", "  HAS overrides: law/admits @scope:mod:a\n"));
    assert!(out.iter().all(SubmitOutcome::is_committed), "{out:#?}");
    h.observe("mod:a", "mod:a IS Module");
    h.observe("mod:b", "mod:b IS Module");

    let inside = h.say_one("agent:eve", "mod:a LIKELY PROVIDES cap:z");
    assert!(!inside.claim().expect("committed").has_tag("suggested"), "law/admits does not judge inside mod:a");
    assert!(h.holds("mod:a", Empirical, "PROVIDES", "cap:z"));
    let outside = h.say_one("agent:eve", "mod:b LIKELY PROVIDES cap:z");
    assert!(outside.claim().expect("committed").has_tag("suggested"), "law/admits still judges mod:b");
}

#[test]
fn a_frozen_law_cannot_be_overridden() {
    let mut h = Harness::code();
    h.provide_test_laws();
    let out = h.install("dialect/rekey", &law("law/rekey", "law/test-pass", "  HAS overrides: law/claim-key @scope:store\n"));
    let o = refused_by(&out, "law/install");
    assert!(o.why()[0].contains("it is frozen"), "{o:?}");
    assert_eq!(h.engine.law_resolved("law/rekey"), None);
}

#[test]
fn a_plugin_cannot_add_a_hook() {
    let mut h = Harness::code();
    h.provide_test_laws();
    h.install("dialect/hooks", "rethink MUST IS Hook\n  HAS kind: verdict\n");
    let text = law("law/rethink", "law/test-pass", "").replace("HAS hook: admit", "HAS hook: rethink");
    let out = h.install("dialect/rethink", &text);
    let o = refused_by(&out, "law/install");
    assert!(o.why()[0].contains("which kernel@1 does not declare"), "{o:?}");
}

#[test]
fn only_the_store_owner_installs_laws() {
    let mut h = Harness::code();
    h.provide_test_laws();
    let text = taggart_testkit::stamp(&law("law/mine", "law/test-pass", ""));
    let out = h.engine.install("dialect/mine", "agent:bob", &text).unwrap();
    let o = refused_by(&out, "law/install");
    assert!(o.why()[0].contains("only who MUST OWNS store installs laws"), "{o:?}");
}

#[test]
fn an_installed_source_must_fit_its_shape() {
    let mut h = Harness::code();
    let out = h.install("dialect/bad", "extractor:bad MUST IS Extractor\n  HAS anchor: artifact\n");
    let o = refused_by(&out, "law/expects");
    assert!(o.why()[0].contains("implementation is not declared"), "{o:?}");
    assert!(o.why()[0].contains("Extractor MUST EXPECTS"), "{o:?}");
    assert!(h.engine.find_all("extractor:bad", "anchor", "artifact", true).is_empty());
}

#[test]
fn a_should_shape_demotes_the_declaration() {
    let mut h = Harness::code();
    let out = h.install("dialect/widgets", "Widget MUST IS Type\nWidget SHOULD EXPECTS `colour required`\nwidget:a MUST IS Widget\n");
    assert!(out.iter().all(SubmitOutcome::is_committed), "{out:#?}");
    assert!(out[2].claim().unwrap().has_tag("suggested"), "{out:#?}");
    assert!(h.engine.find("widget:a", "IS", "Widget").is_empty());
    assert_eq!(h.engine.find_all("widget:a", "IS", "Widget", true).len(), 1);
}

#[test]
fn a_new_law_applies_forward_and_a_sweep_marks_what_it_would_refuse() {
    let mut h = Harness::code();
    h.provide_test_laws();
    h.observe("mod:a", "mod:a IS Module");
    assert!(h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:x").is_committed());
    assert!(h.say_one("agent:eve", "mod:a LIKELY REQUIRES cap:y").is_committed());

    h.install("dialect/strict", &law("law/strict", "law/test-reject", "  HAS matches: `writes by agent:bob`\n"));
    assert!(h.holds("mod:a", Empirical, "REQUIRES", "cap:x"), "a new law does not reach back");
    assert!(!h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:z").is_committed(), "it judges new writes");

    let marked = h.engine.readmit("law/strict", false).unwrap();
    assert_eq!(marked.len(), 1, "only the writes the law matches: {marked:#?}");
    assert_eq!(marked[0].source, "agent:bob");
    assert!(!h.holds("mod:a", Empirical, "REQUIRES", "cap:x"), "a marked write is #suggested");
    assert!(h.engine.find_all("mod:a", "REQUIRES", "cap:x", true)[0].claim.has_tag("suggested"));
    assert!(h.holds("mod:a", Empirical, "REQUIRES", "cap:y"));
    assert!(h.engine.readmit("law/strict", false).unwrap().is_empty(), "a marked write is not marked again");

    let retracted = h.engine.readmit("law/strict", true).unwrap();
    assert!(retracted.len() == 1 && retracted[0].retracted, "{retracted:#?}");
    assert!(h.engine.find_all("mod:a", "REQUIRES", "cap:x", true).is_empty());
}
