//! `producer:confluence`: mirrors tracked Confluence pages into the store.
//!
//! A page is the node `page:confluence/<space key>/<page id>`. The store's
//! owner tracks it with `producer:confluence MUST TRACKS page:...`, and each
//! delivery of that write fetches the page through an MCP-Gateway relay to
//! Atlassian's MCP server (`getConfluencePage`, as Markdown). The producer
//! answers with:
//!
//! - a revision of the page node, `v<version>`: the title as a heading,
//!   then the body. The same version again is the same revision, which the
//!   store skips;
//! - empirical claims about it, each citing that revision as `@src`: its
//!   `title`, `url`, `page-version` and `updated`, the pages its body links
//!   to (each introduced as a `Page`), and its ancestors in the page tree:
//!   each page or folder above it, its title, and the `CHILD-OF` between
//!   each and the next. The ancestors come from one CQL search
//!   (`searchConfluenceUsingCql`, expanding `content.ancestors`) per batch
//!   of pages fetched; if it fails, a page's claims name only its parent
//!   page, untitled.
//!
//! `producer:confluence MUST SYNCS space:confluence/<space key>`, written
//! again whenever the pages should be checked, re-fetches every page it
//! tracks in that space. It keeps what it tracks in its state directory
//! (`$TAGGART_SOURCE_STATE`), from the deliveries of `TRACKS` and their
//! retractions.
//!
//! The relay URL is `$TAGGART_CONFLUENCE_RELAY`, else `HAS config:`'s
//! `relay`; the Atlassian site's cloud id is `$TAGGART_CONFLUENCE_CLOUD_ID`,
//! else `cloudId`; and `site` is the site's base URL, for the pages' `url`.
//! The relay takes a user's platform JWT, never a service token:
//! `$TAGGART_CONFLUENCE_TOKEN`, else the contents of the file
//! `$TAGGART_CONFLUENCE_TOKEN_FILE` names, read per request so a long-lived
//! daemon outlives one token.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use taggart_source_sdk::{Delivery, Output, Produced};

pub const RELAY_VAR: &str = "TAGGART_CONFLUENCE_RELAY";
pub const CLOUD_ID_VAR: &str = "TAGGART_CONFLUENCE_CLOUD_ID";
pub const TOKEN_VAR: &str = "TAGGART_CONFLUENCE_TOKEN";
pub const TOKEN_FILE_VAR: &str = "TAGGART_CONFLUENCE_TOKEN_FILE";
/// A file each fetch appends one JSON line to: the page, its version, how
/// long it took, and any error.
pub const LOG_VAR: &str = "TAGGART_CONFLUENCE_LOG";
pub const STATE_VAR: &str = "TAGGART_SOURCE_STATE";
pub const TIMEOUT: Duration = Duration::from_secs(60);

pub const TRACKS: &str = "TRACKS";
pub const SYNCS: &str = "SYNCS";
const PAGE_PREFIX: &str = "page:confluence/";
const FOLDER_PREFIX: &str = "folder:confluence/";
const SPACE_PREFIX: &str = "space:confluence/";
/// How many pages one ancestors search asks about.
const ANCESTOR_BATCH: usize = 25;

/// `HAS config:`, as JSON. Every field is optional.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub relay: Option<String>,
    pub cloud_id: Option<String>,
    pub site: Option<String>,
    pub timeout_secs: Option<u64>,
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

/// Where to fetch pages, and as whom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub relay: String,
    pub cloud_id: String,
    pub site: Option<String>,
    pub token: String,
    pub timeout: Duration,
}

