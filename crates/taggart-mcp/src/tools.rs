//! The tools: one per `taggart/1` operation a session may call, under the
//! operation's own name, with its parameters as the input schema.
//!
//! A call goes through [`taggart_wire::decode_request`], so an agent gets
//! the protocol's own refusals and hints. `stamp` is in no schema and is
//! refused: an agent's shim does not stamp (ARCHITECTURE section 10.2).

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};
use taggart_wire::{decode_request, Class, Error, ErrorCode, Outcome, Reply, Report, Request, Response, Status};

pub struct Tool {
    pub name: &'static str,
    pub class: Class,
    pub description: &'static str,
    /// Each parameter's schema, and whether it is required.
    params: fn() -> Vec<(&'static str, Value, bool)>,
}

impl Tool {
    /// The tool's MCP definition.
    pub fn definition(&self) -> Value {
        let params = (self.params)();
        let properties: Map<String, Value> = params.iter().map(|(n, s, _)| (n.to_string(), s.clone())).collect();
        let required: Vec<&str> = params.iter().filter(|(_, _, r)| *r).map(|(n, _, _)| *n).collect();
        let mut schema = json!({ "type": "object", "properties": properties, "additionalProperties": false });
        if !required.is_empty() {
            schema["required"] = json!(required);
        }
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": schema,
            "annotations": {
                "readOnlyHint": self.class == Class::Read,
                "destructiveHint": self.name == "retract",
                "idempotentHint": self.class == Class::Read || self.name == "extract",
                "openWorldHint": false,
            },
        })
    }

    /// The names of its parameters.
    pub fn param_names(&self) -> Vec<&'static str> {
        (self.params)().into_iter().map(|(n, _, _)| n).collect()
    }
}

/// The operations no session of this shim may call: the session's own,
/// the operator's, and the stand-ins for tests.
pub const UNOFFERED: &[(&str, Class)] = &[
    ("hello", Class::Read),
    ("set_principal", Class::Operator),
    ("shutdown", Class::Operator),
    ("reset", Class::Operator),
    ("install", Class::Operator),
    ("genesis", Class::Operator),
    ("tick", Class::Operator),
    ("set_ref", Class::Operator),
    ("retain", Class::Operator),
    ("replay", Class::Operator),
    ("reindex", Class::Operator),
    ("emit", Class::Test),
    ("attach_echo", Class::Test),
    ("detach", Class::Test),
];

fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn view() -> Value {
    json!({
        "type": "object",
        "description": "Where to read; the head when left out. Every read's result says which view it answered in.",
        "properties": {
            "branch": { "type": "string" },
            "as_of": { "type": "integer", "minimum": 0, "description": "A log sequence number, from `head` or `log`; not a time" },
        },
        "additionalProperties": false,
    })
}

fn page() -> Value {
    json!({
        "type": "object",
        "description": "How much to return: 500 items when left out, at most 5000. A result is {items, total, next_cursor}, and `complete: false` when total counts only what has been found so far.",
        "properties": {
            "limit": { "type": "integer", "minimum": 1 },
            "cursor": { "type": "string", "description": "The next_cursor of the page before, unchanged" },
        },
        "additionalProperties": false,
    })
}

fn one_key(key: &str, schema: Value) -> Value {
    json!({ "type": "object", "properties": { key: schema }, "required": [key], "additionalProperties": false })
}

fn claim_ref() -> Value {
    json!({
        "description": "A stored claim: {id} (64 hex digits), {prefix} (at least 4 hex digits) or {text} (claim text naming a live claim). One that matches more than one claim is an `ambiguous` error listing the candidates; nothing is chosen for you.",
        "oneOf": [
            one_key("id", json!({ "type": "string", "pattern": "^[0-9a-f]{64}$" })),
            one_key("prefix", json!({ "type": "string", "pattern": "^[0-9a-f]{4,64}$" })),
            one_key("text", json!({ "type": "string" })),
        ],
    })
}

