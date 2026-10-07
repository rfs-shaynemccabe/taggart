//! Operations: long work run a slice at a time, between requests, and kept
//! in the store so it can be paused, resumed, cancelled, and continued
//! after a restart.
//!
//! An operation's row lives in [`StatePort`] table `ops`: what it is, who
//! started it, its status, its progress, the checkpoint it continues from,
//! and its result. Whoever runs operations ([`Operation`]) saves the row as
//! it goes; the row commits with the slice that changed it. The engine's own
//! long work, retention and re-admission, can be walked in slices here.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use taggart_model::io::RevPoint;
use taggart_model::{codec, ClaimId};
use taggart_ports::{Backend, BlobPort, FactPort, LogKind, LogPort, LogRecord, ProjectionPort, Revision, Seq, StatePort};

use crate::retention::{Retention, RETAIN};
use crate::upgrade::Readmission;
use crate::{Engine, EngineError};

/// The table operations are kept in.
pub const OPS: &str = "ops";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpStatus {
    Running,
    Paused,
    Done,
    Failed,
    Cancelled,
}

impl OpStatus {
    pub fn name(self) -> &'static str {
        match self {
            OpStatus::Running => "running",
            OpStatus::Paused => "paused",
            OpStatus::Done => "done",
            OpStatus::Failed => "failed",
            OpStatus::Cancelled => "cancelled",
        }
    }

    /// Whether the operation has stopped for good.
    pub fn finished(self) -> bool {
        matches!(self, OpStatus::Done | OpStatus::Failed | OpStatus::Cancelled)
    }
}

/// How far an operation has gone: `done` of `total` steps, when it knows
/// the total, and what it is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpProgress {
    pub done: u64,
    pub total: Option<u64>,
    pub text: String,
}

/// One operation, as the store keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpRecord {
    pub id: u64,
    /// `extract`, `run_jobs`, `replay`, `retain`.
    pub kind: String,
    /// What it was asked, as JSON.
    pub params: String,
    /// The tier it needs, by name.
    pub class: String,
    /// The principal that started it; it, or an operator, controls it.
    pub starter: String,
    pub status: OpStatus,
    pub progress: OpProgress,
    /// Where it continues from, as the operation reads it.
    pub checkpoint: Vec<u8>,
    /// Its answer when done, as JSON; why, when it failed.
    pub result: Option<String>,
    /// The log head when it started, and when its row last changed.
    pub started_at: Seq,
    pub updated_at: Seq,
}

/// How long a slice may run.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    until: Option<Instant>,
}

impl Budget {
    pub fn of(d: Duration) -> Budget {
        Budget { until: Some(Instant::now() + d) }
    }

    /// A budget that is never spent: the slice runs to the end.
    pub fn unbounded() -> Budget {
        Budget { until: None }
    }

    pub fn spent(&self) -> bool {
        self.until.is_some_and(|u| Instant::now() >= u)
    }

    /// What is left of it, at most `cap`.
    pub fn left(&self, cap: Duration) -> Duration {
        self.until.map_or(cap, |u| u.saturating_duration_since(Instant::now()).min(cap))
    }
}

/// What one slice did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// It did some work, and has more.
    More,
    /// It is waiting on something outside the slice: a worker, a backoff.
    Wait,
    /// It finished, with its answer as JSON.
    Done(String),
    Failed(String),
}

/// Long work in slices. `Cx` is what it runs against: the engine, or the
/// engine with what runs sources.
pub trait Operation<Cx: ?Sized> {
    /// Runs until `budget` is spent or the work needs to wait.
    fn step(&mut self, cx: &mut Cx, budget: &Budget) -> Step;
    /// Where to continue from, should this operation be rebuilt.
    fn checkpoint(&self) -> Vec<u8>;
    fn progress(&self) -> OpProgress;
    /// It was paused, `for_` ago; it may let go of what it holds.
    fn paused(&mut self, _cx: &mut Cx, _for_: Duration) {}
    /// It was cancelled: it should stop and let go of what it holds.
    fn cancel(&mut self, _cx: &mut Cx) {}
    /// Whether it still holds something, such as a worker, after it
    /// stopped; it is stepped until it does not.
    fn draining(&self) -> bool {
        false
    }
}

fn key(id: u64) -> String {
    format!("{id:020}")
}

impl<B: Backend> Engine<B> {
    /// Starts an operation's row, running.
    pub fn op_start(&mut self, kind: &str, params: String, class: &str, starter: &str, checkpoint: Vec<u8>) -> OpRecord {
        let id = self.stores.state.load(OPS).last().and_then(|(k, _)| k.parse::<u64>().ok()).unwrap_or(0) + 1;
        let head = self.stores.log.head();
        let record = OpRecord {
            id,
            kind: kind.to_string(),
            params,
            class: class.to_string(),
            starter: starter.to_string(),
            status: OpStatus::Running,
            progress: OpProgress::default(),
            checkpoint,
            result: None,
            started_at: head,
            updated_at: head,
        };
        self.op_save(&record);
        record
    }

