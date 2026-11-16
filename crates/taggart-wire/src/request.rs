//! What a client asks.

use std::collections::BTreeMap;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use taggart_model::io::RevPoint;
use taggart_model::ClaimId;

/// What an operation may do, and so which connections may call it. A
/// connection's tier is a class too: it may call every operation at or
/// below it. `operator` includes `test`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// Reads nothing but the store.
    Read,
    /// Proposes claims and revisions as the connection's principal.
    Write,
    /// Settles, and runs the store's jobs.
    Govern,
    /// Stand-ins for tests: in-process producers, and emitting as an extractor.
    Test,
    /// The store's operator: laws, genesis, refs, retention, the clock, principals, lifecycle.
    Operator,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::Read => "read",
            Class::Write => "write",
            Class::Govern => "govern",
            Class::Test => "test",
            Class::Operator => "operator",
        }
    }
}

/// The first request on a connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub protocol: String,
    /// The client and its version, for the daemon's log.
    pub client: String,
    /// Who the connection writes as. Fixed for the connection; only an
    /// operator may change it.
    pub principal: String,
    /// The tier asked for; the daemon grants no more.
    pub tier: Class,
}

/// Where a read looks. Only `find`, `get`, `about` and `lookup` take one;
/// the other reads read the head. Every read's response says which view
/// it answered in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// A log sequence number (see `head` and `log`), not a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<u64>,
}

/// How much of a listing to return. Without a limit, all of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// The `next_cursor` of the page before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// A stored claim, for reads: its full id, an id prefix, or its text.
/// A prefix or text that matches more than one claim is an `ambiguous`
/// error listing them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimRef {
    Id(ClaimId),
    Prefix(String),
    Text(String),
}

/// A claim to write: claim text (`mod:a MUST REQUIRES cap:x`, one claim a
/// line) or its parts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ClaimInput {
    Text(String),
    Structured(StructuredClaim),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuredClaim {
    /// A node, such as `mod:a`.
    pub subject: String,
    /// A modality's keyword or name: `MUST`, `LIKELY`, `observed`, ...
    pub modality: String,
    /// An upper-case relation the dialect declares, such as `REQUIRES`.
    pub relation: String,
    /// A node, or a quoted literal.
    pub object: String,
    /// `@key:value` context.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context: BTreeMap<String, String>,
}

/// Bytes: text as it is, anything else as base64, or content too large for
/// one frame as the chunks `put_chunk` gave, by sha256, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Text(String),
    Base64(String),
    Chunks(Vec<String>),
}

impl Content {
    pub fn from_bytes(bytes: Vec<u8>) -> Content {
        match String::from_utf8(bytes) {
            Ok(t) => Content::Text(t),
            Err(e) => Content::Base64(base64::engine::general_purpose::STANDARD.encode(e.as_bytes())),
        }
    }

    /// The bytes of text or base64; chunks are joined by the daemon that
    /// holds them.
    pub fn bytes(&self) -> Result<Vec<u8>, String> {
        match self {
            Content::Text(t) => Ok(t.as_bytes().to_vec()),
            Content::Base64(b) => base64::engine::general_purpose::STANDARD.decode(b).map_err(|e| format!("content is not base64: {e}")),
            Content::Chunks(_) => Err("chunks are joined by the daemon they were put to".into()),
        }
    }

