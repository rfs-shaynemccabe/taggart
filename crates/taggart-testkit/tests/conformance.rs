//! Conformance suites: a law that fails its suite, or whose suite is
//! missing, is unresolved. That every root law passes its suite is
//! `tests/attest.rs`.

use std::sync::{Arc, OnceLock};

use taggart_host::Host;
use taggart_testkit::taggart_engine::{Engine, EngineError, MemorySource, SubmitOutcome};
use taggart_testkit::taggart_model::sha256_hex;
use taggart_testkit::taggart_ports::QueuePort;
use taggart_testkit::{kernel_text, package, Harness, KERNEL};

/// A host with no cache directory, so no recorded pass stands in for running
/// a suite.
fn host() -> Arc<Host> {
    static HOST: OnceLock<Arc<Host>> = OnceLock::new();
    HOST.get_or_init(|| Arc::new(Host::new().expect("creating the law host"))).clone()
}

fn suite(name: &str) -> &'static str {
    taggart_kernel::suites().iter().find(|(n, _)| *n == name).map(|(_, s)| *s).unwrap()
}

/// The kernel's laws and suites.
fn kernel_source() -> MemorySource {
    let source = MemorySource::default();
    source.insert(package("kernel-laws").bytes().unwrap());
    for (_, s) in taggart_kernel::suites() {
        source.insert(s.as_bytes().to_vec());
    }
    source
}

/// Boots the shipped kernel with one suite replaced, or its pin removed.
fn boot_with(name: &str, replacement: Option<&str>) -> Result<Engine, EngineError> {
    let original = format!("`sha256:{}`", sha256_hex(suite(name).as_bytes()));
    let source = kernel_source();
    let text = match replacement {
        Some(r) => {
            source.insert(r.as_bytes().to_vec());
            kernel_text().replace(&original, &format!("`sha256:{}`", sha256_hex(r.as_bytes())))
        }
        None => kernel_text().replace(&format!("  HAS conformance: {original}\n"), ""),
    };
    Engine::bootstrap(host(), Box::new(source), KERNEL, &text)
}

#[test]
fn a_root_law_needs_a_suite() {
    let err = boot_with("law-lineage", None).err().expect("bootstrap fails");
    assert!(matches!(&err, EngineError::KernelLaw { law, reason } if law == "law/lineage" && reason.contains("no conformance suite")), "{err}");
}

#[test]
fn a_root_law_that_fails_its_suite_fails_bootstrap() {
    let wrong = suite("law-lineage").replacen("expect cap empirical", "expect pass", 1);
    let err = boot_with("law-lineage", Some(&wrong)).err().expect("bootstrap fails");
    let EngineError::KernelLaw { law, reason } = &err else { panic!("{err}") };
    assert_eq!(law, "law/lineage");
    assert!(reason.contains("case `an observation without lineage is capped to empirical`"), "{reason}");
    assert!(reason.contains("expected pass, got Cap"), "{reason}");
}

#[test]
fn a_suite_must_name_its_law() {
    let other = suite("law-lineage").replacen("suite law/lineage", "suite law/genesis", 1);
    let err = boot_with("law-lineage", Some(&other)).err().expect("bootstrap fails");
    assert!(err.to_string().contains("the suite is for law/genesis"), "{err}");
}

const GATE_PASSES: &str = "suite law/gate

case the gate lets writes through
  write agent:bob
    mod:a LIKELY IMPLEMENTS iface:x
  expect pass
";

fn gate(suite: &str) -> String {
    format!(
        "law/gate MUST IS Law
  HAS hook: admit
  HAS stratum: 3
  HAS matches: `writes using IMPLEMENTS`
  HAS implementation: `@rfsmart/taggart-test-laws@0.1.0#law/test-gate@sha256:{{{{test-laws}}}}`
  HAS conformance: `sha256:{}`
",
        sha256_hex(suite.as_bytes())
    )
}

