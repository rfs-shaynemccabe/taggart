//! The `react` hook (N14): how plug-in code generates.
//!
//! `react` is an effect hook. Producers bind to it, never laws. A producer
//! is a declared source (`P MUST IS Producer`, `HAS hook: react`, `HAS
//! matches:`, a pinned `HAS implementation:`), and runs out of process (D12).
//! The engine sees it only through [`Producer`], attached at runtime as the
//! artifact it pins.
//!
//! After a write commits, each bound producer whose `matches` select it gets
//! a delivery on its own `QueuePort` queue. Delivery is at least once and in
//! commit order: a failed delivery is retried with backoff, and nothing
//! later is delivered to that producer until it succeeds. A producer that is
//! not attached delays its deliveries and blocks nothing. Its only output is
//! new proposals under its own name, admitted like any write, and the
//! revisions it wrote, recorded before the proposals.
//!
//! A producer matching `became stale: recipe/…` also gets `became stale`
//! events for derived nodes of those recipes (kernel/generative), on a queue
//! of their own. The contract is built when the event is delivered, so a
//! node that moved on in the meantime is refreshed at its current basis.

use serde::{Deserialize, Serialize};
use taggart_model::io::RevPoint;
use taggart_model::{codec, Claim, ClaimId, Write};
use taggart_ports::{Backend, Job, LogPort, QueuePort, Seq};

use crate::generative::RefreshContract;
use crate::schema::{self, ClaimView, HookKind, Matcher};
use crate::{Engine, EngineError, SubmitOutcome};

/// Refreshes that fail in a row before a producer's pass stops: past that
/// the producer, not the node, is likely what is failing.
const STALE_FAILURES: u32 = 3;

/// One committed write, as a producer receives it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Delivery {
    pub producer: String,
    /// The commit's sequence number.
    pub seq: Seq,
    pub id: ClaimId,
    pub claim: Claim,
    pub source: String,
    pub retract: bool,
}

/// A revision a producer wrote, with the revisions it read (D7).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Produced {
    pub node: String,
    pub rev: String,
    pub parents: Vec<String>,
    pub content: Vec<u8>,
    pub inputs: Vec<RevPoint>,
}

/// What a producer returns: claims to propose under its name, and the
/// revisions it wrote, which are recorded first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProducerOutput {
    pub claims: Vec<Claim>,
    pub revisions: Vec<Produced>,
}

impl ProducerOutput {
    pub fn claims(claims: Vec<Claim>) -> ProducerOutput {
        ProducerOutput { claims, revisions: Vec::new() }
    }
}

/// A producer's process, as the engine reaches it. It owns its inference,
/// endpoints and credentials; none of them enter the store.
pub trait Producer {
    /// Handles one delivery. An error leaves the delivery queued for a retry.
    fn deliver(&mut self, delivery: &Delivery) -> Result<ProducerOutput, String>;

    /// Handles a `became stale` event. The default refreshes nothing. An
    /// error leaves the event queued for a retry, and the node stale.
    fn stale(&mut self, contract: &RefreshContract) -> Result<ProducerOutput, String> {
        let _ = contract;
        Ok(ProducerOutput::default())
    }

    /// How many refreshes it runs at once.
    fn concurrency(&self) -> usize {
        1
    }

    /// How many `became stale` events the engine hands it at a time. The
    /// engine builds a partition's contracts just before handing it over,
    /// never the whole queue's.
    fn batch_size(&self) -> usize {
        self.concurrency()
    }

    /// Refreshes one partition, calling `done` with each result in the
    /// order given, on the caller's thread. The default runs them one at a
    /// time.
    fn stale_batch(&mut self, contracts: &[RefreshContract], done: &mut dyn FnMut(usize, Result<ProducerOutput, String>)) {
        for (i, c) in contracts.iter().enumerate() {
            done(i, self.stale(c));
        }
    }
}

/// A declared producer bound to an effect hook.
#[derive(Clone, Debug)]
pub(crate) struct Binding {
    pub producer: String,
    pub matches: Vec<Matcher>,
}

impl Binding {
    /// The recipes whose `became stale` events it takes.
    pub fn stale_recipes(&self) -> impl Iterator<Item = &String> {
        self.matches.iter().flat_map(|m| match m {
            Matcher::Stale(rs) => rs.as_slice(),
            _ => &[],
        })
    }
}

/// A queued `became stale` event: the node, and the basis it became stale at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StaleEvent {
    pub node: String,
    pub basis: String,
}

