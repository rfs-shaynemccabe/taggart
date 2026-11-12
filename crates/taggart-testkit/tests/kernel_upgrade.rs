//! Kernel upgrades: a store that runs one root kernel reopens under another
//! only when it is upgraded, and the upgrade is a logged, replayable change.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use taggart_testkit::taggart_engine::pin::MemorySource;
use taggart_testkit::taggart_engine::{Engine, EngineError, KernelUpgrade, SubmitOutcome};
use taggart_testkit::taggart_model::Write;
use taggart_testkit::taggart_ports::{LogKind, LogPort, ProjectionPort, Stores};
use taggart_testkit::taggart_runner::scratch;
use taggart_testkit::taggart_sqlite::{Sqlite, SqliteOptions};
use taggart_testkit::{claim, host, kernel_text, stamp, Harness, KERNEL};

const WIDGET: &str = "Widget MUST IS Type\n  HAS gloss: \"Added by the upgrade\"\n";

const STRICT: &str = "law/strict MUST IS Law
  HAS hook: admit
  HAS stratum: 2
  HAS matches: `writes by agent:bob`
  HAS implementation: `@rfsmart/taggart-test-laws@0.1.0#law/test-reject@sha256:{{test-laws}}`
  HAS conformance: `sha256:{{suite}}`
";

const STRICT_SUITE: &str = "suite law/strict

case it refuses what it matches
  write agent:bob
    mod:a LIKELY REQUIRES cap:x
  expect reject
";

/// `STRICT`, stamped, with its suite in `source`.
fn strict(source: &MemorySource) -> String {
    let suite = source.insert(STRICT_SUITE.as_bytes().to_vec());
    stamp(&STRICT.replace("{{suite}}", &suite))
}

/// A store in a file with the dialect, capabilities, and two agents'
/// claims about `mod:a`, closed. Its file and law source.
fn store(name: &str, laws: bool) -> (PathBuf, MemorySource) {
    let path = scratch(name).join("store.db");
    let mut h = Harness::sqlite(&path).with_genesis().with_dialect().with_capabilities();
    if laws {
        h.provide_test_laws();
    }
    h.observe("mod:a", "mod:a IS Module");
    assert!(h.say_one("agent:bob", "mod:a LIKELY REQUIRES cap:x").is_committed());
    assert!(h.say_one("agent:eve", "mod:a LIKELY REQUIRES cap:y").is_committed());
    (path, h.source.clone())
}

fn stores(path: &Path) -> Stores<Sqlite> {
    Sqlite::open_path(path, SqliteOptions::default()).unwrap()
}

fn open(path: &Path, source: &MemorySource, label: &str, text: &str) -> Result<Engine<Sqlite>, EngineError> {
    Engine::open(stores(path), host(), Box::new(source.clone()), label, text)
}

fn upgrade(path: &Path, source: &MemorySource, label: &str, text: &str) -> (Engine<Sqlite>, KernelUpgrade) {
    let (engine, upgrade) =
        Engine::open_upgrading(stores(path), host(), Box::new(source.clone()), label, text).unwrap_or_else(|e| panic!("{e}"));
    (engine, upgrade.expect("the kernel changed, so the store is upgraded"))
}

fn laws_records(e: &Engine<Sqlite>) -> usize {
    e.stores().log.of_kind(LogKind::Laws).len()
}

fn live(e: &Engine<Sqlite>) -> BTreeSet<String> {
    e.stores().projection.live().into_iter().map(|id| id.0).collect()
}