    pub fn op_save(&mut self, record: &OpRecord) {
        let mut record = record.clone();
        record.updated_at = self.stores.log.head();
        self.stores.state.put(OPS, &key(record.id), Some(codec::encode(&record)));
    }

    pub fn op(&self, id: u64) -> Option<OpRecord> {
        self.stores.state.get(OPS, &key(id)).and_then(|b| codec::decode(&b).ok())
    }

    /// Every operation the store keeps, oldest first.
    pub fn ops(&self) -> Vec<OpRecord> {
        self.stores.state.load(OPS).into_iter().filter_map(|(_, b)| codec::decode(&b).ok()).collect()
    }

    /// Forgets finished operations beyond the newest `keep`.
    pub fn ops_trim(&mut self, keep: usize) {
        let finished: Vec<u64> = self.ops().into_iter().filter(|o| o.status.finished()).map(|o| o.id).collect();
        for id in finished.iter().take(finished.len().saturating_sub(keep)) {
            self.stores.state.put(OPS, &key(*id), None);
        }
    }

    /// The start of [`Engine::retain`] in slices: it marks as of the head
    /// now and, before evicting, reads what the log gained since.
    pub fn retain_walk(&self) -> RetainWalk {
        let revisions: Vec<Revision> = (self.stores.log.of_kind(LogKind::Revision).into_iter())
            .filter_map(|(_, r)| match r {
                LogRecord::Revision(r) => Some(r),
                _ => None,
            })
            .collect();
        let at = self.stores.log.head();
        let mut keep = BTreeSet::new();
        let nodes: BTreeSet<&str> = revisions.iter().map(|r| r.node.as_str()).collect();
        for node in nodes {
            if let Some(h) = self.stores.log.head_revision(node) {
                keep.insert(RevPoint::new(node, &h.revision.rev));
            }
        }
        for name in self.ref_names() {
            keep.extend(self.stores.log.ref_heads(&name, None).unwrap_or_default());
        }
        RetainWalk { live: self.stores.projection.live(), revisions, keep, seen: at, next: 0, phase: Phase::Mark, out: Retention::default() }
    }

    fn ref_names(&self) -> BTreeSet<String> {
        (self.stores.log.of_kind(LogKind::Ref).into_iter())
            .filter_map(|(_, r)| match r {
                LogRecord::Ref { name, .. } => Some(name),
                _ => None,
            })
            .collect()
    }

    /// The revisions a live claim rests on.
    fn rests_on(&self, id: &ClaimId, keep: &mut BTreeSet<RevPoint>) {
        let Some(stored) = self.stores.facts.claim(id) else { return };
        let series = self.stores.facts.series(id);
        let sources: BTreeSet<&str> = series.iter().map(|a| a.source.as_str()).collect();
        for source in sources {
            let Some(a) = series.iter().rev().find(|a| a.source == source).filter(|a| !a.retracted) else { continue };
            keep.extend(a.anchor.as_deref().and_then(RevPoint::parse));
            keep.extend(a.valid_at.clone());
        }
        for context in ["rev", "sha"] {
            if let Some(rev) = stored.claim.context(context) {
                keep.insert(RevPoint::new(&stored.key.subject, rev));
            }
        }
    }

    /// Adds what kept produced revisions read, transitively, and drops
    /// points that are not recorded.
    fn close_inputs(&self, keep: &mut BTreeSet<RevPoint>) {
        let log = &self.stores.log;
        let mut frontier: Vec<RevPoint> = keep.iter().cloned().collect();
        while let Some(p) = frontier.pop() {
            let Some(info) = log.revision(&p.node, &p.rev) else { continue };
            for input in info.revision.inputs.unwrap_or_default() {
                if keep.insert(input.clone()) {
                    frontier.push(input);
                }
            }
        }
        keep.retain(|p| log.revision(&p.node, &p.rev).is_some());
    }

    /// What the log gained since the walk marked: new heads, ref heads,
    /// and the revisions new commits rest on.
    fn catch_up_retain(&self, w: &mut RetainWalk) {
        let head = self.stores.log.head();
        if head == w.seen {
            return;
        }
        let mut more = BTreeSet::new();
        for (_, record) in self.stores.log.between(w.seen, head) {
            match record {
                LogRecord::Commit { claim, .. } if self.stores.projection.is_live(&claim) => self.rests_on(&claim, &mut more),
                LogRecord::Revision(r) => {
                    more.insert(RevPoint::new(&r.node, &r.rev));
                }
                LogRecord::Ref { heads, .. } => more.extend(heads),
                _ => {}
            }
        }
        self.close_inputs(&mut more);
        w.keep.extend(more);
        w.seen = head;
    }

