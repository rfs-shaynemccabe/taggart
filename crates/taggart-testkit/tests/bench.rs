//! What kernel/generative costs the engine at scale: a cold refresh of every
//! derived node, then one edited module. Ignored by default:
//!
//! ```text
//! cargo test --release -p taggart-testkit --test bench -- --ignored --nocapture
//! ```
//!
//! `TAGGART_BENCH_MODULES` (default 400) sets the store's size,
//! `TAGGART_BENCH_DELAY_MS` (default 0) a model call's latency, and
//! `TAGGART_BENCH_CONCURRENCY` (default 1) how many refreshes run at once.
//! The engine's own time per refresh is reported at concurrency 1 only, as
//! is how it moves from the first to the last [`WINDOW`] refreshes of the
//! cold run, which must stay within [`DRIFT`] times.
//! `TAGGART_BENCH_BACKEND=sqlite` runs the store in a SQLite file instead of
//! in memory, with `TAGGART_BENCH_CACHE_WINDOW` as its cache window.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taggart_testkit::taggart_engine::{Delivery, Producer, ProducerOutput, Produced, RefreshContract, SubmitOutcome};
use taggart_testkit::taggart_model::io::RevPoint;
use taggart_testkit::taggart_ports::memory::Memory;
use taggart_testkit::taggart_ports::Backend;
use taggart_testkit::taggart_sqlite::{Sqlite, SqliteOptions};
use taggart_testkit::Harness;

const DIALECT: &str = r#"
store MUST HAS rule-depth: 3
Group MUST IS Type
FileSummary MUST IS Type
  HAS schema: `{"type": "object", "required": ["summary"], "properties": {"summary": {"type": "string"}}}`
Domain MUST IS Type
FileFindings MUST IS Type
  EXTENDS Findings
IN-GROUP MUST IS Relation
  HAS gloss: "Module S belongs to group O"
  DOMAIN Module
  RANGE Group
  ADMITS empirical
IN-GROUP MUST ASSERTED-BY Agent @modality:empirical

recipe/file-summary MUST IS Recipe
  HAS spec: "Summarize the module in one sentence"
  HAS mode: derive
  HAS signature: `Module -> FileSummary`
  HAS output: FileSummary
  HAS reads: `content`
  HAS level: `0 -> 1`
recipe/domain MUST IS Recipe
  HAS spec: "Name the domain these summaries share"
  HAS mode: integrate
  HAS signature: `Domain, FileSummary -> Domain`
  HAS output: Domain
  HAS branching: 8
  HAS accumulator-kind: bounded
  HAS level: `1 + highest member level`
recipe/file-findings MUST IS Recipe
  HAS spec: "Report what the module requires that static analysis missed"
  HAS mode: analyze
  HAS signature: `Module -> FileFindings`
  HAS output: FileFindings
  HAS prompt: prompt/taggart-claims
  HAS reads: `content, claims(PROVIDES, REQUIRES)`

rule/file-summaries MUST IS Rule
  HAS rule: `?m IS Module => Summary[?m] LIKELY IS FileSummary, derive(recipe/file-summary, Summary[?m], ?m)`
rule/file-findings MUST IS Rule
  HAS rule: `?m IS Module => Findings[?m] LIKELY IS FileFindings, analyze(recipe/file-findings, Findings[?m], ?m)`
rule/domains MUST IS Rule
  HAS rule: `?m LIKELY IN-GROUP ?g => Domain[?g] LIKELY IS Domain, integrate(recipe/domain, Domain[?g], Summary[?m])`

producer:bench MUST IS Producer
  HAS hook: react
  HAS matches: `became stale: recipe/file-summary, recipe/file-findings, recipe/domain`
  HAS implementation: `@acme/bench@1.0.0#bench@sha256:5555555555555555555555555555555555555555555555555555555555555555`
REFRESHES MUST ASSERTED-BY producer:bench @modality:empirical
REQUIRES MUST ASSERTED-BY producer:bench @modality:empirical
"#;

const FINGERPRINT: &str = "5555555555555555555555555555555555555555555555555555555555555555";
const GROUP_SIZE: usize = 40;
const WINDOW: usize = 100;
const DRIFT: f64 = 1.5;

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Answers every contract with a summary of its inputs, and no findings,
/// after `delay`. Adds the time it spent to `busy`, and when it started and
/// finished, and whether it integrated, to `spans`.
#[derive(Clone)]
struct Bench {
    delay: Duration,
    concurrency: usize,
    calls: Arc<AtomicU64>,
    busy: Arc<AtomicU64>,
    spans: Arc<Mutex<Vec<(Instant, Instant, bool)>>>,
}

