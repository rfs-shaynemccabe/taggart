//! Laws through the runner: pins resolved from a `file://` registry into the
//! fingerprint cache, the law root, and law dependencies.

use std::path::Path;

use taggart_testkit::taggart_engine::root::verify;
use taggart_testkit::taggart_engine::{Engine, EngineError, LeafDiff, Root, SubmitOutcome};
use taggart_testkit::taggart_ports::{Backend, LogPort, LogRecord};
use taggart_testkit::taggart_runner::manifest::{Entry, Manifest};
use taggart_testkit::taggart_runner::{registry, scratch, LawResolver, Registry, ResolveError};
use taggart_testkit::{genesis_write, host, kernel_text, law_resolver, package, stamp, Harness, KERNEL};

const GATE: &str = "law/gate MUST IS Law
  HAS hook: admit
  HAS stratum: 3
  HAS matches: `writes using IMPLEMENTS`
  HAS implementation: `@rfsmart/taggart-test-laws@0.1.0#law/test-gate@sha256:{{test-laws}}`
";

// ------------------------------------------------------------ resolution

#[test]
fn the_root_kernel_boots_from_the_registry() {
    let r = law_resolver("laws-boot");
    let fp = package("kernel-laws").fingerprint.clone();
    assert!(!r.cache.law(&fp).exists());
    let vendored = r.vendor(&kernel_text());
    assert!(vendored.ok(), "{}", vendored.why());
    assert!(vendored.laws.iter().all(|(_, f)| *f == fp), "every root law is in kernel-laws");
    assert!(r.cache.law(&fp).is_file());

    let engine: Engine = Engine::bootstrap(host(), Box::new(r.source()), KERNEL, &kernel_text()).expect("bootstrap");
    assert!(engine.laws().iter().all(|l| l.error.is_none()), "{:#?}", engine.laws());

    let again = r.vendor(&kernel_text());
    assert!(again.ok() && again.laws.len() == vendored.laws.len(), "a vendored pin is served from the cache");
}

#[test]
fn an_unvendored_pin_blocks_its_writes_until_it_is_vendored() {
    let r = law_resolver("laws-block");
    let mut h = Harness::resolved(&r).with_dialect();
    let out = h.install("dialect/gate", GATE);
    assert!(out.iter().all(|o| !o.is_committed()), "an unvendored law is refused at install: {out:#?}");
    assert!(out[0].why().iter().any(|w| w.contains("is not available")), "{out:#?}");

    let vendored = r.vendor(&stamp(GATE));
    assert!(vendored.ok(), "{}", vendored.why());
    h.install("dialect/gate", GATE);
    assert_eq!(h.engine.law_resolved("law/gate"), Some(true));
    h.declare("IPayment MUST IS Interface\nPaymentAdapter MUST IS Class");

    let artifact = package("test-laws").fingerprint.clone();
    std::fs::remove_file(r.cache.law(&artifact)).unwrap();
    h.engine.evict_artifact(&artifact).unwrap();
    let blocked = h.say_one("agent:bob", "PaymentAdapter LIKELY IMPLEMENTS IPayment");
    assert!(matches!(blocked, SubmitOutcome::Blocked { .. }), "{blocked:?}");

    assert!(r.vendor(&stamp(GATE)).ok());
    h.engine.advance_clock(10);
    let released = h.engine.run_jobs();
    assert_eq!(released.len(), 1);
    assert!(released[0].is_committed(), "{released:#?}");
    let log = h.engine.stores().log.since(0);
    assert!(log.iter().any(|(_, r)| matches!(r, LogRecord::Release { law, .. } if law == "law/gate")));
}

/// A scratch registry with one test-laws@0.1.0 package, laid out by `edit`.
fn doctored(name: &str, edit: impl FnOnce(&Path, &mut Manifest)) -> LawResolver {
    let root = scratch(name);
    let dir = root.join("pkg");
    std::fs::create_dir_all(dir.join("suites")).unwrap();
    std::fs::copy(&package("test-laws").path, dir.join("test-laws.wasm")).unwrap();
    let mut manifest = Manifest::default();
    manifest.entries.insert("default".into(), Entry::Law { component: "test-laws.wasm".into() });
    edit(&dir, &mut manifest);
    manifest.write(&dir).unwrap();
    registry::publish(&root.join("registry"), "@rfsmart/taggart-test-laws", "0.1.0", &dir).unwrap();
    LawResolver::new(Registry::dir(&root.join("registry")), root.join("cache"))
}