    /// Its length in bytes; 0 for chunks, whose bytes the daemon holds.
    pub fn len(&self) -> usize {
        match self {
            Content::Text(t) => t.len(),
            Content::Base64(b) => self.bytes().map(|v| v.len()).unwrap_or(b.len()),
            Content::Chunks(_) => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One operation. Each is one engine call, and has a [`Class`].
/// `stamp` fills `{{package}}` placeholders with the daemon's built
/// fingerprints, for fixtures; it is off unless asked for. A parameter an
/// operation does not take is refused, not ignored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "params", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    // ------------------------------------------------------------ session
    Hello(Hello),
    SetPrincipal {
        principal: String,
    },
    Shutdown,
    /// Deletes the store and starts a new one; refused while other
    /// connections are open.
    Reset,

    // ------------------------------------------------------------ writes
    Write {
        claims: Vec<ClaimInput>,
        #[serde(default)]
        stamp: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_key: Option<String>,
    },
    /// Retracts a stored claim by its full id, or a claim by its content.
    /// `expect` is the stored claim's text; if it differs, nothing is retracted.
    Retract {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<ClaimId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claim: Option<ClaimInput>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect: Option<String>,
        #[serde(default)]
        stamp: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_key: Option<String>,
    },
    /// A refresh computed from `basis`, which must be the node's current
    /// basis (`freshness`).
    Refresh {
        node: String,
        basis: String,
        content: Content,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_key: Option<String>,
    },

    // ------------------------------------------------------------ governance
    Settle {
        session: String,
        scope: String,
    },
    /// Starts the jobs operation: law retries, queued extractions, held
    /// writes, deliveries. Answers `started`.
    RunJobs,

    // ------------------------------------------------------------ operator
    Install {
        label: String,
        text: String,
        #[serde(default)]
        stamp: bool,
    },
    Genesis {
        principal: String,
    },
    Tick {
        ticks: u64,
    },
    SetRef {
        name: String,
        heads: Vec<RevPoint>,
    },
    /// Starts the retention operation; answers `started`.
    Retain,
    /// Starts a replay of the log, which reads a snapshot; answers `started`.
    Replay,
    /// Starts the indexing operation (kernel/search): every node of an
    /// indexed type is embedded again from its head; answers `started`.
    Reindex,

    // ------------------------------------------------------------ artifacts
    /// Holds bytes on this connection, until it closes or content names
    /// them, as `{chunks}` content names them: by the sha256 the answer gives.
    PutChunk {
        content: Content,
    },
    /// Records a revision; without `rev`, the next `rN` after the node's last.
    /// A `rev` that is already the node's head with the same content answers
    /// `unchanged`; a `rev` already recorded with other content is refused.
    RecordRevision {
        node: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rev: Option<String>,
        content: Content,
        #[serde(default)]
        stamp: bool,
    },
    /// Starts an extraction of the node's head; answers `started`.
    Extract {
        extractor: String,
        node: String,
    },
    Emit {
        extractor: String,
        node: String,
    },
    AttachEcho {
        producer: String,
        fingerprint: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        template: Option<String>,
    },
    Detach {
        producer: String,
    },

    // ------------------------------------------------------------ reads
    /// Claims by subject, relation and object, through `law/belief` and
    /// `law/projection`, including `#suggested` ones. Each position is exact:
    /// a node, a relation, or a literal's text.
    Find {
        #[serde(default)]
        view: View,
        subject: String,
        relation: String,
        object: String,
        #[serde(default)]
        page: Page,
    },
    Get {
        #[serde(default)]
        view: View,
        subject: String,
        modality: String,
        relation: String,
        object: String,
    },
    About {
        #[serde(default)]
        view: View,
        node: String,
        #[serde(default)]
        page: Page,
    },
    Why {
        claim: ClaimRef,
        #[serde(default)]
        stamp: bool,
    },
    /// A rule body without heads, matched the way rules match.
    Query {
        pattern: String,
        #[serde(default)]
        stamp: bool,
        #[serde(default)]
        page: Page,
    },
    /// The one claim a reference names; claim text names a claim live in
    /// the view.
    Lookup {
        #[serde(default)]
        view: View,
        claim: ClaimRef,
        #[serde(default)]
        stamp: bool,
    },
    Rules {
        #[serde(default)]
        page: Page,
    },
    Laws,
    Warnings {
        #[serde(default)]
        page: Page,
    },
    Held {
        #[serde(default)]
        page: Page,
    },
    Blocked,
    ReviewQueue {
        queue: String,
        #[serde(default)]
        page: Page,
    },
    /// The live `#suggested` claims no owner has dismissed, at the head,
    /// most confident first; with `scope`, only those about it or a part
    /// of it.
    Suggested {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default)]
        page: Page,
    },
    Closure {
        #[serde(default)]
        page: Page,
    },
    /// The taint closure of a source or `source@sha256:<fingerprint>`: what
    /// it asserts, and everything that rests on that, live at the head.
    Taint {
        source: String,
        #[serde(default)]
        page: Page,
    },
    Degraded,
    Calls {
        #[serde(default)]
        page: Page,
    },
    Sources,
    Root {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    ResolvePin {
        package: String,
        export: String,
        range: String,
    },
    /// The last `tail` log records, or all of them; later pages read as of
    /// the first.
    Log {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tail: Option<usize>,
        #[serde(default)]
        page: Page,
    },
    Deliveries {
        producer: String,
        #[serde(default)]
        page: Page,
    },
    Freshness {
        node: String,
    },
    /// The node's head rev, and the rev of the extractor's last completed
    /// run over it: an extraction is due where they differ.
    LastRun {
        extractor: String,
        node: String,
    },
    Stale {
        #[serde(default)]
        page: Page,
    },
    Head,
    /// The nodes whose indexed chunks (kernel/search) are nearest `text`,
    /// best first, each with its best chunk: at most `k` (10), and only
    /// nodes of one of `types` when any are given. At the head.
    Search {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        k: Option<usize>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        types: Vec<String>,
    },
    /// What writing each claim in `text` would get, as `principal` (else
    /// the connection's), found without writing anything.
    Check {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        principal: Option<String>,
        #[serde(default)]
        stamp: bool,
    },

    // ------------------------------------------------------------ operations
    /// The store's operations, newest first.
    Operations {
        #[serde(default)]
        page: Page,
    },
    Operation {
        id: u64,
    },
    /// Pauses an operation where it is; its starter or an operator may.
    Pause {
        id: u64,
    },
    Resume {
        id: u64,
    },
    /// Stops an operation for good. What it committed stays.
    Cancel {
        id: u64,
    },
}

impl Request {
    pub fn class(&self) -> Class {
        use Request::*;
        match self {
            Hello(_) => Class::Read,
            SetPrincipal { .. } | Shutdown | Reset => Class::Operator,
            Write { .. } | Retract { .. } | Refresh { .. } | PutChunk { .. } | RecordRevision { .. } | Extract { .. } => Class::Write,
            Settle { .. } | RunJobs => Class::Govern,
            Install { .. } | Genesis { .. } | Tick { .. } | SetRef { .. } | Retain | Replay | Reindex => Class::Operator,
            Emit { .. } | AttachEcho { .. } | Detach { .. } => Class::Test,
            Find { .. } | Get { .. } | About { .. } | Why { .. } | Query { .. } | Lookup { .. } | Rules { .. } | Laws
            | Warnings { .. } | Held { .. } | Blocked | ReviewQueue { .. } | Suggested { .. } | Closure { .. } | Taint { .. } | Degraded | Calls { .. }
            | Sources | Root { .. } | ResolvePin { .. } | Log { .. } | Deliveries { .. } | Freshness { .. } | LastRun { .. } | Stale { .. }
            | Head | Search { .. } | Check { .. } | Operations { .. } | Operation { .. } => Class::Read,
            Pause { .. } | Resume { .. } | Cancel { .. } => Class::Write,
        }
    }