impl Bench {
    fn answer(&self, c: &RefreshContract) -> ProducerOutput {
        let start = Instant::now();
        let out = self.answer_now(c, start);
        self.spans.lock().unwrap().push((start, Instant::now(), c.mode == "integrate"));
        out
    }

    fn answer_now(&self, c: &RefreshContract, start: Instant) -> ProducerOutput {
        std::thread::sleep(self.delay);
        let content = match c.mode.as_str() {
            "analyze" => Vec::new(),
            _ => {
                let text: String = c.inputs.iter().map(|i| String::from_utf8_lossy(&i.content).replace(['"', '\\', '\n'], " ")).collect();
                format!("{{\"summary\": \"{}\"}}", text.trim()).into_bytes()
            }
        };
        let inputs = c.inputs.iter().filter(|i| !i.rev.is_empty()).map(|i| RevPoint::new(i.node.clone(), i.rev.clone())).collect();
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.busy.fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
        ProducerOutput { claims: Vec::new(), revisions: vec![Produced { node: c.node.clone(), rev: "p1".into(), parents: Vec::new(), content, inputs }] }
    }
}

impl Producer for Bench {
    fn deliver(&mut self, _: &Delivery) -> Result<ProducerOutput, String> {
        Ok(ProducerOutput::default())
    }

    fn stale(&mut self, c: &RefreshContract) -> Result<ProducerOutput, String> {
        Ok(self.answer(c))
    }

    fn concurrency(&self) -> usize {
        self.concurrency
    }

    fn stale_batch(&mut self, contracts: &[RefreshContract], done: &mut dyn FnMut(usize, Result<ProducerOutput, String>)) {
        let next = AtomicUsize::new(0);
        let results: Vec<Mutex<Option<ProducerOutput>>> = contracts.iter().map(|_| Mutex::new(None)).collect();
        std::thread::scope(|s| {
            for _ in 0..self.concurrency.min(contracts.len()) {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(c) = contracts.get(i) else { break };
                    *results[i].lock().unwrap() = Some(self.answer(c));
                });
            }
        });
        for (i, r) in results.into_iter().enumerate() {
            done(i, r.into_inner().unwrap().ok_or_else(|| "no answer".to_string()));
        }
    }
}

fn module<B: Backend>(h: &mut Harness<B>, i: usize, note: &str) {
    let m = format!("mod:m{i}");
    let body = format!("{m} IS Module\n; module {i} of group {} {note}\n", i / GROUP_SIZE);
    let report = h.observe(&m, &body);
    assert!(report.outcomes.iter().all(SubmitOutcome::is_committed), "{report:#?}");
}

/// Runs jobs until no `became stale` event is pending.
fn drain<B: Backend>(h: &mut Harness<B>) {
    for _ in 0..1000 {
        if h.engine.pending_stale("producer:bench").is_empty() {
            return;
        }
        h.engine.run_jobs();
    }
    panic!("refreshing did not settle: {:#?}", h.engine.warnings());
}

#[test]
#[ignore]
fn generative_at_scale() {
    match std::env::var("TAGGART_BENCH_BACKEND").as_deref() {
        Ok("sqlite") => {
            let path = std::env::temp_dir().join(format!("taggart-bench-{}.db", std::process::id()));
            let _ = Sqlite::remove(&path);
            let default = SqliteOptions::default();
            let options = SqliteOptions { cache_window: env("TAGGART_BENCH_CACHE_WINDOW", default.cache_window) };
            println!("backend sqlite, {}, cache window {}", path.display(), options.cache_window);
            let h = Harness::sqlite_with(&path, options).with_genesis().with_dialect();
            bench(h, |h| Sqlite::cached(h.engine.stores()));
            let _ = Sqlite::remove(&path);
        }
        Ok("memory") | Err(_) => bench(Harness::kernel_on(Memory::open()).with_genesis().with_dialect(), |_| 0),
        Ok(other) => panic!("TAGGART_BENCH_BACKEND is memory or sqlite, not {other}"),
    }
}

