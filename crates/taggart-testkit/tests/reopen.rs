//! Reopening a store (ARCHITECTURE D10): each scenario runs on a SQLite file three
//! times, kept open throughout, closed and reopened midway, and crashed
//! midway. A reopened store is the one that closed, and what follows
//! writes the same log as a store that never closed.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;

use taggart_testkit::taggart_engine::{Engine, Producer, ProducerOutput, Produced, RefreshContract, SubmitOutcome, DAY};
use taggart_testkit::taggart_model::io::RevPoint;
use taggart_testkit::taggart_model::Modality::{Empirical, Observed};
use taggart_testkit::taggart_model::{Claim, Write};
use taggart_testkit::taggart_ports::{Backend, LogPort, ProjectionPort, QueuePort};
use taggart_testkit::taggart_runner::scratch;
use taggart_testkit::taggart_sqlite::Sqlite;
use taggart_testkit::{claim, Harness, OWNER};

type H = Harness<Sqlite>;

/// Everything a reopened store must hold as it was: the log, liveness, the
/// queue, and the engine's working state.
fn snapshot<B: Backend>(e: &Engine<B>) -> String {
    let s = e.stores();
    let mut out = String::new();
    for (seq, r) in s.log.since(0) {
        let _ = writeln!(out, "log {seq} {r:?}");
    }
    let _ = writeln!(out, "live {:?}", s.projection.live());
    let _ = writeln!(out, "jobs {:?}", s.queue.pending());
    let _ = writeln!(out, "held {:?}", e.held());
    let _ = writeln!(out, "blocked {:?}", e.blocked());
    let _ = writeln!(out, "calls {:?}", e.calls());
    let _ = writeln!(out, "rules {:?}", e.rules());
    let _ = writeln!(out, "laws {:?}", e.laws());
    let _ = writeln!(out, "derived {:?}", e.derived_nodes());
    let _ = writeln!(out, "stale {:?}", e.stale_nodes());
    out
}

/// Panics at the first line where `got` and `want` differ.
fn same(what: &str, got: &str, want: &str) {
    if got == want {
        return;
    }
    let (g, w): (Vec<&str>, Vec<&str>) = (got.lines().collect(), want.lines().collect());
    let at = g.iter().zip(&w).position(|(a, b)| a != b).unwrap_or(g.len().min(w.len()));
    panic!(
        "{what}: differs at line {at} of {} vs {}\n--- got\n{}\n--- want\n{}",
        g.len(),
        w.len(),
        g.get(at).unwrap_or(&"<end>"),
        w.get(at).unwrap_or(&"<end>")
    );
}

#[derive(Clone, Copy, Debug)]
enum Close {
    Reopen,
    Crash,
}

fn run(name: &str, close: Option<Close>, setup: fn(H) -> H, before: fn(&mut H), after: fn(&mut H)) -> String {
    let path = scratch(name).join("store.db");
    let mut h = setup(Harness::sqlite(&path));
    before(&mut h);
    if let Some(close) = close {
        let at_close = snapshot(&h.engine);
        let mismatches = h.engine.replay().expect("replay").mismatches(&h.engine);
        let head = h.engine.stores().log.head();
        h = match close {
            Close::Reopen => h.reopen(),
            Close::Crash => h.crash(),
        };
        assert_eq!(h.engine.stores().log.head(), head, "{close:?}: reopening appends nothing to the log");
        same(&format!("{name}: the store after {close:?}"), &snapshot(&h.engine), &at_close);
        assert_eq!(h.engine.replay().expect("replay").mismatches(&h.engine), mismatches, "{close:?}");
    }
    after(&mut h);
    snapshot(&h.engine)
}

/// Runs `before` then `after`, straight through and with the store closed
/// between them, and compares.
fn differential(name: &str, setup: fn(H) -> H, before: fn(&mut H), after: fn(&mut H)) {
    let kept = run(name, None, setup, before, after);
    for close in [Close::Reopen, Close::Crash] {
        let closed = run(name, Some(close), setup, before, after);
        same(&format!("{name}: {close:?} midway, then the rest"), &closed, &kept);
    }
}

