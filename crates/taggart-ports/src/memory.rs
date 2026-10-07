//! The in-memory reference backend.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use taggart_model::io::RevPoint;
use taggart_model::{sha256_hex, Claim, ClaimId, ClaimKey, KeyObject};

use crate::*;

pub struct Memory;

impl Backend for Memory {
    type Log = MemoryLog;
    type Facts = MemoryFacts;
    type Projection = MemoryProjection;
    type Index = MemoryIndex;
    type Queue = MemoryQueue;
    type Blobs = MemoryBlobs;
    type State = MemoryState;

    fn open() -> Stores<Self> {
        Stores {
            log: MemoryLog::default(),
            facts: MemoryFacts::default(),
            projection: MemoryProjection::default(),
            index: MemoryIndex::default(),
            queue: MemoryQueue::default(),
            blobs: MemoryBlobs::default(),
            state: MemoryState::default(),
        }
    }
}

impl Clone for Stores<Memory> {
    fn clone(&self) -> Self {
        Stores {
            log: self.log.clone(),
            facts: self.facts.clone(),
            projection: self.projection.clone(),
            index: self.index.clone(),
            queue: self.queue.clone(),
            blobs: self.blobs.clone(),
            state: self.state.clone(),
        }
    }
}

#[derive(Default, Clone)]
pub struct MemoryLog {
    records: Vec<LogRecord>,
    genesis: Option<ClaimId>,
    revisions: HashMap<(String, String), RevisionInfo>,
    heads: HashMap<String, String>,
    /// Each ref's moves, in log order.
    refs: HashMap<String, Vec<(Seq, Vec<RevPoint>)>>,
}

impl LogPort for MemoryLog {
    fn append(&mut self, record: LogRecord) -> PortResult<Seq> {
        let seq = self.records.len() as Seq + 1;
        match &record {
            LogRecord::Genesis { claim, .. } => {
                if self.genesis.is_some() {
                    return Err(PortError::DuplicateGenesis);
                }
                self.genesis = Some(claim.clone());
            }
            LogRecord::Revision(r) => {
                let key = (r.node.clone(), r.rev.clone());
                if self.revisions.contains_key(&key) {
                    return Err(PortError::DuplicateRevision { node: r.node.clone(), rev: r.rev.clone() });
                }
                let mut generation = 1;
                for parent in &r.parents {
                    let info = self.revisions.get(&(r.node.clone(), parent.clone())).ok_or_else(|| {
                        PortError::UnknownParent { node: r.node.clone(), rev: r.rev.clone(), parent: parent.clone() }
                    })?;
                    generation = generation.max(info.generation + 1);
                }
                self.revisions.insert(key, RevisionInfo { revision: r.clone(), generation, seq });
                self.heads.insert(r.node.clone(), r.rev.clone());
            }
            LogRecord::Ref { name, heads } => {
                if let Some(h) = heads.iter().find(|h| !self.revisions.contains_key(&(h.node.clone(), h.rev.clone()))) {
                    return Err(PortError::UnknownRevision { node: h.node.clone(), rev: h.rev.clone() });
                }
                self.refs.entry(name.clone()).or_default().push((seq, heads.clone()));
            }
            _ => {}
        }
        self.records.push(record);
        Ok(seq)
    }

    fn get(&self, seq: Seq) -> Option<LogRecord> {
        seq.checked_sub(1).and_then(|i| self.records.get(i as usize)).cloned()
    }

    fn since(&self, after: Seq) -> Vec<(Seq, LogRecord)> {
        self.records
            .iter()
            .enumerate()
            .skip(after as usize)
            .map(|(i, r)| (i as Seq + 1, r.clone()))
            .collect()
    }

    fn head(&self) -> Seq {
        self.records.len() as Seq
    }

    fn genesis(&self) -> Option<ClaimId> {
        self.genesis.clone()
    }

    fn revision(&self, node: &str, rev: &str) -> Option<RevisionInfo> {
        self.revisions.get(&(node.to_string(), rev.to_string())).cloned()
    }

    fn head_revision(&self, node: &str) -> Option<RevisionInfo> {
        self.heads.get(node).and_then(|rev| self.revision(node, rev))
    }

