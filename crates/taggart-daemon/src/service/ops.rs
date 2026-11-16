//! Operations: `extract`, `run_jobs`, `retain`, `replay` and `reindex`, run
//! a slice at a time between requests.
//!
//! Starting one answers `started` at once. The writer runs a slice of about
//! [`SLICE`] when no request is waiting, round-robin, and commits after it,
//! with the operation's row: its status, progress and checkpoint. An
//! extractor runs on a worker thread and hands its batches over a bounded
//! socket, which each slice pulls from and commits. A paused extraction is
//! not pulled from, so the extractor waits; one paused past [`grace`] is
//! stopped, and resuming relaunches it from the last committed checkpoint.
//! A replay reads a snapshot on a thread of its own. Indexing for search
//! (kernel/search) embeds a node per step: `run_jobs` ends with the nodes
//! recorded since the last one, and `reindex` queues them all first. At
//! boot, operations
//! that were running carry on from their rows.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use taggart_bus::{push_pull, PushError, Puller};
use taggart_engine::ops::{Budget, OpProgress, OpRecord, OpStatus, Operation, Step};
use taggart_engine::{LeasedExtraction, PendingRun, RunReport, Skipped, SubmitOutcome};
use taggart_ports::{LogPort, Seq};
use taggart_runner::{Batch, Batches, Lent, Output, Revision, Sources};
use taggart_wire::{self as wire, Class, Error, ErrorCode, Note, NoteKind, Page, Reply};

use super::{ConnState, Service};
use crate::paging;

/// About how long a slice runs.
pub(crate) const SLICE: Duration = Duration::from_millis(50);
/// How many batches an extractor may get ahead of the writer.
const BATCHES: usize = 4;
/// How many retries a queued extraction that fails gets.
const RETRIES: u32 = 3;
/// How many finished operations the store keeps.
const KEEP: usize = 200;

/// How long a paused extraction keeps its extractor waiting before it is
/// stopped: `TAGGARTD_PAUSE_GRACE_MS`, else 30 s.
fn grace() -> Duration {
    millis("TAGGARTD_PAUSE_GRACE_MS").unwrap_or(Duration::from_secs(30))
}

/// The wait before retry `n` of a failed extraction: doubling from
/// `TAGGARTD_RETRY_BACKOFF_MS`, else 250 ms.
fn backoff(n: u32) -> Duration {
    millis("TAGGARTD_RETRY_BACKOFF_MS").unwrap_or(Duration::from_millis(250)) * (1 << n.min(8))
}

fn millis(var: &str) -> Option<Duration> {
    std::env::var(var).ok()?.parse().ok().map(Duration::from_millis)
}

type Op = Box<dyn Operation<Service>>;

struct Live {
    op: Op,
    record: OpRecord,
    notes: Vec<Note>,
    paused_since: Option<Instant>,
}

/// The operations the writer is running.
#[derive(Default)]
pub(crate) struct Ops {
    live: BTreeMap<u64, Live>,
    /// Stopped for good, but still letting go of a worker.
    draining: BTreeMap<u64, Op>,
    /// The last operation a slice ran, for round-robin.
    last: u64,
}

/// What the writer's operations are doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Activity {
    /// One did work and has more.
    Busy,
    /// Some are waiting on workers or backoffs.
    Waiting,
    /// None is running.
    Idle,
}

/// An operation's answer as its row keeps it.
#[derive(Default, Serialize, Deserialize)]
struct Outcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Reply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<Error>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    notes: Vec<Note>,
}

fn status(s: OpStatus) -> wire::OpStatus {
    match s {
        OpStatus::Running => wire::OpStatus::Running,
        OpStatus::Paused => wire::OpStatus::Paused,
        OpStatus::Done => wire::OpStatus::Done,
        OpStatus::Failed => wire::OpStatus::Failed,
        OpStatus::Cancelled => wire::OpStatus::Cancelled,
    }
}

/// An operation's row on the wire.
pub(crate) fn info(record: &OpRecord) -> wire::OpInfo {
    let outcome: Outcome = record.result.as_deref().and_then(|r| serde_json::from_str(r).ok()).unwrap_or_default();
    wire::OpInfo {
        id: record.id,
        kind: record.kind.clone(),
        params: serde_json::from_str(&record.params).unwrap_or(serde_json::Value::Null),
        starter: record.starter.clone(),
        status: status(record.status),
        progress: wire::OpProgress { done: record.progress.done, total: record.progress.total, text: record.progress.text.clone() },
        result: outcome.result.map(Box::new),
        error: outcome.error,
        notes: outcome.notes,
        started_at: record.started_at,
        updated_at: record.updated_at,
    }
}