    /// The operation's name on the wire.
    pub fn op(&self) -> String {
        let v = serde_json::to_value(self).expect("a request serializes");
        v.get("op").and_then(|o| o.as_str()).unwrap_or_default().to_string()
    }

    /// Whether sending the request twice does what sending it once does, so
    /// a client may resend it when it cannot tell whether it arrived. An
    /// extraction of a node already under way answers the operation under
    /// way, so `extract` is; a chunk is named by its bytes, so `put_chunk`
    /// is; pausing, resuming or cancelling twice is doing it once. Other
    /// writes are not.
    pub fn retry_safe(&self) -> bool {
        self.class() == Class::Read
            || matches!(self, Request::Extract { .. } | Request::PutChunk { .. } | Request::Pause { .. } | Request::Resume { .. } | Request::Cancel { .. })
    }

    /// The read that tells whether a write that may not have arrived took
    /// effect.
    pub fn landed_by(&self) -> Option<&'static str> {
        match self {
            Request::Write { .. } => Some("`find` or `check` the claims"),
            Request::Retract { .. } => Some("`lookup` the claim"),
            Request::Refresh { .. } => Some("read the node's `freshness`"),
            Request::RecordRevision { .. } => Some("read the `log` with a `tail`"),
            _ => None,
        }
    }

    /// The page of a paged read, for following its cursors.
    pub fn page_mut(&mut self) -> Option<&mut Page> {
        use Request::*;
        match self {
            Find { page, .. } | About { page, .. } | Query { page, .. } | Rules { page } | Warnings { page } | Held { page }
            | ReviewQueue { page, .. } | Suggested { page, .. } | Closure { page } | Taint { page, .. } | Calls { page } | Log { page, .. }
            | Deliveries { page, .. } | Stale { page } | Operations { page } => Some(page),
            _ => None,
        }
    }

    /// The idempotency key of a write that has one.
    pub fn request_key(&self) -> Option<&str> {
        match self {
            Request::Write { request_key, .. } | Request::Retract { request_key, .. } | Request::Refresh { request_key, .. } => {
                request_key.as_deref()
            }
            _ => None,
        }
    }
}