    fn is_ancestor(&self, node: &str, ancestor: &str, descendant: &str) -> bool {
        let Some(target) = self.revision(node, ancestor) else { return false };
        let mut stack = vec![descendant.to_string()];
        let mut seen = BTreeSet::new();
        while let Some(rev) = stack.pop() {
            if rev == ancestor {
                return true;
            }
            if !seen.insert(rev.clone()) {
                continue;
            }
            if let Some(info) = self.revision(node, &rev) {
                if info.generation > target.generation {
                    stack.extend(info.revision.parents.iter().cloned());
                }
            }
        }
        false
    }

    fn ref_heads(&self, name: &str, at: Option<Seq>) -> Option<Vec<RevPoint>> {
        let moves: Vec<_> = self.refs.get(name)?.iter().filter(|(seq, _)| at.is_none_or(|at| *seq <= at)).collect();
        if moves.is_empty() {
            return None;
        }
        let mut heads: BTreeMap<&str, &RevPoint> = BTreeMap::new();
        for (_, points) in moves {
            for p in points {
                heads.insert(p.node.as_str(), p);
            }
        }
        Some(heads.into_values().cloned().collect())
    }
}

#[derive(Default, Clone)]
pub struct MemoryFacts {
    claims: HashMap<ClaimId, StoredClaim>,
    order: Vec<ClaimId>,
    by_relation: HashMap<String, Vec<ClaimId>>,
    by_subject: HashMap<String, Vec<ClaimId>>,
    by_node: HashMap<String, Vec<ClaimId>>,
    /// By (node object, relation).
    by_object: HashMap<(String, String), Vec<ClaimId>>,
    /// By (subject, relation).
    by_subject_relation: HashMap<(String, String), Vec<ClaimId>>,
    /// By (subject or node object, relation).
    by_node_relation: HashMap<(String, String), Vec<ClaimId>>,
    /// By (subject, relation, node object).
    by_triple: HashMap<(String, String, String), Vec<ClaimId>>,
    by_label: HashMap<String, BTreeSet<ClaimId>>,
    series: HashMap<ClaimId, Vec<Assertion>>,
    supports: BTreeMap<SupportId, Support>,
    /// Support ids by the claim they support, and by each premise.
    by_claim: HashMap<ClaimId, BTreeSet<SupportId>>,
    by_premise: HashMap<ClaimId, BTreeSet<SupportId>>,
    next_support: u64,
    generation: Generation,
    nodes: NodeGenerations,
}

impl MemoryFacts {
    fn indexed(&self, index: &HashMap<ClaimId, BTreeSet<SupportId>>, claim: &ClaimId) -> Vec<Support> {
        index.get(claim).into_iter().flatten().filter_map(|id| self.supports.get(id)).cloned().collect()
    }
}

impl FactPort for MemoryFacts {
    fn upsert_claim(&mut self, id: &ClaimId, key: &ClaimKey, claim: &Claim, seq: Seq) -> bool {
        self.generation.bump();
        self.nodes.touch(key);
        if let Some(label) = &claim.label {
            self.by_label.entry(label.clone()).or_default().insert(id.clone());
        }
        if let Some(stored) = self.claims.get_mut(id) {
            if let Some(old) = stored.claim.label.as_ref().filter(|l| claim.label.as_ref() != Some(*l)) {
                if let Some(ids) = self.by_label.get_mut(old) {
                    ids.remove(id);
                }
            }
            stored.claim = claim.clone();
            return false;
        }
        self.claims.insert(
            id.clone(),
            StoredClaim { id: id.clone(), key: key.clone(), claim: claim.clone(), first_seq: seq },
        );
        self.order.push(id.clone());
        self.by_relation.entry(key.relation.clone()).or_default().push(id.clone());
        self.by_subject.entry(key.subject.clone()).or_default().push(id.clone());
        self.by_node.entry(key.subject.clone()).or_default().push(id.clone());
        self.by_subject_relation.entry((key.subject.clone(), key.relation.clone())).or_default().push(id.clone());
        self.by_node_relation.entry((key.subject.clone(), key.relation.clone())).or_default().push(id.clone());
        if let KeyObject::Node(object) = &key.object {
            if object != &key.subject {
                self.by_node.entry(object.clone()).or_default().push(id.clone());
                self.by_node_relation.entry((object.clone(), key.relation.clone())).or_default().push(id.clone());
            }
            self.by_object.entry((object.clone(), key.relation.clone())).or_default().push(id.clone());
            self.by_triple.entry((key.subject.clone(), key.relation.clone(), object.clone())).or_default().push(id.clone());
        }
        true
    }