#[test]
fn a_changed_kernel_reopens_only_when_the_store_is_upgraded() {
    let (path, source) = store("kernel-upgrade-text", false);
    let old = kernel_text();
    let new = format!("{}{}", old.replace("the golden-case suite", "the golden suite"), stamp(WIDGET));
    let (roots, before) = {
        let e = open(&path, &source, KERNEL, &old).unwrap();
        (laws_records(&e), live(&e))
    };

    let refused = open(&path, &source, KERNEL, &new).err().expect("a store does not reopen under a changed kernel");
    assert!(matches!(refused, EngineError::KernelChanged { .. }), "{refused}");

    let (e, u) = upgrade(&path, &source, KERNEL, &new);
    assert_eq!(u.asserted.len(), 3, "the changed gloss, and Widget's two claims: {u:#?}");
    assert!(u.retracted.is_empty() && u.moved == 0 && u.laws.is_empty() && u.readmitted.is_empty(), "{u:#?}");
    assert!(!e.find("Widget", "IS", "Type").is_empty());
    assert!(before.is_subset(&live(&e)), "nothing that was live closed");
    assert_eq!(laws_records(&e), roots, "the laws did not change, so no law root is recorded");
    assert!(e.replay().unwrap().mismatches(&e).is_empty(), "the upgrade replays from the log");
    drop(e);

    assert!(open(&path, &source, KERNEL, &new).is_ok(), "the store runs the new kernel");
    let back = open(&path, &source, KERNEL, &old).err().expect("and not the old one");
    assert!(matches!(back, EngineError::KernelChanged { .. }), "{back}");
}

#[test]
fn a_new_label_moves_what_rested_on_the_old_kernels_claims() {
    let (path, source) = store("kernel-upgrade-label", false);
    let old = kernel_text();
    let new = old.replace("kernel@1", "kernel@2");
    let before = live(&open(&path, &source, KERNEL, &old).unwrap());

    let (mut e, u) = upgrade(&path, &source, "kernel@2", &new);
    assert_eq!(u.asserted.len(), u.retracted.len(), "every kernel claim is re-keyed under the new label: {u}");
    assert!(u.moved > 0, "supports rested on the old kernel's claims: {u}");
    assert!(u.laws.is_empty(), "{u}");
    let retracted: BTreeSet<String> = u.retracted.iter().map(|id| id.0.clone()).collect();
    let after = live(&e);
    let closed: Vec<&String> = before.iter().filter(|id| !retracted.contains(*id) && !after.contains(*id)).collect();
    assert!(closed.is_empty(), "only the old kernel's own claims closed: {closed:?}");
    assert!(e.replay().unwrap().mismatches(&e).is_empty(), "the upgrade replays from the log");

    let out = e.submit(Write::new(claim("mod:a LIKELY REQUIRES cap:z"), "agent:eve"));
    assert!(matches!(out, SubmitOutcome::Committed { .. }), "the store takes writes under the new kernel: {out:?}");
    drop(e);
    assert!(open(&path, &source, "kernel@2", &new).is_ok());
}

#[test]
fn a_law_the_new_kernel_adds_re_judges_what_was_committed_before_it() {
    let (path, source) = store("kernel-upgrade-law", true);
    let old = kernel_text();
    let new = format!("{old}{}", strict(&source));
    let roots = laws_records(&open(&path, &source, KERNEL, &old).unwrap());

    let (e, u) = upgrade(&path, &source, KERNEL, &new);
    assert_eq!(u.laws, vec!["law/strict".to_string()], "{u:#?}");
    assert_eq!(u.readmitted.len(), 1, "only bob's write: {u:#?}");
    assert_eq!(u.readmitted[0].source, "agent:bob");
    assert!(!u.readmitted[0].retracted);
    assert!(e.find_all("mod:a", "REQUIRES", "cap:x", true)[0].claim.has_tag("suggested"));
    assert!(!e.find_all("mod:a", "REQUIRES", "cap:y", true)[0].claim.has_tag("suggested"));
    assert_eq!(laws_records(&e), roots + 1, "the new law set's root is recorded");
    assert!(e.replay().unwrap().mismatches(&e).is_empty(), "the upgrade replays from the log");
}

#[test]
fn a_kernel_whose_laws_do_not_load_leaves_the_store_as_it_was() {
    let (path, source) = store("kernel-upgrade-refused", false);
    let old = kernel_text();
    let new = format!("{old}{}", strict(&source));
    let head = open(&path, &source, KERNEL, &old).unwrap().stores().log.head();

    let refused = Engine::open_upgrading(stores(&path), host(), Box::new(source.clone()), KERNEL, &new).err().expect("refused");
    assert!(matches!(&refused, EngineError::KernelLaw { law, .. } if law == "law/strict"), "{refused}");
    let e = open(&path, &source, KERNEL, &old).expect("the store still runs the old kernel");
    assert_eq!(e.stores().log.head(), head, "nothing the upgrade wrote was kept");
}
