//! The tools: one per `taggart/1` operation a session may call, under the
//! operation's own name, with its parameters as the input schema.
//!
//! A call goes through [`taggart_wire::decode_request`], so an agent gets
//! the protocol's own refusals and hints. `stamp` is in no schema and is
//! refused: an agent's shim does not stamp (README section 10.2).

use serde_json::{json, Map, Value};
use taggart_wire::{decode_request, Class, Error, ErrorCode, Request, Response};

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
                "idempotentHint": self.class == Class::Read,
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
        "description": "How much to return; everything when left out. A result is {items, total, next_cursor}.",
        "properties": {
            "limit": { "type": "integer", "minimum": 1 },
            "cursor": { "type": "string", "description": "The next_cursor of the page before" },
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
        "description": "Bytes: {text} for text, {base64} for anything else",
        "oneOf": [one_key("text", json!({ "type": "string" })), one_key("base64", json!({ "type": "string" }))],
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
            description: "Claims with an exact subject, relation and object, each with its belief and projection. Each position is exact: a node, a relation the dialect declares, or a literal's text.",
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
            name: "closure",
            class: Read,
            description: "What law/closure flagged in the root kernel at bootstrap: terms declared but never read, and terms read but never declared.",
            params: || vec![("page", page(), false)],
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
                    ("package", string("A package, such as @taggart/kernel-laws"), true),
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
        Tool { name: "stale", class: Read, description: "The derived nodes that are stale.", params: || vec![("page", page(), false)] },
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
            name: "record_revision",
            class: Write,
            description: "Records a revision of a node with its content; without `rev`, the next rN after the node's last.",
            params: || vec![("node", node("A node"), true), ("rev", string("A revision name"), false), ("content", content(), true)],
        },
        Tool {
            name: "extract",
            class: Write,
            description: "Runs an extractor over a node's head revision, as the artifact it pins, and commits what it finds; what it no longer finds is retracted.",
            params: || vec![("extractor", node("An extractor, such as extractor:lsp"), true), ("node", node("A node with a revision"), true)],
        },
        Tool {
            name: "settle",
            class: Govern,
            description: "Settles a scope now, for a session.",
            params: || vec![("session", string("A session"), true), ("scope", string("A scope"), true)],
        },
        Tool { name: "run_jobs", class: Govern, description: "Runs the store's queued jobs now.", params: Vec::new },
    ]
}

/// The tools a session at `tier` lists.
pub fn listed(tier: Class) -> Vec<Tool> {
    all().into_iter().filter(|t| t.class <= tier).collect()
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

/// A tool result for a response. `note` is said first, if any.
pub fn result(response: Response, note: Option<&str>) -> Value {
    match payload(response, note) {
        Ok(out) => json!({ "content": [{ "type": "text", "text": out.to_string() }], "structuredContent": out, "isError": false }),
        Err(e) => error(e),
    }
}

/// What a response says: `{type, value, view, notes, replayed}`, or its error.
pub fn payload(response: Response, note: Option<&str>) -> Result<Value, Error> {
    if let Some(e) = response.error {
        return Err(e);
    }
    let mut out = match response.result.map(|r| serde_json::to_value(r).expect("a reply serializes")) {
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
