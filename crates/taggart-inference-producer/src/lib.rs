//! `producer:inference`: refreshes derived nodes through the AI Platform
//! Inference-Server.
//!
//! For each `became stale` event it posts one single-turn prompt to
//! `{url}/v1/prompt` as the `ObjectGenerator` agent, with
//! `Authorization: Bearer $TAGGART_INFERENCE_TOKEN`:
//!
//! - the system messages are the recipe's pinned prompt (if it names one),
//!   the relations the producer may write (for `analyze`), and the recipe's
//!   spec with the shape of the answer;
//! - the user message holds the basis inputs, cut at the recipe's input cap,
//!   and for `analyze` what the store already holds about them;
//! - `extensions.outputConfig` is the output type's schema, or for `analyze`
//!   `{"claims": [string]}`, unless the config says `"structuredOutput":
//!   false`.
//!
//! The answer is the text of the reply's last message. For `integrate` and
//! `derive` it is JSON, stored in canonical form so the same answer is the
//! same revision. For `analyze` its claims that parse, one per line, are
//! both the revision and the findings it reports; the rest are dropped. The
//! engine writes the `REFRESHES` claim for the revision.
//!
//! The base URL is `HAS config:`'s `url`, else `$TAGGART_INFERENCE_URL`.
//! The token is `$TAGGART_INFERENCE_TOKEN`, else the contents of the file
//! `$TAGGART_INFERENCE_TOKEN_FILE` names, read per request so a long run can
//! outlive one token. Without a token or a URL, or when the request fails, a
//! refresh is an error: the event stays queued and the node stale.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use taggart_source_sdk::{Output, RefreshContract};

pub const URL_VAR: &str = "TAGGART_INFERENCE_URL";
pub const TOKEN_VAR: &str = "TAGGART_INFERENCE_TOKEN";
pub const TOKEN_FILE_VAR: &str = "TAGGART_INFERENCE_TOKEN_FILE";
/// A file each refresh appends one JSON line to: timing, tokens, findings
/// kept and dropped, and any error.
pub const LOG_VAR: &str = "TAGGART_INFERENCE_LOG";
pub const AGENT: &str = "ObjectGenerator";
pub const TIMEOUT: Duration = Duration::from_secs(240);

/// `HAS config:`, as JSON. Every field is optional.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub url: Option<String>,
    pub agent_id: Option<String>,
    pub timeout_secs: Option<u64>,
    /// `false` leaves `outputConfig` out, for an agent whose model has no
    /// structured output: the system messages still give the answer's shape.
    pub structured_output: Option<bool>,
}

impl Config {
    pub fn parse(config: Option<&[u8]>) -> Result<Config, String> {
        match config.map(|c| std::str::from_utf8(c).map(str::trim)) {
            None | Some(Ok("")) => Ok(Config::default()),
            Some(Ok(text)) => serde_json::from_str(text).map_err(|e| format!("the config is not JSON: {e}")),
            Some(Err(_)) => Err("the config is not text".into()),
        }
    }
}

/// Where to send a prompt and as whom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub url: String,
    pub token: String,
    pub agent: String,
    pub timeout: Duration,
}

impl Endpoint {
    /// From the config, then the environment through `var`.
    pub fn resolve(config: &Config, var: impl Fn(&str) -> Option<String>) -> Result<Endpoint, String> {
        let url = config
            .url
            .clone()
            .or_else(|| var(URL_VAR))
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| format!("no Inference-Server URL: set {URL_VAR} or the producer's config url"))?;
        let from_file = || {
            let path = var(TOKEN_FILE_VAR)?;
            std::fs::read_to_string(path).ok()
        };
        let token = var(TOKEN_VAR)
            .or_else(from_file)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| format!("no token: set {TOKEN_VAR}, or {TOKEN_FILE_VAR} to a file holding one"))?;
        Ok(Endpoint {
            url: url.trim_end_matches('/').to_string(),
            token: token.trim().to_string(),
            agent: config.agent_id.clone().unwrap_or_else(|| AGENT.into()),
            timeout: config.timeout_secs.map(Duration::from_secs).unwrap_or(TIMEOUT),
        })
    }
}

fn claims_schema() -> Value {
    json!({
        "type": "object",
        "required": ["claims"],
        "properties": { "claims": { "type": "array", "items": { "type": "string" } } }
    })
}

/// The JSON Schema the answer must match.
pub fn answer_schema(c: &RefreshContract) -> Result<Option<Value>, String> {
    if c.mode == "analyze" {
        return Ok(Some(claims_schema()));
    }
    c.schema
        .as_deref()
        .map(|s| serde_json::from_str(s).map_err(|e| format!("{}'s schema is not JSON: {e}", c.output.as_deref().unwrap_or("the output"))))
        .transpose()
}

