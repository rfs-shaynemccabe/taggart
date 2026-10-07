//! Engine ports (ARCHITECTURE section 12.4, D10).
//!
//! The engine reaches storage only through these seven traits. The in-memory
//! backend in [`memory`] is the reference; the SQLite backend will implement
//! the same traits and must pass the same [`conformance`] suite.
//!
//! Ports are synchronous and single-writer (D10). Time is the log's sequence
//! number or a caller-supplied logical clock, never the wall clock, so replay
//! is deterministic.

pub mod conformance;
pub mod memory;
mod records;

pub use records::*;

use taggart_model::io::RevPoint;
use taggart_model::{Claim, ClaimId, ClaimKey};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PortError {
    #[error("the store already has a genesis claim")]
    DuplicateGenesis,
    #[error("revision {node}@{rev} is already recorded")]
    DuplicateRevision { node: String, rev: String },
    #[error("revision {node}@{rev} names unknown parent {parent}")]
    UnknownParent { node: String, rev: String, parent: String },
    #[error("revision {node}@{rev} is unknown")]
    UnknownRevision { node: String, rev: String },
    #[error("claim {0} is unknown")]
    UnknownClaim(ClaimId),
    #[error("claim {0} is already live")]
    AlreadyLive(ClaimId),
    #[error("claim {0} is not live")]
    NotLive(ClaimId),
    #[error("job {0} is unknown or not leased")]
    UnknownJob(u64),
    #[error("blob {hash} is pinned by {by}")]
    Pinned { hash: String, by: String },
    #[error("blob {0} is unknown")]
    UnknownBlob(String),
}

pub type PortResult<T> = Result<T, PortError>;

/// A change counter whose values are unique within the process: a new or
/// cloned port starts at one no other port has had, so equal values mean the
/// same port, unchanged.
#[derive(Debug, PartialEq, Eq)]
pub struct Generation(u64);

impl Generation {
    /// A value no generation in this process has had.
    pub fn fresh() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn get(&self) -> u64 {
        self.0
    }

    pub fn bump(&mut self) {
        self.0 = Generation::fresh();
    }
}

impl Default for Generation {
    fn default() -> Generation {
        Generation(Generation::fresh())
    }
}

impl Clone for Generation {
    fn clone(&self) -> Generation {
        Generation::default()
    }
}

/// Per-node change counters, as [`FactPort::node_generation`] reports them.
/// A clone keeps the values, so a cloned store's nodes read as unchanged.
#[derive(Clone, Debug, Default)]
pub struct NodeGenerations(std::collections::HashMap<String, u64>);

impl NodeGenerations {
    pub fn get(&self, node: &str) -> u64 {
        self.0.get(node).copied().unwrap_or(0)
    }

    /// Records that a claim with this key was added or rewritten.
    pub fn touch(&mut self, key: &ClaimKey) {
        let g = Generation::fresh();
        self.0.insert(key.subject.clone(), g);
        if let taggart_model::KeyObject::Node(o) = &key.object {
            self.0.insert(o.clone(), g);
        }
    }
}

/// A page of a first-seen list, keyed by position from 1: a list only
/// grows at its end, so a position keys its claim for good.
pub fn page_after(ids: Vec<ClaimId>, after: Option<u64>, limit: usize) -> Vec<(u64, ClaimId)> {
    let from = after.unwrap_or(0) as usize;
    (ids.into_iter().enumerate().skip(from).take(limit)).map(|(i, id)| (i as u64 + 1, id)).collect()
}

