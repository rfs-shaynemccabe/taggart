//! The first milestone's acceptance scenarios, end to end: the fixture kernel
//! bootstrapped from text, the dialect installed through `grammar/claim`,
//! mock artifacts read by a mock extractor, and every judgment made by wasm laws.

use taggart_testkit::taggart_engine::SubmitOutcome;
use taggart_testkit::taggart_model::Modality;
use taggart_testkit::taggart_ports::{LogPort, LogRecord, ProjectionPort, QueuePort};
use taggart_testkit::{Harness, OWNER};

use Modality::{Empirical, Observed};

/// An extractor dialect/code grants nothing; the harness never resolves its pin.
const OTHER: &str = "extractor:other MUST IS Extractor
  HAS implementation: `file://./extractors/other@sha256:3333333333333333333333333333333333333333333333333333333333333333`
  HAS anchor: artifact
  EMITS DEPENDS-ON";

/// Modules a and b, where a requires what b provides.
fn two_modules(h: &mut Harness) {
    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x");
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
}

/// 1. Genesis, grants, extractor claims, and an observed conclusion.
#[test]
fn scenario_1_observed_dependency() {
    let mut h = Harness::code();
    two_modules(&mut h);

    let dep = h.get("mod:a", Observed, "DEPENDS-ON", "mod:b").expect("mod:a DEPENDS-ON mod:b");
    assert_eq!(dep.belief.sources, vec!["rule/satisfaction".to_string()]);
    assert!(dep.belief.live);

    let why = h.engine.why(&dep.id);
    let requires = h.id_of("mod:a REQUIRES cap:x");
    let provides = h.id_of("mod:b PROVIDES cap:x");
    assert!(
        why.supports.iter().any(|s| s.via == "rule/satisfaction" && s.because == vec![requires.clone(), provides.clone()]),
        "{why:#?}"
    );
    assert!(why.verdicts.iter().any(|(law, _)| law == "law/admits"));

    // Everything is in the log: genesis first, then proposals and commits.
    let log = h.engine.stores().log.since(0);
    let genesis = log.iter().position(|(_, r)| matches!(r, LogRecord::Genesis { .. })).unwrap();
    let first_dialect = log
        .iter()
        .position(|(_, r)| matches!(r, LogRecord::Proposal { write, .. } if write.source == OWNER))
        .unwrap();
    assert!(genesis < first_dialect);
}

/// 2. A new revision no longer provides the capability: the dependency goes.
#[test]
fn scenario_2_retraction_cascades() {
    let mut h = Harness::code();
    two_modules(&mut h);
    let provides = h.id_of("mod:b PROVIDES cap:x");
    let dep = h.id_of("mod:a DEPENDS-ON mod:b");

    let report = h.observe("mod:b", "mod:b IS Module");
    assert_eq!(report.retracted.len(), 1);
    assert!(report.retracted[0].is_committed());

    assert!(!h.engine.is_live(&provides));
    assert!(!h.engine.is_live(&dep));
    assert!(!h.holds("mod:a", Observed, "DEPENDS-ON", "mod:b"));
    // History is kept: both claims were live over a closed interval.
    let intervals = h.engine.stores().projection.intervals(&dep);
    assert_eq!(intervals.len(), 1);
    assert!(intervals[0].1.is_some());
    // The requirement itself is untouched.
    assert!(h.holds("mod:a", Observed, "REQUIRES", "cap:x"));
}

