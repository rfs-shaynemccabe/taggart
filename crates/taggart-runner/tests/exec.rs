//! Running the test sources as each kind, and how a runner fails.

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use taggart_lawbuild::{sources_for_tests, workspace_root, BuiltSource};
use taggart_runner::exec::{self, Revision, WireDelivery};
use taggart_runner::{pack, scratch, Limits, Registry, Resolver, SourceKind, SourceRunner, WasiHost};

fn sources() -> &'static [BuiltSource] {
    static BUILT: OnceLock<Vec<BuiltSource>> = OnceLock::new();
    BUILT.get_or_init(|| sources_for_tests().expect("building the test sources"))
}

fn wasi() -> Arc<WasiHost> {
    static HOST: OnceLock<Arc<WasiHost>> = OnceLock::new();
    HOST.get_or_init(|| Arc::new(WasiHost::new().unwrap())).clone()
}

fn resolver(name: &str) -> Resolver {
    Resolver::new(scratch(name).join("cache"), workspace_root(), Registry::dir(&workspace_root().join("target/registry")))
}

fn start(source: &str, kind: SourceKind, config: Option<&str>, limits: Limits) -> Result<Box<dyn SourceRunner>, String> {
    let built = sources().iter().find(|s| s.name == source).unwrap_or_else(|| panic!("no source {source}"));
    let resolved = resolver(source).resolve(&built.specifier()).map_err(|e| e.to_string())?;
    exec::start(&resolved, "source:test", kind, config.map(|c| c.as_bytes().to_vec()), &wasi(), limits)
}

fn revision(content: &str) -> Revision {
    Revision { node: "mod:a".into(), rev: "r1".into(), content: content.as_bytes().to_vec(), ..Revision::default() }
}

fn delivery(retract: bool) -> WireDelivery {
    WireDelivery {
        producer: "producer:echo".into(),
        seq: 7,
        id: "ab".repeat(32),
        claim: "mod:a PROVIDES cap:x".into(),
        source: "extractor:text".into(),
        retract,
    }
}

#[test]
fn claim_text_extracts_as_both_kinds() {
    for kind in ["process", "wasi"] {
        let mut r = start(&format!("claim-text-{kind}"), SourceKind::Extractor, None, Limits::default()).unwrap();
        assert_eq!(r.kind(), kind);
        let out = r.extract(&revision("mod:a IS Module\nmod:a PROVIDES cap:x")).unwrap();
        assert_eq!(out.claims, "mod:a IS Module\nmod:a PROVIDES cap:x", "{kind}");
        assert!(out.revisions.is_empty());
        let again = r.extract(&revision("mod:b IS Module")).unwrap();
        assert_eq!(again.claims, "mod:b IS Module", "{kind}: a runner serves many calls");
        assert!(r.running());
    }
}

#[test]
fn echo_delivers_as_both_kinds() {
    let template = "{subject} LIKELY REQUIRES {object} @by:{source} @seq:{seq}";
    for kind in ["process", "wasi"] {
        let mut r = start(&format!("echo-{kind}"), SourceKind::Producer, Some(template), Limits::default()).unwrap();
        let out = r.deliver(&delivery(false)).unwrap();
        assert_eq!(out.claims, "mod:a LIKELY REQUIRES cap:x @by:extractor:text @seq:7", "{kind}");
        assert_eq!(r.deliver(&delivery(true)).unwrap().claims, "", "{kind}: a retraction proposes nothing");
        let silent = start(&format!("echo-{kind}"), SourceKind::Producer, None, Limits::default()).unwrap().deliver(&delivery(false));
        assert_eq!(silent.unwrap().claims, "", "{kind}: without a template it only listens");
    }
}

#[test]
fn a_component_is_run_only_as_the_world_it_exports() {
    let e = start("claim-text-wasi", SourceKind::Producer, None, Limits::default()).err().unwrap();
    assert!(e.contains("not a producer package"), "{e}");
    let mut p = start("claim-text-process", SourceKind::Extractor, None, Limits::default()).unwrap();
    let e = p.deliver(&delivery(false)).unwrap_err();
    assert!(e.contains("not a producer"), "{e}");
}

#[test]
fn a_component_that_runs_out_of_fuel_fails_the_call() {
    let limits = Limits { fuel: 2_000, ..Limits::default() };
    let mut r = start("claim-text-wasi", SourceKind::Extractor, None, limits).unwrap();
    let e = r.extract(&revision("mod:a IS Module")).unwrap_err();
    assert!(e.contains("out of fuel"), "{e}");
}