    fn claim(&self, id: &ClaimId) -> Option<StoredClaim> {
        self.claims.get(id).cloned()
    }

    fn claims(&self) -> Vec<ClaimId> {
        self.order.clone()
    }

    fn with_relation(&self, relation: &str) -> Vec<ClaimId> {
        self.by_relation.get(relation).cloned().unwrap_or_default()
    }

    fn with_subject(&self, node: &str) -> Vec<ClaimId> {
        self.by_subject.get(node).cloned().unwrap_or_default()
    }

    fn about(&self, node: &str) -> Vec<ClaimId> {
        self.by_node.get(node).cloned().unwrap_or_default()
    }

    fn with_object(&self, object: &str, relation: &str) -> Vec<ClaimId> {
        self.by_object.get(&(object.to_string(), relation.to_string())).cloned().unwrap_or_default()
    }

    fn with_subject_relation(&self, node: &str, relation: &str) -> Vec<ClaimId> {
        self.by_subject_relation.get(&(node.to_string(), relation.to_string())).cloned().unwrap_or_default()
    }

    fn about_relation(&self, node: &str, relation: &str) -> Vec<ClaimId> {
        self.by_node_relation.get(&(node.to_string(), relation.to_string())).cloned().unwrap_or_default()
    }

    fn with_triple(&self, subject: &str, relation: &str, object: &str) -> Vec<ClaimId> {
        self.by_triple.get(&(subject.to_string(), relation.to_string(), object.to_string())).cloned().unwrap_or_default()
    }

    fn assert(&mut self, id: &ClaimId, assertion: Assertion) -> PortResult<()> {
        if !self.claims.contains_key(id) {
            return Err(PortError::UnknownClaim(id.clone()));
        }
        self.series.entry(id.clone()).or_default().push(assertion);
        Ok(())
    }

    fn series(&self, id: &ClaimId) -> Vec<Assertion> {
        self.series.get(id).cloned().unwrap_or_default()
    }

    fn add_support(&mut self, claim: &ClaimId, kind: SupportKind, via: &str, because: &[ClaimId]) -> SupportId {
        if let Some(existing) = self
            .indexed(&self.by_claim, claim)
            .into_iter()
            .find(|s| s.kind == kind && s.via == via && s.because == because)
        {
            return existing.id;
        }
        self.next_support += 1;
        let id = SupportId(self.next_support);
        self.by_claim.entry(claim.clone()).or_default().insert(id);
        for p in because {
            self.by_premise.entry(p.clone()).or_default().insert(id);
        }
        self.supports.insert(
            id,
            Support { id, claim: claim.clone(), kind, via: via.to_string(), because: because.to_vec() },
        );
        id
    }

    fn remove_support(&mut self, id: SupportId) -> Option<Support> {
        let s = self.supports.remove(&id)?;
        let unindex = |index: &mut HashMap<ClaimId, BTreeSet<SupportId>>, key: &ClaimId| {
            if let Some(ids) = index.get_mut(key) {
                ids.remove(&id);
                if ids.is_empty() {
                    index.remove(key);
                }
            }
        };
        unindex(&mut self.by_claim, &s.claim);
        for p in &s.because {
            unindex(&mut self.by_premise, p);
        }
        Some(s)
    }

    fn supports(&self, claim: &ClaimId) -> Vec<Support> {
        self.indexed(&self.by_claim, claim)
    }

    fn dependents(&self, premise: &ClaimId) -> Vec<Support> {
        self.indexed(&self.by_premise, premise)
    }

    fn labeled(&self, label: &str) -> Vec<ClaimId> {
        self.by_label.get(label).into_iter().flatten().cloned().collect()
    }

    fn supports_via(&self, kind: SupportKind, via: &str) -> Vec<Support> {
        self.supports.values().filter(|s| s.kind == kind && s.via == via).cloned().collect()
    }

    fn generation(&self) -> u64 {
        self.generation.get()
    }

    fn node_generation(&self, node: &str) -> u64 {
        self.nodes.get(node)
    }
}

