//! Inputs and outputs for each hook, as they cross the law boundary.

use serde::{Deserialize, Serialize};

use crate::claim::{Claim, Confidence, Span};
use crate::key::{ClaimId, ClaimKey};
use crate::modality::{Class, Modality};
use crate::rule::Rule;
use crate::term::Term;

// ---------------------------------------------------------------- parse

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseInput {
    /// `claim` or `rule-text`.
    pub part: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedClaim {
    pub claim: Claim,
    /// Index of the block (header plus indented lines) the claim came from.
    pub block: u32,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParseOutput {
    Claims(Vec<ParsedClaim>),
    Rule(Rule),
    Error(ParseFailure),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseFailure {
    pub message: String,
    pub span: Span,
}

// ---------------------------------------------------------------- key

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyInput {
    pub claim: Claim,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyOutput {
    pub key: ClaimKey,
    pub id: ClaimId,
}

// ---------------------------------------------------------------- register

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    pub writer: String,
    pub kernel: String,
    pub kind: DeclKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeclKind {
    Rule { label: String, text: String, rule: Rule },
    Grant { relation: String, grantee: String, modality: Modality },
    Law(LawDecl),
    Node(NodeDecl),
    /// A kernel bundle, checked for closure.
    Bundle { claims: Vec<Claim> },
}

/// A law an install declares, as the core found it after vendoring.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LawDecl {
    pub label: String,
    pub hook: String,
    /// The root kernel declares the hook.
    pub hook_in_root: bool,
    /// The hook's kind, when it is declared: `computing`, `verdict`, `table`
    /// or `effect`.
    pub hook_kind: Option<String>,
    pub stability: Option<String>,
    /// Why vendoring failed: the artifact, its fingerprint, or its suite.
    pub vendor_error: Option<String>,
    pub overrides: Vec<OverrideDecl>,
    pub cells: Vec<CellDecl>,
}

/// `L HAS overrides: X @scope:S`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideDecl {
    pub target: String,
    pub scope: Option<String>,
    /// The target's stability; `None` if no such law is declared.
    pub target_stability: Option<String>,
}

/// A confront cell's relation and the kernel that declared it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellDecl {
    pub relation: String,
    pub declared_by: Option<String>,
}

/// A node an install declares, with the `EXPECTS` shapes of its types.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDecl {
    pub node: String,
    /// What the install says about it.
    pub claims: Vec<Claim>,
    /// Attribute declarations it inherits from its types.
    pub inherited: Vec<Claim>,
    pub shapes: Vec<Shape>,
}

/// `T MUST EXPECTS \`shape\``.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shape {
    pub on: String,
    pub text: String,
    pub modality: Modality,
    pub claim: ClaimId,
}

// ---------------------------------------------------------------- admit and commit

/// A point on a node's revision DAG, written `node@rev`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RevPoint {
    pub node: String,
    pub rev: String,
}

impl RevPoint {
    pub fn new(node: impl Into<String>, rev: impl Into<String>) -> RevPoint {
        RevPoint { node: node.into(), rev: rev.into() }
    }

    /// `node@rev`; the node may itself contain `@`.
    pub fn parse(text: &str) -> Option<RevPoint> {
        let (node, rev) = text.rsplit_once('@')?;
        (!node.is_empty() && !rev.is_empty()).then(|| RevPoint::new(node, rev))
    }
}

impl core::fmt::Display for RevPoint {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}@{}", self.node, self.rev)
    }
}

/// What admit and commit laws see about a write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteView {
    pub claim: Claim,
    pub key: ClaimKey,
    pub id: ClaimId,
    pub source: String,
    /// Every type the source is an instance of, including supertypes.
    pub source_types: Vec<String>,
    pub deterministic: bool,
    /// Lineage to genesis (D5): the anchor revision's, or all premises' for a derivation.
    pub lineage: bool,
    /// The artifact revision the write is anchored to (an extractor run).
    pub anchor: Option<RevPoint>,
    pub derived: bool,
    /// A derived write's premises.
    pub because: Vec<ClaimId>,
    /// This write re-entered admit after a cap.
    pub capped: bool,
    pub retract: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmitInput {
    pub write: WriteView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitInput {
    pub write: WriteView,
    pub rev: u64,
}

/// `law/existence`: the claims this one is supported by.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Existence {
    pub supports: Vec<ClaimId>,
    /// Live pin claims that keep this existence claim alive on their own.
    pub pinned_by: Vec<ClaimId>,
    /// For a `PINS` write: the existence claims it keeps alive.
    pub pins: Vec<ClaimId>,
}

