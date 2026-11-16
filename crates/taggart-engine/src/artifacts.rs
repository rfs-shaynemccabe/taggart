//! Artifact revisions and extractor runs.
//!
//! An extractor run is closed-world for its extractor and node: claims it
//! emitted on an earlier run and not on this one are retracted, and the run
//! makes absences observable for the relations the extractor `EMITS`.

use std::collections::BTreeSet;

use taggart_model::io::{ReplayInput, RevPoint};
use taggart_model::query::LineageInfo;
use serde::{Deserialize, Serialize};
use taggart_model::{codec, Claim, ClaimId, Modality, Write, WriteContext, STORE_SCOPE};
use taggart_ports::{Backend, BlobPort, FactPort, LogPort, LogRecord, QueuePort, Revision, StatePort};

use crate::confront::Triple;
use crate::open::run_key;
use crate::pin::specifier_fingerprint;
use crate::schema::{self, ClaimView};
use crate::{Engine, EngineError, ExtractorRun, SubmitOutcome};

/// Which contract a source implements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SourceKind {
    Extractor,
    Producer,
}

impl SourceKind {
    pub fn name(self) -> &'static str {
        match self {
            SourceKind::Extractor => "extractor",
            SourceKind::Producer => "producer",
        }
    }
}

/// A declared extractor or producer, as [`Engine::sources`] reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceDecl {
    pub name: String,
    pub kind: SourceKind,
    /// `HAS implementation:`, as written.
    pub implementation: Option<String>,
    /// `HAS config:`: a `blob:sha256:…` reference or the bytes themselves.
    pub config: Option<String>,
    pub emits: Vec<String>,
}

/// The table runs under way are kept in.
pub(crate) const RUNS_PENDING: &str = "runs-pending";

/// The table of what abandoned runs committed, by run key: the next run to
/// finish on the node retracts what of it that run does not emit.
pub(crate) const RUNS_RESIDUE: &str = "runs-residue";

/// An extractor run under way: begun, with some batches committed, not yet
/// finished ([`Engine::begin_run`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRun {
    pub extractor: String,
    pub node: String,
    pub rev: String,
    pub fingerprint: String,
    pub version: Option<String>,
    /// What its batches emitted.
    pub emitted: BTreeSet<ClaimId>,
    /// The checkpoint of its last committed batch: where it continues.
    pub checkpoint: Option<String>,
    pub batches: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunReport {
    pub outcomes: Vec<SubmitOutcome>,
    /// Retractions of claims the extractor no longer emits.
    pub retracted: Vec<SubmitOutcome>,
    /// Why the run was refused before anything was written (`law/fingerprint`).
    pub refused: Option<String>,
}

/// What an extractor's writes record as their tool: `<version>@sha256:<fingerprint>`,
/// or `sha256:<fingerprint>` for an artifact with no version (`file://`).
pub fn stamp(version: Option<&str>, fingerprint: &str) -> String {
    match version {
        Some(v) => format!("{v}@sha256:{fingerprint}"),
        None => format!("sha256:{fingerprint}"),
    }
}

/// The fingerprint a [`stamp`] names.
pub fn stamped_fingerprint(tool: &str) -> Option<&str> {
    tool.rsplit_once("sha256:").map(|(_, fp)| fp).filter(|fp| !fp.is_empty())
}

impl<B: Backend> Engine<B> {
    /// Records a revision of an artifact node, with its content.
    pub fn record_revision(&mut self, node: &str, rev: &str, parents: &[&str], content: &[u8]) -> Result<(), EngineError> {
        self.record_revision_by(node, rev, parents, content, None)
    }

    /// Records a revision with the source that wrote it. A revision an agent
    /// or pair wrote has no lineage until an owner accepts it (D5).
    pub fn record_revision_by(
        &mut self,
        node: &str,
        rev: &str,
        parents: &[&str],
        content: &[u8],
        author: Option<&str>,
    ) -> Result<(), EngineError> {
        self.record(node, rev, parents, content, author, None, None)
    }