fn claim_input() -> Value {
    json!({
        "oneOf": [
            { "type": "string", "description": "Claim text, such as `mod:a LIKELY REQUIRES cap:x`" },
            {
                "type": "object",
                "properties": {
                    "subject": string("A node, such as `mod:a`"),
                    "modality": string("A modality's keyword or name: MUST, LIKELY, MAY, observed, ..."),
                    "relation": string("An upper-case relation the dialect declares, such as REQUIRES"),
                    "object": string("A node, or a quoted literal"),
                    "context": { "type": "object", "additionalProperties": { "type": "string" }, "description": "@key:value context" },
                },
                "required": ["subject", "modality", "relation", "object"],
                "additionalProperties": false,
            },
        ],
    })
}

fn content() -> Value {
    json!({
        "description": "Bytes: {text} for text, {base64} for anything else, or {chunks} for more than one call carries: the sha256s `put_chunk` gave, in order",
        "oneOf": [
            one_key("text", json!({ "type": "string" })),
            one_key("base64", json!({ "type": "string" })),
            one_key("chunks", json!({ "type": "array", "items": { "type": "string" } })),
        ],
    })
}

fn request_key() -> Value {
    string("Makes the write idempotent: the daemon answers a key it has seen from you with the first response again, marked replayed, while it runs")
}

fn node(what: &str) -> Value {
    string(what)
}

