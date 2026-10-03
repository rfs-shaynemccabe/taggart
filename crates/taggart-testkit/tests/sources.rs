//! Sources end to end: pinned extractor artifacts, lineage through trusted
//! refs and owner acceptance, connectors acting for a principal, and real
//! artifacts run by the runner as each kind.

use taggart_testkit::taggart_engine::SubmitOutcome;
use taggart_testkit::taggart_model::Modality::{Empirical, Must, Observed};
use taggart_testkit::taggart_model::Write;
use taggart_testkit::{built_source, claim, claims, sources, Harness, OWNER};

fn committed(report: &taggart_testkit::taggart_engine::RunReport) -> bool {
    report.refused.is_none() && report.outcomes.iter().all(SubmitOutcome::is_committed)
}

#[test]
fn an_extractor_runs_only_as_the_artifact_it_pins() {
    let mut h = Harness::code();
    h.engine.record_revision("mod:a", "r1", &[], b"").unwrap();
    let swapped = "3".repeat(64);
    let report = h.engine.run_extractor("extractor:lsp", &swapped, "mod:a", "r1", claims("mod:a IS Module"));
    let why = report.refused.clone().expect("a swapped artifact is refused");
    assert!(why.contains("not the pinned"), "{why}");
    assert!(report.outcomes.is_empty() && h.engine.find("mod:a", "IS", "Module").is_empty(), "a refused run writes nothing");
    assert!(h.engine.warnings().iter().any(|w| w.starts_with("health:") && w.contains("extractor:lsp")));

    let report = h.run("extractor:lsp", "mod:a", "r1", claims("mod:a IS Module"));
    assert!(committed(&report), "{report:#?}");
}

#[test]
fn an_extractor_that_emits_must_pin_its_artifact() {
    let mut h = Harness::code();
    let bare = "extractor:bare MUST IS Extractor\n  HAS anchor: artifact\n  EMITS IS";
    let out = h.install("dialect/extra", bare);
    assert_eq!(out[0].law(), Some("law/expects"), "an install checks its shape: {out:#?}");
    // Declared outside an install, the core still refuses to run it.
    h.declare(bare);
    h.engine.record_revision("mod:a", "r1", &[], b"").unwrap();
    let report = h.run("extractor:bare", "mod:a", "r1", claims("mod:a IS Module"));
    assert!(report.refused.as_deref().is_some_and(|w| w.contains("pins no implementation")), "{report:#?}");
}

#[test]
fn only_a_revision_merged_into_a_trusted_ref_has_lineage() {
    let mut h = Harness::code();
    h.declare("store MUST HAS trusted-ref: main");
    h.engine.record_revision("mod:a", "r1", &[], b"").unwrap();
    h.engine.set_ref("main", &[("mod:a", "r1")]).unwrap();
    assert!(committed(&h.run("extractor:lsp", "mod:a", "r1", claims("mod:a IS Module"))));
    assert!(h.holds("mod:a", Observed, "IS", "Module"));

    h.engine.record_revision("mod:a", "f1", &["r1"], b"").unwrap();
    let found = "mod:a IS Module\nmod:a PROVIDES cap:x";
    let report = h.run("extractor:lsp", "mod:a", "f1", claims(found));
    assert!(h.holds("mod:a", Empirical, "PROVIDES", "cap:x"), "an unmerged branch is capped to empirical: {report:#?}");
    assert!(h.get("mod:a", Observed, "PROVIDES", "cap:x").is_none());

    h.engine.set_ref("main", &[("mod:a", "f1")]).unwrap();
    h.run("extractor:lsp", "mod:a", "f1", claims(found));
    assert!(h.holds("mod:a", Observed, "PROVIDES", "cap:x"), "once merged, the same revision has lineage");
}

#[test]
fn an_agent_edit_breaks_lineage_until_an_owner_accepts_it() {
    let mut h = Harness::code();
    let found = "mod:a IS Module\nmod:a PROVIDES cap:x";
    h.engine.record_revision("mod:a", "r1", &[], b"").unwrap();
    h.engine.record_revision_by("mod:a", "r2", &["r1"], b"", Some("agent:bob")).unwrap();
    h.run("extractor:lsp", "mod:a", "r2", claims(found));
    assert!(h.holds("mod:a", Empirical, "PROVIDES", "cap:x"), "content an agent wrote is not observed");

    let own = h.say_one("agent:bob", "agent:bob MUST ACCEPTS mod:a @rev:r2");
    assert!(!own.is_committed(), "an agent is no principal, so it cannot accept its own edit: {own:?}");

    h.declare("user:owner MUST IS Human");
    let accept = h.say_one(OWNER, "user:owner MUST ACCEPTS mod:a @rev:r2");
    assert!(accept.is_committed(), "{accept:?}");
    let report = h.run("extractor:lsp", "mod:a", "r2", claims(found));
    assert!(h.holds("mod:a", Observed, "PROVIDES", "cap:x"), "an owner's acceptance restores lineage: {report:#?}");
    assert_eq!(h.engine.find("user:owner", "ACCEPTS", "mod:a").len(), 1, "replacing mod:a's existence claim keeps what rests on it");
}