fn vocabulary(c: &RefreshContract) -> String {
    let mut s = String::from("You may report claims in these relations only, each at LIKELY or NOT LIKELY:\n");
    for v in &c.vocabulary {
        let gloss = v.gloss.as_deref().map(|g| format!(": {g}")).unwrap_or_default();
        let domain = if v.domain.is_empty() { String::new() } else { format!(" (subject: {})", v.domain.join(" or ")) };
        let range = if v.range.is_empty() { String::new() } else { format!(" (object: {})", v.range.join(" or ")) };
        s.push_str(&format!("- {}{gloss}{domain}{range}\n", v.relation));
    }
    s
}

fn instructions(c: &RefreshContract, schema: Option<&Value>) -> String {
    let mut s = format!("{}\n\n", c.spec);
    match (c.mode.as_str(), schema) {
        ("analyze", _) => s.push_str(
            "Answer with a JSON object whose `claims` is a list of strings, one claim each, in the syntax above. \
             An empty list is a fine answer when you find nothing.",
        ),
        (_, Some(schema)) => s.push_str(&format!("Answer with one JSON object that matches this JSON Schema, and nothing else:\n{schema}")),
        (_, None) => s.push_str("Answer with the text alone."),
    }
    s
}

fn user_message(c: &RefreshContract) -> String {
    let mut s = String::new();
    for i in &c.inputs {
        let cut = if i.truncated { " (cut at the input limit)" } else { "" };
        s.push_str(&format!("## {}@{}{cut}\n\n{}\n\n", i.node, i.rev, String::from_utf8_lossy(&i.content)));
    }
    if c.mode == "analyze" && !c.known.trim().is_empty() {
        s.push_str(&format!("## What the store already holds about it\n\n{}\n", c.known.trim()));
    }
    s
}

/// The schema as Bedrock's structured output takes it: every object that
/// does not say otherwise gets `"additionalProperties": false`, which
/// Bedrock requires and rejects the whole turn without.
pub fn closed(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out: serde_json::Map<String, Value> = map.iter().map(|(k, v)| (k.clone(), closed(v))).collect();
            let is_object = match map.get("type") {
                Some(Value::String(t)) => t == "object",
                Some(Value::Array(ts)) => ts.iter().any(|t| t == "object"),
                _ => map.contains_key("properties"),
            };
            if is_object {
                out.entry("additionalProperties").or_insert(Value::Bool(false));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(closed).collect()),
        other => other.clone(),
    }
}

/// The `/v1/prompt` request body for a contract; `structured` sends the
/// answer's schema as `outputConfig`.
pub fn request_body(c: &RefreshContract, agent: &str, structured: bool) -> Result<Value, String> {
    let schema = answer_schema(c)?;
    let mut system: Vec<String> = Vec::new();
    system.extend(c.prompt.clone());
    if c.mode == "analyze" {
        system.push(vocabulary(c));
    }
    system.push(instructions(c, schema.as_ref()));
    let mut extensions = json!({ "additionalSystemMessages": system });
    if let Some(schema) = schema.filter(|_| structured) {
        let name: String = c.output.as_deref().unwrap_or("answer").chars().filter(char::is_ascii_alphanumeric).collect();
        extensions["outputConfig"] = json!({ "name": name, "description": c.spec, "schema": closed(&schema) });
    }
    Ok(json!({
        "customizations": { "agentId": agent, "extensions": extensions },
        "messages": [{ "role": "user", "content": [{ "text": user_message(c) }] }],
    }))
}

/// The text of the reply's last message.
pub fn reply_text(result: &Value) -> Result<String, String> {
    let messages = result.get("messages").and_then(Value::as_array).ok_or("the reply has no messages")?;
    let last = messages.last().ok_or("the reply has no messages")?;
    let content = last.get("content").and_then(Value::as_array).ok_or("the reply's last message has no content")?;
    let texts: Vec<&str> = content.iter().filter_map(|c| c.get("text").and_then(Value::as_str)).collect();
    if texts.is_empty() {
        return Err("the reply's last message has no text".into());
    }
    Ok(texts.join(""))
}