impl Endpoint {
    /// From the environment through `var`, then the config: a host points a
    /// store's producer elsewhere without rewriting its declaration.
    pub fn resolve(config: &Config, var: impl Fn(&str) -> Option<String>) -> Result<Endpoint, String> {
        let pick = |given: &Option<String>, name: &str| var(name).filter(|v| !v.trim().is_empty()).or_else(|| given.clone()).filter(|v| !v.trim().is_empty());
        let relay = pick(&config.relay, RELAY_VAR).ok_or_else(|| format!("no relay URL: set {RELAY_VAR} or the producer's config relay"))?;
        let cloud_id = pick(&config.cloud_id, CLOUD_ID_VAR).ok_or_else(|| format!("no Atlassian cloud id: set {CLOUD_ID_VAR} or the producer's config cloudId"))?;
        let from_file = || std::fs::read_to_string(var(TOKEN_FILE_VAR)?).ok();
        let token = var(TOKEN_VAR)
            .or_else(from_file)
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| format!("no token: set {TOKEN_VAR}, or {TOKEN_FILE_VAR} to a file holding a user's platform JWT"))?;
        Ok(Endpoint {
            relay: relay.trim().to_string(),
            cloud_id: cloud_id.trim().to_string(),
            site: config.site.as_deref().map(|s| s.trim().trim_end_matches('/').to_string()).filter(|s| !s.is_empty()),
            token: token.trim().to_string(),
            timeout: config.timeout_secs.map(Duration::from_secs).unwrap_or(TIMEOUT),
        })
    }
}

/// A tracked page's node: its space key and page id.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PageRef {
    pub space: String,
    pub id: String,
}

impl PageRef {
    /// `page:confluence/<space>/<id>`, with a numeric id.
    pub fn parse(node: &str) -> Option<PageRef> {
        let (space, id) = node.strip_prefix(PAGE_PREFIX)?.split_once('/')?;
        (!space.is_empty() && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| PageRef { space: space.into(), id: id.into() })
    }

    pub fn node(&self) -> String {
        format!("{PAGE_PREFIX}{}/{}", self.space, self.id)
    }
}

/// `space:confluence/<space>`'s space key.
pub fn space_of(node: &str) -> Option<&str> {
    node.strip_prefix(SPACE_PREFIX).filter(|s| !s.is_empty() && !s.contains('/'))
}

/// A page as `getConfluencePage` gives it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub id: String,
    pub title: String,
    pub parent: Option<String>,
    pub version: u64,
    pub updated: Option<String>,
    pub body: String,
}

impl Page {
    /// From the tool's JSON answer.
    pub fn from_json(v: &Value) -> Result<Page, String> {
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let id = text("id").or_else(|| v.get("id").and_then(Value::as_u64).map(|n| n.to_string())).ok_or("the page has no id")?;
        let version = v.pointer("/version/number").and_then(Value::as_u64).ok_or_else(|| format!("page {id} has no version number"))?;
        let parent = (text("parentType").as_deref().unwrap_or("page") == "page").then(|| text("parentId")).flatten();
        let body = match v.get("body") {
            Some(Value::String(s)) => s.clone(),
            Some(b) => b.pointer("/storage/value").or_else(|| b.pointer("/markdown/value")).and_then(Value::as_str).unwrap_or_default().to_string(),
            None => String::new(),
        };
        Ok(Page {
            title: text("title").unwrap_or_else(|| format!("page {id}")),
            id,
            parent,
            version,
            updated: v.pointer("/version/createdAt").and_then(Value::as_str).map(str::to_string),
            body,
        })
    }
}

/// A page or folder above a page, in the same space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ancestor {
    pub id: String,
    pub folder: bool,
    pub title: String,
}

impl Ancestor {
    /// `page:confluence/<space>/<id>`, or `folder:confluence/<space>/<id>`.
    pub fn node(&self, space: &str) -> String {
        let prefix = if self.folder { FOLDER_PREFIX } else { PAGE_PREFIX };
        format!("{prefix}{space}/{}", self.id)
    }

    fn kind(&self) -> &'static str {
        if self.folder {
            "Folder"
        } else {
            "Page"
        }
    }
}

/// Each page's ancestors, root first, from a CQL search's answer that
/// expands `content.ancestors`. Ancestors that are neither pages nor
/// folders are left out, so the chain joins across them.
pub fn ancestors_of(answer: &Value) -> BTreeMap<String, Vec<Ancestor>> {
    let id = |v: &Value| v.get("id").and_then(|i| i.as_str().map(str::to_string).or_else(|| i.as_u64().map(|n| n.to_string())));
    let results = answer.get("results").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    results
        .iter()
        .map(|r| r.get("content").unwrap_or(r))
        .filter_map(|c| {
            let chain = (c.get("ancestors").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default().iter())
                .filter_map(|a| {
                    let folder = match a.get("type").and_then(Value::as_str) {
                        Some("page") => false,
                        Some("folder") => true,
                        _ => return None,
                    };
                    let id = id(a)?;
                    let title = a.get("title").and_then(Value::as_str).map_or_else(|| format!("{} {id}", if folder { "folder" } else { "page" }), str::to_string);
                    Some(Ancestor { id, folder, title })
                })
                .collect();
            Some((id(c)?, chain))
        })
        .collect()
}

