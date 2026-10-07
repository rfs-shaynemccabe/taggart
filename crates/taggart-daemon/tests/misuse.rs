//! How `taggart/1` answers the mistakes a model driving it tends to make:
//! each is refused with a code and a hint, and changes nothing, or is
//! made harmless.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use taggart_daemon::{Local, Options, Service};
use taggart_model::key::{ClaimKey, KeyObject};
use taggart_model::ClaimId;
use taggart_wire::{
    self as wire, ClaimInput, ClaimRef, Class, Content, Error, ErrorCode, Hello, Outcome, Page, Reply, Request, Response, Status,
    Transport, View,
};

fn root() -> PathBuf {
    taggart_lawbuild::workspace_root()
}

/// Builds and publishes the law packages and sources once, unless
/// `cargo xtask test` already has; each store then boots `prebuilt` on them.
fn built() {
    static BUILT: OnceLock<()> = OnceLock::new();
    BUILT.get_or_init(|| {
        taggart_lawbuild::built_for_tests().expect("building the laws and sources");
    });
}

/// A connection to a fresh in-memory store, as the owner, at `tier`.
fn connect(tier: Class) -> Local {
    built();
    let mut options = Options::new(root());
    options.prebuilt = true;
    let mut local = Local::new(Service::boot(options).expect("booting"));
    let hello = Hello { protocol: wire::PROTOCOL.into(), client: "misuse".into(), principal: "user:owner".into(), tier };
    match local.call(Request::Hello(hello)).unwrap().into_result() {
        Ok(Reply::Welcome(w)) => assert_eq!(w.tier, tier),
        other => panic!("hello: {other:?}"),
    }
    local
}

fn send(c: &mut Local, r: Request) -> Response {
    c.call_finished(r).expect("the transport")
}

fn ok(c: &mut Local, r: Request) -> Reply {
    let op = r.op();
    send(c, r).into_result().unwrap_or_else(|e| panic!("{op}: {e}"))
}

fn fails(c: &mut Local, r: Request) -> Error {
    let op = r.op();
    match send(c, r).into_result() {
        Ok(reply) => panic!("{op} succeeded: {reply:?}"),
        Err(e) => e,
    }
}

fn write(c: &mut Local, text: &str) -> Vec<Outcome> {
    match ok(c, Request::Write { claims: vec![ClaimInput::Text(text.into())], stamp: false, request_key: None }) {
        Reply::Outcomes(os) => os,
        r => panic!("write: {r:?}"),
    }
}

/// Writes `text`, every claim of which the laws accept.
fn committed(c: &mut Local, text: &str) -> Vec<Outcome> {
    let os = write(c, text);
    assert!(os.iter().all(|o| o.is_committed()), "{os:?}");
    os
}

fn id(o: &Outcome) -> ClaimId {
    assert!(o.is_committed(), "{o:?}");
    o.id.clone().expect("a committed write's id")
}

fn head(c: &mut Local) -> u64 {
    match ok(c, Request::Head) {
        Reply::Head { seq } => seq,
        r => panic!("head: {r:?}"),
    }
}

fn install(c: &mut Local, label: &str, file: &str) {
    let text = std::fs::read_to_string(root().join(file)).unwrap();
    ok(c, Request::Install { label: label.into(), text, stamp: true });
}

fn observe(c: &mut Local, node: &str, content: &str) {
    ok(c, Request::RecordRevision { node: node.into(), rev: None, content: Content::Text(content.into()), stamp: false });
    ok(c, Request::Extract { extractor: "extractor:text".into(), node: node.into() });
}

fn dialects(c: &mut Local) {
    install(c, "dialect/code", "crates/taggart-testkit/fixtures/dialect-code.tg");
    install(c, "dialect/text", "crates/taggart-cli/examples/sources/text.tg");
}

fn about(c: &mut Local, node: &str, page: Page) -> (Vec<ClaimId>, usize, Option<String>) {
    match ok(c, Request::About { view: View::default(), node: node.into(), page }) {
        Reply::Claims(page) => (page.items.into_iter().map(|r| r.id).collect(), page.total, page.next_cursor),
        r => panic!("about: {r:?}"),
    }
}