/// The append-only, commit-ordered log: revisions, refs, genesis, proposals,
/// verdicts, commits, blocks, and releases (D1, D4, D11).
pub trait LogPort {
    /// Appends a record and returns its sequence number (1, 2, ...).
    /// Rejects a second genesis, a repeated revision, an unknown parent, or a
    /// ref to an unknown revision.
    fn append(&mut self, record: LogRecord) -> PortResult<Seq>;
    fn get(&self, seq: Seq) -> Option<LogRecord>;
    /// Records after `after`, in order.
    fn since(&self, after: Seq) -> Vec<(Seq, LogRecord)>;
    /// Records after `after` up to and including `upto`, in order.
    fn between(&self, after: Seq, upto: Seq) -> Vec<(Seq, LogRecord)> {
        self.since(after).into_iter().take_while(|(seq, _)| *seq <= upto).collect()
    }
    /// The records of one kind, in order.
    fn of_kind(&self, kind: LogKind) -> Vec<(Seq, LogRecord)> {
        self.since(0).into_iter().filter(|(_, r)| r.kind() == kind).collect()
    }
    /// The records about one proposal (its intake, verdicts, block and
    /// commit), in order.
    fn for_proposal(&self, proposal: ProposalId) -> Vec<(Seq, LogRecord)> {
        self.since(0).into_iter().filter(|(_, r)| r.proposal() == Some(proposal)).collect()
    }
    /// The last sequence number, or 0 for an empty log.
    fn head(&self) -> Seq;
    fn genesis(&self) -> Option<ClaimId>;
    fn revision(&self, node: &str, rev: &str) -> Option<RevisionInfo>;
    /// The most recently recorded revision of a node.
    fn head_revision(&self, node: &str) -> Option<RevisionInfo>;
    /// Whether `descendant` is `ancestor` or descends from it. Generation
    /// numbers prune the walk.
    fn is_ancestor(&self, node: &str, ancestor: &str, descendant: &str) -> bool;
    /// Moves a branch ref (a `LogRecord::Ref`).
    fn set_ref(&mut self, name: &str, heads: Vec<RevPoint>) -> PortResult<Seq> {
        self.append(LogRecord::Ref { name: name.to_string(), heads })
    }
    /// A branch's head revision of each node, as of `at` (the head if `None`),
    /// ordered by node; `None` if the ref did not exist yet.
    fn ref_heads(&self, name: &str, at: Option<Seq>) -> Option<Vec<RevPoint>>;
}