#[test]
fn a_tampered_component_or_suite_is_refused() {
    let swapped = doctored("laws-swapped", |dir, _| {
        std::fs::copy(&package("kernel-laws").path, dir.join("test-laws.wasm")).unwrap();
    });
    let v = swapped.vendor(&stamp(GATE));
    let [(label, ResolveError::Mismatch { pinned, got })] = v.failed.as_slice() else { panic!("{v:?}") };
    assert_eq!(label, "law/gate");
    assert_eq!((pinned, got), (&package("test-laws").fingerprint, &package("kernel-laws").fingerprint));
    assert!(!swapped.cache.law(pinned).exists() && !swapped.cache.law(got).exists(), "nothing is cached");

    let suite = "suite law/gate\n\ncase passes\n  write agent:bob\n    mod:a LIKELY IMPLEMENTS iface:x\n  expect pass\n";
    let hex = taggart_testkit::taggart_model::sha256_hex(suite.as_bytes());
    let tampered = doctored("laws-suite", |dir, m| {
        std::fs::write(dir.join("suites/gate.suite"), suite.replace("expect pass", "expect reject")).unwrap();
        m.suites.insert(hex.clone(), "suites/gate.suite".into());
    });
    let text = format!("{GATE}  HAS conformance: `sha256:{hex}`\n");
    let v = tampered.vendor(&stamp(&text));
    let [(_, ResolveError::Manifest(why))] = v.failed.as_slice() else { panic!("{v:?}") };
    assert!(why.contains("suites/gate.suite") && why.contains(&hex), "{why}");
    assert!(!tampered.cache.blob(&hex).exists());

    let missing = doctored("laws-no-suite", |_, _| {});
    let v = missing.vendor(&stamp(&text));
    let [(_, ResolveError::Manifest(why))] = v.failed.as_slice() else { panic!("{v:?}") };
    assert!(why.contains("ships no suite"), "{why}");
}

// -------------------------------------------------------------- law root

fn laws_records<B: Backend>(engine: &Engine<B>) -> Vec<LogRecord> {
    engine.stores().log.since(0).into_iter().map(|(_, r)| r).filter(|r| matches!(r, LogRecord::Laws { .. })).collect()
}