/// One of every request, for tests.
#[doc(hidden)]
pub fn examples() -> Vec<Request> {
    let page = Page { limit: Some(10), cursor: Some("v2.e30".into()) };
    let view = View { branch: Some("main".into()), as_of: Some(3) };
    let id = ClaimId("ab".repeat(32));
    vec![
        Request::Hello(Hello { protocol: crate::PROTOCOL.into(), client: "test".into(), principal: "user:a".into(), tier: Class::Write }),
        Request::SetPrincipal { principal: "user:b".into() },
        Request::Shutdown,
        Request::Reset,
        Request::Write {
            claims: vec![
                ClaimInput::Text("mod:a MUST REQUIRES cap:x".into()),
                ClaimInput::Structured(StructuredClaim {
                    subject: "mod:a".into(),
                    modality: "LIKELY".into(),
                    relation: "REQUIRES".into(),
                    object: "cap:y".into(),
                    context: BTreeMap::from([("basis".into(), "x".into())]),
                }),
            ],
            stamp: true,
            request_key: Some("k1".into()),
        },
        Request::Retract { id: Some(id.clone()), claim: None, expect: Some("a MUST R b".into()), stamp: false, request_key: None },
        Request::Retract { id: None, claim: Some(ClaimInput::Text("a MUST R b".into())), expect: None, stamp: true, request_key: None },
        Request::Refresh { node: "Summary[mod:a]".into(), basis: "abc".into(), content: Content::Text("x".into()), request_key: None },
        Request::Settle { session: "s".into(), scope: "repo".into() },
        Request::RunJobs,
        Request::Install { label: "k".into(), text: "x".into(), stamp: true },
        Request::Genesis { principal: "user:a".into() },
        Request::Tick { ticks: 5 },
        Request::SetRef { name: "main".into(), heads: vec![RevPoint::new("n", "r1")] },
        Request::Retain,
        Request::Replay,
        Request::Reindex,
        Request::PutChunk { content: Content::from_bytes(vec![0, 255]) },
        Request::RecordRevision { node: "n".into(), rev: None, content: Content::from_bytes(vec![0, 255]), stamp: false },
        Request::RecordRevision { node: "n".into(), rev: Some("r2".into()), content: Content::Chunks(vec!["ab".repeat(32)]), stamp: false },
        Request::Extract { extractor: "extractor:text".into(), node: "n".into() },
        Request::Emit { extractor: "extractor:text".into(), node: "n".into() },
        Request::AttachEcho { producer: "p".into(), fingerprint: "f".into(), template: Some("{subject} R x".into()) },
        Request::Detach { producer: "p".into() },
        Request::Find { view: view.clone(), subject: "a".into(), relation: "R".into(), object: "b".into(), page: page.clone() },
        Request::Get { view: View::default(), subject: "a".into(), modality: "MUST".into(), relation: "R".into(), object: "b".into() },
        Request::About { view, node: "a".into(), page: Page::default() },
        Request::Why { claim: ClaimRef::Id(id), stamp: false },
        Request::Why { claim: ClaimRef::Prefix("abab".into()), stamp: false },
        Request::Query { pattern: "?a MUST R ?b".into(), stamp: true, page: page.clone() },
        Request::Lookup { view: View { branch: None, as_of: Some(2) }, claim: ClaimRef::Text("a MUST R b".into()), stamp: true },
        Request::Rules { page: page.clone() },
        Request::Laws,
        Request::Warnings { page: Page::default() },
        Request::Held { page: Page::default() },
        Request::Blocked,
        Request::ReviewQueue { queue: "q".into(), page: Page::default() },
        Request::Suggested { scope: Some("path:web/".into()), page: Page::default() },
        Request::Suggested { scope: None, page: Page::default() },
        Request::Closure { page: Page::default() },
        Request::Taint { source: "extractor:x@sha256:abab".into(), page: Page::default() },
        Request::Degraded,
        Request::Calls { page: Page::default() },
        Request::Sources,
        Request::Root { label: None },
        Request::Root { label: Some("law/belief".into()) },
        Request::ResolvePin { package: "p".into(), export: "e".into(), range: "^1".into() },
        Request::Log { tail: Some(3), page: Page { limit: Some(2), cursor: None } },
        Request::Deliveries { producer: "p".into(), page },
        Request::Freshness { node: "n".into() },
        Request::LastRun { extractor: "extractor:text".into(), node: "n".into() },
        Request::Stale { page: Page::default() },
        Request::Head,
        Request::Search { text: "pick order".into(), k: Some(3), types: vec!["Page".into()] },
        Request::Search { text: "q".into(), k: None, types: vec![] },
        Request::Check { text: "mod:a MUST REQUIRES cap:x".into(), principal: Some("agent:eve".into()), stamp: false },
        Request::Operations { page: Page::default() },
        Request::Operation { id: 3 },
        Request::Pause { id: 3 },
        Request::Resume { id: 3 },
        Request::Cancel { id: 3 },
    ]
}