/// Claims by key, belief series, and support links (D3, D1, D5).
pub trait FactPort {
    /// Records a claim under its id, or updates the stored claim text (a
    /// functional attribute's value can change under the same key). Returns
    /// true when the id is new.
    fn upsert_claim(&mut self, id: &ClaimId, key: &ClaimKey, claim: &Claim, seq: Seq) -> bool;
    fn claim(&self, id: &ClaimId) -> Option<StoredClaim>;
    /// All claim ids, in first-seen order.
    fn claims(&self) -> Vec<ClaimId>;
    /// Claims whose key relation is `relation`, in first-seen order.
    fn with_relation(&self, relation: &str) -> Vec<ClaimId>;
    /// Claims whose key subject is `node`, in first-seen order.
    fn with_subject(&self, node: &str) -> Vec<ClaimId>;
    /// Claims whose subject or node object is `node`, in first-seen order.
    fn about(&self, node: &str) -> Vec<ClaimId>;
    /// Claims whose key object is node `object` and whose key relation is
    /// `relation`, in first-seen order.
    fn with_object(&self, object: &str, relation: &str) -> Vec<ClaimId>;
    /// Claims whose key subject is `node` and whose key relation is
    /// `relation`, in first-seen order.
    fn with_subject_relation(&self, node: &str, relation: &str) -> Vec<ClaimId>;
    /// Claims whose subject or node object is `node` and whose key relation
    /// is `relation`, in first-seen order: [`FactPort::about`] for one
    /// relation, without reading the node's other claims.
    fn about_relation(&self, node: &str, relation: &str) -> Vec<ClaimId>;
    /// Claims whose key is on the triple `subject relation object`, `object`
    /// a node, at any modality and contexts, in first-seen order.
    fn with_triple(&self, subject: &str, relation: &str, object: &str) -> Vec<ClaimId>;
    /// A page of [`FactPort::about`]: the claims after key `after` (from the
    /// first when `None`), at most `limit` of them, each with its key. A
    /// claim's key orders the list and never changes, so a page read later
    /// starts where the last one ended, whatever was added since.
    fn about_after(&self, node: &str, after: Option<u64>, limit: usize) -> Vec<(u64, ClaimId)> {
        page_after(self.about(node), after, limit)
    }
    /// A page of [`FactPort::with_subject_relation`], as
    /// [`FactPort::about_after`] pages.
    fn with_subject_relation_after(&self, node: &str, relation: &str, after: Option<u64>, limit: usize) -> Vec<(u64, ClaimId)> {
        page_after(self.with_subject_relation(node, relation), after, limit)
    }
    /// A page of [`FactPort::with_relation`], as [`FactPort::about_after`]
    /// pages.
    fn with_relation_after(&self, relation: &str, after: Option<u64>, limit: usize) -> Vec<(u64, ClaimId)> {
        page_after(self.with_relation(relation), after, limit)
    }
    /// Appends to a claim's belief series.
    fn assert(&mut self, id: &ClaimId, assertion: Assertion) -> PortResult<()>;
    fn series(&self, id: &ClaimId) -> Vec<Assertion>;
    /// Adds a support link, or returns the identical existing one.
    fn add_support(&mut self, claim: &ClaimId, kind: SupportKind, via: &str, because: &[ClaimId]) -> SupportId;
    fn remove_support(&mut self, id: SupportId) -> Option<Support>;
    fn supports(&self, claim: &ClaimId) -> Vec<Support>;
    /// Support links that name `premise` in their `because`.
    fn dependents(&self, premise: &ClaimId) -> Vec<Support>;
    /// Claims whose stored text carries `label`, ordered by id.
    fn labeled(&self, label: &str) -> Vec<ClaimId>;
    /// Support links of one kind made by `via` (a rule, a law, a source).
    fn supports_via(&self, kind: SupportKind, via: &str) -> Vec<Support>;
    /// The claims [`FactPort::supports_via`] supports, without the links.
    fn supported_via(&self, kind: SupportKind, via: &str) -> Vec<ClaimId> {
        self.supports_via(kind, via).into_iter().map(|s| s.claim).collect()
    }
    /// Changes whenever a claim is added or its stored text changes.
    fn generation(&self) -> u64;
    /// Changes whenever a claim whose key subject or node object is `node` is
    /// added or its stored text changes. Values are unique within the process,
    /// except 0 before any such change since the store was opened; a clone
    /// keeps them.
    fn node_generation(&self, node: &str) -> u64;
}

/// Views at the head: liveness intervals and the continuity map (D1).
pub trait ProjectionPort {
    fn open(&mut self, id: &ClaimId, seq: Seq) -> PortResult<()>;
    fn close(&mut self, id: &ClaimId, seq: Seq) -> PortResult<()>;
    fn is_live(&self, id: &ClaimId) -> bool;
    fn live_at(&self, id: &ClaimId, seq: Seq) -> bool;
    /// Half-open `[from, to)` intervals; `to` is `None` while live.
    fn intervals(&self, id: &ClaimId) -> Vec<(Seq, Option<Seq>)>;
    /// Live claim ids, ordered by id.
    fn live(&self) -> Vec<ClaimId>;
    fn set_continuity(&mut self, old: &ClaimId, new: &ClaimId);
    /// Follows the continuity map to the current id; cycles stop at the start.
    fn current_id(&self, id: &ClaimId) -> ClaimId;
    /// Changes whenever a claim opens or closes, or continuity changes.
    fn generation(&self) -> u64;
}