#[test]
fn the_law_root_is_recorded_and_each_change_links_to_the_one_before() {
    let r = law_resolver("root-chain");
    let mut h = Harness::resolved(&r).with_dialect();
    let boot = h.engine.root();
    assert_eq!(h.engine.roots().len(), 1, "one root at bootstrap");
    assert!(boot.leaves.iter().all(|l| l.fingerprint == package("kernel-laws").fingerprint));
    let first = laws_records(&h.engine);
    let [LogRecord::Laws { root, prev: None, .. }] = first.as_slice() else { panic!("{first:?}") };
    assert_eq!(*root, boot.hash);

    assert!(r.vendor(&stamp(GATE)).ok());
    h.install("dialect/gate", GATE);
    let gated = h.engine.root();
    assert_eq!(boot.diff(&gated), vec![LeafDiff::Added { label: "law/gate".into() }]);

    let upgraded = GATE.replace("test-laws@0.1.0", "test-laws@1.1.0").replace("{{test-laws}}", "{{test-laws@1.1.0}}");
    assert!(r.vendor(&stamp(&upgraded)).ok());
    h.install("dialect/gate", &upgraded);
    let now = h.engine.root();
    let diff = gated.diff(&now);
    let [LeafDiff::Changed { label, field: "fingerprint", .. }] = diff.as_slice() else { panic!("{diff:?}") };
    assert_eq!(label, "law/gate");
    assert!(diff[0].to_string().starts_with("law/gate: fingerprint sha256:"), "{}", diff[0]);

    let records = laws_records(&h.engine);
    let chain: Vec<(String, Option<String>)> = records
        .iter()
        .map(|r| match r {
            LogRecord::Laws { root, prev, .. } => (root.clone(), prev.clone()),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(chain, vec![(boot.hash.clone(), None), (gated.hash.clone(), Some(boot.hash)), (now.hash.clone(), Some(gated.hash))]);

    let proof = now.proof("law/gate").unwrap();
    let leaf = now.leaf("law/gate").unwrap().clone();
    assert!(verify(&now.hash, &leaf, &proof));
    let mut forged = leaf;
    forged.fingerprint = package("test-laws").fingerprint.clone();
    assert!(!verify(&now.hash, &forged, &proof), "the old pin is not in the new root");

    let replayed = h.engine.replay().unwrap();
    assert!(replayed.mismatches(&h.engine).is_empty(), "{:?}", replayed.mismatches(&h.engine));
}

#[test]
fn genesis_must_cite_the_root_the_store_runs() {
    let r = law_resolver("root-genesis");
    assert!(r.vendor(&kernel_text()).ok());
    let mut h = Harness::boot(Box::new(r.source()));
    let root = h.engine.root().hash;

    let mut bare = genesis_write(&root);
    bare.claim.contexts.retain(|(k, _)| k != "kernel-root");
    let SubmitOutcome::Rejected { law, why, .. } = h.engine.submit(bare) else { panic!() };
    assert_eq!(law, "law/root");
    assert!(why[0].contains("cites no law root") && why[0].contains(&root), "{why:?}");

    let other = "0".repeat(64);
    let SubmitOutcome::Rejected { law, why, .. } = h.engine.submit(genesis_write(&other)) else { panic!() };
    assert_eq!(law, "law/root");
    assert!(why.iter().any(|w| w.contains("is not a law root this store has held")), "{why:?}");

    let ok = h.engine.submit(genesis_write(&format!("sha256:{root}")));
    assert!(ok.is_committed(), "{ok:?}");
    let log = h.engine.stores().log.since(0);
    assert!(log.iter().any(|(_, r)| matches!(r, LogRecord::Genesis { .. })));
}

#[test]
fn a_root_that_differs_is_traced_to_the_law() {
    let r = law_resolver("root-differs");
    let h = Harness::resolved(&r);
    let held = h.engine.root();
    let label = held.leaves[0].label.clone();

    let mut leaves = held.leaves.clone();
    leaves[0].fingerprint = "f".repeat(64);
    let doctored = Root::new(leaves.clone());
    let mut records = laws_records(&h.engine);
    records[0] = LogRecord::Laws { root: doctored.hash.clone(), prev: None, leaves: leaves.clone() };
    let found = h.engine.verify_roots(&records);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with(&format!("law root differs at {label}: fingerprint sha256:")), "{found:?}");

    records[0] = LogRecord::Laws { root: held.hash.clone(), prev: None, leaves };
    let found = h.engine.verify_roots(&records);
    assert!(found.iter().any(|w| w.contains("does not hash to its leaves")), "{found:?}");
    assert!(h.engine.verify_roots(&laws_records(&h.engine)).is_empty());

    let err = <Engine>::bootstrap_expecting(host(), Box::new(r.source()), KERNEL, &kernel_text(), &doctored)
        .err()
        .expect("a kernel whose laws differ from the recorded root does not boot");
    let EngineError::Root(diff) = &err else { panic!("{err}") };
    assert_eq!(diff.len(), 1);
    assert_eq!(diff[0].label(), label);
    assert!(err.to_string().contains(&label), "{err}");
    assert!(<Engine>::bootstrap_expecting(host(), Box::new(r.source()), KERNEL, &kernel_text(), &held).is_ok());
}

#[test]
fn the_root_does_not_depend_on_the_order_of_the_kernel_text() {
    let r = law_resolver("root-order");
    assert!(r.vendor(&kernel_text()).ok());
    let text = kernel_text();
    let mut blocks: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.starts_with(char::is_whitespace) && !blocks.is_empty() {
            blocks.last_mut().unwrap().push_str(line);
        } else {
            blocks.push(line.to_string());
        }
        blocks.last_mut().unwrap().push('\n');
    }
    let laws: Vec<usize> = (0..blocks.len()).filter(|&i| blocks[i].lines().next().unwrap().ends_with("MUST IS Law")).collect();
    assert!(laws.len() > 2);
    let moved: Vec<String> = laws.iter().rev().map(|&i| blocks[i].clone()).collect();
    for (&i, block) in laws.iter().zip(moved) {
        blocks[i] = block;
    }
    let reordered = blocks.concat();
    assert_ne!(reordered, text);
    let a: Engine = Engine::bootstrap(host(), Box::new(r.source()), KERNEL, &text).unwrap();
    let b: Engine = Engine::bootstrap(host(), Box::new(r.source()), KERNEL, &reordered).unwrap();
    assert_eq!(a.root(), b.root());
}