    /// Records a revision a non-deterministic source produced, with the
    /// fingerprint of the artifact it ran and the revisions it read, so replay
    /// never has to run it again (`law/replay`).
    #[allow(clippy::too_many_arguments)]
    pub fn record_produced(
        &mut self,
        node: &str,
        rev: &str,
        parents: &[&str],
        content: &[u8],
        author: &str,
        fingerprint: &str,
        inputs: &[(&str, &str)],
    ) -> Result<(), EngineError> {
        let inputs = inputs.iter().map(|(n, r)| RevPoint::new(*n, *r)).collect();
        self.record(node, rev, parents, content, Some(author), Some(fingerprint.to_string()), Some(inputs))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &mut self,
        node: &str,
        rev: &str,
        parents: &[&str],
        content: &[u8],
        author: Option<&str>,
        fingerprint: Option<String>,
        inputs: Option<Vec<RevPoint>>,
    ) -> Result<(), EngineError> {
        if let Some(p) = inputs.iter().flatten().find(|p| self.stores.log.revision(&p.node, &p.rev).is_none()) {
            return Err(EngineError::Law(format!("{node}@{rev} read {p}, which is not recorded")));
        }
        let check = ReplayInput {
            node: node.into(),
            rev: rev.into(),
            author: author.map(str::to_string),
            fingerprint: fingerprint.clone(),
            inputs: inputs.clone(),
        };
        let refused = self.replay_check(&check).map_err(EngineError::Law)?;
        if !refused.is_empty() {
            return Err(EngineError::Law(refused.join("; ")));
        }
        let content_hash = self.stores.blobs.put(content.to_vec());
        self.stores.log.append(LogRecord::Revision(Revision {
            node: node.into(),
            rev: rev.into(),
            parents: parents.iter().map(|p| p.to_string()).collect(),
            content_hash: content_hash.clone(),
            author: author.map(str::to_string),
            fingerprint,
            inputs,
        }))?;
        let _ = self.stores.blobs.pin(&content_hash, crate::retention::RETAIN);
        self.queue_extraction(node, rev, content, author);
        self.queue_index(node, rev);
        self.gen.touched.insert(node.to_string());
        // A new head revision invalidates absences observed on the old one.
        for t in self.triples_about(node, None) {
            self.touched.insert(t);
        }
        self.settle();
        Ok(())
    }

    /// Moves a branch ref: on `name`, each listed node's head becomes `rev`.
    pub fn set_ref(&mut self, name: &str, heads: &[(&str, &str)]) -> Result<(), EngineError> {
        let heads = heads.iter().map(|(node, rev)| RevPoint::new(*node, *rev)).collect();
        self.stores.log.set_ref(name, heads)?;
        self.sync();
        Ok(())
    }

    /// Runs an extractor's output for one node revision through the pipeline.
    /// `fingerprint` is the hex sha256 of the artifact the host actually ran.
    pub fn run_extractor(&mut self, extractor: &str, fingerprint: &str, node: &str, rev: &str, claims: Vec<Claim>) -> RunReport {
        self.run_extractor_as(extractor, fingerprint, None, node, rev, claims)
    }

    /// [`Engine::run_extractor`] for an artifact at a resolved `version`, the
    /// package version or git commit its specifier names. Each write records
    /// the version and fingerprint as its tool ([`stamp`]), outside the claim,
    /// so the claim's key and belief series carry on across upgrades.
    pub fn run_extractor_as(
        &mut self,
        extractor: &str,
        fingerprint: &str,
        version: Option<&str>,
        node: &str,
        rev: &str,
        claims: Vec<Claim>,
    ) -> RunReport {
        let mut run = match self.begin_run(extractor, fingerprint, version, node, rev) {
            Ok(run) => run,
            Err(why) => return RunReport { outcomes: Vec::new(), retracted: Vec::new(), refused: Some(why) },
        };
        let outcomes = self.propose_batch(&mut run, claims);
        let retracted = self.finish_run(run);
        RunReport { outcomes, retracted, refused: None }
    }