fn queue(producer: &str) -> String {
    format!("react:{producer}")
}

pub(crate) fn stale_queue(producer: &str) -> String {
    format!("stale:{producer}")
}

impl<B: Backend> Engine<B> {
    /// Re-reads producer bindings from live declarations.
    pub(crate) fn bind_producers(&mut self) {
        let view = self.view();
        let mut bindings = Vec::new();
        let mut problems = Vec::new();
        for (_, c) in view.with_relation("IS") {
            let name = c.subject_id();
            if c.via_has || bindings.iter().any(|b: &Binding| b.producer == name) {
                continue;
            }
            if !schema::types(&view, &name).iter().any(|t| t == "Producer") {
                continue;
            }
            let decls = schema::declarations(&view, &name);
            let Some(hook) = schema::attr_text(&decls, "hook") else { continue };
            if self.hooks.get(&hook).map(|h| h.kind) != Some(HookKind::Effect) {
                problems.push(format!("producer {name} binds to {hook}, which is not an effect hook"));
                continue;
            }
            let matches: Result<Vec<Matcher>, String> =
                schema::attr(&decls, "matches").into_iter().map(|t| Matcher::parse(&schema::text(t))).collect();
            match matches {
                Ok(m) if !m.is_empty() => bindings.push(Binding { producer: name, matches: m }),
                Ok(_) => problems.push(format!("producer {name} declares no `HAS matches:`, so nothing is delivered to it")),
                Err(e) => problems.push(format!("producer {name}: {e}")),
            }
        }
        drop(view);
        self.bindings = bindings;
        for p in problems {
            if !self.warnings.contains(&p) {
                self.warnings.push(p);
            }
        }
    }

    /// Queues a committed write for each producer it matches, never for
    /// the producer that wrote it.
    pub(crate) fn react(&mut self, seq: Seq, write: &Write, id: &ClaimId) {
        let targets: Vec<String> = self
            .bindings
            .iter()
            .filter(|b| b.producer != write.source && self.matches(&b.matches, write))
            .map(|b| b.producer.clone())
            .collect();
        for producer in targets {
            let delivery = Delivery {
                producer: producer.clone(),
                seq,
                id: id.clone(),
                claim: write.claim.clone(),
                source: write.source.clone(),
                retract: write.retract,
            };
            self.stores.queue.enqueue(&queue(&producer), codec::encode(&delivery), self.now);
        }
    }

    /// Attaches a producer's process, as the artifact whose hex sha256 is
    /// `fingerprint`. It must be a declared producer bound to an effect hook
    /// and run exactly the artifact it pins; otherwise it is refused and a
    /// health warning raised.
    pub fn attach_producer(&mut self, name: &str, fingerprint: &str, producer: Box<dyn Producer>) -> Result<(), String> {
        if !self.bindings.iter().any(|b| b.producer == name) {
            return Err(format!("{name} is not a declared producer bound to an effect hook"));
        }
        let refused = match self.pinned_fingerprint(name) {
            None => Some(format!("{name} pins no implementation: declare `HAS implementation:` with a sha256 digest")),
            Some(p) if p != fingerprint.to_ascii_lowercase() => {
                Some(format!("{name} runs an artifact with sha256 {fingerprint}, not the pinned {p}, so it is not attached"))
            }
            Some(_) => None,
        };
        if let Some(why) = refused {
            self.warnings.push(format!("health: {why}"));
            return Err(why);
        }
        self.producers.insert(name.to_string(), producer);
        Ok(())
    }

    pub fn detach_producer(&mut self, name: &str) -> Option<Box<dyn Producer>> {
        self.producers.remove(name)
    }

    /// A declared producer's `HAS config:`, for whoever launches its
    /// process. The core never reads it.
    pub fn producer_config(&self, name: &str) -> Option<String> {
        schema::latest_attr(&self.view(), name, "config")
    }

    /// Deliveries still queued for a producer, oldest first.
    pub fn pending_deliveries(&self, producer: &str) -> Vec<Delivery> {
        let kind = queue(producer);
        self.stores
            .queue
            .pending()
            .into_iter()
            .filter(|j| j.kind == kind)
            .filter_map(|j| codec::decode(&j.payload).ok())
            .collect()
    }

    /// `became stale` events still queued for a producer, oldest first: the
    /// node and the basis it became stale at.
    pub fn pending_stale(&self, producer: &str) -> Vec<(String, String)> {
        let kind = stale_queue(producer);
        self.stores
            .queue
            .pending()
            .into_iter()
            .filter(|j| j.kind == kind)
            .filter_map(|j| codec::decode::<StaleEvent>(&j.payload).ok())
            .map(|e| (e.node, e.basis))
            .collect()
    }

