//! Confront detection, cell dispatch, and reads through the resolve hook.

use taggart_testkit::taggart_engine::Triple;
use taggart_testkit::taggart_model::Modality;
use taggart_testkit::{Harness, OWNER};

use Modality::Observed;

/// An extractor with no closed world; the harness never resolves its pin.
const OTHER: &str = "extractor:other MUST IS Extractor
  HAS implementation: `file://./extractors/other@sha256:3333333333333333333333333333333333333333333333333333333333333333`
  HAS anchor: artifact
  EMITS DEPENDS-ON";

fn triple(s: &str, r: &str, o: &str) -> Triple {
    Triple { subject: s.into(), relation: r.into(), object: o.into() }
}

/// The dialect, with the payment nodes the norms are about.
fn payments() -> Harness {
    let mut h = Harness::dialect();
    h.declare("PaymentAdapter MUST IS Class\nIPayment MUST IS Interface");
    h
}
#[test]
fn a_norm_is_satisfied_by_observation() {
    let mut h = payments();
    h.say(OWNER, "PaymentAdapter MUST IMPLEMENTS IPayment");
    let norm = h.id_of("PaymentAdapter MUST IMPLEMENTS IPayment");
    h.observe("PaymentAdapter", "PaymentAdapter IS Class\nPaymentAdapter IMPLEMENTS IPayment");
    let sat = h.engine.about_claim("PaymentAdapter", "SATISFIES", &norm);
    assert_eq!(sat.len(), 1, "{:#?}", h.engine.warnings());
    assert!(h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm).is_empty());
    let why = h.engine.why(&sat[0].id);
    assert!(why.explanation.iter().any(|w| w.contains("is observed")), "{why:#?}");
}

#[test]
fn absence_counts_only_on_the_current_revision() {
    let mut h = payments();
    h.say(OWNER, "PaymentAdapter MUST IMPLEMENTS IPayment");
    let norm = h.id_of("PaymentAdapter MUST IMPLEMENTS IPayment");
    h.observe("PaymentAdapter", "PaymentAdapter IS Class");
    assert!(h.engine.is_absent(&triple("PaymentAdapter", "IMPLEMENTS", "IPayment")));
    assert_eq!(h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm).len(), 1);

    // A new revision that has not been extracted yet: nothing is known.
    h.commit("PaymentAdapter", "PaymentAdapter IS Class\nPaymentAdapter IMPLEMENTS IPayment");
    assert!(!h.engine.is_absent(&triple("PaymentAdapter", "IMPLEMENTS", "IPayment")));
    assert!(h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm).is_empty());

    h.extract("extractor:lsp", "PaymentAdapter");
    assert_eq!(h.engine.about_claim("PaymentAdapter", "SATISFIES", &norm).len(), 1);
}

#[test]
fn only_closed_world_extractors_make_absences() {
    let mut h = payments();
    h.declare(OTHER);
    h.install("dialect/other", "IS MUST ASSERTED-BY extractor:other @modality:observed");
    h.say(OWNER, "PaymentAdapter MUST IMPLEMENTS IPayment");
    let norm = h.id_of("PaymentAdapter MUST IMPLEMENTS IPayment");
    h.commit("PaymentAdapter", "PaymentAdapter IS Class");
    h.extract("extractor:other", "PaymentAdapter");
    assert!(h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm).is_empty());
}

#[test]
fn permission_is_not_violated_by_disuse() {
    let mut h = payments();
    h.say(OWNER, "PaymentAdapter MAY IMPLEMENTS IPayment");
    let norm = h.id_of("PaymentAdapter MAY IMPLEMENTS IPayment");
    h.observe("PaymentAdapter", "PaymentAdapter IS Class");
    assert!(h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm).is_empty());
    assert!(h.engine.about_claim("PaymentAdapter", "SATISFIES", &norm).is_empty());
}