/// A recorded revision, as `law/replay` checks it: before it is recorded,
/// and when the log is replayed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayInput {
    pub node: String,
    pub rev: String,
    pub author: Option<String>,
    /// The artifact the author ran, by hex sha256.
    pub fingerprint: Option<String>,
    /// The revisions the author read; `None` if not recorded.
    pub inputs: Option<Vec<RevPoint>>,
}

/// Why the revision cannot be replayed from the record alone; empty if it can.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayCheck {
    pub refused: Vec<String>,
}

/// `law/valid-time`: when and where the assertion (or retraction) holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidTime {
    /// Transaction time: the commit's sequence number.
    pub from: u64,
    /// The assertion or retraction point on the revision DAG; `None` for a
    /// claim that is not about a revision, which holds on every branch.
    pub at: Option<RevPoint>,
    /// A new value on a functional relation: the source's other values for
    /// the same subject are retracted at the same point.
    pub supersede: bool,
}

// ---------------------------------------------------------------- fire

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PremiseFact {
    pub id: ClaimId,
    pub modality: Modality,
    pub confidence: Confidence,
    pub lineage: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FireInput {
    pub rule: String,
    /// The head's modality as stated from the premise variables.
    pub stated: Modality,
    pub premises: Vec<PremiseFact>,
    pub rule_confidence: Confidence,
    pub rule_deterministic: bool,
    /// The rule has an `UNLESS` over an open-world relation.
    pub unless_open_world: bool,
}

// ---------------------------------------------------------------- confront

/// A confront cell, keyed by `(relation, class x class)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    pub law: String,
    /// A relation name, or `*`.
    pub relation: String,
    pub left: Class,
    pub right: Class,
    pub outcomes: Vec<String>,
    /// The class of the outcome claims.
    pub class: Class,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Side {
    pub id: ClaimId,
    pub claim: Claim,
    /// An observed absence: a closed-world extractor ran on the subject's
    /// current revision and did not emit the claim.
    pub absence: bool,
    pub lineage: bool,
    /// The anchor kind of the claim's sources: `runtime` if any of them
    /// reads runtime evidence.
    pub anchor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfrontInput {
    pub cell: Cell,
    pub left: Side,
    pub right: Side,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub subject: Term,
    pub modality: Modality,
    pub relation: String,
    pub object: Term,
    pub why: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfrontOutput {
    pub outcomes: Vec<Outcome>,
}

// ---------------------------------------------------------------- resolve

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssertionView {
    pub source: String,
    pub confidence: Confidence,
    pub negated: bool,
    pub tags: Vec<String>,
    pub rev: u64,
    pub lineage: bool,
    /// The assertion or retraction point on the revision DAG.
    pub at: Option<RevPoint>,
}

/// The view a read is made in. The default is the head of the whole log.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewFilter {
    /// Only assertions committed at or before this sequence number.
    pub as_of: Option<u64>,
    /// A branch view: the branch's head revision of each node. An assertion
    /// with a DAG point counts only when the node's head descends from it.
    pub heads: Option<Vec<RevPoint>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveInput {
    pub id: ClaimId,
    pub key: ClaimKey,
    /// Every assertion and retraction, in commit order.
    pub series: Vec<AssertionView>,
    pub show_suggested: bool,
    pub view: ViewFilter,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Belief {
    pub live: bool,
    pub confidence: Confidence,
    pub negated: bool,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Projection {
    pub visible: bool,
    pub tags: Vec<String>,
}

// ---------------------------------------------------------------- freshness (kernel/generative)

/// `S REFRESHES node @basis:B @rev:R`: one refresh of a derived node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshView {
    pub source: String,
    pub basis: String,
    pub rev: Option<String>,
    /// The commit that asserted it.
    pub seq: u64,
}

/// A derived node, as the resolve hook's `freshness` part reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshnessInput {
    pub node: String,
    pub recipe: String,
    /// `integrate`, `derive` or `analyze`.
    pub mode: String,
    /// hash(recipe hash, the read projection of each input at its settled head).
    pub basis: String,
    /// The basis inputs: at most `branching` children for a fold node.
    pub inputs: Vec<RevPoint>,
    /// Inputs that are derived nodes with no revision yet.
    pub waiting: Vec<String>,
    /// Live refreshes of the node, oldest first.
    pub refreshes: Vec<RefreshView>,
    pub input_cap: Option<u32>,
    pub input_tokens: u32,
    /// The rule deriving it declares `HAS pins: inputs`.
    pub pinned: bool,
    /// The latest revision has a live `reconstructs` claim.
    pub reconstructed: bool,
    /// Why no contract can be offered at all; empty if one can.
    pub blocked: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshnessOutput {
    /// `fresh`, `stale` or `missing`.
    pub state: String,
    /// A refresh contract is offered at this basis.
    pub offered: bool,
    pub verification_due: bool,
    pub why: Vec<String>,
}