/// 3. An agent's hypothesis: an empirical dependency and a hidden-dependency
///    finding, retracted once the extractor observes the requirement.
#[test]
fn scenario_3_hypothesis_then_observation() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module");
    h.observe("mod:c", "mod:c IS Module\nmod:c PROVIDES cap:y");

    let bob = h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:y");
    assert!(bob.is_committed(), "{bob:?}");
    assert!(h.holds("mod:a", Empirical, "DEPENDS-ON", "mod:c"));
    assert!(!h.holds("mod:a", Observed, "DEPENDS-ON", "mod:c"));
    let finding = "Finding(rule/hidden-dependency:mod:a,cap:y)";
    let f = h.get(finding, Empirical, "IS", "HiddenDependency").expect("hidden-dependency finding");

    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:y");
    assert!(!h.engine.is_live(&f.id), "the finding is retracted");
    assert!(h.holds("mod:a", Observed, "DEPENDS-ON", "mod:c"));
    let likely = h.id_of("mod:a LIKELY REQUIRES cap:y");
    assert_eq!(h.engine.about_claim("mod:a", "CONFIRMS", &likely).len(), 1);
}

/// 4. A norm and an observed absence: a violation.
#[test]
fn scenario_4_violation_by_absence() {
    let mut h = Harness::dialect();
    h.declare("PaymentAdapter MUST IS Class\nIPayment MUST IS Interface");
    let norm = h.say_one(OWNER, "PaymentAdapter MUST IMPLEMENTS IPayment");
    let norm = norm.id().cloned().expect("the norm is committed");
    h.observe("PaymentAdapter", "PaymentAdapter IS Class");

    let violations = h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm);
    assert_eq!(violations.len(), 1, "{:#?}", h.engine.warnings());
    let v = &violations[0];
    assert_eq!(v.key.modality, Observed);
    let why = h.engine.why(&v.id);
    assert!(why.supports.iter().any(|s| s.via == "law/confront" && s.because == vec![norm.clone()]));
    assert!(why.explanation.iter().any(|w| w.contains("was not observed on the current revision")), "{why:#?}");
}

/// 5. No grant: an agent's hedged claim is demoted to a suggestion and its
///    bare claim is rejected; a deterministic extractor is rejected outright.
#[test]
fn scenario_5_ungranted_writes() {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module");

    let bare = h.say_one("agent:eve", "mod:a PROVIDES cap:z");
    assert_eq!(bare.law(), Some("law/admits"), "{bare:?}");
    let eve = h.say_one("agent:eve", "mod:a LIKELY PROVIDES cap:z");
    let claim = eve.claim().expect("committed as a suggestion");
    assert!(claim.has_tag("suggested"));
    assert_eq!(claim.modality, Empirical);
    assert!(h.engine.find("mod:a", "PROVIDES", "cap:z").is_empty());
    assert_eq!(h.engine.find_all("mod:a", "PROVIDES", "cap:z", true).len(), 1);

    h.commit("mod:q", "mod:q IS Module");
    h.declare(OTHER);
    let report = h.extract("extractor:other", "mod:q");
    match &report.outcomes[0] {
        SubmitOutcome::Rejected { law, why, .. } => {
            assert_eq!(law, "law/admits");
            assert!(why[0].contains("no grant"), "{why:?}");
        }
        other => panic!("expected a rejection, got {other:?}"),
    }
    assert!(!h.holds("mod:q", Observed, "IS", "Module"));
}

const GATE: &str = "law/gate MUST IS Law
  HAS hook: admit
  HAS stratum: 3
  HAS matches: `writes using IMPLEMENTS`
  HAS implementation: `@rfsmart/taggart-test-laws@0.1.0#law/test-gate@sha256:{{test-laws}}`
";