    /// Begins a run of `extractor` on `node@rev`, or picks up the one under
    /// way there as the same artifact. Nothing is retracted until the run
    /// finishes, and until then it is not the extractor's run on the node.
    pub fn begin_run(&mut self, extractor: &str, fingerprint: &str, version: Option<&str>, node: &str, rev: &str) -> Result<PendingRun, String> {
        if let Err(why) = self.check_fingerprint(extractor, fingerprint) {
            self.warnings.push(format!("health: {why}"));
            return Err(why);
        }
        if let Some(run) = self.pending_run(extractor, node).filter(|r| r.rev == rev && r.fingerprint == fingerprint) {
            return Ok(run);
        }
        self.abandon_run(extractor, node);
        let run = PendingRun {
            extractor: extractor.to_string(),
            node: node.to_string(),
            rev: rev.to_string(),
            fingerprint: fingerprint.to_string(),
            version: version.map(str::to_string),
            emitted: BTreeSet::new(),
            checkpoint: None,
            batches: 0,
        };
        self.save_pending(&run, &[]);
        Ok(run)
    }

    /// The run under way for `extractor` on `node`, as its committed batches
    /// left it.
    pub fn pending_run(&self, extractor: &str, node: &str) -> Option<PendingRun> {
        let key = run_key(extractor, node);
        let mut run: PendingRun = codec::decode(&self.stores.state.get(RUNS_PENDING, &key)?).ok()?;
        let prefix = format!("{key}\u{1}");
        for (k, bytes) in self.stores.state.load(RUNS_PENDING) {
            if k.starts_with(&prefix) {
                run.emitted.extend(codec::decode::<Vec<ClaimId>>(&bytes).unwrap_or_default());
            }
        }
        Some(run)
    }

    /// Commits one batch of a run with the checkpoint the extractor gave
    /// it, so a run that stops continues after the batch.
    pub fn run_batch(&mut self, run: &mut PendingRun, claims: Vec<Claim>, checkpoint: Option<String>) -> Vec<SubmitOutcome> {
        let outcomes = self.propose_batch(run, claims);
        if checkpoint.is_some() {
            run.checkpoint = checkpoint;
        }
        self.settle();
        outcomes
    }

    /// Proposes a batch under the run's stamp and anchor; records what it
    /// emitted.
    fn propose_batch(&mut self, run: &mut PendingRun, claims: Vec<Claim>) -> Vec<SubmitOutcome> {
        let context = (!run.fingerprint.is_empty())
            .then(|| WriteContext { tool: Some(stamp(run.version.as_deref(), &run.fingerprint)), ..WriteContext::default() });
        let anchor = format!("{}@{}", run.node, run.rev);
        self.depth += 1;
        let mut emitted = Vec::new();
        let mut outcomes = Vec::new();
        for claim in claims {
            // A capped emission still found the claim: its uncapped key stays emitted.
            let found = self.key(&claim).ok().map(|k| k.id);
            let mut write = Write::new(claim, &run.extractor).anchored(anchor.clone());
            if let Some(c) = &context {
                write = write.under(c.clone());
            }
            let outcome = self.propose(write);
            if let Some(id) = outcome.id() {
                emitted.push(id.clone());
                emitted.extend(found);
            }
            outcomes.push(outcome);
        }
        self.depth -= 1;
        run.batches += 1;
        run.emitted.extend(emitted.iter().cloned());
        self.save_pending(run, &emitted);
        outcomes
    }