#[test]
fn content_too_large_for_a_frame_goes_in_chunks() {
    let mut c = connect(Class::Operator);
    dialects(&mut c);
    let put = |c: &mut Local, text: &str| match ok(c, Request::PutChunk { content: Content::Text(text.into()) }) {
        Reply::Chunk { sha256, size } => {
            assert_eq!(size, text.len() as u64);
            sha256
        }
        r => panic!("put_chunk: {r:?}"),
    };
    let a = put(&mut c, "mod:a IS ");
    assert_eq!(put(&mut c, "mod:a IS "), a, "a chunk is named by its bytes, so putting it again does nothing more");
    let b = put(&mut c, "Module");
    let chunks = Content::Chunks(vec![a, b]);
    ok(&mut c, Request::RecordRevision { node: "mod:a".into(), rev: None, content: chunks.clone(), stamp: false });
    ok(&mut c, Request::Extract { extractor: "extractor:text".into(), node: "mod:a".into() });
    assert_eq!(about(&mut c, "mod:a", Page::default()).1, 1, "the chunks, joined in order, are the revision's content");

    let e = fails(&mut c, Request::RecordRevision { node: "mod:a".into(), rev: None, content: chunks, stamp: false });
    assert_eq!(e.code, ErrorCode::NotFound, "recording the content let go of its chunks");
    assert!(e.hint.as_deref().unwrap_or_default().contains("put_chunk"), "{e:?}");
    let e = fails(&mut c, Request::RecordRevision { node: "mod:a".into(), rev: None, content: Content::Chunks(vec!["ab".repeat(32)]), stamp: false });
    assert_eq!(e.code, ErrorCode::NotFound, "a chunk never put");
}

#[test]
fn hello_comes_first() {
    built();
    let mut options = Options::new(root());
    options.prebuilt = true;
    let mut c = Local::new(Service::boot(options).unwrap());
    let e = fails(&mut c, Request::Head);
    assert_eq!(e.code, ErrorCode::Protocol);
    assert!(e.hint.as_deref().unwrap_or_default().contains("hello"), "{e:?}");
    let wrong = Hello { protocol: "taggart/0".into(), client: "old".into(), principal: "user:owner".into(), tier: Class::Read };
    let e = fails(&mut c, Request::Hello(wrong));
    assert_eq!(e.code, ErrorCode::Protocol);
    assert!(e.message.contains("taggart/1"), "{e:?}");
}

#[test]
fn a_connection_cannot_exceed_its_tier() {
    let mut c = connect(Class::Write);
    let before = head(&mut c);
    for r in [
        Request::Install { label: "law/x".into(), text: "x:a MUST IS Thing".into(), stamp: false },
        Request::SetPrincipal { principal: "user:root".into() },
        Request::Tick { ticks: 1 },
        Request::RunJobs,
        Request::Reset,
    ] {
        let op = r.op();
        let e = fails(&mut c, r);
        assert_eq!(e.code, ErrorCode::Forbidden, "{op}: {e:?}");
        assert!(e.hint.is_some(), "{op}");
    }
    assert_eq!(head(&mut c), before, "nothing forbidden was done");
    write(&mut c, "x:a MUST IS Thing");
}