/// The ancestors of the pages `ids`, one search per [`ANCESTOR_BATCH`].
/// A page the search does not find is not in the map.
pub fn fetch_ancestors(endpoint: &Endpoint, ids: &[String]) -> Result<BTreeMap<String, Vec<Ancestor>>, String> {
    let mut out = BTreeMap::new();
    for batch in ids.chunks(ANCESTOR_BATCH) {
        let cql = format!("id in ({})", batch.join(","));
        let args = json!({ "cloudId": endpoint.cloud_id, "cql": cql, "expand": "content.ancestors", "limit": batch.len() });
        out.extend(ancestors_of(&call_tool(endpoint, "searchConfluenceUsingCql", args)?));
    }
    Ok(out)
}

/// The pages a body links to, `(space, id)`, in order, each once: every
/// `/wiki/spaces/<space>/pages/<id>` in it.
pub fn links(body: &str) -> Vec<PageRef> {
    const MARK: &str = "/wiki/spaces/";
    let mut out: Vec<PageRef> = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find(MARK) {
        rest = &rest[at + MARK.len()..];
        let Some((space, after)) = rest.split_once('/') else { break };
        let Some(after) = after.strip_prefix("pages/") else { continue };
        let id: String = after.chars().take_while(char::is_ascii_digit).collect();
        let valid = !id.is_empty() && !space.is_empty() && space.chars().all(|c| c.is_ascii_alphanumeric() || c == '~' || c == '-' || c == '_');
        if valid {
            let r = PageRef { space: space.to_string(), id };
            if !out.contains(&r) {
                out.push(r);
            }
        }
    }
    out
}

/// `text` as a claim literal. Literals have no escapes: a title with a
/// double quote is written in backticks, and one with both loses its
/// double quotes to single ones.
pub fn literal(text: &str) -> String {
    let text = text.replace(['\n', '\r'], " ");
    if !text.contains('"') {
        format!("\"{text}\"")
    } else if !text.contains('`') {
        format!("`{text}`")
    } else {
        format!("\"{}\"", text.replace('"', "'"))
    }
}

/// What mirroring `page` as `at` reports: its revision and the claims.
/// `ancestors`, root first, are the page's place in the tree; without
/// them, its parent page stands in, untitled.
pub fn mirror(at: &PageRef, page: &Page, ancestors: Option<&[Ancestor]>, site: Option<&str>) -> Output {
    let node = at.node();
    let rev = format!("v{}", page.version);
    let src = format!("@src:{node}@{rev}");
    let mut claims = vec![
        format!("{node} LIKELY HAS title: {} {src}", literal(&page.title)),
        format!("{node} LIKELY HAS page-version: {} {src}", page.version),
    ];
    if let Some(site) = site {
        claims.push(format!("{node} LIKELY HAS url: {} {src}", literal(&format!("{site}/wiki/spaces/{}/pages/{}", at.space, at.id))));
    }
    if let Some(updated) = &page.updated {
        claims.push(format!("{node} LIKELY HAS updated: {} {src}", literal(updated)));
    }
    let above: Vec<(String, &str, Option<&str>)> = match ancestors {
        Some(chain) => chain.iter().rev().map(|a| (a.node(&at.space), a.kind(), Some(a.title.as_str()))).collect(),
        None => page.parent.iter().map(|p| (PageRef { space: at.space.clone(), id: p.clone() }.node(), "Page", None)).collect(),
    };
    let mut below = node.clone();
    for (up, kind, title) in above {
        claims.push(format!("{up} LIKELY IS {kind} {src}"));
        if let Some(title) = title {
            claims.push(format!("{up} LIKELY HAS title: {} {src}", literal(title)));
        }
        claims.push(format!("{below} LIKELY CHILD-OF {up} {src}"));
        below = up;
    }
    for target in links(&page.body).into_iter().filter(|t| t != at) {
        let target = target.node();
        claims.push(format!("{target} LIKELY IS Page {src}"));
        claims.push(format!("{node} LIKELY LINKS-TO {target} {src}"));
    }
    let content = format!("# {}\n\n{}\n", page.title, page.body.trim()).into_bytes();
    Output { claims: claims.join("\n") + "\n", revisions: vec![Produced { node, rev, parents: Vec::new(), content, inputs: Vec::new() }] }
}

