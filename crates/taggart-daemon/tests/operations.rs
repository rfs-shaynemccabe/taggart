//! Operations through taggartd over a store file: an extraction in batches
//! commits as it goes, waits while paused, is stopped once paused past its
//! grace and resumes from its checkpoint, retracts nothing until it
//! finishes, can be cancelled, and carries on after the daemon restarts; a
//! queued extraction that fails is tried again before it is reported.

use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use taggart_daemon::{server, Options, Service};
use taggart_wire::{self as wire, ClaimInput, Class, Client, Content, Hello, OpInfo, OpStatus, Page, Reply, Request, Transport, View};

fn root() -> PathBuf {
    taggart_lawbuild::workspace_root()
}

const SOURCE: &str = "\
extractor:batch MUST IS Extractor
  HAS implementation: `file://target/sources/batch-text-process@sha256:{{batch-text-process}}`
  HAS anchor: artifact
  HAS config: `40`
  EMITS IS
IS MUST ASSERTED-BY extractor:batch @modality:observed
";

fn boot(store: &Path, socket: &Path) -> JoinHandle<()> {
    let (store, socket) = (store.to_path_buf(), socket.to_path_buf());
    std::thread::spawn(move || {
        let mut options = Options::new(root());
        options.prebuilt = true;
        options.store = Some(store);
        let mut service = Service::boot(options).expect("booting");
        server::serve(&mut service, &socket, None).unwrap();
    })
}

fn connect(socket: &Path) -> Client {
    let hello = Hello { protocol: wire::PROTOCOL.into(), client: "operations".into(), principal: "user:owner".into(), tier: Class::Operator };
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match Client::connect(socket, hello.clone()) {
            Ok(c) => return c,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => panic!("connecting: {e}"),
        }
    }
}

fn ok(c: &mut Client, r: Request) -> Reply {
    let op = r.op();
    c.call(r).expect("the transport").into_result().unwrap_or_else(|e| panic!("{op}: {e}"))
}

fn record(c: &mut Client, node: &str, text: &str) {
    ok(c, Request::RecordRevision { node: node.into(), rev: None, content: Content::Text(text.into()), stamp: false });
}

fn start(c: &mut Client, r: Request) -> OpInfo {
    match ok(c, r) {
        Reply::Started(op) => op,
        r => panic!("started: {r:?}"),
    }
}

fn op(c: &mut Client, r: Request) -> OpInfo {
    match ok(c, r) {
        Reply::Operation(op) => op,
        r => panic!("operation: {r:?}"),
    }
}