    /// Finishes a run: retracts what the extractor emitted on its last run,
    /// or on a run abandoned since, and not on this one, and makes this its
    /// run on the node. A claim the extractor's run on another node emits,
    /// finished or under way, stays. Returns the retractions.
    pub fn finish_run(&mut self, run: PendingRun) -> Vec<SubmitOutcome> {
        let context = (!run.fingerprint.is_empty())
            .then(|| WriteContext { tool: Some(stamp(run.version.as_deref(), &run.fingerprint)), ..WriteContext::default() });
        let under = |w: Write| match &context {
            Some(c) => w.under(c.clone()),
            None => w,
        };
        let (extractor, node) = (run.extractor.as_str(), run.node.as_str());
        let anchor = format!("{node}@{}", run.rev);
        self.depth += 1;
        let run_key = (extractor.to_string(), node.to_string());
        let previous = self.runs.get(&run_key).map(|r| r.emitted.clone()).unwrap_or_default();
        self.cluster_continuity(&anchor, &previous, &run.emitted);
        let key = crate::open::run_key(extractor, node);
        let mut dropped: BTreeSet<ClaimId> = previous.difference(&run.emitted).cloned().collect();
        dropped.extend(self.residue(&key).into_iter().filter(|id| !run.emitted.contains(id)));
        let pending = if dropped.is_empty() { BTreeSet::new() } else { self.pending_elsewhere(extractor, node) };
        dropped.retain(|id| !pending.contains(id) && !self.emitted_elsewhere(extractor, node, id));
        let mut retracted = Vec::new();
        for id in &dropped {
            let Some(stored) = self.stores.facts.claim(id) else { continue };
            let write = under(Write::new(stored.claim, extractor).anchored(anchor.clone()).retraction());
            retracted.push(self.propose(write));
        }
        self.set_run(run_key, ExtractorRun { rev: run.rev.clone(), emitted: run.emitted.clone() });
        let head = self.stores.log.head();
        self.stores.queue.set_cursor(&format!("run/{extractor}/{node}"), head);

        let emits: BTreeSet<String> = schema::emits(&self.view(), extractor).into_iter().collect();
        let inherited: Vec<_> = self.norm_triples(node).into_iter().filter(|t| emits.contains(&t.relation)).collect();
        for t in self.triples_about(node, Some(&emits)).into_iter().chain(inherited) {
            self.touched.insert(t);
        }
        self.depth -= 1;
        self.stores.state.put(RUNS_RESIDUE, &key, None);
        self.drop_pending(extractor, node);
        self.settle();
        retracted
    }

    /// Drops the run under way for `extractor` on `node`, if any. What its
    /// batches committed stays, as residue the next run to finish there
    /// retracts what of it it does not emit.
    pub fn abandon_run(&mut self, extractor: &str, node: &str) {
        let Some(run) = self.pending_run(extractor, node) else {
            return self.drop_pending(extractor, node);
        };
        if !run.emitted.is_empty() {
            let key = run_key(extractor, node);
            let mut residue = self.residue(&key);
            residue.extend(run.emitted);
            self.stores.state.put(RUNS_RESIDUE, &key, Some(codec::encode(&residue)));
        }
        self.drop_pending(extractor, node);
    }

    /// What runs abandoned on a node since its last finished run committed.
    fn residue(&self, key: &str) -> BTreeSet<ClaimId> {
        self.stores.state.get(RUNS_RESIDUE, key).and_then(|b| codec::decode(&b).ok()).unwrap_or_default()
    }

    /// Whether `extractor`'s last finished run on another node emitted `id`.
    fn emitted_elsewhere(&self, extractor: &str, node: &str, id: &ClaimId) -> bool {
        self.emitters.get(id).is_some_and(|e| e.iter().any(|(x, n)| x == extractor && n != node))
    }

    /// What the batches of `extractor`'s runs under way on other nodes emitted.
    fn pending_elsewhere(&self, extractor: &str, node: &str) -> BTreeSet<ClaimId> {
        let mut out = BTreeSet::new();
        let mine = run_key(extractor, node);
        let prefix = run_key(extractor, "");
        for (k, bytes) in self.stores.state.load(RUNS_PENDING) {
            let Some((run, _batch)) = k.split_once('\u{1}') else { continue };
            if run.starts_with(&prefix) && run != mine {
                out.extend(codec::decode::<Vec<ClaimId>>(&bytes).unwrap_or_default());
            }
        }
        out
    }

    /// Removes the rows of the run under way for `extractor` on `node`.
    fn drop_pending(&mut self, extractor: &str, node: &str) {
        let key = run_key(extractor, node);
        if self.stores.state.get(RUNS_PENDING, &key).is_none() {
            return;
        }
        let prefix = format!("{key}\u{1}");
        for (k, _) in self.stores.state.load(RUNS_PENDING) {
            if k == key || k.starts_with(&prefix) {
                self.stores.state.put(RUNS_PENDING, &k, None);
            }
        }
    }