/// The JSON-RPC answer in a relay reply: the body itself, or the `data:`
/// event of a Streamable HTTP event stream that answers.
pub fn rpc_reply(content_type: &str, body: &str) -> Result<Value, String> {
    if content_type.starts_with("text/event-stream") {
        for line in body.lines() {
            let Some(data) = line.strip_prefix("data:") else { continue };
            if let Ok(v) = serde_json::from_str::<Value>(data.trim()) {
                if v.get("result").is_some() || v.get("error").is_some() {
                    return Ok(v);
                }
            }
        }
        return Err("the relay's event stream held no answer".into());
    }
    serde_json::from_str(body).map_err(|e| format!("the relay's reply is not JSON: {e}"))
}

/// A tool's answer: the JSON its text content holds, or the text itself.
pub fn tool_result(reply: &Value) -> Result<Value, String> {
    if let Some(e) = reply.get("error") {
        return Err(format!("the relay answered with an error: {}", e.get("message").and_then(Value::as_str).unwrap_or("unknown")));
    }
    let result = reply.get("result").ok_or("the relay's answer has no result")?;
    let text: String = result
        .get("content")
        .and_then(Value::as_array)
        .map(|c| c.iter().filter_map(|c| c.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join(""))
        .unwrap_or_default();
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let head: String = text.chars().take(300).collect();
        return Err(format!("the tool failed: {head}"));
    }
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// Calls one of the connection's tools through the relay.
pub fn call_tool(endpoint: &Endpoint, name: &str, arguments: Value) -> Result<Value, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(endpoint.timeout)).http_status_as_error(false).build().into();
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": arguments } });
    let mut response = agent
        .post(&endpoint.relay)
        .header("Authorization", &format!("Bearer {}", endpoint.token))
        .header("Accept", "application/json, text/event-stream")
        .send_json(&body)
        .map_err(|e| format!("{name}: POST {}: {e}", endpoint.relay))?;
    let status = response.status();
    let content_type = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    let text = response.body_mut().read_to_string().map_err(|e| format!("{name}: reading the relay's reply: {e}"))?;
    match status.as_u16() {
        401 | 403 => {
            return Err(format!(
                "{name}: the relay refused the token ({status}): refresh the user JWT in {TOKEN_FILE_VAR}, for a member of the connection"
            ))
        }
        s if !(200..300).contains(&s) => {
            let head: String = text.chars().take(300).collect();
            return Err(format!("{name}: the relay answered {status}: {head}"));
        }
        _ => {}
    }
    tool_result(&rpc_reply(&content_type, &text)?).map_err(|e| format!("{name}: {e}"))
}

/// Fetches one page, as Markdown.
pub fn fetch_page(endpoint: &Endpoint, id: &str) -> Result<Page, String> {
    let answer = call_tool(endpoint, "getConfluencePage", json!({ "cloudId": endpoint.cloud_id, "pageId": id, "contentFormat": "markdown" }))?;
    Page::from_json(&answer)
}

/// The pages tracked so far, kept in the state directory.
#[derive(Clone, Debug, Default)]
pub struct Tracked {
    path: Option<PathBuf>,
    pub pages: BTreeSet<PageRef>,
}

impl Tracked {
    pub fn load(state: Option<&Path>) -> Tracked {
        let path = state.map(|d| d.join("tracked.json"));
        let pages = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
            .unwrap_or_default()
            .iter()
            .filter_map(|n| PageRef::parse(n))
            .collect();
        Tracked { path, pages }
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let nodes: Vec<String> = self.pages.iter().map(PageRef::node).collect();
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&nodes).unwrap()).map_err(|e| format!("saving {}: {e}", path.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("saving {}: {e}", path.display()))
    }
}