#[test]
fn a_connector_carries_its_principals_authority_while_it_lasts() {
    let mut h = Harness::code();
    h.declare(
        "Directory MUST IS Type
Directory MUST EXTENDS Scope
path:web/ MUST IS Directory
group:web MUST IS Principal
group:web MUST OWNS path:web/
store MUST HAS trusted-ref: main
connector:review MUST IS Connector
connector:review MUST HAS acts-for: group:web
doc:adr MUST IS Thing",
    );
    h.engine.record_revision("doc:adr", "r1", &[], b"").unwrap();
    h.engine.set_ref("main", &[("doc:adr", "r1")]).unwrap();

    let o = h.engine.submit(Write::new(claim("path:web/ MUST REQUIRES cap:x"), "connector:review").anchored("doc:adr@r1"));
    assert!(o.is_committed() && !o.claim().unwrap().has_tag("suggested"), "{o:?}");
    assert!(h.holds("path:web/", Must, "REQUIRES", "cap:x"));

    let o = h.say_one("connector:review", "path:web/ MUST REQUIRES cap:y");
    assert!(!o.is_committed() && o.law() == Some("law/delegation"), "{o:?}");
    let o = h.engine.submit(
        Write::new(claim("REQUIRES MUST ASSERTED-BY agent:bob @modality:empirical"), "connector:review").anchored("doc:adr@r1"),
    );
    assert!(!o.is_committed(), "a connector never grants: {o:?}");

    assert!(h.say_one(OWNER, "group:web MUST OWNS path:web/ @ 0%").is_committed());
    assert!(h.get("path:web/", Must, "REQUIRES", "cap:x").is_none(), "a delegated norm rests on its principal's authority");
}

// ------------------------------------------------------------ real artifacts

/// `extractor:text`, pinned to a built test source.
fn text_extractor(source: &str) -> String {
    format!(
        "extractor:text MUST IS Extractor
  HAS implementation: `file://target/sources/{source}@sha256:{{{{{source}}}}}`
  HAS anchor: artifact
  EMITS IS, PROVIDES
IS MUST ASSERTED-BY extractor:text @modality:observed
PROVIDES MUST ASSERTED-BY extractor:text @modality:observed
"
    )
}

