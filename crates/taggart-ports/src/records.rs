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
        laws: Vec<LawArtifact>,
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

/// What a log record is, without its content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LogKind {
    Genesis,
    Revision,
    Proposal,
    Verdict,
    Commit,
    Withdrawn,
    Blocked,
    Release,
    Ref,
    Laws,
}

impl LogKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LogKind::Genesis => "genesis",
            LogKind::Revision => "revision",
            LogKind::Proposal => "proposal",
            LogKind::Verdict => "verdict",
            LogKind::Commit => "commit",
            LogKind::Withdrawn => "withdrawn",
            LogKind::Blocked => "blocked",
            LogKind::Release => "release",
            LogKind::Ref => "ref",
            LogKind::Laws => "laws",
        }
    }
}

impl LogRecord {
    pub fn kind(&self) -> LogKind {
        match self {
            LogRecord::Genesis { .. } => LogKind::Genesis,
            LogRecord::Revision(_) => LogKind::Revision,
            LogRecord::Proposal { .. } => LogKind::Proposal,
            LogRecord::Verdict { .. } => LogKind::Verdict,
            LogRecord::Commit { .. } => LogKind::Commit,
            LogRecord::Withdrawn(_) => LogKind::Withdrawn,
            LogRecord::Blocked { .. } => LogKind::Blocked,
            LogRecord::Release { .. } => LogKind::Release,
            LogRecord::Ref { .. } => LogKind::Ref,
            LogRecord::Laws { .. } => LogKind::Laws,
        }
    }

    /// The proposal a record is about, if any.
    pub fn proposal(&self) -> Option<ProposalId> {
        match self {
            LogRecord::Proposal { id, .. } => Some(*id),
            LogRecord::Verdict { proposal, .. } | LogRecord::Commit { proposal, .. } | LogRecord::Blocked { proposal, .. } => {
                Some(*proposal)
            }
            _ => None,
        }
    }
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

/// The laws that admitted a commit from one artifact: a component exports
/// many laws, so its fingerprint is written once for all of them.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LawArtifact {
    pub fingerprint: String,
    pub labels: Vec<String>,
}

impl LawArtifact {
    /// `uses` grouped by fingerprint, each group's labels sorted.
    pub fn group(uses: impl IntoIterator<Item = LawUse>) -> Vec<LawArtifact> {
        let mut by: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
        for u in uses {
            by.entry(u.fingerprint).or_default().push(u.law);
        }
        by.into_iter()
            .map(|(fingerprint, mut labels)| {
                labels.sort();
                labels.dedup();
                LawArtifact { fingerprint, labels }
            })
            .collect()
    }

    /// Each law in `groups`, by label.
    pub fn uses(groups: &[LawArtifact]) -> Vec<LawUse> {
        let mut out: Vec<LawUse> = groups
            .iter()
            .flat_map(|g| g.labels.iter().map(|l| LawUse { law: l.clone(), fingerprint: g.fingerprint.clone() }))
            .collect();
        out.sort();
        out
    }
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
    /// Whether the assertion's claim becomes the text stored under the key;
    /// not for a retraction.
    pub stores: bool,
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
    /// What the source wrote under (ARCHITECTURE 8.4).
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
    /// pin claim (ARCHITECTURE D14).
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn law_uses_group_by_artifact_and_expand_back() {
        let using = |law: &str, fingerprint: &str| LawUse { law: law.into(), fingerprint: fingerprint.into() };
        let uses = vec![using("law/b", "f1"), using("law/c", "f2"), using("law/a", "f1"), using("law/a", "f1")];
        let groups = LawArtifact::group(uses);
        assert_eq!(
            groups,
            vec![
                LawArtifact { fingerprint: "f1".into(), labels: vec!["law/a".into(), "law/b".into()] },
                LawArtifact { fingerprint: "f2".into(), labels: vec!["law/c".into()] },
            ]
        );
        assert_eq!(LawArtifact::uses(&groups), vec![using("law/a", "f1"), using("law/b", "f1"), using("law/c", "f2")]);
    }
}