/// What one delivery asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Track(PageRef),
    Untrack(PageRef),
    Sync(String),
    Nothing,
}

/// Reads a delivered claim: a `TRACKS` of a page, or a `SYNCS` of a space,
/// by anyone but the producer itself.
pub fn ask(delivery: &Delivery) -> Ask {
    let Ok(parsed) = taggart_syntax::parse_claims(&delivery.claim) else { return Ask::Nothing };
    let Some(claim) = parsed.into_iter().next().map(|p| p.claim) else { return Ask::Nothing };
    if claim.subject_id() != delivery.producer || claim.negated {
        return Ask::Nothing;
    }
    let object = claim.object_id();
    match claim.relation.as_str() {
        TRACKS => match PageRef::parse(&object) {
            Some(p) if delivery.retract => Ask::Untrack(p),
            Some(p) => Ask::Track(p),
            None => Ask::Nothing,
        },
        SYNCS if !delivery.retract => space_of(&object).map_or(Ask::Nothing, |s| Ask::Sync(s.to_string())),
        _ => Ask::Nothing,
    }
}

fn join(into: &mut Output, more: Output) {
    into.claims.push_str(&more.claims);
    into.revisions.extend(more.revisions);
}

/// Handles one delivery.
pub fn deliver(delivery: &Delivery, config: Option<&[u8]>, var: impl Fn(&str) -> Option<String>) -> Result<Output, String> {
    let ask = ask(delivery);
    if ask == Ask::Nothing {
        return Ok(Output::default());
    }
    let state = var(STATE_VAR).map(PathBuf::from);
    let mut tracked = Tracked::load(state.as_deref());
    let pages: Vec<PageRef> = match &ask {
        Ask::Untrack(p) => {
            tracked.pages.remove(p);
            tracked.save()?;
            return Ok(Output::default());
        }
        Ask::Track(p) => {
            tracked.pages.insert(p.clone());
            tracked.save()?;
            vec![p.clone()]
        }
        Ask::Sync(space) if state.is_none() => return Err(format!("cannot sync {space}: no state directory ({STATE_VAR}) holds what is tracked")),
        Ask::Sync(space) => tracked.pages.iter().filter(|p| &p.space == space).cloned().collect(),
        Ask::Nothing => unreachable!(),
    };
    let config = Config::parse(config)?;
    let endpoint = Endpoint::resolve(&config, &var)?;
    let log = var(LOG_VAR);
    let log_line = |line: Value| {
        if let Some(path) = &log {
            let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let mut line = line;
            line["at"] = json!(at);
            append(path, &line.to_string());
        }
    };
    let total = pages.len();
    let mut fetched = Vec::new();
    for (i, page) in pages.iter().enumerate() {
        taggart_source_sdk::progress(format!("fetching {} ({}/{total})", page.node(), i + 1));
        let started = std::time::Instant::now();
        let got = fetch_page(&endpoint, &page.id);
        log_line(json!({
            "node": page.node(),
            "ms": started.elapsed().as_millis() as u64,
            "version": got.as_ref().ok().map(|p| p.version),
            "bytes": got.as_ref().ok().map(|p| p.body.len()),
            "error": got.as_ref().err(),
        }));
        fetched.push((page, got?));
    }
    let ids: Vec<String> = fetched.iter().map(|(p, _)| p.id.clone()).collect();
    let started = std::time::Instant::now();
    let ancestors = fetch_ancestors(&endpoint, &ids);
    log_line(json!({
        "ancestors": ids.len(),
        "ms": started.elapsed().as_millis() as u64,
        "found": ancestors.as_ref().ok().map(BTreeMap::len),
        "error": ancestors.as_ref().err(),
    }));
    if let Err(e) = &ancestors {
        taggart_source_sdk::progress(format!("no ancestors, so parents only: {e}"));
    }
    let ancestors = ancestors.ok();
    let mut out = Output::default();
    for (page, got) in &fetched {
        let chain = ancestors.as_ref().and_then(|a| a.get(&page.id)).map(Vec::as_slice);
        join(&mut out, mirror(page, got, chain, endpoint.site.as_deref()));
    }
    Ok(out)
}