fn bench<B: Backend>(mut h: Harness<B>, cached: impl Fn(&Harness<B>) -> usize) {
    let modules = env("TAGGART_BENCH_MODULES", 400) as usize;
    let producer = Bench {
        delay: Duration::from_millis(env("TAGGART_BENCH_DELAY_MS", 0)),
        concurrency: env("TAGGART_BENCH_CONCURRENCY", 1) as usize,
        calls: Arc::default(),
        busy: Arc::default(),
        spans: Arc::default(),
    };

    h.engine.verify_incremental(false);
    h.install_kernel("kernel/generative");
    let refused: Vec<SubmitOutcome> = h.install("dialect/bench", DIALECT).into_iter().filter(|o| !o.is_committed()).collect();
    assert!(refused.is_empty(), "{refused:#?}");
    h.engine.attach_producer("producer:bench", FINGERPRINT, Box::new(producer.clone())).expect("attach");

    let start = Instant::now();
    for g in 0..modules.div_ceil(GROUP_SIZE) {
        h.declare(&format!("group:g{g} MUST IS Group"));
    }
    for i in 0..modules {
        module(&mut h, i, "");
        assert!(h.say_one("agent:bob", &format!("mod:m{i} LIKELY IN-GROUP group:g{}", i / GROUP_SIZE)).is_committed());
    }
    let setup = start.elapsed();
    let derived = h.engine.derived_nodes().len();

    let start = Instant::now();
    drain(&mut h);
    let cold = start.elapsed();
    let cold_calls = producer.calls.swap(0, Ordering::Relaxed);
    let cold_busy = Duration::from_micros(producer.busy.swap(0, Ordering::Relaxed));
    let spans = std::mem::take(&mut *producer.spans.lock().unwrap());
    assert!(h.engine.stale_nodes().is_empty(), "{:?}", h.engine.stale_nodes().first());

    let start = Instant::now();
    module(&mut h, modules / 2, "edited");
    let observed = start.elapsed();
    let stale = h.engine.stale_nodes().len();
    drain(&mut h);
    let edit = start.elapsed();
    let edit_calls = producer.calls.swap(0, Ordering::Relaxed);
    let edit_busy = Duration::from_micros(producer.busy.swap(0, Ordering::Relaxed));

    let per = |d: Duration, n: u64| d.as_secs_f64() * 1000.0 / n.max(1) as f64;
    println!("modules {modules}, derived nodes {derived}, delay {:?}, concurrency {}", producer.delay, producer.concurrency);
    println!("setup: {:.1}s ({:.1} ms per module)", setup.as_secs_f64(), per(setup, modules as u64));
    print!("cold: {cold_calls} refreshes in {:.1}s wall, producer busy {:.1}s", cold.as_secs_f64(), cold_busy.as_secs_f64());
    if producer.concurrency == 1 {
        print!(", engine {:.1} ms per refresh", per(cold.saturating_sub(cold_busy), cold_calls));
    }
    println!();
    if producer.concurrency == 1 {
        // A refresh's engine time runs from the one before it finishing to it starting.
        let gaps = |integrate: bool| -> Vec<Duration> {
            spans.windows(2).filter(|w| w[1].2 == integrate).map(|w| w[1].0.saturating_duration_since(w[0].1)).collect()
        };
        let mean = |g: &[Duration]| g.iter().sum::<Duration>().as_secs_f64() * 1000.0 / g.len().max(1) as f64;
        let (modules, integrates) = (gaps(false), gaps(true));
        println!("engine per integrate refresh: {:.2} ms over {}", mean(&integrates), integrates.len());
        if modules.len() > 2 * WINDOW {
            let (first, last) = (mean(&modules[..WINDOW]), mean(&modules[modules.len() - WINDOW..]));
            println!("engine per module refresh: first {WINDOW} {first:.2} ms, last {WINDOW} {last:.2} ms ({:.2}x)", last / first);
            assert!(last <= first * DRIFT, "the engine's time per module refresh grew from {first:.2} ms to {last:.2} ms");
        }
    }
    println!(
        "edit: observed in {:.0} ms, {stale} stale, {edit_calls} refreshes in {:.0} ms wall, producer busy {:.0} ms",
        observed.as_secs_f64() * 1000.0,
        edit.as_secs_f64() * 1000.0,
        edit_busy.as_secs_f64() * 1000.0,
    );
    let cached = cached(&h);
    if cached > 0 {
        println!("cached entries at the end: {cached}");
    }
}