/// Polls operation `id` until `until` holds of it.
fn until(c: &mut Client, id: u64, what: &str, until: impl Fn(&OpInfo) -> bool) -> OpInfo {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let o = op(c, Request::Operation { id });
        if until(&o) {
            return o;
        }
        assert!(Instant::now() < deadline, "operation {id} never {what}: {o:?}");
        assert!(!o.status.finished() || what == "finished", "operation {id} finished before it {what}: {o:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn finished(c: &mut Client, id: u64) -> OpInfo {
    until(c, id, "finished", |o| o.status.finished())
}

fn has(c: &mut Client, node: &str) -> bool {
    let r = Request::Find { view: View::default(), subject: node.into(), relation: "IS".into(), object: "Module".into(), page: Page::default() };
    match ok(c, r) {
        Reply::Claims(p) => !p.items.is_empty(),
        r => panic!("find: {r:?}"),
    }
}

fn lines(names: impl Iterator<Item = String>) -> String {
    names.map(|n| format!("{n} IS Module\n")).collect()
}

fn xs(range: std::ops::Range<usize>) -> impl Iterator<Item = String> {
    range.map(|i| format!("mod:x{i}"))
}

fn ys(range: std::ops::Range<usize>) -> impl Iterator<Item = String> {
    range.map(|i| format!("mod:y{i}"))
}

fn extract() -> Request {
    Request::Extract { extractor: "extractor:batch".into(), node: "file:list".into() }
}

#[test]
fn an_extraction_is_an_operation_that_pauses_resumes_cancels_and_outlives_its_daemon() {
    taggart_lawbuild::built_for_tests().expect("building the laws and sources");
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("TAGGART_RUNTIME_DIR", dir.path().join("run"));
    std::env::set_var("TAGGARTD_PAUSE_GRACE_MS", "400");
    std::env::set_var("TAGGARTD_RETRY_BACKOFF_MS", "10");
    let store = dir.path().join("store.db");
    let socket = server::socket(&store).unwrap();
    let daemon = boot(&store, &socket);
    let mut c = connect(&socket);
    let dialect = std::fs::read_to_string(root().join("crates/taggart-testkit/fixtures/dialect-code.tg")).unwrap();
    ok(&mut c, Request::Install { label: "dialect/code".into(), text: dialect, stamp: true });
    ok(&mut c, Request::Install { label: "sources/batch".into(), text: SOURCE.into(), stamp: true });

    // r1: twenty claims, one batch each. Paused, it commits no more and
    // holds its extractor; past the grace the extractor is stopped, and
    // resuming relaunches it after the last batch committed.
    record(&mut c, "file:list", &lines(xs(0..20)));
    let first = start(&mut c, extract());
    assert_eq!((first.kind.as_str(), first.status), ("extract", OpStatus::Running));
    let again = start(&mut c, extract());
    assert_eq!(again.id, first.id, "asking again while it runs answers the same operation");
    let at = until(&mut c, first.id, "committed 3 batches", |o| o.progress.done >= 3);
    assert!(has(&mut c, "mod:x0"), "a batch is committed, and read, before the run finishes: {at:?}");
    let paused = op(&mut c, Request::Pause { id: first.id });
    assert_eq!(paused.status, OpStatus::Paused);
    std::thread::sleep(Duration::from_millis(150));
    let held = op(&mut c, Request::Operation { id: first.id }).progress.done;
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(op(&mut c, Request::Operation { id: first.id }).progress.done, held, "a paused extraction commits nothing more");
    assert!(!has(&mut c, "mod:x19"));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(op(&mut c, Request::Resume { id: first.id }).status, OpStatus::Running);
    let done = finished(&mut c, first.id);
    assert_eq!(done.status, OpStatus::Done, "{done:?}");
    match done.result.as_deref() {
        Some(Reply::Report(r)) => {
            assert_eq!(r.outcomes.len(), 20, "each line once, though the extractor was stopped and relaunched: {r:?}");
            assert!(r.outcomes.iter().all(|o| o.is_committed()), "{r:?}");
        }
        r => panic!("report: {r:?}"),
    }
    assert!(xs(0..20).all(|n| has(&mut c, &n)));

    // r2 drops x10..x19: nothing is retracted until the run finishes.
    record(&mut c, "file:list", &lines(xs(0..10).chain(ys(0..10))));
    let second = start(&mut c, extract());
    until(&mut c, second.id, "reached the new lines", |o| o.progress.done >= 12);
    op(&mut c, Request::Pause { id: second.id });
    assert!(has(&mut c, "mod:y0") && has(&mut c, "mod:x15"), "what r2 drops stays until its run finishes");
    op(&mut c, Request::Resume { id: second.id });
    match finished(&mut c, second.id).result.as_deref() {
        Some(Reply::Report(r)) => assert_eq!(r.retracted.len(), 10, "{r:?}"),
        r => panic!("report: {r:?}"),
    }
    assert!(!has(&mut c, "mod:x15") && has(&mut c, "mod:y9"));

    // r3 brings x10..x19 back. Cancelled, the run retracts nothing and
    // leaves its committed batches; run again, it finishes.
    record(&mut c, "file:list", &lines(xs(0..20)));
    let third = start(&mut c, extract());
    until(&mut c, third.id, "committed 2 batches", |o| o.progress.done >= 2);
    assert_eq!(op(&mut c, Request::Cancel { id: third.id }).status, OpStatus::Cancelled);
    assert!(has(&mut c, "mod:y0"), "a cancelled run retracts nothing");
    let e = c.call(Request::Resume { id: third.id }).unwrap().into_result().unwrap_err();
    assert!(e.message.contains("cancelled"), "{e:?}");
    let fourth = start(&mut c, extract());
    assert_ne!(fourth.id, third.id);
    assert_eq!(finished(&mut c, fourth.id).status, OpStatus::Done);
    assert!(has(&mut c, "mod:x15") && !has(&mut c, "mod:y0"));

    // r4 is r2 again. The daemon stops mid-run; the next one carries on.
    record(&mut c, "file:list", &lines(xs(0..10).chain(ys(0..10))));
    let fifth = start(&mut c, extract());
    until(&mut c, fifth.id, "committed 3 batches", |o| o.progress.done >= 3);
    ok(&mut c, Request::Shutdown);
    daemon.join().unwrap();
    let daemon = boot(&store, &socket);
    let mut c = connect(&socket);
    let listed = match ok(&mut c, Request::Operations { page: Page::default() }) {
        Reply::Operations(p) => p.items,
        r => panic!("operations: {r:?}"),
    };
    assert_eq!(listed.first().map(|o| o.id), Some(fifth.id), "newest first: {listed:?}");
    assert_eq!(finished(&mut c, fifth.id).status, OpStatus::Done);
    assert!(has(&mut c, "mod:y0") && !has(&mut c, "mod:x15"), "the resumed run finished as an uninterrupted one would");

    // A queued extraction that fails is tried again, then reported once.
    let input = Request::Write { claims: vec![ClaimInput::Text("extractor:batch MUST HAS input: File".into())], stamp: false, request_key: None };
    ok(&mut c, input);
    ok(&mut c, Request::RecordRevision { node: "file:bad".into(), rev: None, content: Content::Base64("//4=".into()), stamp: false });
    let jobs = start(&mut c, Request::RunJobs);
    let done = finished(&mut c, jobs.id);
    assert_eq!(done.status, OpStatus::Done, "{done:?}");
    let failed: Vec<_> = done.notes.iter().filter(|n| n.text.contains("extractor:batch failed on file:bad")).collect();
    assert_eq!(failed.len(), 1, "{:?}", done.notes);

    ok(&mut c, Request::Shutdown);
    daemon.join().unwrap();
}