/// Every tool, from the lowest class.
pub fn all() -> Vec<Tool> {
    use Class::*;
    vec![
        Tool {
            name: "find",
            class: Read,
            description: "Claims with an exact subject, relation and object, each with its belief and projection, including `#suggested` claims, whose tags say so. Each position is exact: a node, a relation the dialect declares, or a literal's text.",
            params: || {
                vec![
                    ("view", view(), false),
                    ("subject", node("A node, such as `mod:a`"), true),
                    ("relation", string("A relation, such as REQUIRES"), true),
                    ("object", node("A node, or a literal's text"), true),
                    ("page", page(), false),
                ]
            },
        },
        Tool {
            name: "get",
            class: Read,
            description: "The one claim with this subject, modality, relation and object, if it is visible in the view; null if not.",
            params: || {
                vec![
                    ("view", view(), false),
                    ("subject", node("A node"), true),
                    ("modality", string("MUST, LIKELY, MAY, ..."), true),
                    ("relation", string("A relation"), true),
                    ("object", node("A node, or a literal's text"), true),
                ]
            },
        },
        Tool {
            name: "about",
            class: Read,
            description: "Every claim about a node, as its subject or object, each with its belief, its projection and, when a recipe derives the node, its freshness.",
            params: || vec![("view", view(), false), ("node", node("A node, such as `mod:app:shop/src/cart.ts`"), true), ("page", page(), false)],
        },
        Tool {
            name: "why",
            class: Read,
            description: "Why a claim is what it is: its supports (derived, asserted, pinned) and what each rests on, the verdicts on the proposals that committed it, and the laws used. Reads the head.",
            params: || vec![("claim", claim_ref(), true)],
        },
        Tool {
            name: "query",
            class: Read,
            description: "Matches a rule body without heads, as rules match: `?m MUST REQUIRES ?c` or `?m REQUIRES ?c, ?c IS Capability`. Each row is the bindings and the claims it rests on. Reads the head.",
            params: || vec![("pattern", string("A rule body, with ?variables"), true), ("page", page(), false)],
        },
        Tool {
            name: "lookup",
            class: Read,
            description: "The one claim a reference names, in the view.",
            params: || vec![("view", view(), false), ("claim", claim_ref(), true)],
        },
        Tool { name: "rules", class: Read, description: "The store's rules, as text.", params: || vec![("page", page(), false)] },
        Tool {
            name: "laws",
            class: Read,
            description: "The laws in force: each one's hook and fingerprint, or why it did not load.",
            params: Vec::new,
        },
        Tool {
            name: "warnings",
            class: Read,
            description: "What the store has warned of, including `health:` warnings about its sources.",
            params: || vec![("page", page(), false)],
        },
        Tool { name: "held", class: Read, description: "Writes waiting in review queues.", params: || vec![("page", page(), false)] },
        Tool {
            name: "blocked",
            class: Read,
            description: "Proposals waiting on a law that could not be resolved. Polling does not unblock them; the store's operator has to make the law available.",
            params: Vec::new,
        },
        Tool {
            name: "review_queue",
            class: Read,
            description: "The writes waiting in one review queue, as a held write's `queue` names it.",
            params: || vec![("queue", string("A review queue"), true), ("page", page(), false)],
        },
        Tool {
            name: "suggested",
            class: Read,
            description: "The `#suggested` claims waiting on an owner, most confident first, each with why it was demoted. Those an owner dismissed are left out. Give `scope` for only those about a node or a part of it. Reads the head.",
            params: || vec![("scope", node("A scope, such as `path:web/`; every suggestion when left out"), false), ("page", page(), false)],
        },
        Tool {
            name: "closure",
            class: Read,
            description: "What law/closure flagged in the root kernel at bootstrap: terms declared but never read, and terms read but never declared.",
            params: || vec![("page", page(), false)],
        },
        Tool {
            name: "taint",
            class: Read,
            description: "The blast radius of a suspect source: the live claims it asserts, and everything that rests on them. Name the source, or `source@sha256:<fingerprint>` (a prefix will do) for only what one artifact of it wrote, as `why` shows it.",
            params: || vec![("source", string("A source, or source@sha256:<fingerprint>"), true), ("page", page(), false)],
        },
        Tool {
            name: "degraded",
            class: Read,
            description: "Nodes that only their pins keep alive: nothing asserts or derives their existence any more.",
            params: Vec::new,
        },
        Tool {
            name: "calls",
            class: Read,
            description: "The generic call heads rules have fired, with their arguments and the claims they rest on; recorded, never run by the store.",
            params: || vec![("page", page(), false)],
        },
        Tool {
            name: "sources",
            class: Read,
            description: "The store's extractors and producers: each one's pin, verified fingerprint, how it runs, or why it is disabled.",
            params: Vec::new,
        },
        Tool {
            name: "root",
            class: Read,
            description: "The law root and its leaves; with `label`, that law's inclusion proof.",
            params: || vec![("label", string("A law, such as law/belief"), false)],
        },
        Tool {
            name: "resolve_pin",
            class: Read,
            description: "The version of a law package a range resolves to in the registry, skipping versions that would break what depends on it. Resolves only; nothing is installed.",
            params: || {
                vec![
                    ("package", string("A package, such as @rfsmart/taggart-kernel-laws"), true),
                    ("export", string("An export, such as law/belief"), true),
                    ("range", string("A semver range, such as ^1"), true),
                ]
            },
        },
        Tool {
            name: "log",
            class: Read,
            description: "The store's log: genesis, revisions, proposals, verdicts, commits and the rest, each at its sequence number. Later pages read as of the first.",
            params: || {
                vec![
                    ("tail", json!({ "type": "integer", "minimum": 0, "description": "Only the last this many records" }), false),
                    ("page", page(), false),
                ]
            },
        },
        Tool {
            name: "deliveries",
            class: Read,
            description: "What is waiting to be delivered to a producer.",
            params: || vec![("producer", node("A producer, such as producer:inference"), true), ("page", page(), false)],
        },
        Tool {
            name: "freshness",
            class: Read,
            description: "Whether a derived node is fresh, stale or missing; when you may refresh it, the refresh contract: the recipe, its inputs, and the `basis` to pass to `refresh`.",
            params: || vec![("node", node("A derived node, such as Summary[mod:a]"), true)],
        },
        Tool {
            name: "last_run",
            class: Read,
            description: "A node's head revision, and the revision the extractor last completed a run over: an extraction is due where they differ.",
            params: || {
                vec![("extractor", node("An extractor, such as extractor:lsp"), true), ("node", node("A node with revisions, such as repo:shop"), true)]
            },
        },
        Tool { name: "stale", class: Read, description: "The derived nodes that are stale.", params: || vec![("page", page(), false)] },
        Tool {
            name: "search",
            class: Read,
            description: "The nodes whose text is nearest `text` in meaning, best first: each with its best chunk (its heading, text, and which chunk of which revision), its title, and a cosine score. Only types that declare `HAS index: embedding` (kernel/search) are indexed, such as dialect/confluence's Page, and only by a store whose taggartd embeds; a node its owner gave `HAS index-as: unindexed` is left out, though the store still holds it. A hit is a lead, not a claim: read the node with `about` for what the store holds of it.",
            params: || {
                vec![
                    ("text", string("What to look for, in words: a question or a phrase"), true),
                    ("k", json!({ "type": "integer", "minimum": 1, "maximum": 100, "description": "How many nodes; 10 when left out" }), false),
                    ("types", json!({ "type": "array", "items": { "type": "string" }, "description": "Only nodes of one of these types (or their subtypes), such as [\"Page\"]" }), false),
                ]
            },
        },
        Tool {
            name: "head",
            class: Read,
            description: "The log's head: the sequence number to pass as a view's `as_of` to read the store as it is now, later.",
            params: Vec::new,
        },
        Tool {
            name: "check",
            class: Read,
            description: "What writing each claim in `text` would get, with each claim's span, found without writing, holding or logging anything.",
            params: || {
                vec![
                    ("text", string("Claim text, one claim a line"), true),
                    ("principal", string("Whom to check as; this session's principal when left out"), false),
                ]
            },
        },
        Tool {
            name: "write",
            class: Write,
            description: "Proposes claims as this session's principal. Each outcome says what happened: committed, committed_with_changes (and how), held (and in which queue), blocked (and on which law), or refused (and by which law), with hints and the operations worth calling next.",
            params: || {
                vec![
                    ("claims", json!({ "type": "array", "items": claim_input(), "minItems": 1 }), true),
                    ("request_key", request_key(), false),
                ]
            },
        },
        Tool {
            name: "retract",
            class: Write,
            description: "Retracts a stored claim. Prefer `id` (the full 64-hex id) with `expect` (the claim's text as you read it): if the stored claim differs, nothing is retracted. With `claim`, retracts by content, and only a live claim that matches.",
            params: || {
                vec![
                    ("id", json!({ "type": "string", "pattern": "^[0-9a-f]{64}$" }), false),
                    ("claim", claim_input(), false),
                    ("expect", string("The claim's text, as you read it"), false),
                    ("request_key", request_key(), false),
                ]
            },
        },
        Tool {
            name: "refresh",
            class: Write,
            description: "Submits a derived node's new content, computed from `basis`, the basis `freshness` gave. If the node's basis has moved since, it is `stale`: read `freshness` again and recompute, rather than resubmitting.",
            params: || {
                vec![
                    ("node", node("A derived node"), true),
                    ("basis", string("The basis from `freshness`"), true),
                    ("content", content(), true),
                    ("request_key", request_key(), false),
                ]
            },
        },
        Tool {
            name: "put_chunk",
            class: Write,
            description: "Holds part of a large content on this connection and returns its sha256; name the parts, in order, as {chunks} content in `record_revision` or `refresh`, which then lets go of them. Safe to send again.",
            params: || vec![("content", content(), true)],
        },
        Tool {
            name: "record_revision",
            class: Write,
            description: "Records a revision of a node with its content; without `rev`, the next rN after the node's last.",
            params: || vec![("node", node("A node"), true), ("rev", string("A revision name"), false), ("content", content(), true)],
        },
        Tool {
            name: "extract",
            class: Write,
            description: "Runs an extractor over a node's head revision, as the artifact it pins, and commits what it finds; what it no longer finds is retracted once the run finishes. Safe to send again. It is an operation: this tool waits for it a while, then answers `started` with the operation to `wait` on, `pause`, `resume` or `cancel`; sending it again while it runs answers the same operation. Returns a summary: counts by status and by committed relation, and in full only the outcomes that did not commit as written and the retractions (up to 50 of each). Read the committed claims with `about` or `query`.",
            params: || vec![("extractor", node("An extractor, such as extractor:lsp"), true), ("node", node("A node with a revision"), true)],
        },
        Tool {
            name: "settle",
            class: Govern,
            description: "Settles a scope now, for a session.",
            params: || vec![("session", string("A session"), true), ("scope", string("A scope"), true)],
        },
        Tool {
            name: "run_jobs",
            class: Govern,
            description: "Runs the store's queued jobs now: law retries, queued extractions, held writes and deliveries. It is an operation; like `extract`, this tool waits for it a while, then answers `started` with the operation to `wait` on.",
            params: Vec::new,
        },
        Tool {
            name: "operations",
            class: Read,
            description: "The store's operations (extract, run_jobs, retain, replay), newest first: running, paused, and those that finished lately, with their progress and answers.",
            params: || vec![("page", page(), false)],
        },
        Tool {
            name: "operation",
            class: Read,
            description: "One operation: its status, progress, the notes it raised, and once it finished its answer or why it failed.",
            params: || vec![("id", op_id(), true)],
        },
        Tool {
            name: "pause",
            class: Write,
            description: "Pauses an operation you started. An extraction paused long enough is stopped, and `resume` continues it from its last committed batch.",
            params: || vec![("id", op_id(), true)],
        },
        Tool { name: "resume", class: Write, description: "Resumes a paused operation you started.", params: || vec![("id", op_id(), true)] },
        Tool {
            name: "cancel",
            class: Write,
            description: "Cancels an operation you started. What its committed batches wrote stays; nothing it would have retracted is.",
            params: || vec![("id", op_id(), true)],
        },
    ]
}