#[derive(Default, Clone)]
pub struct MemoryState {
    tables: HashMap<String, BTreeMap<String, Vec<u8>>>,
}

impl StatePort for MemoryState {
    fn put(&mut self, table: &str, key: &str, value: Option<Vec<u8>>) {
        match value {
            Some(v) => {
                self.tables.entry(table.to_string()).or_default().insert(key.to_string(), v);
            }
            None => {
                if let Some(t) = self.tables.get_mut(table) {
                    t.remove(key);
                }
            }
        }
    }

    fn get(&self, table: &str, key: &str) -> Option<Vec<u8>> {
        self.tables.get(table).and_then(|t| t.get(key)).cloned()
    }

    fn load(&self, table: &str) -> Vec<(String, Vec<u8>)> {
        self.tables.get(table).into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

#[derive(Default, Clone)]
pub struct MemoryProjection {
    intervals: BTreeMap<ClaimId, Vec<(Seq, Option<Seq>)>>,
    continuity: HashMap<ClaimId, ClaimId>,
    generation: Generation,
}

impl ProjectionPort for MemoryProjection {
    fn open(&mut self, id: &ClaimId, seq: Seq) -> PortResult<()> {
        if self.is_live(id) {
            return Err(PortError::AlreadyLive(id.clone()));
        }
        self.intervals.entry(id.clone()).or_default().push((seq, None));
        self.generation.bump();
        Ok(())
    }

    fn close(&mut self, id: &ClaimId, seq: Seq) -> PortResult<()> {
        match self.intervals.get_mut(id).and_then(|v| v.last_mut()) {
            Some(last) if last.1.is_none() => {
                last.1 = Some(seq);
                self.generation.bump();
                Ok(())
            }
            _ => Err(PortError::NotLive(id.clone())),
        }
    }

    fn is_live(&self, id: &ClaimId) -> bool {
        self.intervals.get(id).and_then(|v| v.last()).is_some_and(|last| last.1.is_none())
    }

    fn live_at(&self, id: &ClaimId, seq: Seq) -> bool {
        self.intervals
            .get(id)
            .is_some_and(|v| v.iter().any(|&(from, to)| from <= seq && to.is_none_or(|to| seq < to)))
    }

    fn intervals(&self, id: &ClaimId) -> Vec<(Seq, Option<Seq>)> {
        self.intervals.get(id).cloned().unwrap_or_default()
    }

    fn live(&self) -> Vec<ClaimId> {
        self.intervals.iter().filter(|(_, v)| v.last().is_some_and(|l| l.1.is_none())).map(|(k, _)| k.clone()).collect()
    }

    fn set_continuity(&mut self, old: &ClaimId, new: &ClaimId) {
        self.continuity.insert(old.clone(), new.clone());
        self.generation.bump();
    }

    fn current_id(&self, id: &ClaimId) -> ClaimId {
        let mut current = id.clone();
        let mut seen = BTreeSet::from([id.clone()]);
        while let Some(next) = self.continuity.get(&current) {
            if !seen.insert(next.clone()) {
                break;
            }
            current = next.clone();
        }
        current
    }

    fn generation(&self) -> u64 {
        self.generation.get()
    }
}

#[derive(Default, Clone)]
pub struct MemoryIndex {
    vectors: BTreeMap<(String, String), Vec<f32>>,
}

impl IndexPort for MemoryIndex {
    fn upsert(&mut self, model: &str, key: &str, vector: Vec<f32>) {
        self.vectors.insert((model.to_string(), key.to_string()), vector);
    }

    fn remove(&mut self, model: &str, key: &str) {
        self.vectors.remove(&(model.to_string(), key.to_string()));
    }

    fn nearest(&self, model: &str, vector: &[f32], k: usize) -> Vec<(String, f32)> {
        let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
        let q = norm(vector);
        let mut scored: Vec<(String, f32)> = self
            .vectors
            .iter()
            .filter(|((m, _), v)| m == model && v.len() == vector.len())
            .map(|((_, key), v)| {
                let dot: f32 = v.iter().zip(vector).map(|(a, b)| a * b).sum();
                let denom = norm(v) * q;
                (key.clone(), if denom == 0.0 { 0.0 } else { dot / denom })
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k);
        scored
    }
}

/// A deterministic stand-in for a real embedder: signed feature hashing of
/// lowercased words. Texts that share words score high; nothing else does.
#[derive(Clone, Debug)]
pub struct HashEmbedder {
    pub dims: usize,
}

impl Default for HashEmbedder {
    fn default() -> Self {
        HashEmbedder { dims: 256 }
    }
}

impl EmbedPort for HashEmbedder {
    fn model(&self) -> String {
        format!("hash-{}", self.dims)
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        let mut v = vec![0f32; self.dims];
        for word in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
            let mut h: u64 = 0xcbf29ce484222325;
            for b in word.to_lowercase().bytes() {
                h = (h ^ b as u64).wrapping_mul(0x100000001b3);
            }
            let sign = if h >> 63 == 0 { 1.0 } else { -1.0 };
            v[(h % self.dims as u64) as usize] += sign;
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            v.iter_mut().for_each(|x| *x /= norm);
        }
        Ok(v)
    }
}

#[derive(Default, Clone)]
pub struct MemoryQueue {
    jobs: BTreeMap<JobId, Job>,
    next: u64,
    cursors: HashMap<String, u64>,
}

impl QueuePort for MemoryQueue {
    fn enqueue(&mut self, kind: &str, payload: Vec<u8>, not_before: u64) -> JobId {
        self.next += 1;
        let id = JobId(self.next);
        self.jobs.insert(id, Job { id, kind: kind.to_string(), payload, attempts: 0, not_before, leased: false });
        id
    }

    fn lease(&mut self, kind: Option<&str>, now: u64) -> Option<Job> {
        let job = self
            .jobs
            .values_mut()
            .find(|j| !j.leased && j.not_before <= now && kind.is_none_or(|k| j.kind == k))?;
        job.leased = true;
        Some(job.clone())
    }

    fn complete(&mut self, id: JobId) -> PortResult<()> {
        match self.jobs.get(&id) {
            Some(j) if j.leased => {
                self.jobs.remove(&id);
                Ok(())
            }
            _ => Err(PortError::UnknownJob(id.0)),
        }
    }

    fn retry(&mut self, id: JobId, not_before: u64) -> PortResult<()> {
        match self.jobs.get_mut(&id) {
            Some(j) if j.leased => {
                j.leased = false;
                j.attempts += 1;
                j.not_before = not_before;
                Ok(())
            }
            _ => Err(PortError::UnknownJob(id.0)),
        }
    }

    fn pending(&self) -> Vec<Job> {
        self.jobs.values().cloned().collect()
    }

    fn cursor(&self, name: &str) -> Option<u64> {
        self.cursors.get(name).copied()
    }

    fn set_cursor(&mut self, name: &str, value: u64) {
        self.cursors.insert(name.to_string(), value);
    }
}

#[derive(Default, Clone)]
pub struct MemoryBlobs {
    blobs: HashMap<String, Option<Vec<u8>>>,
    pins: HashMap<String, BTreeSet<String>>,
}

impl BlobPort for MemoryBlobs {
    fn put(&mut self, bytes: Vec<u8>) -> String {
        let hash = sha256_hex(&bytes);
        self.blobs.insert(hash.clone(), Some(bytes));
        hash
    }

    fn get(&self, hash: &str) -> Option<Vec<u8>> {
        self.blobs.get(hash).cloned().flatten()
    }

    fn has(&self, hash: &str) -> bool {
        self.blobs.get(hash).is_some_and(Option::is_some)
    }

    fn pin(&mut self, hash: &str, by: &str) -> PortResult<()> {
        if !self.blobs.contains_key(hash) {
            return Err(PortError::UnknownBlob(hash.to_string()));
        }
        self.pins.entry(hash.to_string()).or_default().insert(by.to_string());
        Ok(())
    }

    fn unpin(&mut self, hash: &str, by: &str) {
        if let Some(p) = self.pins.get_mut(hash) {
            p.remove(by);
        }
    }

    fn evict(&mut self, hash: &str) -> PortResult<()> {
        if let Some(by) = self.pins.get(hash).and_then(|p| p.iter().next()) {
            return Err(PortError::Pinned { hash: hash.to_string(), by: by.clone() });
        }
        match self.blobs.get_mut(hash) {
            Some(slot) => {
                *slot = None;
                Ok(())
            }
            None => Err(PortError::UnknownBlob(hash.to_string())),
        }
    }
}