/// Vectors keyed by model version. A stub until clustering needs it.
pub trait IndexPort {
    fn upsert(&mut self, model: &str, key: &str, vector: Vec<f32>);
    fn remove(&mut self, model: &str, key: &str);
    /// The `k` nearest keys by cosine similarity, most similar first.
    fn nearest(&self, model: &str, vector: &[f32], k: usize) -> Vec<(String, f32)>;
}

/// Text to vectors. Not a storage port: the host hands the engine one, and
/// an engine without one skips embedding checks. Vectors must be a pure
/// function of the model and the text, so replay sees the same cosines.
pub trait EmbedPort {
    /// The model's name, which keys its vectors.
    fn model(&self) -> String;
    /// A unit-length vector for the text.
    fn embed(&self, text: &str) -> Result<Vec<f32>, String>;
}

/// Cosine similarity; 0 when either vector is zero.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

/// Durable jobs and cursors: extractor runs, law retries (D11).
pub trait QueuePort {
    fn enqueue(&mut self, kind: &str, payload: Vec<u8>, not_before: u64) -> JobId;
    /// Leases the oldest ready job, optionally of one kind.
    fn lease(&mut self, kind: Option<&str>, now: u64) -> Option<Job>;
    fn complete(&mut self, id: JobId) -> PortResult<()>;
    /// Returns a leased job to the queue with one more attempt counted.
    fn retry(&mut self, id: JobId, not_before: u64) -> PortResult<()>;
    /// Jobs not yet completed, leased or not, in enqueue order.
    fn pending(&self) -> Vec<Job>;
    fn cursor(&self, name: &str) -> Option<u64>;
    fn set_cursor(&mut self, name: &str, value: u64);
}

/// Content-addressed blobs: revision contents and law artifacts (D7, D11).
pub trait BlobPort {
    /// Stores bytes and returns their sha256 hex.
    fn put(&mut self, bytes: Vec<u8>) -> String;
    fn get(&self, hash: &str) -> Option<Vec<u8>>;
    fn has(&self, hash: &str) -> bool;
    /// Records that `by` (a commit, a law pin) depends on the blob.
    fn pin(&mut self, hash: &str, by: &str) -> PortResult<()>;
    fn unpin(&mut self, hash: &str, by: &str);
    /// Evicts an unpinned blob, keeping only its hash.
    fn evict(&mut self, hash: &str) -> PortResult<()>;
}

/// The engine's working state that is not history: the logical clock,
/// writes held for review or blocked on a law, source runs, and rate
/// counters. Tables are named by the engine; each maps keys to bytes.
pub trait StatePort {
    /// Sets a key's value, or removes the key.
    fn put(&mut self, table: &str, key: &str, value: Option<Vec<u8>>);
    fn get(&self, table: &str, key: &str) -> Option<Vec<u8>>;
    /// A table's entries, ordered by key.
    fn load(&self, table: &str) -> Vec<(String, Vec<u8>)>;
}

/// A storage backend: one of each port.
pub trait Backend {
    type Log: LogPort;
    type Facts: FactPort;
    type Projection: ProjectionPort;
    type Index: IndexPort;
    type Queue: QueuePort;
    type Blobs: BlobPort;
    type State: StatePort;

    /// Whether the store outlives the process, so the engine must keep its
    /// working state in [`StatePort`] to be reopened.
    const DURABLE: bool = false;

    /// A fresh, empty store.
    fn open() -> Stores<Self>;

    /// Makes everything written so far durable, together. A backend that
    /// is not durable does nothing.
    fn sync(_stores: &mut Stores<Self>) -> PortResult<()> {
        Ok(())
    }

    /// Closes the store, dropping everything written since the last sync.
    fn abandon(_stores: Stores<Self>) {}
}

pub struct Stores<B: Backend + ?Sized> {
    pub log: B::Log,
    pub facts: B::Facts,
    pub projection: B::Projection,
    pub index: B::Index,
    pub queue: B::Queue,
    pub blobs: B::Blobs,
    pub state: B::State,
}