#[test]
fn an_ambiguous_reference_lists_its_candidates() {
    let mut c = connect(Class::Operator);
    // Two claims whose ids share their first four hex digits.
    let keyed = |i: usize| {
        let text = format!("n:{i} MUST IS Thing");
        let claim = taggart_syntax::parse_claims(&text).unwrap().remove(0).claim;
        let key = ClaimKey {
            subject: format!("n:{i}"),
            relation: "IS".into(),
            modality: claim.modality,
            object: KeyObject::Node("Thing".into()),
            contexts: vec![],
        };
        (text, key.id())
    };
    let mut by_prefix: BTreeMap<String, (String, ClaimId)> = BTreeMap::new();
    let (a, b) = (0..)
        .find_map(|i| {
            let (text, id) = keyed(i);
            by_prefix.insert(id.as_str()[..4].to_string(), (text.clone(), id.clone())).map(|earlier| (earlier, (text, id)))
        })
        .unwrap();
    let written: Vec<ClaimId> = committed(&mut c, &format!("{}\n{}", a.0, b.0)).iter().map(id).collect();
    assert_eq!(written, vec![a.1.clone(), b.1.clone()], "claim ids are the keys' digests");
    let prefix = a.1.as_str()[..4].to_string();
    let ids = written;

    let e = fails(&mut c, Request::Lookup { view: View::default(), claim: ClaimRef::Prefix(prefix.clone()), stamp: false });
    assert_eq!(e.code, ErrorCode::Ambiguous, "{e:?}");
    let named: Vec<ClaimId> = e.candidates.iter().map(|c| c.id.clone()).collect();
    assert!(ids.iter().all(|id| named.contains(id)), "{named:?}");
    assert!(e.candidates.iter().all(|c| c.id.as_str().starts_with(&prefix) && !c.text.is_empty()), "{:?}", e.candidates);

    let e = fails(&mut c, Request::Why { claim: ClaimRef::Prefix(prefix.clone()), stamp: false });
    assert_eq!(e.code, ErrorCode::Ambiguous);

    // A write takes the full id, never a prefix.
    let before = head(&mut c);
    let e = fails(
        &mut c,
        Request::Retract { id: Some(ClaimId(prefix)), claim: None, expect: None, stamp: false, request_key: None },
    );
    assert_eq!(e.code, ErrorCode::BadRequest);
    assert!(e.hint.as_deref().unwrap_or_default().contains("full"), "{e:?}");
    assert_eq!(head(&mut c), before);

    let one = ids[0].clone();
    match ok(&mut c, Request::Lookup { view: View::default(), claim: ClaimRef::Id(one.clone()), stamp: false }) {
        Reply::Found(f) => assert_eq!(f.id, one),
        r => panic!("{r:?}"),
    }
}

#[test]
fn claim_text_that_names_two_claims_lists_them() {
    let mut c = connect(Class::Operator);
    let direct = id(&committed(&mut c, "x:a MUST IS Thing")[0]);
    let before = head(&mut c);
    // Installed, the same claim carries `@kernel:dialect/x`, a key of its own.
    ok(&mut c, Request::Install { label: "dialect/x".into(), text: "x:a MUST IS Thing\n".into(), stamp: false });
    let text = || ClaimRef::Text("x:a MUST IS Thing".into());

    let e = fails(&mut c, Request::Lookup { view: View::default(), claim: text(), stamp: false });
    assert_eq!(e.code, ErrorCode::Ambiguous, "{e:?}");
    assert_eq!(e.candidates.len(), 2, "{:?}", e.candidates);
    assert!(e.candidates.iter().any(|k| k.id == direct));
    assert!(e.candidates.iter().any(|k| k.text.contains("@kernel:dialect/x")), "{:?}", e.candidates);
    assert_eq!(fails(&mut c, Request::Why { claim: text(), stamp: false }).code, ErrorCode::Ambiguous);

    // As of before the install, the text names one claim.
    let then = View { branch: None, as_of: Some(before) };
    let r = send(&mut c, Request::Lookup { view: then, claim: text(), stamp: false });
    assert_eq!(r.view.as_ref().map(|v| v.as_of), Some(Some(before)), "{r:?}");
    match r.into_result() {
        Ok(Reply::Found(f)) => assert_eq!(f.id, direct),
        other => panic!("{other:?}"),
    }
}