fn code(h: H) -> H {
    h.with_genesis().with_dialect().with_capabilities()
}

#[test]
fn rules_and_what_they_derived() {
    differential(
        "reopen-rules",
        code,
        |h| {
            h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x");
            h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
            assert!(h.holds("mod:a", Observed, "DEPENDS-ON", "mod:b"));
        },
        |h| {
            assert!(h.engine.rules().contains(&"rule/satisfaction".to_string()), "{:?}", h.engine.rules());
            h.observe("mod:b", "mod:b IS Module");
            assert!(!h.holds("mod:a", Observed, "DEPENDS-ON", "mod:b"), "the firing was remembered, and undone");
            h.observe("mod:c", "mod:c IS Module\nmod:c PROVIDES cap:x");
            assert!(h.holds("mod:a", Observed, "DEPENDS-ON", "mod:c"), "the rule still fires");
        },
    );
}

#[test]
fn held_review_items_and_the_budget() {
    differential(
        "reopen-held",
        code,
        |h| {
            h.declare("mod:a MUST IS Module");
            assert!(h.say_one(OWNER, "policy/default-resolution MUST HAS review-budget: 2").is_committed());
            h.say("agent:bob", "mod:a LIKELY PROVIDES cap:x\nmod:a LIKELY PROVIDES cap:y\nmod:a LIKELY PROVIDES cap:z @ 60%");
            assert_eq!(h.engine.review_queue("review:agent:bob").len(), 1);
        },
        |h| {
            assert_eq!(h.engine.review_queue("review:agent:bob").len(), 1);
            assert!(h.engine.run_jobs().iter().all(|o| !o.is_committed()), "the budget has not refilled");
            h.engine.advance_clock(DAY);
            assert!(h.engine.run_jobs().iter().any(|o| o.is_committed()));
            assert!(h.engine.review_queue("review:agent:bob").is_empty());
        },
    );
}

const GATE: &str = "law/gate MUST IS Law
  HAS hook: admit
  HAS stratum: 3
  HAS matches: `writes using IMPLEMENTS`
  HAS implementation: `@rfsmart/taggart-test-laws@0.1.0#law/test-gate@sha256:{{test-laws}}`
";

#[test]
fn writes_blocked_on_a_missing_law() {
    differential(
        "reopen-blocked",
        |h| h.with_genesis().with_dialect(),
        |h| {
            let artifact = h.provide_test_laws();
            h.install("dialect/gate", GATE);
            h.declare("IPayment MUST IS Interface");
            h.source.remove(&artifact);
            h.engine.evict_artifact(&artifact).expect("evicting the artifact");
            let report = h.observe("PaymentAdapter", "PaymentAdapter IS Class\nPaymentAdapter IMPLEMENTS IPayment");
            assert!(matches!(&report.outcomes[1], SubmitOutcome::Blocked { .. }));
            assert!(matches!(h.say_one("agent:bob", "PaymentAdapter LIKELY IMPLEMENTS IPayment"), SubmitOutcome::Blocked { .. }));
            assert!(h.engine.run_jobs().is_empty(), "still missing: the retry backs off");
        },
        |h| {
            assert_eq!(h.engine.blocked().len(), 2);
            assert_eq!(h.engine.law_resolved("law/gate"), Some(false));
            h.provide_test_laws();
            assert!(h.engine.run_jobs().is_empty(), "not before the backoff");
            h.engine.advance_clock(10);
            let released = h.engine.run_jobs();
            assert_eq!(released.len(), 2, "{released:#?}");
            assert!(released.iter().all(|o| o.is_committed()), "{released:#?}");
            assert!(h.engine.blocked().is_empty());
        },
    );
}