    /// Delivers what is due to each attached producer, in commit order, and
    /// proposes what it returns; then its `became stale` events.
    pub(crate) fn deliver_reactions(&mut self) -> Vec<SubmitOutcome> {
        let mut out = Vec::new();
        let names: Vec<String> = self.producers.keys().cloned().collect();
        for name in names {
            let kind = queue(&name);
            loop {
                let Some(next) = self.stores.queue.pending().into_iter().find(|j| j.kind == kind) else { break };
                if next.leased || next.not_before > self.now {
                    break;
                }
                let Some(job) = self.stores.queue.lease(Some(&kind), self.now) else { break };
                let Ok(delivery) = codec::decode::<Delivery>(&job.payload) else {
                    let _ = self.stores.queue.complete(job.id);
                    continue;
                };
                let Some(result) = self.producers.get_mut(&name).map(|p| p.deliver(&delivery)) else { break };
                match result {
                    Ok(output) => {
                        out.extend(self.apply_output(&name, output, None));
                        let _ = self.stores.queue.complete(job.id);
                        self.settle();
                    }
                    Err(why) => {
                        self.warnings.push(format!("{name} failed delivery of commit {}: {why}", delivery.seq));
                        let backoff = 1u64 << job.attempts.min(16);
                        let _ = self.stores.queue.retry(job.id, self.now + backoff);
                        break;
                    }
                }
            }
            out.extend(self.deliver_stale(&name));
        }
        out
    }

    /// Delivers a producer's due `became stale` events, a partition of at
    /// most its [`Producer::batch_size`] at a time. An event whose node is
    /// fresh again, or has moved to another basis, is dropped: the move
    /// queued an event of its own. Results commit in the order the events
    /// were leased, and a result whose node moved while the partition ran
    /// is dropped the same way. Events are independent: one that fails
    /// waits out its backoff while the rest go ahead, until
    /// [`STALE_FAILURES`] fail in a row.
    fn deliver_stale(&mut self, name: &str) -> Vec<SubmitOutcome> {
        let mut out = Vec::new();
        let kind = stale_queue(name);
        let mut failures = 0;
        while failures < STALE_FAILURES {
            let Some(size) = self.producers.get(name).map(|p| p.batch_size().max(1)) else { break };
            let mut partition: Vec<(Job, StaleEvent)> = Vec::new();
            let mut contracts: Vec<RefreshContract> = Vec::new();
            while partition.len() < size {
                let Some(job) = self.stores.queue.lease(Some(&kind), self.now) else { break };
                let Ok(event) = codec::decode::<StaleEvent>(&job.payload) else {
                    let _ = self.stores.queue.complete(job.id);
                    continue;
                };
                let Some(contract) = self.contract(name, &event.node).filter(|c| c.basis == event.basis) else {
                    let _ = self.stores.queue.complete(job.id);
                    continue;
                };
                partition.push((job, event));
                contracts.push(contract);
            }
            if partition.is_empty() {
                break;
            }
            let Some(mut producer) = self.producers.remove(name) else { break };
            let built_at = self.stores.log.head();
            producer.stale_batch(&contracts, &mut |i, result| {
                let (job, event) = &partition[i];
                let moved = self.stores.log.head() != built_at
                    && !self.freshness(&event.node).is_some_and(|f| f.offered && f.basis == event.basis);
                match result {
                    _ if moved => {
                        let _ = self.stores.queue.complete(job.id);
                    }
                    Ok(output) => {
                        out.extend(self.apply_output(name, output, Some(&contracts[i])));
                        let _ = self.stores.queue.complete(job.id);
                        self.settle();
                        failures = 0;
                    }
                    Err(why) => {
                        self.warnings.push(format!("{name} failed to refresh {} at basis {}: {why}", event.node, short(&event.basis)));
                        let backoff = 1u64 << job.attempts.min(16);
                        let _ = self.stores.queue.retry(job.id, self.now + backoff);
                        failures += 1;
                    }
                }
            });
            self.producers.insert(name.to_string(), producer);
        }
        out
    }