#[test]
fn check_says_what_writes_would_get_and_writes_nothing() {
    let mut c = connect(Class::Operator);
    dialects(&mut c);
    committed(&mut c, "cap:y MUST IS Capability");
    observe(&mut c, "mod:a", "mod:a IS Module");
    let before = head(&mut c);
    let text = "mod:a MUST REQUIRES cap:y\nmod:a LIKELY REQUIRES cap:y\ncap:y REQUIRES mod:a\nmod:a REQIRES cap:y\n";
    let checked = match ok(&mut c, Request::Check { text: text.into(), principal: Some("agent:eve".into()), stamp: false }) {
        Reply::Checked(v) => v,
        r => panic!("check: {r:?}"),
    };
    let lines: Vec<(u32, Status, Option<&str>)> =
        checked.iter().map(|k| (k.span.line, k.outcome.status, k.outcome.law.as_deref())).collect();
    assert_eq!(
        lines,
        [
            (1, Status::CommittedWithChanges, None),
            (2, Status::Committed, None),
            (3, Status::Refused, Some("law/admits")),
            (4, Status::Refused, Some("law/admits")),
        ]
    );
    assert!(checked[0].outcome.changes[0].contains("law/normative-write"), "{:?}", checked[0].outcome);
    assert!(checked[3].outcome.hints[0].contains("did you mean REQUIRES"), "{:?}", checked[3].outcome);
    assert_eq!(head(&mut c), before, "a check writes nothing");
    match ok(&mut c, Request::Held { page: Page::default() }) {
        Reply::Held(page) => assert_eq!(page.total, 0),
        r => panic!("held: {r:?}"),
    }
    let e = fails(&mut c, Request::Check { text: "mod:a MUST".into(), principal: None, stamp: false });
    assert_eq!(e.code, ErrorCode::BadRequest);
}

#[test]
fn every_read_says_which_view_it_answered_in() {
    let mut c = connect(Class::Operator);
    committed(&mut c, "x:a MUST IS Thing");
    let now = head(&mut c);
    let r = send(&mut c, Request::Query { pattern: "?x MUST IS Thing".into(), stamp: false, page: Page::default() });
    assert_eq!(r.view, Some(wire::EffectiveView { branch: None, as_of: None, head: now }), "a head-only read");
    let at = View { branch: None, as_of: Some(now - 1) };
    let r = send(
        &mut c,
        Request::Find { view: at, subject: "x:a".into(), relation: "IS".into(), object: "Thing".into(), page: Page::default() },
    );
    assert_eq!(r.view, Some(wire::EffectiveView { branch: None, as_of: Some(now - 1), head: now }));
    let w = send(&mut c, Request::Write { claims: vec![ClaimInput::Text("x:b MUST IS Thing".into())], stamp: false, request_key: None });
    assert_eq!(w.view, None, "a write is not a read");
}

#[test]
fn log_pages_read_where_the_first_did() {
    let mut c = connect(Class::Operator);
    let page = |cursor| Request::Log { tail: Some(5), page: Page { limit: Some(2), cursor } };
    let log = |c: &mut Local, r| match ok(c, r) {
        Reply::Log(p) => p,
        r => panic!("{r:?}"),
    };
    let first = log(&mut c, page(None));
    assert_eq!((first.items.len(), first.total), (2, 5));
    let last = first.items.last().unwrap().seq;
    committed(&mut c, "x:a MUST IS Thing");
    let second = log(&mut c, page(first.next_cursor));
    assert_eq!((second.items.len(), second.total), (2, 5), "the write between pages is not in them");
    assert!(second.items[0].seq > last);
    let third = log(&mut c, page(second.next_cursor));
    assert_eq!((third.items.len(), third.next_cursor), (1, None));
    let now = head(&mut c);
    assert!(third.items[0].seq < now);
    let all = log(&mut c, Request::Log { tail: None, page: Page::default() });
    assert_eq!(all.total, now as usize, "no tail is the whole log");
    assert_eq!(all.items.len(), all.total.min(taggart_daemon::paging::DEFAULT_LIMIT), "a page at a time");
}

#[test]
fn retracting_claim_text_nothing_live_matches_retracts_nothing() {
    let mut c = connect(Class::Operator);
    committed(&mut c, "x:a MUST IS Thing");
    let before = head(&mut c);
    for text in ["x:b MUST IS Thing", "x:a SHOULD IS Thing"] {
        let e = fails(
            &mut c,
            Request::Retract { id: None, claim: Some(ClaimInput::Text(text.into())), expect: None, stamp: false, request_key: None },
        );
        assert_eq!(e.code, ErrorCode::NotFound, "{text}: {e:?}");
        assert!(e.hint.as_deref().unwrap_or_default().contains("by its id"), "{e:?}");
    }
    assert_eq!(head(&mut c), before);
    let r = Request::Retract { id: None, claim: Some(ClaimInput::Text("x:a MUST IS Thing".into())), expect: None, stamp: false, request_key: None };
    match ok(&mut c, r) {
        Reply::Outcomes(os) => assert!(os[0].is_committed(), "{os:?}"),
        r => panic!("{r:?}"),
    }
}