#[test]
fn extractor_runs_and_closed_world_absence() {
    differential(
        "reopen-absence",
        |h| {
            let mut h = code(h);
            h.declare("PaymentAdapter MUST IS Class\nIPayment MUST IS Interface");
            h
        },
        |h| {
            h.say(OWNER, "PaymentAdapter MUST IMPLEMENTS IPayment");
            h.observe("PaymentAdapter", "PaymentAdapter IS Class");
            let norm = h.id_of("PaymentAdapter MUST IMPLEMENTS IPayment");
            assert_eq!(h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm).len(), 1);
        },
        |h| {
            let norm = h.id_of("PaymentAdapter MUST IMPLEMENTS IPayment");
            assert!(h.engine.last_run("extractor:lsp", "PaymentAdapter").is_some());
            assert_eq!(h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm).len(), 1);
            h.observe("PaymentAdapter", "PaymentAdapter IS Class\nPaymentAdapter IMPLEMENTS IPayment");
            assert!(h.engine.about_claim("PaymentAdapter", "VIOLATES", &norm).is_empty());
            assert_eq!(h.engine.about_claim("PaymentAdapter", "SATISFIES", &norm).len(), 1);
        },
    );
}

#[test]
fn a_confront_outcome_held_for_review() {
    differential(
        "reopen-confront",
        code,
        |h| {
            h.declare("mod:a MUST IS Module");
            assert!(h.say_one(OWNER, "mod:a MUST REQUIRES cap:x").is_committed());
            assert!(h.say_one("agent:bob", "mod:a NOT LIKELY REQUIRES cap:x").is_committed());
            assert_eq!(h.engine.review_queue("review:agent:bob").len(), 1);
        },
        |h| {
            let norm = h.id_of("mod:a MUST REQUIRES cap:x");
            let evidence = format!("$sha256:{}", h.id_of("mod:a LIKELY REQUIRES cap:x").0);
            assert!(h.engine.about_claim(&evidence, "CHALLENGES", &norm).is_empty());
            assert!(h.say_one("agent:eve", "mod:a NOT LIKELY REQUIRES cap:x").is_committed());
            assert_eq!(h.engine.about_claim(&evidence, "CHALLENGES", &norm).len(), 1, "{:#?}", h.engine.warnings());
            assert!(h.engine.review_queue("review:agent:bob").is_empty());
        },
    );
}

#[test]
fn continuity_copies() {
    differential(
        "reopen-continuity",
        |h| {
            let mut h = code(h);
            h.declare("mod:old MUST IS Module\nmod:new MUST IS Module\nuser:alice MUST IS Human");
            h.declare("CONTINUES-AS MUST ASSERTED-BY user:alice @modality:empirical");
            h
        },
        |h| {
            assert!(h.say_one("agent:bob", "mod:old LIKELY REQUIRES cap:x @ 80%").is_committed());
            assert!(h.say_one("user:alice", "mod:old LIKELY CONTINUES-AS mod:new @ 50%").is_committed());
            assert!(h.holds("mod:new", Empirical, "REQUIRES", "cap:x"));
        },
        |h| {
            assert!(h.say_one("agent:bob", "mod:old LIKELY REQUIRES cap:y @ 80%").is_committed());
            assert!(h.holds("mod:new", Empirical, "REQUIRES", "cap:y"), "mod:old still continues");
            let retract = Write::new(claim("mod:old LIKELY CONTINUES-AS mod:new"), "user:alice").retraction();
            assert!(h.engine.submit(retract).is_committed());
            assert!(!h.holds("mod:new", Empirical, "REQUIRES", "cap:x"));
            assert!(!h.holds("mod:new", Empirical, "REQUIRES", "cap:y"));
        },
    );
}

const SUMMARIES: &str = r#"
store MUST HAS rule-depth: 3
Module MUST HAS fidelity: 3
FileSummary MUST IS Type
  HAS fidelity: 2
  HAS schema: `{"type": "object", "required": ["summary"], "properties": {"summary": {"type": "string"}}}`
recipe/file-summary MUST IS Recipe
  HAS spec: "Summarize the module in one sentence"
  HAS mode: derive
  HAS signature: `Module -> FileSummary`
  HAS output: FileSummary
  HAS reads: `content`
  HAS level: `0 -> 1`
  HAS verify: `embedding >= 0.1`
rule/file-summaries MUST IS Rule
  HAS rule: `?m IS Module => Summary[?m] LIKELY IS FileSummary, derive(recipe/file-summary, Summary[?m], ?m)`

