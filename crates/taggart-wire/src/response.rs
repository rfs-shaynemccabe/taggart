//! What the daemon answers. The records mirror the engine's, without
//! depending on it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use taggart_model::io::{Belief, Projection, RevPoint};
use taggart_model::query::FreshnessInfo;
use taggart_model::{Claim, ClaimId, Modality, Span, Term, Verdict, Write};

use crate::error::Error;
use crate::request::{Class, Content};

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Reply>,
    /// The view a read answered in; on every read's success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<EffectiveView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
    /// The first response to this `request_key`, sent again.
    #[serde(default, skip_serializing_if = "is_false")]
    pub replayed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
}

impl Response {
    pub fn ok(id: u64, reply: Reply) -> Response {
        Response { id, result: Some(reply), view: None, notes: Vec::new(), replayed: false, error: None }
    }

    pub fn err(id: u64, error: Error) -> Response {
        Response { id, result: None, view: None, notes: Vec::new(), replayed: false, error: Some(error) }
    }

    /// The reply, or the error.
    pub fn into_result(self) -> Result<Reply, Error> {
        match (self.result, self.error) {
            (_, Some(e)) => Err(e),
            (Some(r), None) => Ok(r),
            (None, None) => Err(Error::new(crate::ErrorCode::Protocol, "a response with neither a result nor an error")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    /// Raised while this request ran.
    Warning,
    /// From bringing the running sources in line with the store after it.
    Health,
    /// What an in-process test producer was delivered.
    Echo,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub kind: NoteKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Reply {
    Welcome(Welcome),
    Done,
    Outcomes(Vec<Outcome>),
    Installed(Installed),
    Recorded(Recorded),
    Report(Report),
    Claims(Paged<Resolved>),
    Claim(Option<Resolved>),
    Why(Why),
    Matches(Paged<QueryRow>),
    Found(Found),
    Lines(Paged<String>),
    Laws(Vec<LawStatus>),
    Held(Paged<Held>),
    Blocked(Vec<BlockedProposal>),
    Calls(Paged<Call>),
    Sources(Vec<SourceStatus>),
    Root(RootInfo),
    Proof(LawProof),
    Pin(PinInfo),
    Log(Paged<LogEntry>),
    Swept(Swept),
    Replayed(ReplayReport),
    Detached { detached: bool },
    Deliveries(Paged<Delivery>),
    Freshness { freshness: FreshnessInfo, contract: Option<Contract> },
    Stale(Paged<FreshnessInfo>),
    Head { seq: u64 },
    Checked(Vec<Checked>),
}

/// What writing one claim would get, found without writing it. The
/// outcome's `proposal` is 0, and its `claim` is what would commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    /// Where the claim is in the text checked.
    pub span: Span,
    pub outcome: Outcome,
}

/// How the daemon was booted, from `taggartd`'s flags.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Boot {
    pub owner: String,
    pub genesis: bool,
    pub root: String,
    pub registry: Option<String>,
    pub embed: bool,
    pub prebuilt: bool,
    pub refresh_concurrency: Option<usize>,
}

/// The answer to `hello`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol: String,
    /// `taggartd` and its version.
    pub daemon: String,
    /// The process serving the store.
    pub pid: u32,
    pub tier: Class,
    pub principal: String,
    /// The store's file; `None` in memory.
    pub store: Option<String>,
    pub kernel: String,
    pub law_root: String,
    pub head: u64,
    pub boot: Boot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Committed,
    /// Committed, but not as written: `changes` says how.
    CommittedWithChanges,
    /// Waiting in a review queue.
    Held,
    /// Waiting on a law that could not be resolved.
    Blocked,
    /// Rejected by a law.
    Refused,
}

/// A verdict other than pass that a proposal got.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Judged {
    pub law: String,
    pub verdict: Verdict,
}

/// An operation worth calling next, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Next {
    pub op: String,
    pub why: String,
}