#[test]
fn a_real_extractor_commits_what_it_finds_and_survives_a_re_pin() {
    let mut h = Harness::code();
    h.install("dialect/text", &text_extractor("claim-text-process"));
    let mut s = sources("e2e-extract");
    s.sync(&mut h.engine);
    let status = s.status().into_iter().find(|st| st.name == "extractor:text").unwrap();
    assert_eq!(status.fingerprint.as_deref(), Some(built_source("claim-text-process").fingerprint.as_str()), "{status:?}");
    assert_eq!(status.runs_as, Some("process"));
    assert!(!status.running, "a process starts on its first call");

    h.commit("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
    let report = s.extract(&mut h.engine, "extractor:text", "mod:a", None).unwrap();
    assert!(committed(&report), "{report:#?}");
    assert!(h.holds("mod:a", Observed, "PROVIDES", "cap:x"));
    let id = h.id_of("mod:a PROVIDES cap:x");
    let before = s.status().into_iter().find(|st| st.name == "extractor:text").unwrap();
    s.sync(&mut h.engine);
    s.sync(&mut h.engine);
    let after = s.status().into_iter().find(|st| st.name == "extractor:text").unwrap();
    assert_eq!(after, before, "a sync with no new declaration restarts nothing");

    let wasi = built_source("claim-text-wasi");
    let out = h.install("dialect/text", &text_extractor("claim-text-wasi"));
    assert!(out.iter().all(SubmitOutcome::is_committed), "{out:#?}");
    s.sync(&mut h.engine);
    let status = s.status().into_iter().find(|st| st.name == "extractor:text").unwrap();
    assert_eq!((status.fingerprint.as_deref(), status.runs_as), (Some(wasi.fingerprint.as_str()), Some("wasi")), "{status:?}");

    h.commit("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x\nmod:a PROVIDES cap:y");
    let report = s.extract(&mut h.engine, "extractor:text", "mod:a", None).unwrap();
    assert!(committed(&report), "{report:#?}");
    assert_eq!(h.id_of("mod:a PROVIDES cap:x"), id, "the re-pinned extractor continues the same belief");
    assert!(h.holds("mod:a", Observed, "PROVIDES", "cap:y"));

    h.commit("mod:a", "mod:a IS Module");
    s.extract(&mut h.engine, "extractor:text", "mod:a", None).unwrap();
    assert!(!h.holds("mod:a", Observed, "PROVIDES", "cap:x"), "a claim the artifact no longer finds is retracted");
}

#[test]
fn the_most_recent_pin_is_the_one_that_runs() {
    let mut h = Harness::code();
    h.install("dialect/text", &text_extractor("claim-text-process"));
    let process = built_source("claim-text-process");
    let wasi = built_source("claim-text-wasi");
    let mut s = sources("e2e-repin");
    let running = |s: &taggart_testkit::taggart_runner::Sources| {
        s.status().into_iter().find(|st| st.name == "extractor:text").and_then(|st| st.fingerprint)
    };

    let repin = format!("extractor:text MUST HAS implementation: `{}`", wasi.specifier());
    let out = h.install("dialect/text-wasi", &repin);
    assert!(out.iter().all(SubmitOutcome::is_committed), "{out:#?}");
    s.sync(&mut h.engine);
    assert_eq!(running(&s).as_deref(), Some(wasi.fingerprint.as_str()), "a pin from another install supersedes the first");
    assert_eq!(h.engine.pinned_fingerprint("extractor:text").as_deref(), Some(wasi.fingerprint.as_str()));

    h.declare(&format!("extractor:text MUST HAS implementation: `{}`", process.specifier()));
    s.sync(&mut h.engine);
    assert_eq!(running(&s).as_deref(), Some(process.fingerprint.as_str()), "pinning back to an earlier artifact takes effect too");
    h.commit("mod:a", "mod:a IS Module");
    assert!(committed(&s.extract(&mut h.engine, "extractor:text", "mod:a", None).unwrap()));
}

#[test]
fn a_tampered_pin_is_refused_with_a_health_warning() {
    let mut h = Harness::code();
    let wrong = "0".repeat(64);
    let text = text_extractor("claim-text-process").replace("{{claim-text-process}}", &wrong);
    h.install("dialect/text", &text);
    let mut s = sources("e2e-tampered");
    s.sync(&mut h.engine);
    let status = s.status().into_iter().find(|st| st.name == "extractor:text").unwrap();
    let why = status.disabled.expect("the source is disabled");
    assert!(why.contains(&wrong) && why.contains(&built_source("claim-text-process").fingerprint), "{why}");
    assert!(
        h.engine.warnings().iter().any(|w| w.starts_with("health: extractor:text is disabled")),
        "{:#?}",
        h.engine.warnings()
    );

    h.commit("mod:a", "mod:a IS Module");
    let e = s.extract(&mut h.engine, "extractor:text", "mod:a", None).unwrap_err();
    assert!(e.contains("disabled"), "{e}");
    assert!(h.engine.find("mod:a", "IS", "Module").is_empty(), "a disabled source writes nothing");
}

#[test]
fn a_real_producer_is_attached_by_sync_and_its_proposals_are_admitted() {
    for kind in ["process", "wasi"] {
        let mut h = Harness::code();
        h.install("dialect/text", &text_extractor("claim-text-process"));
        let echo = built_source(&format!("echo-{kind}"));
        h.install(
            "dialect/echo",
            &format!(
                "producer:echo MUST IS Producer
  HAS hook: react
  HAS matches: `writes using PROVIDES`
  HAS implementation: `{}`
  HAS config: `{{subject}} LIKELY REQUIRES {{object}}`
REQUIRES MUST ASSERTED-BY producer:echo @modality:empirical
",
                echo.specifier()
            ),
        );
        let mut s = sources(&format!("e2e-echo-{kind}"));
        s.sync(&mut h.engine);
        let status = s.status().into_iter().find(|st| st.name == "producer:echo").unwrap();
        assert!(status.disabled.is_none(), "{kind}: {status:?}");

        h.commit("mod:a", "mod:a IS Module\nmod:a PROVIDES cap:x");
        s.extract(&mut h.engine, "extractor:text", "mod:a", None).unwrap();
        let proposed = h.engine.run_jobs();
        assert!(proposed.iter().any(|o| o.is_committed()), "{kind}: {proposed:#?}");
        assert!(h.holds("mod:a", Empirical, "REQUIRES", "cap:x"), "{kind}");
    }
}