/// What two operations must not both be doing: the same extraction, or
/// another jobs run or retention sweep.
fn exclusive(kind: &str, params: &serde_json::Value) -> Option<String> {
    match kind {
        "extract" => Some(format!("extract {} {}", params["extractor"], params["node"])),
        "run_jobs" | "retain" | "reindex" => Some(kind.to_string()),
        _ => None,
    }
}

impl Service {
    /// Starts an operation, or answers the one already doing the same.
    fn start_op(&mut self, conn: &ConnState, kind: &str, params: serde_json::Value, class: Class, op: Op) -> Result<Reply, Error> {
        if let Some(key) = exclusive(kind, &params) {
            let same = self.ops.live.values().find(|l| serde_json::from_str(&l.record.params).ok().and_then(|p| exclusive(&l.record.kind, &p)) == Some(key.clone()));
            if let Some(l) = same {
                return Ok(Reply::Started(info(&l.record)));
            }
        }
        let record = self.engine.op_start(kind, params.to_string(), class.name(), &conn.principal, Vec::new());
        let reply = Reply::Started(info(&record));
        self.ops.live.insert(record.id, Live { op, record, notes: Vec::new(), paused_since: None });
        Ok(reply)
    }

    pub(super) fn start_extract(&mut self, conn: &ConnState, extractor: String, node: String, started: Seq) -> Result<Reply, Error> {
        let head = self.engine.stores().log.head_revision(&node).ok_or_else(|| Error::not_found(format!("{node} has no revision")))?;
        self.sources.can_extract(&extractor).map_err(Error::engine)?;
        let rev = head.revision.rev;
        let params = serde_json::json!({ "extractor": extractor, "node": node, "rev": rev });
        self.start_op(conn, "extract", params, Class::Write, Box::new(ExtractOp::new(extractor, node, rev, started)))
    }

    pub(super) fn start_run_jobs(&mut self, conn: &ConnState, started: Seq) -> Result<Reply, Error> {
        self.start_op(conn, "run_jobs", serde_json::json!({}), Class::Govern, Box::new(RunJobsOp::new(started)))
    }

    pub(super) fn start_retain(&mut self, conn: &ConnState) -> Result<Reply, Error> {
        self.start_op(conn, "retain", serde_json::json!({}), Class::Operator, Box::<RetainOp>::default())
    }

    pub(super) fn start_replay(&mut self, conn: &ConnState) -> Result<Reply, Error> {
        self.start_op(conn, "replay", serde_json::json!({}), Class::Operator, Box::<ReplayOp>::default())
    }

    pub(super) fn start_reindex(&mut self, conn: &ConnState) -> Result<Reply, Error> {
        if !self.engine.can_embed() {
            return Err(Error::bad_request("reindex needs an embedding model").hint("start taggartd with --embed, built with `--features embed`"));
        }
        self.start_op(conn, "reindex", serde_json::json!({}), Class::Operator, Box::<IndexOp>::default())
    }

    /// An operation as the writer knows it: live, else from its row.
    fn op_record(&self, id: u64) -> Result<OpRecord, Error> {
        match self.ops.live.get(&id) {
            Some(l) => Ok(l.record.clone()),
            None => self.engine.op(id).ok_or_else(|| Error::not_found(format!("no operation {id}")).hint("`operations` lists them")),
        }
    }

    pub(super) fn operation(&self, id: u64) -> Result<Reply, Error> {
        Ok(Reply::Operation(info(&self.op_record(id)?)))
    }

    pub(super) fn operations(&self, page: &Page) -> Result<Reply, Error> {
        let mut all = self.engine.ops();
        for l in self.ops.live.values() {
            if let Some(r) = all.iter_mut().find(|r| r.id == l.record.id) {
                *r = l.record.clone();
            }
        }
        all.reverse();
        let items = all.iter().map(info).collect();
        Ok(Reply::Operations(paging::listing("operations", self.head(), page, items, |_, o: &wire::OpInfo| o.id.to_string())?))
    }