    /// Runs `w` until `budget` is spent; true when it is done.
    pub fn retain_step(&mut self, w: &mut RetainWalk, budget: &Budget) -> bool {
        const CHUNK: usize = 256;
        loop {
            match w.phase {
                Phase::Mark => {
                    let end = (w.next + CHUNK).min(w.live.len());
                    for id in w.live[w.next..end].to_vec() {
                        self.rests_on(&id, &mut w.keep);
                    }
                    w.next = end;
                    if w.next == w.live.len() {
                        let mut keep = std::mem::take(&mut w.keep);
                        self.close_inputs(&mut keep);
                        w.keep = keep;
                        w.live = Vec::new();
                        (w.phase, w.next) = (Phase::Evict, 0);
                    }
                }
                Phase::Evict => {
                    self.catch_up_retain(w);
                    let kept_hashes: BTreeSet<String> = (w.revisions.iter())
                        .filter(|r| w.keep.contains(&RevPoint::new(&r.node, &r.rev)))
                        .map(|r| r.content_hash.clone())
                        .collect();
                    let end = (w.next + CHUNK).min(w.revisions.len());
                    for r in &w.revisions[w.next..end] {
                        let point = RevPoint::new(&r.node, &r.rev);
                        if kept_hashes.contains(&r.content_hash) {
                            if self.stores.blobs.has(&r.content_hash) {
                                let _ = self.stores.blobs.pin(&r.content_hash, RETAIN);
                            }
                            if w.keep.contains(&point) {
                                w.out.kept.push(point);
                            }
                            continue;
                        }
                        self.stores.blobs.unpin(&r.content_hash, RETAIN);
                        if self.stores.blobs.has(&r.content_hash) && self.stores.blobs.evict(&r.content_hash).is_ok() {
                            w.out.evicted.push(point);
                        }
                    }
                    w.next = end;
                    if w.next == w.revisions.len() {
                        w.phase = Phase::Done;
                        self.sync();
                    }
                }
                Phase::Done => return true,
            }
            if budget.spent() {
                return w.phase == Phase::Done;
            }
        }
    }

    /// [`Engine::readmit`] a page at a time: the live claims after `after`,
    /// in id order, up to `limit` of them. Returns what it marked and the
    /// last claim it judged, which is where the next page starts; `None`
    /// when no claim is left.
    pub fn readmit_from(
        &mut self,
        label: &str,
        retract: bool,
        after: Option<&ClaimId>,
        limit: usize,
    ) -> Result<(Vec<Readmission>, Option<ClaimId>), EngineError> {
        let live = self.stores.projection.live();
        let start = after.map_or(0, |a| live.partition_point(|id| id <= a));
        let page = &live[start..(start + limit).min(live.len())];
        let out = self.sweep_over(label, retract, page)?;
        self.settle();
        let last = (start + page.len() < live.len()).then(|| page.last().cloned()).flatten();
        Ok((out, last))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Mark,
    Evict,
    Done,
}

/// [`Engine::retain`] as far as it has gone.
pub struct RetainWalk {
    live: Vec<ClaimId>,
    revisions: Vec<Revision>,
    keep: BTreeSet<RevPoint>,
    /// The log head the walk has read up to.
    seen: Seq,
    next: usize,
    phase: Phase,
    pub(crate) out: Retention,
}

impl RetainWalk {
    pub fn progress(&self) -> OpProgress {
        let (done, total, text) = match self.phase {
            Phase::Mark => (self.next, self.live.len(), "marking what live claims rest on"),
            Phase::Evict => (self.next, self.revisions.len(), "evicting what nothing rests on"),
            Phase::Done => (self.revisions.len(), self.revisions.len(), "done"),
        };
        OpProgress { done: done as u64, total: Some(total as u64), text: text.into() }
    }

    /// What it kept and evicted.
    pub fn retention(&self) -> &Retention {
        &self.out
    }
}

impl<B: Backend> Operation<Engine<B>> for RetainWalk {
    fn step(&mut self, engine: &mut Engine<B>, budget: &Budget) -> Step {
        if !engine.retain_step(self, budget) {
            return Step::More;
        }
        let r = &self.out;
        let points = |ps: &[RevPoint]| ps.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        Step::Done(serde_json::json!({ "kept": points(&r.kept), "evicted": points(&r.evicted) }).to_string())
    }

    fn checkpoint(&self) -> Vec<u8> {
        Vec::new()
    }

    fn progress(&self) -> OpProgress {
        RetainWalk::progress(self)
    }
}
