//! Extraction on each new revision, through `taggart/1`: recording a revision
//! queues the extractors whose `HAS input:` it matches, and `run_jobs` runs
//! them, each after those it declares `HAS after:`.

use std::path::PathBuf;
use std::sync::OnceLock;

use taggart_daemon::{Local, Options, Service};
use taggart_wire::{self as wire, ClaimInput, ClaimRef, Class, Content, Hello, Page, Reply, Request, Resolved, Transport, View};

fn root() -> PathBuf {
    taggart_lawbuild::workspace_root()
}

fn built() {
    static BUILT: OnceLock<()> = OnceLock::new();
    BUILT.get_or_init(|| {
        taggart_lawbuild::built_for_tests().expect("building the laws and sources");
    });
}

fn connect() -> Local {
    built();
    let mut options = Options::new(root());
    options.prebuilt = true;
    let mut local = Local::new(Service::boot(options).expect("booting"));
    let hello = Hello { protocol: wire::PROTOCOL.into(), client: "extraction".into(), principal: "user:owner".into(), tier: Class::Operator };
    local.call(Request::Hello(hello)).unwrap().into_result().expect("hello");
    local
}

fn ok(c: &mut Local, r: Request) -> Reply {
    let op = r.op();
    c.call_finished(r).expect("the transport").into_result().unwrap_or_else(|e| panic!("{op}: {e}"))
}

fn install(c: &mut Local, label: &str, file: &str) {
    let text = std::fs::read_to_string(root().join(file)).unwrap();
    match ok(c, Request::Install { label: label.into(), text, stamp: true }) {
        Reply::Installed(i) => {
            assert!(i.not_vendored.is_empty(), "{label}: {:?}", i.not_vendored);
            assert!(i.outcomes.iter().all(|o| o.is_committed()), "{label}: {:#?}", i.outcomes);
        }
        r => panic!("install: {r:?}"),
    }
}

fn record(c: &mut Local, node: &str, content: Content) {
    ok(c, Request::RecordRevision { node: node.into(), rev: None, content, stamp: false });
}

fn run_jobs(c: &mut Local) -> Vec<wire::Outcome> {
    match ok(c, Request::RunJobs) {
        Reply::Outcomes(os) => os,
        r => panic!("run_jobs: {r:?}"),
    }
}

fn claims(c: &mut Local, r: Request) -> Vec<Resolved> {
    match ok(c, r) {
        Reply::Claims(page) => page.items,
        r => panic!("claims: {r:?}"),
    }
}

fn about(c: &mut Local, node: &str) -> Vec<Resolved> {
    claims(c, Request::About { view: View::default(), node: node.into(), page: Page::default() })
}

fn warnings(c: &mut Local) -> Vec<String> {
    match ok(c, Request::Warnings { page: Page::default() }) {
        Reply::Lines(l) => l.items,
        r => panic!("warnings: {r:?}"),
    }
}

/// dialect/code and the text extractor, which runs on every revision that is
/// not a tree.
fn text_on_files() -> Local {
    let mut c = connect();
    install(&mut c, "dialect/code", "crates/taggart-testkit/fixtures/dialect-code.tg");
    install(&mut c, "dialect/text", "crates/taggart-cli/examples/sources/text.tg");
    let input = Request::Write { claims: vec![ClaimInput::Text("extractor:text MUST HAS input: File".into())], stamp: false, request_key: None };
    match ok(&mut c, input) {
        Reply::Outcomes(os) => assert!(os.iter().all(|o| o.is_committed()), "{os:#?}"),
        r => panic!("write: {r:?}"),
    }
    c
}

#[test]
fn a_new_revision_is_extracted_when_jobs_run_and_the_next_retracts_what_it_drops() {
    let mut c = text_on_files();
    record(&mut c, "mod:a", Content::Text("mod:a IS Module".into()));
    assert!(about(&mut c, "mod:a").is_empty(), "recording only queues");
    let outcomes = run_jobs(&mut c);
    assert!(outcomes.iter().all(|o| o.is_committed()), "{outcomes:#?}");
    let found = about(&mut c, "mod:a");
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(run_jobs(&mut c).is_empty(), "each revision runs once");

    record(&mut c, "mod:a", Content::Text("mod:b IS Module".into()));
    run_jobs(&mut c);
    assert!(about(&mut c, "mod:a").is_empty(), "r2 no longer says mod:a IS Module");
    assert_eq!(about(&mut c, "mod:b").len(), 1);
    assert!(warnings(&mut c).is_empty(), "{:#?}", warnings(&mut c));
}

fn record_at(c: &mut Local, node: &str, rev: &str, text: &str) -> Result<wire::Recorded, wire::Error> {
    let r = Request::RecordRevision { node: node.into(), rev: Some(rev.into()), content: Content::Text(text.into()), stamp: false };
    match c.call_finished(r).expect("the transport").into_result()? {
        Reply::Recorded(r) => Ok(r),
        r => panic!("record: {r:?}"),
    }
}