#[test]
fn a_plugin_law_that_passes_its_suite_judges_writes() {
    let mut h = Harness::dialect();
    h.provide_test_laws();
    h.source.insert(GATE_PASSES.as_bytes().to_vec());
    h.install("dialect/gate", &gate(GATE_PASSES));
    assert_eq!(h.engine.law_resolved("law/gate"), Some(true), "{:#?}", h.engine.warnings());
}

/// The install that declares a law, refused by `law/install` for `why`.
fn refused_install(out: &[SubmitOutcome], why: &str) {
    assert!(out.iter().all(|o| !o.is_committed()), "{out:#?}");
    assert_eq!(out[0].law(), Some("law/install"));
    assert!(out[0].why().iter().any(|w| w.contains(why)), "{out:#?}");
}

#[test]
fn a_plugin_law_that_fails_its_suite_is_refused_at_install() {
    let mut h = Harness::dialect();
    h.provide_test_laws();
    let wrong = GATE_PASSES.replace("expect pass", "expect reject");
    h.source.insert(wrong.as_bytes().to_vec());
    let out = h.install("dialect/gate", &gate(&wrong));
    refused_install(&out, "fails its conformance suite");
    assert_eq!(h.engine.law_resolved("law/gate"), None);
    h.declare("IPayment MUST IS Interface");
    let report = h.observe("PaymentAdapter", "PaymentAdapter IS Class\nPaymentAdapter IMPLEMENTS IPayment");
    assert!(report.outcomes.iter().all(SubmitOutcome::is_committed), "nothing is gated: {report:#?}");
    assert!(h.engine.stores().queue.pending().is_empty(), "nothing waits on a refused law");
}

#[test]
fn a_plugin_law_whose_suite_is_missing_is_refused_at_install() {
    let mut h = Harness::dialect();
    h.provide_test_laws();
    let out = h.install("dialect/gate", &gate(GATE_PASSES));
    refused_install(&out, "is not available");
    assert_eq!(h.engine.law_resolved("law/gate"), None);
    assert!(h.engine.stores().queue.pending().is_empty(), "vendoring does not schedule a retry");
}

/// A runner that silently passes would make every suite meaningless: each
/// kind of expectation must fail when it is wrong.
#[test]
fn each_expectation_kind_fails_when_wrong() {
    let cases = [
        ("grammar-claim", "    mod:a NOT PROVIDES cap:y\n  expect canonical", "    mod:a NOT PROVIDES cap:y\n  expect claims 1\n  expect canonical"),
        ("grammar-rule", "  expect error", "  expect rule"),
        ("law-claim-key", "expect contexts branch:main kernel:dialect/a", "expect contexts kernel:dialect/a"),
        ("law-claim-key", "expect object attr", "expect object value 1"),
        ("law-rank", "  premise LIKELY\n  expect modality LIKELY", "  premise LIKELY\n  expect modality observed"),
        ("law-confidence", "expect confidence 0.72", "expect confidence 0.7"),
        ("law-confront", "expect outcome REFUTES", "expect outcome CONFIRMS"),
        ("law-confront", "expect outcome LIKELY SATISFIES", "expect outcome SATISFIES"),
        ("law-existence", "    Module MUST IS Type\n\ncase an attribute", "    Capability MUST IS Type\n\ncase an attribute"),
        ("law-valid-time", "expect from commit", "expect from 1"),
        ("law-belief", "expect sources agent:bob agent:eve", "expect sources agent:bob"),
        ("law-projection", "expect tags draft review", "expect tags draft"),
        ("law-chain", "expect reject `rule-depth`", "expect pass"),
        ("law-admits", "expect demote suggested", "expect pass"),
    ];
    for (name, from, to) in cases {
        let s = suite(name);
        assert!(s.contains(from), "{name}: {from}");
        let wrong = s.replacen(from, to, 1);
        let err = boot_with(name, Some(&wrong)).err().unwrap_or_else(|| panic!("{name}: `{to}` did not fail"));
        assert!(err.to_string().contains("fails its conformance suite"), "{name}: {err}");
    }
}