    /// Writes a run's header, and the ids its last batch emitted.
    fn save_pending(&mut self, run: &PendingRun, batch: &[ClaimId]) {
        let key = run_key(&run.extractor, &run.node);
        let header = PendingRun { emitted: BTreeSet::new(), ..run.clone() };
        self.stores.state.put(RUNS_PENDING, &key, Some(codec::encode(&header)));
        if !batch.is_empty() {
            self.stores.state.put(RUNS_PENDING, &format!("{key}\u{1}{:08}", run.batches), Some(codec::encode(&batch.to_vec())));
        }
    }

    /// `law/fingerprint` (engine core): a source that `EMITS` runs only as the
    /// artifact its `HAS implementation:` pins. A mismatch disables it, so a
    /// silently swapped binary cannot write observed claims.
    fn check_fingerprint(&self, extractor: &str, running: &str) -> Result<(), String> {
        let view = self.view();
        if schema::emits(&view, extractor).is_empty() {
            return Ok(());
        }
        let spec = schema::source_info(&view, extractor).implementation;
        match spec.as_deref().and_then(specifier_fingerprint) {
            None => Err(format!("{extractor} EMITS but pins no implementation: declare `HAS implementation:` with a sha256 digest")),
            Some(pinned) if pinned != running.to_ascii_lowercase() => {
                Err(format!("{extractor} ran an artifact with sha256 {running}, not the pinned {pinned}, so it is disabled until re-pinned"))
            }
            Some(_) => Ok(()),
        }
    }

    /// The fingerprint a source pins, for a host that runs exactly it.
    pub fn pinned_fingerprint(&self, source: &str) -> Option<String> {
        schema::source_info(&self.view(), source).implementation.as_deref().and_then(specifier_fingerprint)
    }