#[test]
fn an_explicit_rev_recorded_again_is_unchanged_and_queues_nothing() {
    let mut c = text_on_files();
    let first = record_at(&mut c, "mod:a", "c0ffee", "mod:a IS Module").expect("recording");
    assert!(!first.unchanged);
    assert_eq!(run_jobs(&mut c).len(), 1);

    let head = |c: &mut Local| match ok(c, Request::Head) {
        Reply::Head { seq } => seq,
        r => panic!("head: {r:?}"),
    };
    let before = head(&mut c);
    let again = record_at(&mut c, "mod:a", "c0ffee", "mod:a IS Module").expect("recording again");
    assert!(again.unchanged, "{again:?}");
    assert!(run_jobs(&mut c).is_empty(), "nothing was queued");
    assert_eq!(head(&mut c), before, "nothing was appended");

    let e = record_at(&mut c, "mod:a", "c0ffee", "mod:b IS Module").expect_err("a rev names one content");
    assert_eq!(e.code, wire::ErrorCode::Refused, "{e:?}");

    record_at(&mut c, "mod:a", "beef", "mod:b IS Module").expect("a new rev");
    run_jobs(&mut c);
    let back = record_at(&mut c, "mod:a", "c0ffee", "mod:a IS Module").expect("an earlier rev is the head again");
    assert_eq!((back.rev.as_str(), back.unchanged), ("c0ffee.2", false));
    run_jobs(&mut c);
    assert_eq!(about(&mut c, "mod:a").len(), 1, "c0ffee is extracted again");
    assert!(about(&mut c, "mod:b").is_empty());
}

#[test]
fn a_revision_no_input_matches_runs_nothing() {
    let mut c = connect();
    install(&mut c, "dialect/code", "crates/taggart-testkit/fixtures/dialect-code.tg");
    install(&mut c, "dialect/text", "crates/taggart-cli/examples/sources/text.tg");
    record(&mut c, "mod:a", Content::Text("mod:a IS Module".into()));
    assert!(run_jobs(&mut c).is_empty(), "the LSP extractors read trees, and extractor:text declares no input");
    assert!(about(&mut c, "mod:a").is_empty());
}

#[test]
fn why_and_about_show_the_artifact_that_wrote_a_claim_and_taint_selects_it() {
    let mut c = text_on_files();
    record(&mut c, "mod:a", Content::Text("mod:a IS Module".into()));
    run_jobs(&mut c);
    let found = about(&mut c, "mod:a");
    let tool = found[0].stamps.get("extractor:text").cloned().unwrap_or_else(|| panic!("{found:#?}"));
    let fingerprint = tool.strip_prefix("sha256:").unwrap_or_else(|| panic!("a file:// artifact has no version: {tool}"));
    assert_eq!(fingerprint.len(), 64, "{tool}");

    let w = match ok(&mut c, Request::Why { claim: ClaimRef::Id(found[0].id.clone()), stamp: false }) {
        Reply::Why(w) => w,
        r => panic!("why: {r:?}"),
    };
    assert_eq!(w.stamps.get("extractor:text"), Some(&tool));

    let tainted = |c: &mut Local, source: &str| -> Vec<_> {
        claims(c, Request::Taint { source: source.into(), page: Page::default() }).into_iter().map(|r| r.id).collect()
    };
    assert!(tainted(&mut c, &format!("extractor:text@sha256:{}", &fingerprint[..12])).contains(&found[0].id));
    assert!(tainted(&mut c, "extractor:text").contains(&found[0].id));
    let other = if fingerprint.starts_with('0') { "1111" } else { "0000" };
    assert!(tainted(&mut c, &format!("extractor:text@sha256:{other}")).is_empty(), "another artifact wrote nothing");
}

#[test]
fn a_snapshot_runs_the_lsp_extractors_then_cluster() {
    let mut c = connect();
    install(&mut c, "dialect/code", "crates/taggart-testkit/fixtures/dialect-code.tg");
    install(&mut c, "kernel/cluster", "crates/taggart-cluster-laws/kernel-cluster.tg");
    let tree = taggart_runner::pack::pack(&root().join("crates/taggart-testkit/fixtures/ts-domains")).unwrap();
    record(&mut c, "app:shop", Content::from_bytes(tree));
    let outcomes = run_jobs(&mut c);
    let refused: Vec<_> = outcomes.iter().filter(|o| !o.is_committed()).collect();
    assert!(refused.is_empty(), "{refused:#?}");
    assert!(warnings(&mut c).is_empty(), "{:#?}", warnings(&mut c));

    let module = about(&mut c, "mod:app:shop/src/billing/tax.ts");
    let by = |r: &Resolved, source: &str| r.belief.sources.iter().any(|s| s == source);
    assert!(module.iter().any(|r| by(r, "extractor:lsp")), "extractor:lsp read the tree: {module:#?}");
    assert!(module.iter().any(|r| by(r, "extractor:cluster") && r.claim.relation == "IN"), "cluster ran after it: {module:#?}");
}