// ---------------------------------------------------------- dependencies

fn base(version: &str, supersedes: Option<&str>) -> String {
    let lineage = supersedes.map(|v| format!("  HAS supersedes: `sha256:{{{{test-laws@{v}}}}}`\n")).unwrap_or_default();
    format!(
        "law/base MUST IS Law
  HAS hook: admit
  HAS stratum: 3
  HAS matches: `writes using IMPLEMENTS`
  HAS implementation: `@rfsmart/taggart-test-laws@{version}#law/test-base@sha256:{{{{test-laws@{version}}}}}`
{lineage}"
    )
}

fn dependent(label: &str, requires: &[&str]) -> String {
    let mut text = format!(
        "{label} MUST IS Law
  HAS hook: admit
  HAS stratum: 3
  HAS matches: `writes using REQUIRES`
  HAS implementation: `@rfsmart/taggart-test-laws@1.0.0#law/test-dependent@sha256:{{{{test-laws@1.0.0}}}}`
"
    );
    for r in requires {
        text.push_str(&format!("  HAS requires: `{r}`\n"));
    }
    text
}

const PASSES: &str = "law/base passes sha256:{{suite:base-compat}}";
const SINCE: &str = "law/base since sha256:{{test-laws@1.0.0}}";

/// A store with the kernel vendored and the dialect installed.
fn store(name: &str) -> (LawResolver, Harness) {
    let r = law_resolver(name);
    let h = Harness::resolved(&r).with_dialect();
    (r, h)
}

/// Vendors and installs `text` as `dialect`: whether every write committed,
/// and every reason given for one that did not.
fn put(r: &LawResolver, h: &mut Harness, dialect: &str, text: &str) -> (bool, Vec<String>) {
    let v = r.vendor(&stamp(text));
    assert!(v.ok(), "{}", v.why());
    let out = h.install(dialect, text);
    (out.iter().all(|o| o.is_committed()), out.iter().flat_map(|o| o.why().to_vec()).collect())
}

fn pinned(h: &Harness, label: &str) -> Option<String> {
    h.engine.laws().into_iter().find(|l| l.label == label).and_then(|l| l.fingerprint)
}

fn fp(version: &str) -> String {
    package(&format!("test-laws@{version}")).fingerprint.clone()
}

#[test]
fn a_version_requirement_is_checked_against_the_pin() {
    let (r, mut h) = store("deps-version");
    assert!(put(&r, &mut h, "dialect/base", &base("1.1.0", None)).0);
    let (ok, why) = put(&r, &mut h, "dialect/in-range", &dependent("law/in-range", &["law/base version >=1.0.0"]));
    assert!(ok, "{why:?}");
    let (ok, why) = put(&r, &mut h, "dialect/too-new", &dependent("law/too-new", &["law/base version >=2"]));
    assert!(!ok);
    assert!(why.iter().any(|w| w.contains("law/too-new requires `law/base version >=2`: law/base is pinned at 1.1.0")), "{why:?}");
    assert_eq!(h.engine.law_resolved("law/in-range"), Some(true));
    assert_eq!(pinned(&h, "law/too-new"), None);
}