fn op_id() -> Value {
    json!({ "type": "integer", "minimum": 1, "description": "An operation's id, from `started` or `operations`" })
}

/// The tool that waits on an operation. The shim answers it by polling
/// `operation`, so it is not in [`all`].
pub fn wait() -> Tool {
    Tool {
        name: "wait",
        class: Class::Read,
        description: "Waits for an operation to finish, up to `timeout_ms` (25000 when left out), sending progress notifications when the call asks for them. Answers the operation's answer once it finished, or `operation` with its progress when it is still running.",
        params: || vec![("id", op_id(), true), ("timeout_ms", json!({ "type": "integer", "minimum": 0, "maximum": 600000 }), false)],
    }
}

/// How Taggart works and how an agent uses it: the `help` tool's answer and
/// the `taggart://guide` resource.
pub const GUIDE: &str = include_str!("guide.md");

/// The one tool the shim answers itself. It is no operation, so it is not
/// in [`all`] and never reaches the daemon.
pub fn help() -> Tool {
    Tool {
        name: "help",
        class: Class::Read,
        description: "How Taggart works and how to use this server: claims and modalities, node names, where claims come from, finding the store's dialect, recipes for reading and writing, outcomes and errors, and what to trust. Call it first.",
        params: Vec::new,
    }
}