/// 6. A law whose artifact goes missing after its install blocks the writes
///    it would judge, and only those; restoring it releases them in intake
///    order.
#[test]
fn scenario_6_blocked_until_released() {
    let mut h = Harness::dialect();
    let artifact = h.provide_test_laws();
    h.install("dialect/gate", GATE);
    h.declare("IPayment MUST IS Interface");
    assert_eq!(h.engine.law_resolved("law/gate"), Some(true));
    h.source.remove(&artifact);
    h.engine.evict_artifact(&artifact).expect("evicting the artifact");
    assert_eq!(h.engine.law_resolved("law/gate"), Some(false));

    let report = h.observe("PaymentAdapter", "PaymentAdapter IS Class\nPaymentAdapter IMPLEMENTS IPayment");
    assert!(report.outcomes[0].is_committed(), "IS is not gated");
    assert!(matches!(&report.outcomes[1], SubmitOutcome::Blocked { law, .. } if law == "law/gate"));
    let again = h.say_one("agent:bob", "PaymentAdapter LIKELY IMPLEMENTS IPayment");
    assert!(matches!(again, SubmitOutcome::Blocked { .. }), "{again:?}");
    assert_eq!(h.engine.blocked().len(), 2);
    assert!(!h.holds("PaymentAdapter", Observed, "IMPLEMENTS", "IPayment"));

    // Still missing: the retry backs off.
    assert!(h.engine.run_jobs().is_empty());
    assert_eq!(h.engine.stores().queue.pending().len(), 1);

    h.provide_test_laws();
    assert!(h.engine.run_jobs().is_empty(), "not before the backoff");
    h.engine.advance_clock(10);
    let released = h.engine.run_jobs();
    assert_eq!(released.len(), 2);
    assert!(released.iter().all(|o| o.is_committed()), "{released:#?}");
    assert!(released[0].proposal() < released[1].proposal(), "intake order");
    assert!(h.holds("PaymentAdapter", Observed, "IMPLEMENTS", "IPayment"));
    assert!(h.engine.blocked().is_empty());
    assert_eq!(h.engine.law_resolved("law/gate"), Some(true));

    let log = h.engine.stores().log.since(0);
    assert!(log.iter().any(|(_, r)| matches!(r, LogRecord::Release { law, .. } if law == "law/gate")));
    assert!(log.iter().any(|(_, r)| matches!(r, LogRecord::Blocked { law, .. } if law == "law/gate")));
}

/// A law recorded against another `taggart:law` version cannot be vendored,
/// even with its artifact present: `law/install` refuses it, and what the
/// install says about it.
#[test]
fn a_law_built_for_another_abi_is_refused_at_install() {
    let mut h = Harness::dialect();
    h.provide_test_laws();
    let out = h.install("dialect/gate", &format!("{GATE}  HAS abi: `taggart:law@0.1.0`\n"));
    assert!(out.iter().all(|o| !o.is_committed()), "{out:#?}");
    assert_eq!(out[0].law(), Some("law/install"));
    assert!(out[0].why()[0].contains("was built against taggart:law@0.1.0"), "{out:#?}");
    assert_eq!(h.engine.law_resolved("law/gate"), None);
}

const SPIN: &str = "law/spin MUST IS Law
  HAS hook: admit
  HAS stratum: 3
  HAS fuel: 2000000
  HAS matches: `writes by agent:eve`
  HAS implementation: `@rfsmart/taggart-test-laws@0.1.0#law/test-spin@sha256:{{test-laws}}`
";

/// 7. A law that never halts runs out of fuel and rejects the write it was
///    judging; nothing else is affected.
#[test]
fn scenario_7_out_of_fuel() {
    let mut h = Harness::code();
    h.provide_test_laws();
    h.install("dialect/spin", SPIN);
    assert_eq!(h.engine.law_resolved("law/spin"), Some(true));
    h.observe("mod:a", "mod:a IS Module");

    let eve = h.say_one("agent:eve", "mod:a LIKELY REQUIRES cap:x");
    match &eve {
        SubmitOutcome::Rejected { law, why, .. } => {
            assert_eq!(law, "law/spin");
            assert!(why[0].contains("fuel"), "{why:?}");
        }
        other => panic!("expected an out-of-fuel rejection, got {other:?}"),
    }
    let bob = h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:x");
    assert!(bob.is_committed(), "{bob:?}");
    assert!(h.holds("mod:a", Empirical, "REQUIRES", "cap:x"));
    assert!(h.holds("mod:a", Observed, "IS", "Module"));
}
