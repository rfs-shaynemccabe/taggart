//! The admin and review APIs' request and response bodies: the contract
//! Agent Studio's `types/taggart.ts` mirrors. Field names are camelCase on
//! the wire; times are seconds since the Unix epoch.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use taggart_wire::{Class, NotVendored, Outcome, Why};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreStatus {
    /// Registered; its first boot runs genesis.
    Creating,
    Active,
    /// Its creation did not finish.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Store {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub status: StoreStatus,
    pub created_by: String,
    pub created_at: u64,
}

/// `POST /v1/stores`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateStore {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The store's id; from `name` when left out.
    #[serde(default)]
    pub id: Option<String>,
    /// Kernel files to install, by name among the bundled ones; the hub's
    /// defaults when left out.
    #[serde(default)]
    pub kernels: Option<Vec<String>>,
}

/// `GET /v1/stores/{id}`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreDetail {
    #[serde(flatten)]
    pub store: Store,
    pub running: bool,
    /// The log head, when the store answered.
    pub head: Option<u64>,
    /// The kernel and the law root it runs.
    pub kernel: Option<String>,
    pub law_root: Option<String>,
    /// The laws installed, by label.
    pub laws: Vec<String>,
    pub db_bytes: Option<u64>,
    /// When Litestream last wrote to the replica, from its log.
    pub last_sync: Option<u64>,
    /// What the caller may do in it.
    pub access: Option<Access>,
}

/// What a caller may do in a store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Access {
    pub tier: Tier,
    pub store_admin: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Read,
    Write,
    Govern,
}

impl Tier {
    pub fn class(self) -> Class {
        match self {
            Tier::Read => Class::Read,
            Tier::Write => Class::Write,
            Tier::Govern => Class::Govern,
        }
    }

    pub fn parse(s: &str) -> Option<Tier> {
        match s {
            "read" => Some(Tier::Read),
            "write" => Some(Tier::Write),
            "govern" => Some(Tier::Govern),
            _ => None,
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A store's member: `person:<oid>` or `agent:<name>`, or an invitation,
/// `email:<address>`, that becomes the person's membership the first time
/// they call the hub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub store: String,
    pub principal: String,
    pub tier: Tier,
    pub store_admin: bool,
    pub added_by: String,
    pub added_at: u64,
    /// The person's email, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// An invitation, not yet claimed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending: bool,
    /// The scopes an invitation's person will own once they claim it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<String>,
    /// A service's (`app:`) API key fingerprint: a token exchanged for that
    /// key acts as this member over MCP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

/// `PUT /v1/stores/{id}/members/{principal}`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutMember {
    pub tier: Tier,
    #[serde(default)]
    pub store_admin: bool,
    /// A person's email, written into the store as their gloss so claims
    /// that name them by oid can be read.
    #[serde(default)]
    pub email: Option<String>,
    /// The API key fingerprint a service (`app:<name>`) is bound to;
    /// required for one, refused for anyone else.
    #[serde(default)]
    pub api_key: Option<String>,
}

/// A scope's owner: the claim `principal MUST OWNS scope`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Owner {
    pub principal: String,
    pub scope: String,
    /// Empty for an invitation's scope, which is not yet a claim.
    pub claim_id: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending: bool,
}

/// `PUT` and `DELETE /v1/stores/{id}/owners`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutOwner {
    pub principal: String,
    pub scope: String,
}

/// `POST /v1/stores/{id}/dialects` and `.../dialects/validate`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DialectInput {
    pub label: String,
    pub text: String,
}

/// What installing a dialect did, or would do.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialectResult {
    /// Whether every claim committed and every law vendored.
    pub ok: bool,
    pub outcomes: Vec<Outcome>,
    pub not_vendored: Vec<NotVendored>,
    /// The install's record; only when it was installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Dialect>,
}

/// A dialect installed in a store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Dialect {
    pub store: String,
    pub label: String,
    pub sha: String,
    pub installed_by: String,
    pub at: u64,
    /// How many claims committed, and how many did not.
    pub summary: String,
    /// Where its text is archived.
    pub url: String,
}

/// An installed dialect with its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialectText {
    #[serde(flatten)]
    pub record: Dialect,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewKind {
    /// A `#suggested` claim: stored, but skipped by queries and rules.
    Suggested,
    /// A write held in a review queue: not stored yet.
    Held,
}

/// Something waiting on a reviewer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewItem {
    /// The claim's id for a suggestion; `held:<proposal>` for a held write.
    pub id: String,
    pub kind: ReviewKind,
    pub text: String,
    /// Who wrote it.
    pub proposer: Vec<String>,
    pub modality: String,
    /// Out of 1.
    pub confidence: f64,
    /// The reviewer's scope it falls under.
    pub scope: String,
    /// Why it waits: the demoting or holding verdicts' reasons.
    pub reasons: Vec<String>,
    /// For a held write, the queue it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<String>,
}

/// `GET /v1/stores/{id}/review`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewPage {
    pub items: Vec<ReviewItem>,
    /// The scopes the caller owns, which the items fall under.
    pub scopes: Vec<String>,
    pub next_cursor: Option<String>,
    /// The proposers' emails, when they are members: a person's own, and
    /// for `agent:<oid>` the email of the `person:<oid>` it acts for.
    #[serde(default)]
    pub emails: BTreeMap<String, String>,
}