/// A process artifact whose command is a shell script.
fn script(name: &str, body: &str) -> Box<dyn SourceRunner> {
    script_with(name, body, Duration::from_secs(5))
}

fn script_with(name: &str, body: &str, timeout: Duration) -> Box<dyn SourceRunner> {
    let root = scratch(name);
    let dir = root.join("src");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("run.sh"), format!("#!/bin/sh\n{body}")).unwrap();
    pack::set_executable(&dir.join("run.sh"), true).unwrap();
    std::fs::write(dir.join("taggart.json"), r#"{"entries":{"default":{"kind":"process","command":["run.sh"]}}}"#).unwrap();
    let fp = pack::fingerprint(&dir).unwrap();
    let r = Resolver::new(root.join("cache"), &root, Registry::dir(Path::new("/nonexistent")));
    let resolved = r.resolve(&format!("file://src@sha256:{fp}")).unwrap();
    let limits = Limits { timeout, ..Limits::default() };
    exec::start(&resolved, "source:script", SourceKind::Extractor, None, &wasi(), limits).unwrap()
}

/// Answers `init`, then each call with the claim text `answer`, echoing ids.
fn serving(answer: &str, before: &str) -> String {
    format!(
        r#"while read -r line; do
  id=$(echo "$line" | sed 's/^{{"id":\([0-9]*\).*/\1/')
  case "$line" in
    *'"init"'*) echo "{{\"id\":$id,\"result\":{{}}}}" ;;
    *) {before}
       echo "{{\"id\":$id,\"result\":{{\"claims\":\"{answer}\"}}}}" ;;
  esac
done
"#
    )
}

#[test]
fn a_process_that_dies_mid_call_is_restarted_once() {
    let marker = scratch("proc-marker").join("crashed");
    let before = format!("if [ ! -f {m} ]; then touch {m}; exit 1; fi", m = marker.display());
    let mut r = script("proc-restart", &serving("a IS b", &before));
    assert!(!r.running(), "a process starts on its first call");
    assert_eq!(r.extract(&revision("")).unwrap().claims, "a IS b");
    assert!(marker.exists(), "the first process died");
    assert!(r.running());

    let mut always = script("proc-crash", &serving("a IS b", "exit 3"));
    let e = always.extract(&revision("")).unwrap_err();
    assert!(e.contains("exited") && e.contains("again after a restart"), "{e}");
}

#[test]
fn a_process_that_does_not_answer_is_stopped() {
    let mut r = script_with("proc-slow", &serving("a IS b", "sleep 10"), Duration::from_millis(1500));
    let started = std::time::Instant::now();
    let e = r.extract(&revision("")).unwrap_err();
    assert!(e.contains("did not answer extract within"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(6));
    assert!(!r.running(), "a process that timed out is killed");

    let mut mute = script_with("proc-mute", "sleep 10\n", Duration::from_millis(500));
    let e = mute.extract(&revision("")).unwrap_err();
    assert!(e.contains("did not start") && e.contains("init"), "{e}");
}

#[test]
fn progress_keeps_a_long_call_alive() {
    let working = r#"for i in 1 2 3 4; do sleep 0.5; echo "{\"progress\":\"file $i\"}"; done"#;
    let mut r = script_with("proc-progress", &serving("a IS b", working), Duration::from_millis(1200));
    let started = std::time::Instant::now();
    assert_eq!(r.extract(&revision("")).unwrap().claims, "a IS b", "a call longer than its timeout, never quiet for as long");
    assert!(started.elapsed() > Duration::from_millis(1200));

    let stalls = r#"echo "{\"progress\":\"file 1\"}"; sleep 10"#;
    let mut r = script_with("proc-stall", &serving("a IS b", stalls), Duration::from_millis(1200));
    let e = r.extract(&revision("")).unwrap_err();
    assert!(e.contains("said nothing for 1.2s") && e.contains("`file 1`"), "{e}");
}

#[test]
fn a_process_error_is_the_call_error() {
    let body = r#"while read -r line; do
  id=$(echo "$line" | sed 's/^{"id":\([0-9]*\).*/\1/')
  case "$line" in
    *'"init"'*) echo "{\"id\":$id,\"result\":{}}" ;;
    *) echo "{\"id\":$id,\"error\":\"no parser for this file\"}" ;;
  esac
done
"#;
    let mut r = script("proc-error", body);
    assert_eq!(r.extract(&revision("")).unwrap_err(), "no parser for this file");
    assert!(r.running(), "an error answer is not a crash");
}