    /// Pauses, resumes or cancels an operation, for its starter or an operator.
    pub(super) fn control(&mut self, conn: &ConnState, id: u64, to: OpStatus) -> Result<Reply, Error> {
        let record = self.op_record(id)?;
        if conn.principal != record.starter && conn.tier < Class::Operator {
            return Err(Error::new(ErrorCode::Forbidden, format!("operation {id} is {}'s", record.starter))
                .hint("only the principal that started an operation, or an operator, may control it"));
        }
        if record.status == to {
            return self.operation(id);
        }
        if record.status.finished() {
            return Err(Error::bad_request(format!("operation {id} is {}", record.status.name())).hint("a finished operation cannot be paused, resumed or cancelled"));
        }
        match to {
            OpStatus::Paused if record.status == OpStatus::Running => {
                if let Some(l) = self.ops.live.get_mut(&id) {
                    l.paused_since = Some(Instant::now());
                }
            }
            OpStatus::Running if record.status == OpStatus::Paused => {
                if let Some(l) = self.ops.live.get_mut(&id) {
                    l.paused_since = None;
                }
            }
            OpStatus::Cancelled => {
                if let Some(mut l) = self.ops.live.remove(&id) {
                    l.op.cancel(self);
                    if l.op.draining() {
                        self.ops.draining.insert(id, l.op);
                    }
                }
            }
            _ => return Err(Error::bad_request(format!("operation {id} is {}, so it cannot become {}", record.status.name(), to.name()))),
        }
        let mut record = record;
        record.status = to;
        self.save_op(&record);
        self.operation(id)
    }

    fn save_op(&mut self, record: &OpRecord) {
        self.engine.op_save(record);
        let head = self.head();
        if let Some(l) = self.ops.live.get_mut(&record.id) {
            l.record = record.clone();
            l.record.updated_at = head;
        }
    }

    /// Picks up the operations the store's rows say were running or paused.
    pub(crate) fn resume_ops(&mut self) {
        for mut record in self.engine.ops().into_iter().filter(|r| !r.status.finished()) {
            let params: serde_json::Value = serde_json::from_str(&record.params).unwrap_or_default();
            let text = |k: &str| params[k].as_str().unwrap_or_default().to_string();
            let op: Option<Op> = match record.kind.as_str() {
                "extract" => Some(Box::new(ExtractOp::new(text("extractor"), text("node"), text("rev"), record.started_at))),
                "run_jobs" => Some(Box::new(RunJobsOp::new(record.started_at))),
                "retain" => Some(Box::<RetainOp>::default()),
                "replay" => Some(Box::<ReplayOp>::default()),
                "reindex" => Some(Box::new(IndexOp { queued: Some(record.progress.total.unwrap_or(0)), ..IndexOp::default() })),
                _ => None,
            };
            let Some(op) = op else {
                record.status = OpStatus::Failed;
                let e = Error::engine(format!("this taggartd cannot continue a `{}` operation", record.kind));
                record.result = Some(serde_json::to_string(&Outcome { error: Some(e), ..Outcome::default() }).unwrap());
                self.engine.op_save(&record);
                continue;
            };
            let paused_since = (record.status == OpStatus::Paused).then(Instant::now);
            self.ops.live.insert(record.id, Live { op, record, notes: Vec::new(), paused_since });
        }
    }

    /// Whether any operation is running, or letting go of a worker.
    pub(crate) fn ops_running(&self) -> bool {
        !self.ops.draining.is_empty() || self.ops.live.values().any(|l| l.record.status == OpStatus::Running)
    }

    /// Runs one slice: the next running operation that has work, after the
    /// one the last slice ran.
    pub(crate) fn ops_slice(&mut self) -> Activity {
        self.drain_stopped();
        let paused: Vec<(u64, Duration)> =
            self.ops.live.iter().filter_map(|(id, l)| Some((*id, l.paused_since?.elapsed()))).collect();
        for (id, for_) in paused {
            if let Some(mut l) = self.ops.live.remove(&id) {
                l.op.paused(self, for_);
                self.ops.live.insert(id, l);
            }
        }
        let running: Vec<u64> = self.ops.live.iter().filter(|(_, l)| l.record.status == OpStatus::Running).map(|(id, _)| *id).collect();
        if running.is_empty() {
            let holding = !self.ops.draining.is_empty() || self.ops.live.values().any(|l| l.op.draining());
            return if holding { Activity::Waiting } else { Activity::Idle };
        }
        let at = running.iter().position(|id| *id > self.ops.last).unwrap_or(0);
        for id in running[at..].iter().chain(&running[..at]).copied() {
            let Some(mut l) = self.ops.live.remove(&id) else { continue };
            let warned = self.engine.warnings().len();
            let step = l.op.step(self, &Budget::of(SLICE));
            l.notes.extend(self.taken_notes(warned, NoteKind::Warning));
            l.record.progress = l.op.progress();
            l.record.checkpoint = l.op.checkpoint();
            match step {
                Step::Wait => {
                    self.ops.live.insert(id, l);
                    continue;
                }
                Step::More => {
                    self.engine.op_save(&l.record);
                    self.ops.live.insert(id, l);
                }
                Step::Done(reply) => self.finish_op(l, Ok(reply)),
                Step::Failed(error) => self.finish_op(l, Err(error)),
            }
            self.ops.last = id;
            return Activity::Busy;
        }
        Activity::Waiting
    }