fn append(path: &str, line: &str) {
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Page {
        Page {
            id: "820117562".into(),
            title: "Pick Order".into(),
            parent: Some("820117550".into()),
            version: 11,
            updated: Some("2024-10-15T18:52:21.219Z".into()),
            body: "- [Events](https://x.atlassian.net/wiki/spaces/NetSuite/pages/822378552/Picking+Session+Events)\n\
                   - [Self](/wiki/spaces/NetSuite/pages/820117562/Pick+Order)\n\
                   - [Again](/wiki/spaces/NetSuite/pages/822378552)\n\
                   - [Other space](/wiki/spaces/WMS/pages/42/x)\n\
                   - [Not a page](/wiki/spaces/NetSuite/overview)"
                .into(),
        }
    }

    #[test]
    fn a_page_answer_reads_as_a_page() {
        let v = json!({
            "id": "820117562", "title": "Pick Order", "parentId": "820117550", "parentType": "page",
            "version": { "number": 11, "createdAt": "2024-10-15T18:52:21.219Z" }, "body": "text"
        });
        let p = Page::from_json(&v).unwrap();
        assert_eq!((p.id.as_str(), p.version, p.parent.as_deref(), p.body.as_str()), ("820117562", 11, Some("820117550"), "text"));
        let folder = json!({ "id": "1", "parentId": "2", "parentType": "folder", "version": { "number": 1 } });
        assert_eq!(Page::from_json(&folder).unwrap().parent, None, "only a page parent is a page");
    }

    #[test]
    fn links_are_each_page_once() {
        let got: Vec<String> = links(&page().body).iter().map(PageRef::node).collect();
        assert_eq!(
            got,
            ["page:confluence/NetSuite/822378552", "page:confluence/NetSuite/820117562", "page:confluence/WMS/42"]
        );
    }

    #[test]
    fn a_mirror_is_a_revision_and_claims_citing_it() {
        let at = PageRef::parse("page:confluence/NetSuite/820117562").unwrap();
        let out = mirror(&at, &page(), None, Some("https://rfsmart-products.atlassian.net"));
        assert_eq!(out.revisions.len(), 1);
        assert_eq!(out.revisions[0].rev, "v11");
        assert!(String::from_utf8_lossy(&out.revisions[0].content).starts_with("# Pick Order\n\n"));
        let claims = taggart_syntax::parse_claims(&out.claims).expect("the claims parse");
        assert!(claims.iter().all(|c| c.claim.context("src") == Some("page:confluence/NetSuite/820117562@v11")));
        assert!(out.claims.contains("page:confluence/NetSuite/820117562 LIKELY CHILD-OF page:confluence/NetSuite/820117550"));
        assert!(out.claims.contains("LIKELY LINKS-TO page:confluence/WMS/42"));
        assert!(!out.claims.contains("820117562 LIKELY LINKS-TO page:confluence/NetSuite/820117562"), "no link to itself");
        assert!(out.claims.contains("HAS url: \"https://rfsmart-products.atlassian.net/wiki/spaces/NetSuite/pages/820117562\""));
    }

    #[test]
    fn a_search_answer_reads_as_ancestors() {
        let answer = json!({ "results": [
            { "content": { "id": "2821685258", "type": "page", "ancestors": [
                { "id": "820117562", "type": "page", "title": "Pick Order" },
                { "id": "9", "type": "whiteboard", "title": "Sketch" },
                { "id": "3183083522", "type": "folder", "title": "Pick Order Modules and Concepts" },
            ] } },
            { "content": { "id": "237699414", "type": "page", "ancestors": [] } },
        ] });
        let got = ancestors_of(&answer);
        let chain: Vec<(&str, bool)> = got["2821685258"].iter().map(|a| (a.id.as_str(), a.folder)).collect();
        assert_eq!(chain, [("820117562", false), ("3183083522", true)], "only pages and folders, root first");
        assert_eq!(got["237699414"], Vec::new(), "a page at the root has no ancestors");
    }

    #[test]
    fn ancestors_are_titled_and_chained() {
        let at = PageRef::parse("page:confluence/NetSuite/820117562").unwrap();
        let chain = [
            Ancestor { id: "536019003".into(), folder: false, title: "Tech Documentation".into() },
            Ancestor { id: "77".into(), folder: true, title: "Outbound".into() },
        ];
        let out = mirror(&at, &page(), Some(&chain), None);
        for claim in [
            "folder:confluence/NetSuite/77 LIKELY IS Folder",
            "folder:confluence/NetSuite/77 LIKELY HAS title: \"Outbound\"",
            "page:confluence/NetSuite/820117562 LIKELY CHILD-OF folder:confluence/NetSuite/77",
            "page:confluence/NetSuite/536019003 LIKELY HAS title: \"Tech Documentation\"",
            "folder:confluence/NetSuite/77 LIKELY CHILD-OF page:confluence/NetSuite/536019003",
        ] {
            assert!(out.claims.contains(claim), "{claim}");
        }
        assert!(!out.claims.contains("CHILD-OF page:confluence/NetSuite/820117550"), "the ancestors replace the parent id");
        assert!(taggart_syntax::parse_claims(&out.claims).is_ok());
    }

    #[test]
    fn literals_never_break_a_claim() {
        assert_eq!(literal("Pick Order"), "\"Pick Order\"");
        assert_eq!(literal("The \"Pick\" page"), "`The \"Pick\" page`");
        assert_eq!(literal("a \"b\" `c`"), "\"a 'b' `c`\"");
        for t in ["a \"b\"", "x `y` \"z\"", "line\nbreak"] {
            assert!(taggart_syntax::parse_claims(&format!("page:confluence/S/1 LIKELY HAS title: {}", literal(t))).is_ok(), "{t}");
        }
    }

    #[test]
    fn an_event_stream_answer_is_read() {
        let body = "event: message\ndata: {\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"{\\\"id\\\":\\\"7\\\"}\"}]},\"jsonrpc\":\"2.0\",\"id\":1}\n\n";
        let v = tool_result(&rpc_reply("text/event-stream", body).unwrap()).unwrap();
        assert_eq!(v["id"], "7");
        let failed = json!({ "result": { "isError": true, "content": [{ "type": "text", "text": "no such page" }] } });
        assert!(tool_result(&failed).unwrap_err().contains("no such page"));
    }

    fn delivery(claim: &str, retract: bool) -> Delivery {
        Delivery { producer: "producer:confluence".into(), seq: 1, id: "x".into(), claim: claim.into(), source: "user:owner".into(), retract }
    }

    #[test]
    fn deliveries_ask_for_tracking_and_syncs() {
        let page = PageRef { space: "NetSuite".into(), id: "5".into() };
        assert_eq!(ask(&delivery("producer:confluence MUST TRACKS page:confluence/NetSuite/5", false)), Ask::Track(page.clone()));
        assert_eq!(ask(&delivery("producer:confluence MUST TRACKS page:confluence/NetSuite/5", true)), Ask::Untrack(page));
        assert_eq!(ask(&delivery("producer:confluence MUST SYNCS space:confluence/NetSuite", false)), Ask::Sync("NetSuite".into()));
        assert_eq!(ask(&delivery("producer:other MUST TRACKS page:confluence/NetSuite/5", false)), Ask::Nothing);
        assert_eq!(ask(&delivery("producer:confluence MUST TRACKS page:confluence/NetSuite/abc", false)), Ask::Nothing);
    }

    #[test]
    fn untracking_needs_no_endpoint_and_is_remembered() {
        let dir = std::env::temp_dir().join(format!("taggart-confluence-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.to_string_lossy().to_string();
        let var = |k: &str| (k == STATE_VAR).then(|| state.clone());
        let mut t = Tracked::load(Some(&dir));
        t.pages.insert(PageRef { space: "NetSuite".into(), id: "5".into() });
        t.save().unwrap();
        let out = deliver(&delivery("producer:confluence MUST TRACKS page:confluence/NetSuite/5", true), None, var).unwrap();
        assert_eq!(out, Output::default());
        assert!(Tracked::load(Some(&dir)).pages.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