/// The JSON in a reply: the whole text, or the inside of a code fence, or
/// the outermost braces.
pub fn reply_json(text: &str) -> Result<Value, String> {
    let t = text.trim();
    let fenced = t.strip_prefix("```").map(|r| r.trim_start_matches(|c: char| c.is_ascii_alphanumeric())).and_then(|r| r.rsplit_once("```")).map(|(b, _)| b.trim());
    let braces = t.find('{').zip(t.rfind('}')).filter(|(a, b)| a < b).map(|(a, b)| &t[a..=b]);
    for candidate in [Some(t), fenced, braces].into_iter().flatten() {
        if let Ok(v) = serde_json::from_str(candidate) {
            return Ok(v);
        }
    }
    let head: String = t.chars().take(200).collect();
    Err(format!("the reply is not JSON: {head}"))
}

/// What a reply refreshes the node with: the revision content, and for
/// `analyze` the findings as claim text.
pub fn answer(c: &RefreshContract, result: &Value) -> Result<(Vec<u8>, String), String> {
    let text = reply_text(result)?;
    if c.mode == "analyze" {
        let (kept, _) = findings(&text)?;
        let text = kept.join("\n");
        return Ok((text.clone().into_bytes(), text));
    }
    if answer_schema(c)?.is_none() {
        return Ok((text.trim().as_bytes().to_vec(), String::new()));
    }
    let v = reply_json(&text)?;
    Ok((serde_json::to_vec(&v).unwrap(), String::new()))
}

/// The claims an `analyze` reply lists: those that parse as claim text, and
/// those that do not, which are dropped.
pub fn findings(text: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let v = reply_json(text)?;
    let claims = v.get("claims").and_then(Value::as_array).ok_or("the reply has no claims list")?;
    let lines = claims.iter().filter_map(Value::as_str).flat_map(str::lines).map(str::trim).filter(|l| !l.is_empty());
    Ok(lines.map(str::to_string).partition(|l| taggart_syntax::parse_claims(l).is_ok()))
}

/// Token counts from the reply, if it reports them.
pub fn usage(result: &Value) -> Option<(u64, u64)> {
    let u = result.get("usage")?;
    Some((u.get("inputTokens")?.as_u64()?, u.get("outputTokens")?.as_u64()?))
}

/// Posts the prompt and returns the reply.
pub fn post(endpoint: &Endpoint, body: &Value) -> Result<Value, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(endpoint.timeout)).http_status_as_error(false).build().into();
    let url = format!("{}/v1/prompt", endpoint.url);
    let mut response = agent
        .post(&url)
        .header("Authorization", &format!("Bearer {}", endpoint.token))
        .send_json(body)
        .map_err(|e| format!("POST {url}: {e}"))?;
    let status = response.status();
    let text = response.body_mut().read_to_string().map_err(|e| format!("POST {url}: reading the reply: {e}"))?;
    if !status.is_success() {
        let head: String = text.chars().take(300).collect();
        return Err(format!("POST {url}: {status}: {head}"));
    }
    serde_json::from_str(&text).map_err(|e| format!("POST {url}: the reply is not JSON: {e}"))
}

/// Refreshes one node: prompts, then returns the node's revision, and for
/// `analyze` its findings.
pub fn refresh(c: &RefreshContract, config: Option<&[u8]>, var: impl Fn(&str) -> Option<String>) -> Result<Output, String> {
    let config = Config::parse(config)?;
    let log = var(LOG_VAR);
    let endpoint = Endpoint::resolve(&config, var)?;
    let body = request_body(c, &endpoint.agent, config.structured_output.unwrap_or(true))?;
    let started = std::time::Instant::now();
    let result = post(&endpoint, &body);
    let answered = result.as_ref().map_err(Clone::clone).and_then(|r| answer(c, r).map_err(|e| format!("{} ({}): {e}", c.node, c.recipe)));
    if let Some(path) = log {
        let tokens = result.as_ref().ok().and_then(usage);
        let dropped = match (&result, c.mode.as_str()) {
            (Ok(r), "analyze") => reply_text(r).ok().and_then(|t| findings(&t).ok()).map(|(_, d)| d).unwrap_or_default(),
            _ => Vec::new(),
        };
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let line = json!({
            "at": at,
            "node": c.node,
            "recipe": c.recipe,
            "mode": c.mode,
            "ms": started.elapsed().as_millis() as u64,
            "inputTokens": tokens.map(|t| t.0),
            "outputTokens": tokens.map(|t| t.1),
            "findings": answered.as_ref().ok().map(|(_, claims)| claims.lines().count()),
            "dropped": dropped,
            "error": answered.as_ref().err(),
        });
        append(&path, &line.to_string());
    }
    let (content, claims) = answered?;
    Ok(Output { claims, revisions: vec![c.revision(&c.rev(), content)] })
}

fn append(path: &str, line: &str) {
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}