producer:sum MUST IS Producer
  HAS hook: react
  HAS matches: `became stale: recipe/file-summary`
  HAS implementation: `@acme/sum@1.0.0#sum@sha256:4444444444444444444444444444444444444444444444444444444444444444`
REFRESHES MUST ASSERTED-BY producer:sum @modality:empirical
"#;

/// Answers each contract with a summary of its inputs, and counts them.
struct Summarizer(Rc<RefCell<usize>>);

impl Producer for Summarizer {
    fn deliver(&mut self, _: &taggart_testkit::taggart_engine::Delivery) -> Result<ProducerOutput, String> {
        Ok(ProducerOutput::default())
    }

    fn stale(&mut self, c: &RefreshContract) -> Result<ProducerOutput, String> {
        *self.0.borrow_mut() += 1;
        let text: String = c.inputs.iter().map(|i| String::from_utf8_lossy(&i.content).replace(['"', '\\', '\n'], " ")).collect();
        let content = format!("{{\"summary\": \"{}\"}}", text.trim()).into_bytes();
        let inputs = c.inputs.iter().filter(|i| !i.rev.is_empty()).map(|i| RevPoint::new(i.node.clone(), i.rev.clone())).collect();
        Ok(ProducerOutput {
            claims: Vec::<Claim>::new(),
            revisions: vec![Produced { node: c.node.clone(), rev: "p1".into(), parents: Vec::new(), content, inputs }],
        })
    }
}

/// Attaches the summarizer afresh, as a host does in each process.
fn attach(h: &mut H) -> Rc<RefCell<usize>> {
    let calls = Rc::new(RefCell::new(0));
    h.engine.detach_producer("producer:sum");
    h.engine
        .attach_producer("producer:sum", "4444444444444444444444444444444444444444444444444444444444444444", Box::new(Summarizer(calls.clone())))
        .expect("attach");
    calls
}

#[test]
fn generative_freshness_and_pending_stale_events() {
    differential(
        "reopen-generative",
        |h| {
            let mut h = h.with_genesis().with_dialect();
            h.install_kernel("kernel/generative");
            let refused: Vec<SubmitOutcome> = h.install("dialect/summaries", SUMMARIES).into_iter().filter(|o| !o.is_committed()).collect();
            assert!(refused.is_empty(), "{refused:#?}");
            h
        },
        |h| {
            let calls = attach(h);
            h.observe("mod:a", "mod:a IS Module\n; computes invoice tax totals");
            h.engine.run_jobs();
            assert_eq!(*calls.borrow(), 1);
            h.observe("mod:b", "mod:b IS Module\n; sends reminders");
            assert_eq!(h.engine.pending_stale("producer:sum").len(), 1, "one event is pending at the close");
        },
        |h| {
            assert_eq!(h.engine.pending_stale("producer:sum").len(), 1, "and still is");
            let calls = attach(h);
            h.engine.run_jobs();
            assert_eq!(*calls.borrow(), 1, "the reopened store queued nothing more");
            assert!(h.engine.stale_nodes().is_empty(), "{:?}", h.engine.stale_nodes());
            h.observe("mod:a", "mod:a IS Module\n; computes invoice tax totals and discounts");
            assert_eq!(h.engine.pending_stale("producer:sum").len(), 1);
            h.engine.run_jobs();
            assert_eq!(*calls.borrow(), 2);
        },
    );
}

#[test]
fn a_store_reopens_under_its_own_kernel_only() {
    let path = scratch("reopen-kernel").join("store.db");
    let h = Harness::sqlite(&path).with_genesis();
    drop(h);
    let stores = Sqlite::open_path(&path, Default::default()).unwrap();
    let other = taggart_testkit::kernel_text().replace("kernel@1", "kernel@1-other");
    let err = Engine::open(stores, taggart_testkit::host(), Box::new(taggart_testkit::taggart_engine::MemorySource::default()), "kernel@1-other", &other)
        .err()
        .expect("it does not reopen");
    assert!(err.to_string().contains("was bootstrapped from"), "{err}");
}