#[test]
fn a_closed_world_absence_refutes_a_guess_but_not_runtime_evidence() {
    let mut h = Harness::code();
    h.say(OWNER, "agent:tracer MUST IS Agent\n  HAS anchor: runtime");
    h.observe("mod:a", "mod:a IS Module");
    h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:y");
    h.say_one("agent:tracer", "mod:a LIKELY REQUIRES cap:z");
    let guess = h.id_of("mod:a LIKELY REQUIRES cap:y");
    let traced = h.id_of("mod:a LIKELY REQUIRES cap:z");
    h.observe("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:z");
    assert_eq!(h.engine.about_claim("mod:a", "REFUTES", &guess).len(), 1, "{:#?}", h.engine.warnings());
    assert!(h.engine.about_claim("mod:a", "REFUTES", &traced).is_empty(), "a static absence never refutes runtime evidence");
    assert!(h.engine.about_claim("mod:a", "CONFIRMS", &guess).is_empty());

    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:y");
    assert_eq!(h.engine.about_claim("mod:a", "CONFIRMS", &guess).len(), 1, "{:#?}", h.engine.warnings());
    assert!(h.engine.about_claim("mod:a", "REFUTES", &guess).is_empty(), "the refutation is withdrawn");
}

#[test]
fn opposed_norms_conflict() {
    let mut h = Harness::dialect();
    h.declare("mod:ui MUST IS Module\nmod:db MUST IS Module");
    h.say(OWNER, "mod:ui MUST DEPENDS-ON mod:db\nmod:ui MUST-NOT DEPENDS-ON mod:db");
    let must = h.id_of("mod:ui MUST DEPENDS-ON mod:db");
    let must_not = h.id_of("mod:ui MUST-NOT DEPENDS-ON mod:db");
    let (a, b) = if must < must_not { (&must, &must_not) } else { (&must_not, &must) };
    let conflicts = h.engine.find(&format!("$sha256:{}", a.as_str()), "CONFLICTS-WITH", &format!("$sha256:{}", b.as_str()));
    let reverse = h.engine.find(&format!("$sha256:{}", b.as_str()), "CONFLICTS-WITH", &format!("$sha256:{}", a.as_str()));
    assert_eq!(conflicts.len() + reverse.len(), 1, "{:#?}", h.engine.warnings());
}

#[test]
fn outcomes_are_withdrawn_with_their_norm() {
    let mut h = payments();
    h.say(OWNER, "PaymentAdapter MUST IMPLEMENTS IPayment");
    let norm = h.id_of("PaymentAdapter MUST IMPLEMENTS IPayment");
    h.observe("PaymentAdapter", "PaymentAdapter IS Class");
    let violation = h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm)[0].id.clone();

    let mut retract = taggart_testkit::claim("PaymentAdapter MUST IMPLEMENTS IPayment");
    retract.tags.clear();
    let out = h.engine.submit(taggart_testkit::taggart_model::Write::new(retract, OWNER).retraction());
    assert!(out.is_committed(), "{out:?}");
    assert!(!h.engine.is_live(&norm));
    assert!(!h.engine.is_live(&violation));
}

#[test]
fn reads_hide_suggestions_and_report_contest() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module");
    h.say_one("agent:eve", "mod:a LIKELY PROVIDES cap:z");
    assert!(h.engine.find("mod:a", "PROVIDES", "cap:z").is_empty());
    let shown = h.engine.find_all("mod:a", "PROVIDES", "cap:z", true);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].projection.tags.contains(&"suggested".to_string()));

    h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:x");
    h.say_one("agent:eve", "mod:a NOT LIKELY REQUIRES cap:x");
    let r = h.engine.find("mod:a", "REQUIRES", "cap:x");
    assert_eq!(r.len(), 1);
    assert!(r[0].projection.tags.contains(&"contested".to_string()), "{:#?}", r[0]);
    assert_eq!(r[0].belief.sources, vec!["agent:bob".to_string(), "agent:eve".to_string()]);
    assert!(h.get("mod:a", Observed, "IS", "Module").is_some());
}