#[test]
fn since_is_met_through_supersedes_or_through_the_stores_own_chain() {
    let (r, mut h) = store("deps-since-lineage");
    assert!(put(&r, &mut h, "dialect/base", &base("1.1.0", Some("1.0.0"))).0);
    let (ok, why) = put(&r, &mut h, "dialect/dependent", &dependent("law/dependent", &[SINCE]));
    assert!(ok, "declared lineage: {why:?}");

    let (r, mut h) = store("deps-since-none");
    assert!(put(&r, &mut h, "dialect/base", &base("1.1.0", None)).0);
    let (ok, why) = put(&r, &mut h, "dialect/dependent", &dependent("law/dependent", &[SINCE]));
    assert!(!ok);
    assert!(why.iter().any(|w| w.contains("which neither is nor supersedes")), "{why:?}");

    let (r, mut h) = store("deps-since-chain");
    assert!(put(&r, &mut h, "dialect/base", &base("1.0.0", None)).0);
    assert!(put(&r, &mut h, "dialect/dependent", &dependent("law/dependent", &[SINCE])).0);
    let (ok, why) = put(&r, &mut h, "dialect/base", &base("1.1.0", None));
    assert!(ok, "the store held 1.0.0 for law/base: {why:?}");
    assert_eq!(pinned(&h, "law/base"), Some(fp("1.1.0")));
}

#[test]
fn an_upgrade_that_breaks_a_dependent_is_refused_and_the_old_pin_stays() {
    let (r, mut h) = store("deps-passes");
    assert!(put(&r, &mut h, "dialect/base", &base("1.0.0", None)).0);
    let all = [PASSES, SINCE, "law/base version >=1.0.0, <3"];
    let (ok, why) = put(&r, &mut h, "dialect/dependent", &dependent("law/dependent", &all));
    assert!(ok, "{why:?}");

    let (ok, why) = put(&r, &mut h, "dialect/base", &base("1.1.0", Some("1.0.0")));
    assert!(ok, "1.1.0 passes the dependent's suite: {why:?}");
    assert_eq!(pinned(&h, "law/base"), Some(fp("1.1.0")));

    let (ok, why) = put(&r, &mut h, "dialect/base", &base("2.0.0", Some("1.1.0")));
    assert!(!ok, "2.0.0 rejects IMPLEMENTS, which the suite needs");
    let named = why.iter().find(|w| w.contains("this would break law/dependent")).unwrap_or_else(|| panic!("{why:?}"));
    assert!(named.contains("passes sha256:") && named.contains("rejects IMPLEMENTS"), "{named}");
    assert_eq!(pinned(&h, "law/base"), Some(fp("1.1.0")), "the old pin stays");
    assert_eq!(h.engine.law_resolved("law/base"), Some(true));

    let chosen = r
        .resolve_where("@rfsmart/taggart-test-laws", "law/test-base", ">=1.0.0", |pin| h.engine.check_upgrade("law/base", pin))
        .unwrap();
    assert_eq!((chosen.version.as_str(), chosen.fingerprint), ("1.1.0", fp("1.1.0")), "2.0.0 is skipped");
}

#[test]
fn resolve_picks_the_highest_version_in_the_range() {
    let r = law_resolver("deps-resolve");
    let pin = r.resolve("@rfsmart/taggart-test-laws", "law/test-base", ">=1.0.0, <2").unwrap();
    assert_eq!(pin.version, "1.1.0");
    assert_eq!(pin.to_string(), format!("@rfsmart/taggart-test-laws@1.1.0#law/test-base@sha256:{}", fp("1.1.0")));
    assert!(r.cache.law(&pin.fingerprint).is_file(), "the pin it returns is vendored");
    assert_eq!(r.resolve("@rfsmart/taggart-test-laws", "law/test-base", ">=1.0.0").unwrap().version, "2.0.0");
    let none = r.resolve("@rfsmart/taggart-test-laws", "law/test-base", ">=3").unwrap_err();
    assert!(none.to_string().contains("no version of @rfsmart/taggart-test-laws satisfies `>=3`"), "{none}");
}

#[test]
fn an_unmet_requirement_on_a_root_law_does_not_boot() {
    let r = law_resolver("deps-boot");
    assert!(r.vendor(&kernel_text()).ok());
    let text = format!("{}\nlaw/exists MUST HAS requires: `law/closure version >=9`\n", kernel_text());
    let err = <Engine>::bootstrap(host(), Box::new(r.source()), KERNEL, &text).err().expect("it does not boot");
    let EngineError::Requirement { law, requires, why } = &err else { panic!("{err}") };
    assert_eq!((law.as_str(), requires.as_str()), ("law/exists", "law/closure version >=9"));
    assert!(why.contains("law/closure is pinned at 1.0.0"), "{why}");
}