/// One write's outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub status: Status,
    pub proposal: u64,
    /// The committed claim's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ClaimId>,
    /// The committed claim, with its final modality and tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<Claim>,
    /// The claim as written, when the request named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted: Option<Claim>,
    /// The law that rejected, held or blocked it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub law: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub judged: Vec<Judged>,
    /// How what committed differs from what was written, one line each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<String>,
    /// Likely mistakes, such as a relation the dialect does not declare.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<Next>,
}

impl Outcome {
    pub fn is_committed(&self) -> bool {
        matches!(self.status, Status::Committed | Status::CommittedWithChanges)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotVendored {
    pub law: String,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub not_vendored: Vec<NotVendored>,
    pub outcomes: Vec<Outcome>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    pub node: String,
    pub rev: String,
}

/// An extractor run over a node's head revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub extractor: String,
    pub node: String,
    pub rev: String,
    pub outcomes: Vec<Outcome>,
    /// Retractions of claims it no longer emits.
    pub retracted: Vec<Outcome>,
}

/// The view a read answered in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveView {
    pub branch: Option<String>,
    pub as_of: Option<u64>,
    /// The log head when it answered.
    pub head: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paged<T> {
    pub items: Vec<T>,
    /// How many there are in all.
    pub total: usize,
    /// Pass as `page.cursor` for the next page; `None` on the last.
    pub next_cursor: Option<String>,
}

impl<T> Paged<T> {
    pub fn all(items: Vec<T>) -> Paged<T> {
        Paged { total: items.len(), items, next_cursor: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    pub id: ClaimId,
    pub claim: Claim,
    pub belief: Belief,
    pub projection: Projection,
    /// The subject's freshness, if a recipe derives it.
    pub freshness: Option<FreshnessInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupportKind {
    Derived,
    Exists,
    Asserted,
    Pinned,
}

impl SupportKind {
    pub fn name(self) -> &'static str {
        match self {
            SupportKind::Derived => "derived",
            SupportKind::Exists => "exists",
            SupportKind::Asserted => "asserted",
            SupportKind::Pinned => "pinned",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Support {
    pub kind: SupportKind,
    pub via: String,
    pub because: Vec<ClaimId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LawUse {
    pub law: String,
    pub fingerprint: String,
}

/// Why a claim is what it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Why {
    pub id: ClaimId,
    pub text: String,
    pub supports: Vec<Support>,
    /// Every verdict on the proposals that committed it, passes included.
    pub verdicts: Vec<Judged>,
    pub explanation: Vec<String>,
    pub laws: Vec<LawUse>,
    /// The text of each claim a support rests on.
    pub texts: BTreeMap<ClaimId, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryRow {
    pub bindings: BTreeMap<String, String>,
    pub claims: Vec<ClaimId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub id: ClaimId,
    pub claim: Claim,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LawStatus {
    pub label: String,
    pub hook: String,
    pub fingerprint: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub proposal: u64,
    pub write: Write,
    pub law: String,
    pub queue: String,
    pub why: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedProposal {
    pub proposal: u64,
    pub law: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub rule: String,
    pub name: String,
    pub args: Vec<Term>,
    pub because: Vec<ClaimId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    pub name: String,
    /// `extractor` or `producer`.
    pub kind: String,
    pub implementation: Option<String>,
    pub fingerprint: Option<String>,
    pub disabled: Option<String>,
    /// `process` or `wasi`, when ready.
    pub runs_as: Option<String>,
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LawLeaf {
    pub label: String,
    pub fingerprint: String,
    pub conformance: Option<String>,
    pub abi: Option<String>,
    pub supersedes: Vec<String>,
    pub requires: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootInfo {
    pub hash: String,
    /// How many roots are in the chain.
    pub chain: usize,
    pub leaves: Vec<LawLeaf>,
}

/// A law's inclusion proof in the law root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LawProof {
    pub label: String,
    pub root: String,
    pub index: usize,
    pub size: usize,
    pub leaf: LawLeaf,
    /// Hex, leaf end first.
    pub path: Vec<String>,
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinInfo {
    /// The law that pins the package now, which accepted the upgrade.
    pub accepted_by: Option<String>,
    pub pin: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LogEvent {
    Genesis { claim: ClaimId, text: String, writer: String },
    Revision { node: String, rev: String, content_hash: String, author: Option<String> },
    Proposal { proposal: u64, retract: bool, claim: Claim, source: String },
    Verdict { proposal: u64, law: String, verdict: Verdict },
    Commit { proposal: u64, claim: ClaimId, text: String },
    Withdrawn { support: SupportKind, via: String, claim: ClaimId, text: String },
    Blocked { proposal: u64, law: String },
    Release { law: String, fingerprint: String },
    Ref { name: String, heads: Vec<RevPoint> },
    Laws { root: String, leaves: usize },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub event: LogEvent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Swept {
    pub kept: Vec<RevPoint>,
    pub evicted: Vec<RevPoint>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayReport {
    pub unreplayable: Vec<String>,
    pub mismatches: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub producer: String,
    pub seq: u64,
    pub id: ClaimId,
    pub claim: Claim,
    pub source: String,
    pub retract: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractInput {
    pub node: String,
    pub rev: String,
    pub content: Content,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vocabulary {
    pub relation: String,
    pub gloss: Option<String>,
    pub domain: Vec<String>,
    pub range: Vec<String>,
    pub modalities: Vec<String>,
}

/// What refreshing a derived node takes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contract {
    pub producer: String,
    pub node: String,
    pub head: Option<String>,
    pub recipe: String,
    pub mode: String,
    pub spec: String,
    pub output: Option<String>,
    pub schema: Option<String>,
    pub prompt: Option<String>,
    /// Pass this to `refresh`.
    pub basis: String,
    pub inputs: Vec<ContractInput>,
    pub input_cap: Option<u32>,
    pub vocabulary: Vec<Vocabulary>,
    pub known: String,
}

/// One of most replies, for tests.
#[doc(hidden)]
pub fn examples() -> Vec<Response> {
    let claim = Claim::new(Term::node("mod:a"), Modality::Must, "REQUIRES", Term::node("cap:x"));
    let id = ClaimId("cd".repeat(32));
    let outcome = Outcome {
        status: Status::CommittedWithChanges,
        proposal: 3,
        id: Some(id.clone()),
        claim: Some(claim.clone()),
        submitted: Some(claim.clone()),
        law: None,
        queue: None,
        why: vec![],
        judged: vec![Judged { law: "law/x".into(), verdict: Verdict::Pass }],
        changes: vec!["capped to LIKELY by law/x".into()],
        hints: vec!["did you mean REQUIRES?".into()],
        next: vec![Next { op: "why".into(), why: "see the verdicts".into() }],
    };
    let leaf = LawLeaf { label: "law/a".into(), fingerprint: "f".into(), conformance: None, abi: None, supersedes: vec![], requires: vec![] };
    let replies = vec![
        Reply::Welcome(Welcome {
            protocol: crate::PROTOCOL.into(),
            daemon: "taggartd 0.1.0".into(),
            pid: 42,
            tier: Class::Operator,
            principal: "user:a".into(),
            store: Some("/tmp/s.db".into()),
            kernel: "kernel@1".into(),
            law_root: "r".into(),
            head: 12,
            boot: Boot::default(),
        }),
        Reply::Done,
        Reply::Outcomes(vec![outcome.clone()]),
        Reply::Installed(Installed { not_vendored: vec![NotVendored { law: "l".into(), why: "w".into() }], outcomes: vec![outcome.clone()] }),
        Reply::Recorded(Recorded { node: "n".into(), rev: "r1".into() }),
        Reply::Report(Report { extractor: "e".into(), node: "n".into(), rev: "r1".into(), outcomes: vec![outcome.clone()], retracted: vec![] }),
        Reply::Claims(Paged {
            items: vec![Resolved {
                id: id.clone(),
                claim: claim.clone(),
                belief: Belief { live: true, confidence: 1000, negated: false, sources: vec!["user:a".into()] },
                projection: Projection { visible: true, tags: vec![] },
                freshness: None,
            }],
            total: 3,
            next_cursor: Some("1@9".into()),
        }),
        Reply::Claim(None),
        Reply::Why(Why {
            id: id.clone(),
            text: "t".into(),
            supports: vec![Support { kind: SupportKind::Derived, via: "rule/x".into(), because: vec![id.clone()] }],
            verdicts: vec![],
            explanation: vec![],
            laws: vec![LawUse { law: "law/a".into(), fingerprint: "f".into() }],
            texts: BTreeMap::from([(id.clone(), "t".into())]),
        }),
        Reply::Matches(Paged::all(vec![QueryRow { bindings: BTreeMap::from([("a".into(), "mod:a".into())]), claims: vec![id.clone()] }])),
        Reply::Found(Found { id: id.clone(), claim: claim.clone(), text: "t".into() }),
        Reply::Lines(Paged::all(vec!["x".into()])),
        Reply::Laws(vec![LawStatus { label: "l".into(), hook: "h".into(), fingerprint: None, error: Some("e".into()) }]),
        Reply::Blocked(vec![BlockedProposal { proposal: 1, law: "l".into() }]),
        Reply::Calls(Paged::all(vec![Call { rule: "r".into(), name: "f".into(), args: vec![Term::node("a")], because: vec![] }])),
        Reply::Root(RootInfo { hash: "h".into(), chain: 1, leaves: vec![leaf.clone()] }),
        Reply::Proof(LawProof { label: "law/a".into(), root: "h".into(), index: 0, size: 1, leaf, path: vec![], verified: true }),
        Reply::Pin(PinInfo { accepted_by: None, pin: "p".into() }),
        Reply::Log(Paged::all(vec![
            LogEntry { seq: 1, event: LogEvent::Genesis { claim: id.clone(), text: "t".into(), writer: "w".into() } },
            LogEntry { seq: 2, event: LogEvent::Verdict { proposal: 1, law: "l".into(), verdict: Verdict::Pass } },
            LogEntry { seq: 3, event: LogEvent::Ref { name: "main".into(), heads: vec![RevPoint::new("n", "r1")] } },
        ])),
        Reply::Swept(Swept { kept: vec![], evicted: vec![RevPoint::new("n", "r1")] }),
        Reply::Replayed(ReplayReport { unreplayable: vec![], mismatches: vec!["m".into()] }),
        Reply::Detached { detached: true },
        Reply::Deliveries(Paged::all(vec![Delivery {
            producer: "p".into(),
            seq: 3,
            id,
            claim,
            source: "s".into(),
            retract: false,
        }])),
        Reply::Freshness { freshness: FreshnessInfo::default(), contract: None },
        Reply::Stale(Paged::all(vec![FreshnessInfo::default()])),
        Reply::Head { seq: 5 },
        Reply::Checked(vec![Checked { span: Span { start: 0, end: 25, line: 1, col: 1 }, outcome: outcome.clone() }]),
    ];
    let mut out: Vec<Response> = replies.into_iter().enumerate().map(|(i, r)| Response::ok(i as u64, r)).collect();
    out[2].notes = vec![Note { kind: NoteKind::Warning, text: "w".into() }, Note { kind: NoteKind::Echo, text: "e".into() }];
    out[2].replayed = true;
    out[4].view = Some(EffectiveView { branch: Some("main".into()), as_of: Some(4), head: 9 });
    out.push(Response::err(
        7,
        Error::new(crate::ErrorCode::Ambiguous, "2 claims start with abcd")
            .hint("use a full id")
            .candidates(vec![crate::Candidate { id: ClaimId("ab".repeat(32)), text: "t".into() }]),
    ));
    out
}