/// The `help` tool's result.
pub fn guide() -> Value {
    json!({ "content": [{ "type": "text", "text": GUIDE }], "isError": false })
}

/// The tools a session at `tier` lists: `help`, then the operations.
pub fn listed(tier: Class) -> Vec<Tool> {
    [help(), wait()].into_iter().chain(all().into_iter().filter(|t| t.class <= tier)).collect()
}

/// Why a call cannot be sent.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    /// No operation has the name.
    Unknown(String),
    /// A tool result that is an error.
    Error(Error),
}

/// The request a call of `name` with `arguments` is, for a session at `tier`.
pub fn request(name: &str, arguments: Value, tier: Class) -> Result<Request, Refusal> {
    let class = match all().into_iter().find(|t| t.name == name) {
        Some(t) => t.class,
        None => match UNOFFERED.iter().find(|(n, _)| *n == name) {
            Some(("hello", _)) => {
                return Err(Refusal::Error(
                    Error::new(ErrorCode::Forbidden, "taggart-mcp says hello for you")
                        .hint("this session's principal and tier are fixed by taggart-mcp's --principal and --tier"),
                ))
            }
            Some((_, class)) => {
                return Err(Refusal::Error(
                    Error::new(ErrorCode::Forbidden, format!("`{name}` is a {} operation, which taggart-mcp does not offer", class.name()))
                        .hint("the store's operator runs it from the taggart REPL"),
                ))
            }
            None => return Err(Refusal::Unknown(name.to_string())),
        },
    };
    if class > tier {
        return Err(Refusal::Error(
            Error::new(ErrorCode::Forbidden, format!("`{name}` is a {} operation, and this session is {}", class.name(), tier.name()))
                .hint(format!("a session that may is started with `taggart-mcp --tier {}`", class.name())),
        ));
    }
    let arguments = match arguments {
        Value::Null => Value::Object(Map::new()),
        Value::Object(m) if m.contains_key("stamp") => {
            return Err(Refusal::Error(
                Error::new(ErrorCode::BadRequest, "bad request: unknown field `stamp`")
                    .hint("stamping fills fixtures' {{...}} placeholders; an agent's session does not stamp"),
            ))
        }
        v @ Value::Object(_) => v,
        _ => return Err(Refusal::Error(Error::new(ErrorCode::BadRequest, "bad request: a tool's arguments are an object"))),
    };
    let line = json!({ "id": 1, "op": name, "params": arguments }).to_string();
    decode_request(&line).map(|(_, r)| r).map_err(|(_, e)| Refusal::Error(e))
}