#[test]
fn a_retraction_that_expects_another_claim_retracts_nothing() {
    let mut c = connect(Class::Operator);
    let a = id(&write(&mut c, "x:a MUST IS Thing")[0]);
    write(&mut c, "x:b MUST IS Thing");
    let before = head(&mut c);
    let e = fails(
        &mut c,
        Request::Retract {
            id: Some(a.clone()),
            claim: None,
            expect: Some("x:b MUST IS Thing".into()),
            stamp: false,
            request_key: None,
        },
    );
    assert_eq!(e.code, ErrorCode::BadRequest);
    assert!(e.message.contains("x:a MUST IS Thing"), "{e:?}");
    assert!(e.hint.as_deref().unwrap_or_default().contains("nothing was retracted"), "{e:?}");
    assert_eq!(head(&mut c), before);
    assert_eq!(about(&mut c, "x:a", Page::default()).0, vec![a.clone()]);

    let e = fails(
        &mut c,
        Request::Retract {
            id: Some(a.clone()),
            claim: Some(ClaimInput::Text("x:a MUST IS Thing".into())),
            expect: None,
            stamp: false,
            request_key: None,
        },
    );
    assert_eq!(e.code, ErrorCode::BadRequest, "an id and a claim");

    let os = match ok(
        &mut c,
        Request::Retract { id: Some(a), claim: None, expect: Some("x:a MUST IS Thing".into()), stamp: false, request_key: None },
    ) {
        Reply::Outcomes(os) => os,
        r => panic!("{r:?}"),
    };
    assert_eq!(os[0].status, Status::Committed, "{os:?}");
    assert!(about(&mut c, "x:a", Page::default()).0.is_empty());
}

