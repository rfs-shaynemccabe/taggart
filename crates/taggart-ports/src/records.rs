use serde::{Deserialize, Serialize};
use taggart_model::io::RevPoint;
use taggart_model::{Claim, ClaimId, ClaimKey, Confidence, Verdict, Write, WriteContext};

/// A log sequence number. 0 means "before the first record".
pub type Seq = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProposalId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SupportId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct JobId(pub u64);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LogRecord {
    /// The store's genesis claim (D4); at most one.
    Genesis { claim: ClaimId, writer: String },
    Revision(Revision),
    /// A write at intake: durable before any law runs (D11).
    Proposal { id: ProposalId, write: Write },
    Verdict { proposal: ProposalId, law: String, verdict: Verdict },
    /// A committed write, with the laws that admitted it (`law/existence`)
    /// and what it did to the fact store, which replay applies without
    /// re-running a law (`law/replay`).
    Commit {
        proposal: ProposalId,
        claim: ClaimId,
        laws: Vec<LawUse>,
        #[serde(default)]
        effect: Option<Box<Effect>>,
    },
    /// A support withdrawn outside a commit: a rule firing that no longer
    /// holds, or a confront outcome whose sides moved on.
    Withdrawn(Edge),
    /// A proposal waiting on a law that could not be resolved.
    Blocked { proposal: ProposalId, law: String },
    /// A law became available; its blocked proposals re-enter in intake order.
    Release { law: String, fingerprint: String },
    /// A branch ref moves: each listed node's head on the branch is `rev`.
    /// Nodes not listed keep their previous head on the branch.
    Ref { name: String, heads: Vec<RevPoint> },
    /// The law root: at bootstrap and whenever the active law set changes.
    /// `prev` is the root before, so the records chain.
    Laws { root: String, prev: Option<String>, leaves: Vec<LawLeaf> },
}

/// One active law, as the law root commits to it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LawLeaf {
    pub label: String,
    /// Hex sha256 of the component.
    pub fingerprint: String,
    /// Hex sha256 of its conformance suite.
    pub conformance: Option<String>,
    pub abi: Option<String>,
    /// Fingerprints it declares it supersedes (`HAS supersedes:`).
    pub supersedes: Vec<String>,
    /// What it requires of other laws (`HAS requires:`), as written.
    pub requires: Vec<String>,
}

/// A law that admitted a commit, by label and artifact fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LawUse {
    pub law: String,
    pub fingerprint: String,
}

/// A revision of an artifact node, with its content hash and parents (D1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub node: String,
    pub rev: String,
    pub parents: Vec<String>,
    pub content_hash: String,
    /// The source that wrote the revision, when the host knows it.
    #[serde(default)]
    pub author: Option<String>,
    /// The artifact a non-deterministic author ran, by hex sha256 (D7).
    #[serde(default)]
    pub fingerprint: Option<String>,
    /// The revisions a non-deterministic author read; `None` if not recorded.
    #[serde(default)]
    pub inputs: Option<Vec<RevPoint>>,
}

/// What one commit did to the fact store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub key: ClaimKey,
    /// The claim text stored under the key; none for a retraction.
    pub stored: Option<Claim>,
    pub assertion: Assertion,
    /// Other claims' values the write superseded, with the retraction
    /// asserted on each.
    pub superseded: Vec<(ClaimId, Assertion)>,
    pub removed: Vec<Edge>,
    pub added: Vec<Edge>,
}

/// A support link, without its id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub claim: ClaimId,
    pub kind: SupportKind,
    pub via: String,
    pub because: Vec<ClaimId>,
}

impl From<&Support> for Edge {
    fn from(s: &Support) -> Edge {
        Edge { claim: s.claim.clone(), kind: s.kind, via: s.via.clone(), because: s.because.clone() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionInfo {
    pub revision: Revision,
    /// One more than the largest parent generation; roots are 1.
    pub generation: u64,
    pub seq: Seq,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredClaim {
    pub id: ClaimId,
    pub key: ClaimKey,
    /// The latest claim text under this key.
    pub claim: Claim,
    pub first_seq: Seq,
}

/// One source's statement of a claim, as a point in its belief series.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Assertion {
    pub source: String,
    pub seq: Seq,
    pub claim: Claim,
    pub confidence: Confidence,
    pub negated: bool,
    pub tags: Vec<String>,
    pub lineage: bool,
    pub anchor: Option<String>,
    /// The assertion or retraction point on the revision DAG (`law/valid-time`);
    /// `None` for a claim that is not about a revision.
    pub valid_at: Option<RevPoint>,
    /// A retraction: the source withdraws the claim.
    pub retracted: bool,
    /// What the source wrote under (README 8.4).
    #[serde(default)]
    pub context: Option<WriteContext>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SupportKind {
    /// `VIA` a rule or confront law, `BECAUSE` of premises.
    Derivation,
    /// The claim exists because an artifact-anchored claim says its node exists.
    Existence,
    /// A source asserted the claim directly; `via` is the source.
    Asserted,
    /// A live `X PINS Y` keeps Y's existence claim alive; `because` is the
    /// pin claim (README D14).
    Pin,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Support {
    pub id: SupportId,
    pub claim: ClaimId,
    pub kind: SupportKind,
    pub via: String,
    pub because: Vec<ClaimId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: JobId,
    pub kind: String,
    pub payload: Vec<u8>,
    pub attempts: u32,
    pub not_before: u64,
    pub leased: bool,
}