    /// The declared extractors and producers, by name, for a host that runs
    /// them: what each pins, its `HAS config:`, and what it `EMITS`. A
    /// source's own declaration wins over its type's.
    pub fn sources(&self) -> Vec<SourceDecl> {
        let view = self.view();
        let producers = schema::instances(&view, "Producer");
        let extractors = schema::instances(&view, "Extractor");
        let mut out: Vec<SourceDecl> = Vec::new();
        for name in producers.union(&extractors) {
            let name = name.clone();
            let kind = if producers.contains(&name) { SourceKind::Producer } else { SourceKind::Extractor };
            let config = std::iter::once(name.clone())
                .chain(schema::types(&view, &name))
                .find_map(|n| schema::latest_attr(&view, &n, "config"));
            out.push(SourceDecl {
                implementation: schema::source_info(&view, &name).implementation,
                emits: schema::emits(&view, &name),
                config,
                kind,
                name,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// `store HAS registry:`: where package specifiers resolve.
    pub fn registry(&self) -> Option<String> {
        schema::attr_text(&schema::declarations(&self.view(), STORE_SCOPE), "registry")
    }

    /// Raises a `health:` warning, once, for a host that could not run a
    /// source as it is pinned.
    pub fn raise_health(&mut self, why: &str) {
        let w = format!("health: {why}");
        if !self.warnings.contains(&w) {
            self.warnings.push(w);
        }
    }

    /// Whether revision `rev` of `node` has lineage (D5), memoized until the
    /// log moves.
    pub(crate) fn lineage(&self, node: &str, rev: &str) -> LineageInfo {
        let head = self.stores.log.head();
        let key = (node.to_string(), rev.to_string());
        if let Some((seq, l)) = self.lineage_memo.borrow().get(&key) {
            if *seq == head {
                return l.clone();
            }
        }
        let l = self.compute_lineage(node, rev);
        self.lineage_memo.borrow_mut().insert(key, (head, l.clone()));
        l
    }

    /// A recorded revision has lineage when it is merged into a trusted ref
    /// (if the node, a scope it is part of, or `store` declares any), and each
    /// revision in its history an agent or pair wrote is covered by an owner's
    /// `MUST ACCEPTS node @rev:A`, with `A` between that revision and this one.
    fn compute_lineage(&self, node: &str, rev: &str) -> LineageInfo {
        let broken = |why: String| LineageInfo { merged_into: None, broken: Some(why) };
        let log = &self.stores.log;
        if log.revision(node, rev).is_none() {
            return broken(format!("{node}@{rev} is not a recorded revision"));
        }
        let view = self.view();
        let mut scopes = vec![node.to_string()];
        scopes.extend(schema::ancestors(&view, node, "PART-OF"));
        scopes.push(STORE_SCOPE.to_string());
        let trusted: Vec<String> = scopes
            .iter()
            .flat_map(|s| schema::attr(&schema::declarations(&view, s), "trusted-ref").into_iter().map(schema::text).collect::<Vec<_>>())
            .collect();
        let merged_into = trusted
            .iter()
            .find(|r| {
                log.ref_heads(r, None)
                    .is_some_and(|hs| hs.iter().any(|h| h.node == node && log.is_ancestor(node, rev, &h.rev)))
            })
            .cloned();
        if !trusted.is_empty() && merged_into.is_none() {
            return broken(format!("{node}@{rev} is not merged into a trusted ref ({})", trusted.join(", ")));
        }

        let owners: BTreeSet<String> = schema::owners(&view, node).into_iter().map(|o| o.principal).collect();
        let authoritative = |p: &str| {
            owners.contains(p) || schema::ancestors(&view, p, "PART-OF").iter().any(|g| owners.contains(g))
        };
        let accepted: Vec<String> = view
            .with_relation("ACCEPTS")
            .into_iter()
            .map(|(_, c)| c)
            .filter(|c| c.modality == Modality::Must && !c.negated && c.object_id() == node && authoritative(&c.subject_id()))
            .filter_map(|c| c.context("rev").map(str::to_string))
            .collect();
        let mut seen = BTreeSet::new();
        let mut frontier = vec![rev.to_string()];
        while let Some(r) = frontier.pop() {
            if !seen.insert(r.clone()) {
                continue;
            }
            let Some(info) = log.revision(node, &r) else { continue };
            frontier.extend(info.revision.parents.iter().cloned());
            let Some(author) = info.revision.author else { continue };
            if !schema::types(&view, &author).iter().any(|t| t == "Agent" || t == "Pair") {
                continue;
            }
            if !accepted.iter().any(|a| log.is_ancestor(node, &r, a) && log.is_ancestor(node, a, rev)) {
                return broken(format!("{node}@{r} was written by {author}, and no owner of {node} ACCEPTS a revision that includes it"));
            }
        }
        LineageInfo { merged_into, broken: None }
    }

    pub(crate) fn triples_about(&self, node: &str, relations: Option<&BTreeSet<String>>) -> Vec<Triple> {
        self.stores
            .facts
            .about(node)
            .into_iter()
            .filter_map(|id: ClaimId| self.triple_of(&id))
            .filter(|t| t.subject == node && relations.is_none_or(|r| r.contains(&t.relation)))
            .collect()
    }

    /// The claim ids an extractor emitted on its last run for a node.
    pub fn last_run(&self, extractor: &str, node: &str) -> Option<(String, Vec<ClaimId>)> {
        self.runs
            .get(&(extractor.to_string(), node.to_string()))
            .map(|r| (r.rev.clone(), r.emitted.iter().cloned().collect()))
    }

    /// Replaces a source's last run for a node, and the claims it emitted
    /// in [`Engine::emitters`].
    pub(crate) fn set_run(&mut self, key: (String, String), run: ExtractorRun) {
        let old = self.runs.get(&key).map(|r| r.emitted.clone()).unwrap_or_default();
        for id in old.symmetric_difference(&run.emitted) {
            self.touch_id(id);
        }
        if let Some(old) = self.runs.get(&key) {
            for id in &old.emitted {
                if let Some(e) = self.emitters.get_mut(id) {
                    e.remove(&key);
                    if e.is_empty() {
                        self.emitters.remove(id);
                    }
                }
            }
        }
        for id in &run.emitted {
            self.emitters.entry(id.clone()).or_default().insert(key.clone());
        }
        self.persist(crate::open::RUNS, crate::open::run_key(&key.0, &key.1));
        self.runs.insert(key, run);
    }
}