#[test]
fn a_refresh_from_an_old_basis_is_stale() {
    let mut c = connect(Class::Operator);
    dialects(&mut c);
    install(&mut c, "kernel/cluster", "crates/taggart-cluster-laws/kernel-cluster.tg");
    install(&mut c, "kernel/generative", "crates/taggart-generative-laws/kernel-generative.tg");
    install(&mut c, "dialect/summaries", "crates/taggart-testkit/fixtures/dialect-summaries.tg");
    let basis = |c: &mut Local| match ok(c, Request::Freshness { node: "Summary[mod:tax]".into() }) {
        Reply::Freshness { freshness, .. } => freshness.basis,
        r => panic!("{r:?}"),
    };
    observe(&mut c, "mod:tax", "mod:tax IS Module\n; computes invoice tax totals");
    let old = basis(&mut c);
    observe(&mut c, "mod:tax", "mod:tax IS Module\n; computes invoice tax totals and refunds");
    let new = basis(&mut c);
    assert_ne!(old, new);
    ok(&mut c, Request::SetPrincipal { principal: "agent:bob".into() });

    let content = Content::Text(r#"{"summary": "Computes invoice tax totals"}"#.into());
    let before = head(&mut c);
    let e = fails(
        &mut c,
        Request::Refresh { node: "Summary[mod:tax]".into(), basis: old, content: content.clone(), request_key: None },
    );
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
    assert!(e.hint.as_deref().unwrap_or_default().contains("recompute"), "{e:?}");
    assert_eq!(head(&mut c), before);

    match ok(&mut c, Request::Refresh { node: "Summary[mod:tax]".into(), basis: new, content, request_key: None }) {
        Reply::Outcomes(os) => assert!(os.iter().all(|o| o.is_committed()), "{os:?}"),
        r => panic!("{r:?}"),
    }
}

#[test]
fn later_pages_read_where_the_first_did() {
    let mut c = connect(Class::Operator);
    let types: Vec<String> = (1..=6).map(|i| format!("T{i} MUST IS Type")).collect();
    committed(&mut c, &types.join("\n"));
    let text: Vec<String> = (1..=5).map(|i| format!("x:a MUST IS T{i}")).collect();
    committed(&mut c, &text.join("\n"));
    let page = |cursor| Page { limit: Some(2), cursor };
    let (first, total, cursor) = about(&mut c, "x:a", page(None));
    assert_eq!((first.len(), total), (2, 3), "a keyed read counts what it has found, and one more");
    committed(&mut c, "x:a MUST IS T6");
    let (second, total, cursor) = about(&mut c, "x:a", page(cursor));
    assert_eq!((second.len(), total), (2, 5), "pinned to the first page's head");
    let (third, total, cursor) = about(&mut c, "x:a", page(cursor));
    assert_eq!((third.len(), total, cursor), (1, 5, None));
    let mut seen: Vec<ClaimId> = first.into_iter().chain(second).chain(third).collect();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 5);
    assert_eq!(about(&mut c, "x:a", Page::default()).1, 6, "a default page holds them all, now");

    // A query's rows are kept for its later pages, so they read where the
    // first did even after the store moves.
    let types = |cursor| Request::Query { pattern: "?t MUST IS Type".into(), stamp: false, page: Page { limit: Some(1), cursor } };
    let (cursor, total) = match ok(&mut c, types(None)) {
        Reply::Matches(p) => (p.next_cursor.expect("the kernel declares more than one type"), p.total),
        r => panic!("{r:?}"),
    };
    committed(&mut c, "T7 MUST IS Type");
    match ok(&mut c, types(Some(cursor.clone()))) {
        Reply::Matches(p) => assert_eq!((p.items.len(), p.total), (1, total), "the kept rows, not the new head's"),
        r => panic!("{r:?}"),
    }

    // Once its scan is gone, a cursor from before the store moved is stale.
    let at = |c: &mut Local| match ok(c, Request::Head) {
        Reply::Head { seq } => seq,
        r => panic!("{r:?}"),
    };
    let gone = |as_of: u64| {
        use base64::Engine as _;
        let body = format!(r#"{{"op":"query","as_of":{as_of},"key":"1","served":1,"scan":"gone"}}"#);
        format!("v2.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(body))
    };
    let head = at(&mut c);
    assert!(matches!(ok(&mut c, types(Some(gone(head)))), Reply::Matches(_)), "at the same head, the rows are found again");
    let e = fails(&mut c, types(Some(gone(head - 1))));
    assert_eq!(e.code, ErrorCode::Stale);
    assert!(e.retryable);

    let e = fails(&mut c, types(Some("soon".into())));
    assert_eq!(e.code, ErrorCode::BadRequest);
    let e = fails(&mut c, types(Some("1@4".into())));
    assert!(e.hint.as_deref().is_some_and(|h| h.contains("first page")), "an old cursor says to start again: {e:?}");
    let e = fails(&mut c, Request::Rules { page: Page { limit: None, cursor: Some(cursor) } });
    assert!(e.message.contains("continues `query`"), "{e:?}");
}

#[test]
fn a_page_is_bounded_and_a_taint_walk_goes_as_far_as_its_pages() {
    let mut c = connect(Class::Operator);
    let types: Vec<String> = (0..600).map(|i| format!("x:n{i:03} MUST IS Thing")).collect();
    committed(&mut c, &types.join("\n"));
    let find = |cursor| Request::Find { view: View::default(), subject: "x:n000".into(), relation: "IS".into(), object: "Thing".into(), page: Page { limit: None, cursor } };
    assert!(matches!(ok(&mut c, find(None)), Reply::Claims(p) if p.items.len() == 1));
    let rows = |c: &mut Local, page| match ok(c, Request::Query { pattern: "?x MUST IS Thing".into(), stamp: false, page }) {
        Reply::Matches(p) => p,
        r => panic!("{r:?}"),
    };
    let first = rows(&mut c, Page::default());
    assert_eq!((first.items.len(), first.total), (500, 600), "500 by default");
    let rest = rows(&mut c, Page { limit: Some(100_000), cursor: first.next_cursor });
    assert_eq!((rest.items.len(), rest.next_cursor), (100, None));
    let big = rows(&mut c, Page { limit: Some(100_000), cursor: None });
    assert_eq!(big.items.len(), 600, "under the most a page may hold");

    let taint = |c: &mut Local, cursor| match ok(c, Request::Taint { source: "user:owner".into(), page: Page { limit: Some(250), cursor } }) {
        Reply::Claims(p) => p,
        r => panic!("{r:?}"),
    };
    let mut seen = Vec::new();
    let mut page = taint(&mut c, None);
    loop {
        seen.extend(page.items.iter().map(|r| r.id.clone()));
        let Some(next) = page.next_cursor.clone() else { break };
        assert!(!page.complete || page.total >= seen.len());
        page = taint(&mut c, Some(next));
    }
    assert!(page.complete);
    assert_eq!(page.total, seen.len());
    let whole: Vec<ClaimId> = match ok(&mut c, Request::Taint { source: "user:owner".into(), page: Page { limit: Some(5_000), cursor: None } }) {
        Reply::Claims(p) => p.items.into_iter().map(|r| r.id).collect(),
        r => panic!("{r:?}"),
    };
    assert_eq!(seen, whole, "pages walk the closure in the order one page lists it");
    assert!(seen.len() >= 600);
}

#[test]
fn a_resent_write_is_answered_once() {
    let mut c = connect(Class::Operator);
    let request = |key: &str| Request::Write {
        claims: vec![ClaimInput::Text("x:a MUST IS Thing".into())],
        stamp: false,
        request_key: Some(key.into()),
    };
    let first = send(&mut c, request("k1"));
    assert!(!first.replayed);
    let after = head(&mut c);
    let again = send(&mut c, request("k1"));
    assert!(again.replayed);
    assert_eq!(again.result, first.result);
    assert_eq!(head(&mut c), after, "the resend wrote nothing");

    // A key is the principal's own.
    ok(&mut c, Request::SetPrincipal { principal: "agent:bob".into() });
    assert!(!send(&mut c, request("k1")).replayed);
}

#[test]
fn placeholders_are_stamped_only_when_asked() {
    let mut c = connect(Class::Operator);
    let text = "x:a MUST HAS pin: `{{claim-text-process}}`";
    let plain = match ok(&mut c, Request::Write { claims: vec![ClaimInput::Text(text.into())], stamp: false, request_key: None }) {
        Reply::Outcomes(os) => os,
        r => panic!("{r:?}"),
    };
    let stamped = match ok(&mut c, Request::Write { claims: vec![ClaimInput::Text(text.into())], stamp: true, request_key: None }) {
        Reply::Outcomes(os) => os,
        r => panic!("{r:?}"),
    };
    let shown = |os: &[Outcome]| format!("{:?}", os[0].submitted);
    assert!(shown(&plain).contains("{{claim-text-process}}"), "{}", shown(&plain));
    assert!(!shown(&stamped).contains("{{"), "{}", shown(&stamped));
}

#[test]
fn a_string_as_of_is_a_bad_request_with_a_hint() {
    let line = r#"{"id":7,"op":"find","params":{"view":{"as_of":"yesterday"},"subject":"x:a","relation":"IS","object":"Thing"}}"#;
    let (id, e) = wire::decode_request(line).expect_err("as_of is a number");
    assert_eq!((id, e.code), (7, ErrorCode::BadRequest));
    assert!(e.hint.as_deref().unwrap_or_default().contains("head"), "{e:?}");
}

#[test]
fn a_write_the_laws_change_says_how() {
    let mut c = connect(Class::Operator);
    dialects(&mut c);
    write(&mut c, "cap:y MUST IS Capability");
    observe(&mut c, "mod:a", "mod:a IS Module");
    ok(&mut c, Request::SetPrincipal { principal: "agent:eve".into() });
    let os = write(&mut c, "mod:a MUST REQUIRES cap:y");
    let o = &os[0];
    assert_eq!(o.status, Status::CommittedWithChanges, "{o:?}");
    assert!(o.changes.iter().any(|c| c.contains("law/normative-write")), "{o:?}");
    assert!(o.judged.iter().any(|j| j.law == "law/normative-write"), "{o:?}");

    let os = write(&mut c, "mod:a LIKELY REQUIRE cap:y");
    assert_eq!(os[0].status, Status::Refused);
    assert!(os[0].hints.iter().any(|h| h.contains("did you mean REQUIRES")), "{:?}", os[0]);
}