    /// Records what a producer wrote, then proposes its claims under its
    /// name. For a refresh, the `REFRESHES` claim goes first, written by the
    /// engine for the node's revision if the producer did not; an `analyze`
    /// refresh's other claims are findings, admitted only if it commits,
    /// anchored to the refresh revision, and closed-world per node.
    pub(crate) fn apply_output(&mut self, name: &str, output: ProducerOutput, contract: Option<&RefreshContract>) -> Vec<SubmitOutcome> {
        let mut out = Vec::new();
        let fingerprint = self.pinned_fingerprint(name).unwrap_or_default();
        self.depth += 1;
        let mut renamed: Vec<(String, String, String)> = Vec::new();
        let mut written: Option<String> = None;
        for p in &output.revisions {
            if contract.is_some_and(|c| c.node == p.node) {
                match self.record_refresh(name, Some(fingerprint.clone()).filter(|f| !f.is_empty()), p) {
                    Ok(rev) => {
                        if rev != p.rev {
                            renamed.push((p.node.clone(), p.rev.clone(), rev.clone()));
                        }
                        written = Some(rev);
                    }
                    Err(e) => self.warnings.push(format!("{name} wrote {}@{}, which could not be recorded: {e}", p.node, p.rev)),
                }
                continue;
            }
            match self.record_output(name, &fingerprint, p) {
                Ok(Some(rev)) if rev != p.rev => renamed.push((p.node.clone(), p.rev.clone(), rev)),
                Ok(_) => {}
                Err(e) => self.warnings.push(format!("{name} wrote {}@{}, which could not be recorded: {e}", p.node, p.rev)),
            }
        }
        let Some(contract) = contract else {
            for claim in output.claims {
                out.push(self.propose(Write::new(claim, name)));
            }
            self.depth -= 1;
            return out;
        };
        let (mut refreshes, others): (Vec<Claim>, Vec<Claim>) = output
            .claims
            .into_iter()
            .partition(|c| c.relation == crate::generative::REFRESHES && c.object_id() == contract.node);
        // Claim text cannot name a rule-minted node, so the engine writes the
        // refresh a producer's revision stands for.
        if refreshes.is_empty() {
            if let Some(rev) = &written {
                refreshes.push(self.refresh_claim(name, &contract.node, &contract.basis, rev));
            }
        }
        let mut refreshed: Option<String> = None;
        for mut claim in refreshes {
            if let Some(rev) = claim.context("rev").map(str::to_string) {
                if let Some((_, _, to)) = renamed.iter().find(|(n, from, _)| *n == contract.node && *from == rev) {
                    claim.set_context("rev", to);
                }
            }
            let rev = claim.context("rev").map(str::to_string);
            let o = self.propose(Write::new(claim, name));
            if o.is_committed() {
                refreshed = rev.or(refreshed);
            }
            out.push(o);
        }
        if contract.mode == "analyze" {
            match refreshed {
                Some(rev) => out.extend(self.run_findings(name, &contract.node, &rev, others)),
                None if !others.is_empty() => self.warnings.push(format!(
                    "{name} reported {} findings for {} without a refresh that committed, so none were admitted",
                    others.len(),
                    contract.node
                )),
                None => {}
            }
        } else {
            for claim in others {
                out.push(self.propose(Write::new(claim, name)));
            }
        }
        self.depth -= 1;
        out
    }

    /// Records a revision a source wrote. The same revision again, as the
    /// node's head, is skipped (`None`); a revision with no parents gets the
    /// head as its parent; a rev already used for other content is recorded
    /// as `rev.N`. Returns the rev it was recorded as.
    pub fn record_output(&mut self, author: &str, fingerprint: &str, p: &Produced) -> Result<Option<String>, EngineError> {
        let hash = taggart_model::sha256_hex(&p.content);
        let head = self.stores.log.head_revision(&p.node).map(|h| h.revision);
        if head.as_ref().is_some_and(|h| h.rev == p.rev && h.content_hash == hash) {
            return Ok(None);
        }
        let mut rev = p.rev.clone();
        let mut n = 1;
        while self.stores.log.revision(&p.node, &rev).is_some() {
            n += 1;
            rev = format!("{}.{n}", p.rev);
        }
        let parents: Vec<String> = match (&p.parents, &head) {
            (ps, Some(h)) if ps.is_empty() => vec![h.rev.clone()],
            (ps, _) => ps.clone(),
        };
        let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
        let inputs: Vec<(&str, &str)> = p.inputs.iter().map(|i| (i.node.as_str(), i.rev.as_str())).collect();
        self.record_produced(&p.node, &rev, &parents, &p.content, author, fingerprint, &inputs)?;
        Ok(Some(rev))
    }
}

fn short(hex: &str) -> &str {
    &hex[..hex.len().min(12)]
}