/// `GET /v1/stores/{id}/review/{claimId}`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewDetail {
    pub item: ReviewItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<Why>,
}

/// `POST .../approve`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Approve {
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST .../reject`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reject {
    #[serde(default)]
    pub note: Option<String>,
    /// For a norm, also write its contrary (`MUST NOT` for `MUST`).
    #[serde(default)]
    pub contrary: bool,
}

/// What an approval or rejection wrote.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub outcomes: Vec<Outcome>,
    /// Whether every write committed as written.
    pub committed: bool,
    /// Whether a write was demoted: the reviewer does not own the scope, or
    /// has no grant for the claim.
    pub demoted: bool,
}

/// `GET /v1/me`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Me {
    pub principal: String,
    pub platform_admin: bool,
    pub memberships: Vec<Member>,
}

/// `POST /v1/stores/{id}/ingest`: a commit to read into the store.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IngestRequest {
    /// The repository's tree node, `repo:<name>`.
    pub node: String,
    /// The commit's sha, which becomes the tree's rev.
    pub rev: String,
    /// The repository, `owner/name`.
    pub repo: String,
    #[serde(rename = "ref", default)]
    pub git_ref: String,
    /// The commit's time, seconds since the epoch: an older commit than the
    /// tree's head is superseded.
    pub committed_at: u64,
    /// The hex sha256 and size of the `git archive` tarball (`.tar.gz`).
    pub sha256: String,
    pub size: u64,
}

/// What `ingest` answers: the commit was read already, or the job to upload
/// its tarball for.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestAccepted {
    pub job: String,
    pub status: JobStatus,
    /// Where to `PUT` the tarball, while the job waits for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_url: Option<String>,
    /// Headers the `PUT` must send, as the URL was signed with them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub upload_headers: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// Waiting for its tarball.
    Uploading,
    /// Submitted; waiting its turn among the repository's commits.
    Queued,
    Running,
    Done,
    Failed,
    /// A later commit of the repository was read, or is waiting, instead.
    Superseded,
    /// The commit was read already; no job ran.
    Unchanged,
}

impl JobStatus {
    pub fn finished(self) -> bool {
        matches!(self, JobStatus::Done | JobStatus::Failed | JobStatus::Superseded | JobStatus::Unchanged)
    }
}

/// A commit's steps, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobPhase {
    /// Recording the tree.
    Record,
    /// Cutting it into segments.
    Segment,
    /// Phase 1: each changed segment's own facts.
    Declare,
    /// Phase 2: the relations of changed segments and their dependents.
    Link,
    /// Clustering the tree.
    Cluster,
    Finished,
}

/// A phase's tasks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCounts {
    pub total: u64,
    pub done: u64,
    pub skipped: u64,
    pub failed: u64,
}

/// A commit being read: `GET /v1/stores/{id}/ingest/{job}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub store: String,
    pub id: String,
    pub node: String,
    pub rev: String,
    pub repo: String,
    #[serde(rename = "ref", default)]
    pub git_ref: String,
    pub committed_at: u64,
    pub sha256: String,
    pub size: u64,
    /// The service (`app:<name>`) that sent it.
    pub principal: String,
    /// The token's person and key the service's calls carry, which the
    /// ingest service acts for.
    pub caller: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    pub status: JobStatus,
    pub phase: JobPhase,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The tree was already recorded at this rev.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unchanged: bool,
    /// The segmenter's operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_op: Option<u64>,
    /// The repository's segments before the cut, once it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Vec<String>>,
    /// The tasks by phase.
    #[serde(default)]
    pub tasks: BTreeMap<String, TaskCounts>,
    /// The claims the tasks wrote, by outcome status, and those committed by relation.
    #[serde(default)]
    pub claims: BTreeMap<String, u64>,
    #[serde(default)]
    pub relations: BTreeMap<String, u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    Done,
    /// The extractor had completed a run over the node's head already.
    Skipped,
    Failed,
}

impl TaskStatus {
    pub fn finished(self) -> bool {
        matches!(self, TaskStatus::Done | TaskStatus::Skipped | TaskStatus::Failed)
    }
}

/// One extraction of a commit: an extractor over a segment node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub store: String,
    pub job: String,
    pub id: String,
    pub phase: JobPhase,
    pub extractor: String,
    pub node: String,
    /// The node's head when the task was made.
    pub rev: String,
    pub status: TaskStatus,
    /// Its message went out.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sent: bool,
    /// Its finish was counted toward the phase.
    #[serde(default, skip_serializing_if = "is_false")]
    pub counted: bool,
    /// Made because a task of an earlier job failed over the same head, or
    /// ran there under another build: it runs though the extractor
    /// completed a run there.
    #[serde(default, skip_serializing_if = "is_false")]
    pub retry: bool,
    /// The extractor's `HAS implementation:` when the task was made. A run
    /// completed under another (a new build) is due again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub claims: BTreeMap<String, u64>,
    #[serde(default)]
    pub relations: BTreeMap<String, u64>,
    pub updated_at: u64,
}

/// What `advance` and the task routes answer: where the job or task is,
/// and how long to wait before asking again, while it is not finished.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IngestStep {
    pub job: Job,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<Task>,
    /// Seconds to wait before asking again; none when there is nothing to
    /// wait for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<u64>,
}

/// Every error body.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
    pub code: String,
}
