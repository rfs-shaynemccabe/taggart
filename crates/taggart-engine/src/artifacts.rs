//! Artifact revisions and extractor runs.
//!
//! An extractor run is closed-world for its extractor and node: claims it
//! emitted on an earlier run and not on this one are retracted, and the run
//! makes absences observable for the relations the extractor `EMITS`.

use std::collections::BTreeSet;

use taggart_model::io::{ReplayInput, RevPoint};
use taggart_model::query::LineageInfo;
use taggart_model::{Claim, ClaimId, Modality, Write, STORE_SCOPE};
use taggart_ports::{Backend, BlobPort, FactPort, LogPort, LogRecord, QueuePort, Revision};

use crate::confront::Triple;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunReport {
    pub outcomes: Vec<SubmitOutcome>,
    /// Retractions of claims the extractor no longer emits.
    pub retracted: Vec<SubmitOutcome>,
    /// Why the run was refused before anything was written (`law/fingerprint`).
    pub refused: Option<String>,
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
        if let Err(why) = self.check_fingerprint(extractor, fingerprint) {
            self.warnings.push(format!("health: {why}"));
            return RunReport { outcomes: Vec::new(), retracted: Vec::new(), refused: Some(why) };
        }
        let anchor = format!("{node}@{rev}");
        self.depth += 1;
        let mut emitted = BTreeSet::new();
        let mut outcomes = Vec::new();
        for claim in claims {
            // A capped emission still found the claim: its uncapped key stays emitted.
            let found = self.key(&claim).ok().map(|k| k.id);
            let outcome = self.propose(Write::new(claim, extractor).anchored(anchor.clone()));
            if let Some(id) = outcome.id() {
                emitted.insert(id.clone());
                emitted.extend(found);
            }
            outcomes.push(outcome);
        }
        let run_key = (extractor.to_string(), node.to_string());
        let previous = self.runs.get(&run_key).map(|r| r.emitted.clone()).unwrap_or_default();
        self.cluster_continuity(&anchor, &previous, &emitted);
        let mut retracted = Vec::new();
        for id in previous.difference(&emitted) {
            let Some(stored) = self.stores.facts.claim(id) else { continue };
            let write = Write::new(stored.claim, extractor).anchored(anchor.clone()).retraction();
            retracted.push(self.propose(write));
        }
        self.set_run(run_key, ExtractorRun { rev: rev.to_string(), emitted });
        let head = self.stores.log.head();
        self.stores.queue.set_cursor(&format!("run/{extractor}/{node}"), head);

        let emits: BTreeSet<String> = schema::emits(&self.view(), extractor).into_iter().collect();
        let inherited: Vec<_> = self.norm_triples(node).into_iter().filter(|t| emits.contains(&t.relation)).collect();
        for t in self.triples_about(node, Some(&emits)).into_iter().chain(inherited) {
            self.touched.insert(t);
        }
        self.depth -= 1;
        self.settle();
        RunReport { outcomes, retracted, refused: None }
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
        let mut out: Vec<SourceDecl> = Vec::new();
        for (_, c) in view.with_relation("IS") {
            let name = c.subject_id();
            if c.via_has || out.iter().any(|s| s.name == name) {
                continue;
            }
            let types = schema::types(&view, &name);
            let kind = if types.iter().any(|t| t == "Producer") {
                SourceKind::Producer
            } else if types.iter().any(|t| t == "Extractor") {
                SourceKind::Extractor
            } else {
                continue;
            };
            let config = std::iter::once(name.clone())
                .chain(types)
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