/// A successful tool result whose structured content is `out`.
pub fn structured(out: Value) -> Value {
    json!({ "content": [{ "type": "text", "text": out.to_string() }], "structuredContent": out, "isError": false })
}

/// A tool result for a response. `note` is said first, if any.
pub fn result(response: Response, note: Option<&str>) -> Value {
    match payload(response, note) {
        Ok(out) => structured(out),
        Err(e) => error(e),
    }
}

/// What a response says: `{type, value, view, notes, replayed}`, or its error.
pub fn payload(response: Response, note: Option<&str>) -> Result<Value, Error> {
    if let Some(e) = response.error {
        return Err(e);
    }
    let reply = response.result.map(|r| match r {
        Reply::Report(report) => json!({ "type": "extract_summary", "value": summary(&report) }),
        r => serde_json::to_value(r).expect("a reply serializes"),
    });
    let mut out = match reply {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    if let Some(view) = response.view {
        out.insert("view".into(), serde_json::to_value(view).expect("a view serializes"));
    }
    let mut notes: Vec<Value> = note.map(|n| json!({ "kind": "warning", "text": n })).into_iter().collect();
    notes.extend(response.notes.into_iter().map(|n| serde_json::to_value(n).expect("a note serializes")));
    if !notes.is_empty() {
        out.insert("notes".into(), Value::Array(notes));
    }
    if response.replayed {
        out.insert("replayed".into(), Value::Bool(true));
    }
    Ok(Value::Object(out))
}

/// How many outcomes of each kind a summary lists in full.
const LISTED: usize = 50;

/// An extractor run, sized for an agent: an extractor commits thousands of
/// claims, which `about` and `query` read back, so only counts are given for
/// them. What did not commit as written, and what was retracted, is listed.
fn summary(r: &Report) -> Value {
    let status = |o: &Outcome| serde_json::to_value(o.status).expect("a status serializes");
    let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_relation: BTreeMap<String, usize> = BTreeMap::new();
    for o in &r.outcomes {
        *by_status.entry(status(o).as_str().unwrap_or_default().to_string()).or_default() += 1;
        if let (true, Some(c)) = (o.is_committed(), &o.claim) {
            *by_relation.entry(c.relation.clone()).or_default() += 1;
        }
    }
    let unusual: Vec<&Outcome> = r.outcomes.iter().filter(|o| o.status != Status::Committed).collect();
    json!({
        "extractor": r.extractor,
        "node": r.node,
        "rev": r.rev,
        "outcomes": r.outcomes.len(),
        "by_status": by_status,
        "committed_by_relation": by_relation,
        "not_as_written": unusual.iter().take(LISTED).collect::<Vec<_>>(),
        "not_as_written_omitted": unusual.len().saturating_sub(LISTED),
        "retracted": r.retracted.iter().take(LISTED).collect::<Vec<_>>(),
        "retracted_omitted": r.retracted.len().saturating_sub(LISTED),
        "next": [
            { "op": "about", "why": format!("every claim about one node, such as a module under {}", r.node) },
            { "op": "query", "why": "claims matching a pattern, such as `?m DEPENDS-ON ?d`" },
        ],
    })
}

/// A tool result for an error.
pub fn error(e: Error) -> Value {
    let out = json!({ "error": e });
    json!({ "content": [{ "type": "text", "text": out.to_string() }], "structuredContent": out, "isError": true })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn examples() -> BTreeMap<String, (Class, Vec<Value>)> {
        let mut out: BTreeMap<String, (Class, Vec<Value>)> = BTreeMap::new();
        for r in taggart_wire::request::examples() {
            let params = serde_json::to_value(&r).unwrap().get("params").cloned().unwrap_or(Value::Null);
            out.entry(r.op()).or_insert((r.class(), Vec::new())).1.push(params);
        }
        out
    }

    #[test]
    fn the_tools_are_the_operations_up_to_govern() {
        let ops = examples();
        let offered: BTreeSet<&str> = ops.iter().filter(|(_, (c, _))| *c <= Class::Govern).map(|(n, _)| n.as_str()).filter(|n| *n != "hello").collect();
        let tools: BTreeSet<&str> = all().iter().map(|t| t.name).collect();
        assert_eq!(tools, offered);
        for t in all() {
            assert_eq!(t.class, ops[t.name].0, "{}", t.name);
        }
        let unoffered: BTreeSet<&str> = ops.keys().map(String::as_str).filter(|n| !offered.contains(n)).collect();
        assert_eq!(unoffered, UNOFFERED.iter().map(|(n, _)| *n).collect(), "every other operation is refused by name");
        for (n, c) in UNOFFERED {
            assert_eq!(*c, ops[*n].0, "{n}");
        }
    }

    #[test]
    fn each_schema_names_the_operations_parameters() {
        let ops = examples();
        for t in all() {
            let names: BTreeSet<&str> = t.param_names().into_iter().collect();
            for params in &ops[t.name].1 {
                for key in params.as_object().map(|m| m.keys().collect::<Vec<_>>()).unwrap_or_default() {
                    assert!(key == "stamp" || names.contains(key.as_str()), "{}: `{key}` is not in its schema", t.name);
                }
            }
            for name in &names {
                let line = json!({ "id": 1, "op": t.name, "params": { *name: 0 } }).to_string();
                if let Err((_, e)) = decode_request(&line) {
                    assert!(!e.message.contains("unknown field"), "{}: `{name}` is not a parameter: {}", t.name, e.message);
                }
            }
            assert!(!names.contains("stamp"), "{}", t.name);
        }
    }

    #[test]
    fn a_session_lists_the_tools_of_its_tier() {
        let names = |tier| listed(tier).iter().map(|t| t.name).collect::<Vec<_>>();
        assert!(names(Class::Read).contains(&"why") && !names(Class::Read).contains(&"write"));
        assert!(names(Class::Write).contains(&"retract") && !names(Class::Write).contains(&"settle"));
        assert!(names(Class::Govern).contains(&"run_jobs"));
        for tier in [Class::Read, Class::Write, Class::Govern] {
            assert_eq!(names(tier)[0], "help");
        }
        assert!(!all().iter().any(|t| t.name == "help"), "help is no operation");
    }

    #[test]
    fn calls_become_requests_or_say_why_not() {
        let r = request("find", json!({ "subject": "a", "relation": "R", "object": "b" }), Class::Read).unwrap();
        assert_eq!(r.op(), "find");
        assert_eq!(request("head", Value::Null, Class::Read).unwrap(), Request::Head);
        let refused = |name, args, tier| match request(name, args, tier) {
            Err(Refusal::Error(e)) => e,
            other => panic!("{name}: {other:?}"),
        };
        let e = refused("write", json!({ "claims": ["a MUST R b"] }), Class::Read);
        assert_eq!(e.code, ErrorCode::Forbidden);
        assert!(e.hint.unwrap().contains("--tier write"));
        assert_eq!(refused("install", json!({}), Class::Govern).code, ErrorCode::Forbidden);
        assert_eq!(refused("hello", json!({}), Class::Govern).code, ErrorCode::Forbidden);
        let e = refused("why", json!({ "claim": { "prefix": "abcd" }, "stamp": true }), Class::Read);
        assert_eq!(e.code, ErrorCode::BadRequest);
        let e = refused("find", json!({ "view": { "as_of": "2026-10-01" }, "subject": "a", "relation": "R", "object": "b" }), Class::Read);
        assert!(e.hint.unwrap().contains("log sequence number"));
        assert_eq!(request("drop_everything", json!({}), Class::Govern), Err(Refusal::Unknown("drop_everything".into())));
    }

    #[test]
    fn an_extract_reply_is_summarized() {
        let outcome = taggart_wire::examples()
            .into_iter()
            .find_map(|r| match r.result {
                Some(Reply::Report(r)) => r.outcomes.into_iter().next(),
                _ => None,
            })
            .unwrap();
        let with = |status| Outcome { status, ..outcome.clone() };
        let mut outcomes: Vec<Outcome> = (0..120).map(|_| with(Status::Committed)).collect();
        outcomes.extend((0..60).map(|_| with(Status::Refused)));
        outcomes.push(with(Status::CommittedWithChanges));
        let report = Report { extractor: "extractor:e".into(), node: "app:a".into(), rev: "r2".into(), outcomes, retracted: vec![with(Status::Committed)] };
        let r = result(Response::ok(1, Reply::Report(report)), None);
        let s = &r["structuredContent"];
        assert_eq!(s["type"], "extract_summary");
        let v = &s["value"];
        assert_eq!((v["rev"].as_str(), v["outcomes"].as_u64()), (Some("r2"), Some(181)));
        assert_eq!(v["by_status"], json!({ "committed": 120, "refused": 60, "committed_with_changes": 1 }));
        assert_eq!(v["committed_by_relation"], json!({ "REQUIRES": 121 }), "only what committed is counted by relation");
        assert_eq!(v["not_as_written"].as_array().unwrap().len(), LISTED, "what did not commit as written is listed, up to a cap");
        assert_eq!(v["not_as_written"][0]["status"], "refused");
        assert_eq!(v["not_as_written_omitted"], 11);
        assert_eq!((v["retracted"].as_array().unwrap().len(), v["retracted_omitted"].as_u64()), (1, Some(0)));
        assert!(r["content"][0]["text"].as_str().unwrap().len() < 40_000, "the summary is small");
    }

    #[test]
    fn results_carry_the_reply_the_view_and_the_notes() {
        let mut response = Response::ok(1, taggart_wire::Reply::Head { seq: 7 });
        response.view = Some(taggart_wire::EffectiveView { branch: None, as_of: None, head: 7 });
        let r = result(response, Some("granted read"));
        assert_eq!(r["isError"], false);
        let s = &r["structuredContent"];
        assert_eq!((s["type"].as_str(), s["value"]["seq"].as_u64(), s["view"]["head"].as_u64()), (Some("head"), Some(7), Some(7)));
        assert_eq!(s["notes"][0]["text"], "granted read");
        assert_eq!(r["content"][0]["text"].as_str().unwrap(), s.to_string());
        let e = result(Response::err(2, Error::not_found("no claim").hint("look it up")), None);
        assert_eq!(e["isError"], true);
        assert_eq!(e["structuredContent"]["error"]["hint"], "look it up");
    }
}