    /// Steps the cancelled operations that still hold a worker.
    fn drain_stopped(&mut self) {
        let ids: Vec<u64> = self.ops.draining.keys().copied().collect();
        for id in ids {
            let Some(mut op) = self.ops.draining.remove(&id) else { continue };
            op.step(self, &Budget::of(Duration::ZERO));
            if op.draining() {
                self.ops.draining.insert(id, op);
            }
        }
    }

    /// The warnings raised since `warned`, and what echo producers were
    /// delivered.
    fn taken_notes(&mut self, warned: usize, kind: NoteKind) -> Vec<Note> {
        let mut notes: Vec<Note> = self.engine.warnings().iter().skip(warned).map(|w| Note { kind, text: w.clone() }).collect();
        for log in self.echoes.values() {
            notes.extend(log.lock().unwrap().drain(..).map(|text| Note { kind: NoteKind::Echo, text }));
        }
        notes
    }

    /// Records an operation's answer; `reply` and `error` are JSON.
    fn finish_op(&mut self, mut l: Live, outcome: Result<String, String>) {
        let warned = self.engine.warnings().len();
        self.sources.sync(&mut self.engine);
        l.notes.extend(self.taken_notes(warned, NoteKind::Health));
        let (status, outcome) = match outcome {
            Ok(reply) => (OpStatus::Done, Outcome { result: serde_json::from_str(&reply).ok(), error: None, notes: l.notes }),
            Err(error) => {
                let error = serde_json::from_str(&error).unwrap_or_else(|_| Error::engine(error));
                (OpStatus::Failed, Outcome { result: None, error: Some(error), notes: l.notes })
            }
        };
        l.record.status = status;
        l.record.result = Some(serde_json::to_string(&outcome).expect("an outcome serializes"));
        self.engine.op_save(&l.record);
        self.engine.ops_trim(KEEP);
        if l.op.draining() {
            self.ops.draining.insert(l.record.id, l.op);
        }
    }

    /// Lets go of every worker, for shutdown. Running operations stay
    /// running in the store, and carry on at the next boot.
    pub(crate) fn stop_ops(&mut self) {
        let ids: Vec<u64> = self.ops.live.keys().copied().collect();
        for id in ids {
            if let Some(mut l) = self.ops.live.remove(&id) {
                l.op.paused(self, Duration::MAX);
                if l.op.draining() {
                    self.ops.draining.insert(id, l.op);
                }
            }
        }
        let until = Instant::now() + Duration::from_secs(2);
        while !self.ops.draining.is_empty() && Instant::now() < until {
            self.drain_stopped();
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn reply_json(reply: Result<Reply, Error>) -> Step {
    match reply {
        Ok(r) => Step::Done(serde_json::to_string(&r).expect("a reply serializes")),
        Err(e) => Step::Failed(serde_json::to_string(&e).expect("an error serializes")),
    }
}

// ---------------------------------------------------------------- extraction

enum Msg {
    Batch(Batch),
    /// The extractor answered, or stopped; its runner comes back with it.
    Finished(Lent, Result<Output, String>),
}

/// An extractor running on a thread of its own.
struct Worker {
    from: Puller<Msg>,
    stop: Arc<AtomicBool>,
}

impl Worker {
    fn spawn(mut lent: Lent, input: Revision, resume: Option<String>) -> Worker {
        let (push, from) = push_pull::<Msg>(Some(BATCHES));
        let stop = Arc::new(AtomicBool::new(false));
        let (to, stopped) = (push.clone(), stop.clone());
        let sink = Box::new(move |batch: Batch| {
            let mut msg = Msg::Batch(batch);
            loop {
                if stopped.load(Ordering::Relaxed) {
                    return Err("the extraction was stopped".to_string());
                }
                match to.push_timeout(msg, Duration::from_millis(100)) {
                    Ok(()) => return Ok(()),
                    Err(PushError::Full(m)) => msg = m,
                    Err(PushError::Closed(_)) => return Err("the extraction's operation is gone".to_string()),
                }
            }
        });
        let batches = Batches { sink, stop: stop.clone() };
        let name = format!("taggartd-extract-{}", lent.extractor);
        std::thread::Builder::new()
            .name(name)
            .spawn(move || {
                let result = lent.runner.extract_batched(&input, resume.as_deref(), batches);
                let _ = push.push(Msg::Finished(lent, result));
            })
            .expect("spawning an extraction worker");
        Worker { from, stop }
    }
}

enum RunStep {
    More,
    Wait,
    Done(RunReport),
    Failed(String),
}

/// One extractor's run on one node revision, in batches, retried from its
/// checkpoint when it fails.
struct ExtractRun {
    extractor: String,
    node: String,
    rev: String,
    run: Option<PendingRun>,
    worker: Option<Worker>,
    outcomes: Vec<SubmitOutcome>,
    retries: u32,
    max_retries: u32,
    not_before: Option<Instant>,
    /// The worker was stopped because the pause outlasted its grace.
    stopped_for_pause: bool,
    cancelled: bool,
}

impl ExtractRun {
    fn new(extractor: String, node: String, rev: String, max_retries: u32) -> ExtractRun {
        ExtractRun {
            extractor,
            node,
            rev,
            run: None,
            worker: None,
            outcomes: Vec::new(),
            retries: 0,
            max_retries,
            not_before: None,
            stopped_for_pause: false,
            cancelled: false,
        }
    }

    fn progress(&self) -> OpProgress {
        let batches = self.run.as_ref().map_or(0, |r| r.batches);
        let text = match (&self.worker, self.run.as_ref().and_then(|r| r.checkpoint.as_deref())) {
            (_, Some(c)) => format!("{} on {}@{}: batch {batches}, at {c}", self.extractor, self.node, self.rev),
            (Some(_), None) => format!("{} on {}@{}: running", self.extractor, self.node, self.rev),
            (None, None) => format!("{} on {}@{}", self.extractor, self.node, self.rev),
        };
        OpProgress { done: batches, total: None, text }
    }

    fn step(&mut self, svc: &mut Service, budget: &Budget) -> RunStep {
        if self.worker.is_none() {
            return self.launch(svc);
        }
        let mut did = false;
        loop {
            let wait = if did { Duration::ZERO } else { budget.left(Duration::from_millis(5)) };
            let msg = match self.worker.as_ref().map(|w| w.from.pull_timeout(wait)) {
                Some(Ok(Some(m))) => m,
                Some(Ok(None)) => return if did { RunStep::More } else { RunStep::Wait },
                Some(Err(_)) | None => {
                    self.worker = None;
                    return RunStep::Failed(format!("{}'s worker on {}@{} went away", self.extractor, self.node, self.rev));
                }
            };
            match msg {
                Msg::Batch(_) if self.stopping() => {}
                Msg::Batch(b) => {
                    if let Err(e) = self.commit(svc, Output { claims: b.claims, revisions: b.revisions }, Some(b.checkpoint)) {
                        self.stop();
                        return RunStep::Failed(e);
                    }
                    did = true;
                }
                Msg::Finished(lent, result) => {
                    svc.sources.give_back(lent);
                    self.worker = None;
                    return self.finished(svc, result);
                }
            }
            if budget.spent() {
                return RunStep::More;
            }
        }
    }

    /// Starts the worker, from the last committed checkpoint.
    fn launch(&mut self, svc: &mut Service) -> RunStep {
        if self.not_before.is_some_and(|t| Instant::now() < t) {
            return RunStep::Wait;
        }
        let lent = match svc.sources.lend(&self.extractor) {
            Ok(Some(lent)) => lent,
            Ok(None) => return RunStep::Wait,
            Err(e) => return RunStep::Failed(e),
        };
        if self.run.is_none() {
            match svc.engine.begin_run(&self.extractor, &lent.fingerprint, lent.version.as_deref(), &self.node, &self.rev) {
                Ok(run) => self.run = Some(run),
                Err(why) => {
                    svc.sources.give_back(lent);
                    return RunStep::Done(RunReport { outcomes: Vec::new(), retracted: Vec::new(), refused: Some(why) });
                }
            }
        }
        let input = match Sources::input(&svc.engine, &self.extractor, &self.node, Some(&self.rev)) {
            Ok(input) => input,
            Err(e) => {
                svc.sources.give_back(lent);
                return RunStep::Failed(e);
            }
        };
        let resume = self.run.as_ref().and_then(|r| r.checkpoint.clone());
        self.worker = Some(Worker::spawn(lent, input, resume));
        RunStep::More
    }

    /// Records the revisions a batch wrote, then commits its claims.
    fn commit(&mut self, svc: &mut Service, out: Output, checkpoint: Option<String>) -> Result<(), String> {
        let out = taggart_runner::output(&self.extractor, out)?;
        let run = self.run.as_mut().expect("a run under way");
        for p in &out.revisions {
            if let Err(e) = svc.engine.record_output(&self.extractor, &run.fingerprint, p) {
                svc.engine.raise_health(&format!("{} wrote {}@{}, which could not be recorded: {e}", self.extractor, p.node, p.rev));
            }
        }
        self.outcomes.extend(svc.engine.run_batch(run, out.claims, checkpoint));
        Ok(())
    }

    fn finished(&mut self, svc: &mut Service, result: Result<Output, String>) -> RunStep {
        if self.cancelled {
            return RunStep::Wait;
        }
        if self.stopped_for_pause && result.is_err() {
            self.stopped_for_pause = false;
            return RunStep::Wait;
        }
        self.stopped_for_pause = false;
        match result {
            Ok(out) => {
                if let Err(e) = self.commit(svc, out, None) {
                    return RunStep::Failed(e);
                }
                let run = self.run.take().expect("a run under way");
                let retracted = svc.engine.finish_run(run);
                RunStep::Done(RunReport { outcomes: std::mem::take(&mut self.outcomes), retracted, refused: None })
            }
            Err(_) if self.retries < self.max_retries => {
                self.retries += 1;
                self.not_before = Some(Instant::now() + backoff(self.retries - 1));
                RunStep::Wait
            }
            Err(e) => {
                let why = format!("{} failed on {}@{}: {e}", self.extractor, self.node, self.rev);
                svc.engine.raise_health(&why);
                svc.engine.abandon_run(&self.extractor, &self.node);
                RunStep::Failed(why)
            }
        }
    }

    /// Whether the worker was told to stop; what it sends then is dropped,
    /// and the run continues from the last batch committed before.
    fn stopping(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.stop.load(Ordering::Relaxed))
    }

    fn stop(&mut self) {
        if let Some(w) = &self.worker {
            w.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Takes what the stopped worker sent, dropping its batches, until its
    /// runner comes back.
    fn drain(&mut self, svc: &mut Service) {
        let Some(w) = &self.worker else { return };
        while let Ok(Some(msg)) = w.from.try_pull() {
            if let Msg::Finished(lent, _) = msg {
                svc.sources.give_back(lent);
                self.worker = None;
                self.stopped_for_pause = false;
                return;
            }
        }
    }

    fn paused(&mut self, svc: &mut Service, for_: Duration) {
        if self.worker.is_some() && for_ >= grace() {
            self.stop();
            self.stopped_for_pause = true;
            self.drain(svc);
        }
    }

    fn cancel(&mut self, svc: &mut Service) {
        self.cancelled = true;
        self.stop();
        self.drain(svc);
        if self.run.take().is_some() {
            svc.engine.abandon_run(&self.extractor, &self.node);
        }
    }
}

/// `extract`: one extractor over a node's head.
struct ExtractOp {
    run: ExtractRun,
    started: Seq,
}

impl ExtractOp {
    fn new(extractor: String, node: String, rev: String, started: Seq) -> ExtractOp {
        ExtractOp { run: ExtractRun::new(extractor, node, rev, 0), started }
    }
}

impl Operation<Service> for ExtractOp {
    fn step(&mut self, svc: &mut Service, budget: &Budget) -> Step {
        if self.run.cancelled {
            self.run.drain(svc);
            return Step::Wait;
        }
        match self.run.step(svc, budget) {
            RunStep::More => Step::More,
            RunStep::Wait => Step::Wait,
            RunStep::Done(report) => {
                let r = &self.run;
                reply_json(svc.report(self.started, r.extractor.clone(), r.node.clone(), r.rev.clone(), report, None))
            }
            RunStep::Failed(why) => reply_json(Err(Error::engine(why))),
        }
    }

    fn checkpoint(&self) -> Vec<u8> {
        self.run.run.as_ref().and_then(|r| r.checkpoint.clone()).unwrap_or_default().into_bytes()
    }

    fn progress(&self) -> OpProgress {
        self.run.progress()
    }

    fn paused(&mut self, svc: &mut Service, for_: Duration) {
        self.run.paused(svc, for_);
    }

    fn cancel(&mut self, svc: &mut Service) {
        self.run.cancel(svc);
    }

    fn draining(&self) -> bool {
        self.run.worker.is_some()
    }
}

// ---------------------------------------------------------------- jobs

enum Phase {
    Laws,
    Extractions,
    Finish,
    Index,
}

/// `run_jobs`: the law retries, then each queued extraction, then the held
/// writes and deliveries, then indexing the nodes recorded for search.
struct RunJobsOp {
    phase: Phase,
    skipped: Skipped,
    current: Option<(LeasedExtraction, ExtractRun)>,
    outcomes: Vec<SubmitOutcome>,
    ran: u64,
    /// Nodes left to index, as of the last step.
    unindexed: usize,
    started: Seq,
    cancelled: bool,
}

impl RunJobsOp {
    fn new(started: Seq) -> RunJobsOp {
        RunJobsOp {
            phase: Phase::Laws,
            skipped: Skipped::default(),
            current: None,
            outcomes: Vec::new(),
            ran: 0,
            unindexed: 0,
            started,
            cancelled: false,
        }
    }
}

impl Operation<Service> for RunJobsOp {
    fn step(&mut self, svc: &mut Service, budget: &Budget) -> Step {
        if self.cancelled {
            if let Some((_, run)) = &mut self.current {
                run.drain(svc);
            }
            return Step::Wait;
        }
        loop {
            match self.phase {
                Phase::Laws => {
                    self.outcomes.extend(svc.engine.retry_laws());
                    svc.engine.release_extraction_leases();
                    self.phase = Phase::Extractions;
                }
                Phase::Extractions => {
                    if self.current.is_none() {
                        match svc.engine.lease_extraction(&mut self.skipped) {
                            Some(job) => {
                                let run = ExtractRun::new(job.extractor.clone(), job.node.clone(), job.rev.clone(), RETRIES);
                                self.current = Some((job, run));
                            }
                            None => {
                                svc.engine.report_skipped(std::mem::take(&mut self.skipped));
                                self.phase = Phase::Finish;
                                continue;
                            }
                        }
                    }
                    let (job, run) = self.current.as_mut().expect("a job in hand");
                    match run.step(svc, budget) {
                        RunStep::More => {}
                        RunStep::Wait => return Step::Wait,
                        RunStep::Done(report) => {
                            self.outcomes.extend(report.outcomes);
                            self.outcomes.extend(report.retracted);
                            svc.engine.complete_extraction(job.job);
                            self.current = None;
                            self.ran += 1;
                        }
                        RunStep::Failed(why) => {
                            svc.engine.raise_health(&why);
                            svc.engine.complete_extraction(job.job);
                            self.current = None;
                            self.ran += 1;
                        }
                    }
                }
                Phase::Finish => {
                    self.outcomes.extend(svc.engine.finish_jobs());
                    self.phase = Phase::Index;
                }
                Phase::Index => match svc.engine.index_next() {
                    Some(result) => {
                        if let Err(why) = result {
                            svc.engine.raise_health(&why);
                        }
                        self.unindexed = svc.engine.index_pending();
                    }
                    None => {
                        let outcomes = std::mem::take(&mut self.outcomes).into_iter().map(|o| (o, None)).collect();
                        return reply_json(Ok(Reply::Outcomes(svc.outcomes(self.started, outcomes, Vec::new()))));
                    }
                },
            }
            if budget.spent() {
                return Step::More;
            }
        }
    }

    fn checkpoint(&self) -> Vec<u8> {
        Vec::new()
    }

    fn progress(&self) -> OpProgress {
        let text = match (&self.phase, &self.current) {
            (Phase::Laws, _) => "retrying laws".to_string(),
            (Phase::Extractions, Some((_, run))) => run.progress().text,
            (Phase::Extractions, None) => "extractions".to_string(),
            (Phase::Finish, _) => "held writes and deliveries".to_string(),
            (Phase::Index, _) => format!("indexing for search, {} left", self.unindexed),
        };
        OpProgress { done: self.ran, total: None, text }
    }

    fn paused(&mut self, svc: &mut Service, for_: Duration) {
        if let Some((_, run)) = &mut self.current {
            run.paused(svc, for_);
        }
    }

    /// The extraction it was running stays leased, and the next jobs run
    /// takes it up again.
    fn cancel(&mut self, svc: &mut Service) {
        self.cancelled = true;
        if let Some((_, run)) = &mut self.current {
            run.cancel(svc);
        }
    }

    fn draining(&self) -> bool {
        self.current.as_ref().is_some_and(|(_, run)| run.worker.is_some())
    }
}

// ---------------------------------------------------------------- indexing

/// `reindex`: queues every node of an indexed type, then embeds them a node
/// a step. Resumed, it carries on with the queue the store kept.
#[derive(Default)]
struct IndexOp {
    queued: Option<u64>,
    done: u64,
    report: wire::Indexed,
}

impl Operation<Service> for IndexOp {
    fn step(&mut self, svc: &mut Service, budget: &Budget) -> Step {
        if self.queued.is_none() {
            self.queued = Some(svc.engine.reindex() as u64);
        }
        loop {
            match svc.engine.index_next() {
                Some(Ok(r)) => {
                    if r.rev.is_some() {
                        self.report.nodes += 1;
                        self.report.chunks += r.chunks as u64;
                    }
                }
                Some(Err(why)) => self.report.failed.push(why),
                None => return reply_json(Ok(Reply::Indexed(std::mem::take(&mut self.report)))),
            }
            self.done += 1;
            if budget.spent() {
                return Step::More;
            }
        }
    }

    fn checkpoint(&self) -> Vec<u8> {
        Vec::new()
    }

    fn progress(&self) -> OpProgress {
        OpProgress { done: self.done, total: self.queued, text: format!("indexing for search, {} chunks", self.report.chunks) }
    }
}

// ---------------------------------------------------------------- retention

#[derive(Default)]
struct RetainOp {
    walk: Option<taggart_engine::ops::RetainWalk>,
}

impl Operation<Service> for RetainOp {
    fn step(&mut self, svc: &mut Service, budget: &Budget) -> Step {
        let walk = self.walk.get_or_insert_with(|| svc.engine.retain_walk());
        if !svc.engine.retain_step(walk, budget) {
            return Step::More;
        }
        let r = walk.retention();
        reply_json(Ok(Reply::Swept(wire::Swept { kept: r.kept.clone(), evicted: r.evicted.clone() })))
    }

    fn checkpoint(&self) -> Vec<u8> {
        Vec::new()
    }

    fn progress(&self) -> OpProgress {
        self.walk.as_ref().map(|w| w.progress()).unwrap_or_default()
    }
}

// ---------------------------------------------------------------- replay

/// A replay on its own snapshot, on its own thread.
struct Replaying {
    from: Puller<Result<wire::ReplayReport, String>>,
    pause: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    at: Arc<AtomicU64>,
    of: Arc<AtomicU64>,
}

#[derive(Default)]
struct ReplayOp {
    thread: Option<Replaying>,
}

impl Operation<Service> for ReplayOp {
    fn step(&mut self, svc: &mut Service, _budget: &Budget) -> Step {
        let Some(t) = &self.thread else {
            let Some(seed) = svc.seed() else {
                let replayed = svc.engine.replay().map_err(|e| format!("replay failed: {e}"));
                return reply_json(replayed.map(|r| Reply::Replayed(wire::ReplayReport { mismatches: r.mismatches(&svc.engine), unreplayable: r.unreplayable })).map_err(Error::engine));
            };
            let (push, from) = push_pull(Some(1));
            let (pause, stop, at, of) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
            let (paused, stopped, now, total) = (pause.clone(), stop.clone(), at.clone(), of.clone());
            std::thread::Builder::new()
                .name("taggartd-replay".into())
                .spawn(move || {
                    let result = Service::boot_reader(seed).and_then(|(reader, _)| {
                        let mut go_on = |seq: u64, length: u64| {
                            now.store(seq, Ordering::Relaxed);
                            total.store(length, Ordering::Relaxed);
                            while paused.load(Ordering::Relaxed) && !stopped.load(Ordering::Relaxed) {
                                std::thread::sleep(Duration::from_millis(20));
                            }
                            !stopped.load(Ordering::Relaxed)
                        };
                        let replayed = reader.engine.replay_until(&mut go_on).map_err(|e| format!("replay failed: {e}"));
                        let report = replayed.map(|r| wire::ReplayReport { mismatches: r.mismatches(&reader.engine), unreplayable: r.unreplayable });
                        reader.end_read();
                        report
                    });
                    let _ = push.push(result);
                })
                .expect("spawning a replay");
            self.thread = Some(Replaying { from, pause, stop, at, of });
            return Step::More;
        };
        t.pause.store(false, Ordering::Relaxed);
        match t.from.try_pull() {
            Ok(Some(result)) => {
                self.thread = None;
                reply_json(result.map(Reply::Replayed).map_err(Error::engine))
            }
            Ok(None) => Step::Wait,
            Err(_) => {
                self.thread = None;
                reply_json(Err(Error::engine("the replay's thread went away")))
            }
        }
    }

    fn checkpoint(&self) -> Vec<u8> {
        Vec::new()
    }

    fn progress(&self) -> OpProgress {
        match &self.thread {
            Some(t) => OpProgress { done: t.at.load(Ordering::Relaxed), total: Some(t.of.load(Ordering::Relaxed)), text: "replaying the log".into() },
            None => OpProgress::default(),
        }
    }

    fn paused(&mut self, _svc: &mut Service, for_: Duration) {
        if let Some(t) = &self.thread {
            t.pause.store(true, Ordering::Relaxed);
            if for_ == Duration::MAX {
                t.stop.store(true, Ordering::Relaxed);
            }
        }
    }

    fn cancel(&mut self, _svc: &mut Service) {
        if let Some(t) = &self.thread {
            t.stop.store(true, Ordering::Relaxed);
        }
    }

    fn draining(&self) -> bool {
        false
    }
}
