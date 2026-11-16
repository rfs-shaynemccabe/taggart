//! The source contract (`wit/source/source.wit`), for extractors and
//! producers written in Rust.
//!
//! A source implements [`Extractor`] or [`Producer`]. The same code runs two
//! ways, as the artifact's `taggart.json` says:
//!
//! - **process**: a binary whose `main` calls [`serve_stdio`], speaking the
//!   `taggart-source/3` protocol as JSON lines on stdin and stdout, bytes as
//!   base64 strings; a long call says it is still working with [`progress`];
//! - **wasi**: a `wasm32-wasip2` component built with this crate's
//!   `extractor` or `producer` feature, exporting its world with
//!   [`export_source!`].
//!
//! ```ignore
//! struct ClaimText;
//! impl taggart_source_sdk::Extractor for ClaimText {
//!     fn extract(input: Revision, _: Option<&[u8]>) -> Result<Output, String> {
//!         Ok(Output::claims(String::from_utf8_lossy(&input.content)))
//!     }
//! }
//! taggart_source_sdk::export_source!(extractor: ClaimText);
//! ```
//!
//! A long extraction reports in batches ([`Extractor::extract_batched`]):
//! each is committed with a checkpoint, and an extraction that stops (it was
//! paused too long, or the daemon restarted) continues from the last one
//! ([`Input::resume`]). A host that takes one answer (`taggart-source/2`)
//! gets the batches together with it. A WASI component that reports in
//! batches exports the `batched-extractor-package` world, with
//! `export_source!(batched_extractor: T)`.

extern crate self as taggart_source_sdk;

use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};

/// The process protocol's name, which `init` carries.
pub const PROTOCOL: &str = "taggart-source/3";
/// The protocol before batches. A host offers [`PROTOCOL`] in `init`'s
/// `upgrade`, so a source that speaks only this one still runs.
pub const PROTOCOL_V2: &str = "taggart-source/2";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevPoint {
    pub node: String,
    pub rev: String,
}

/// One revision of an artifact node, with its content.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub node: String,
    pub rev: String,
    pub parents: Vec<String>,
    #[serde(with = "base64_bytes")]
    pub content: Vec<u8>,
    /// The revisions this one was produced from, given to an extractor that
    /// declares `HAS context: inputs` (a segment's whole tree); empty
    /// otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<Revision>,
}

/// One committed write, as a producer receives it. `claim` is canonical text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub producer: String,
    pub seq: u64,
    pub id: String,
    pub claim: String,
    pub source: String,
    pub retract: bool,
}

/// A revision a source wrote, with the revisions it read (D7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Produced {
    pub node: String,
    pub rev: String,
    pub parents: Vec<String>,
    #[serde(with = "base64_bytes")]
    pub content: Vec<u8>,
    pub inputs: Vec<RevPoint>,
}

/// What one call reports: claim text in the store's dialect, and any
/// revisions the source wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub claims: String,
    #[serde(default)]
    pub revisions: Vec<Produced>,
}

impl Output {
    pub fn claims(text: impl Into<String>) -> Output {
        Output { claims: text.into(), revisions: Vec::new() }
    }
}

/// One basis input: its revision, with content cut at the recipe's input limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshInput {
    pub node: String,
    pub rev: String,
    #[serde(with = "base64_bytes")]
    pub content: Vec<u8>,
    #[serde(default)]
    pub truncated: bool,
}

/// A relation an `analyze` producer may write, as its grants allow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VocabularyEntry {
    pub relation: String,
    pub gloss: Option<String>,
    pub domain: Vec<String>,
    pub range: Vec<String>,
    pub modalities: Vec<String>,
}

/// A derived node that became stale or missing, and what refreshing it
/// takes. A refresh is a revision of `node` whose inputs are the basis
/// inputs. The engine writes `P REFRESHES node @basis:<basis> @rev:<rev>`
/// for it, since claim text cannot name a rule-minted node like `Summary[m]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshContract {
    pub producer: String,
    pub node: String,
    /// The node's head revision, the parent of a refresh.
    pub head: Option<String>,
    pub recipe: String,
    /// `integrate`, `derive` or `analyze`.
    pub mode: String,
    pub spec: String,
    /// The output type, and its `HAS schema:` (JSON Schema text).
    pub output: Option<String>,
    pub schema: Option<String>,
    /// The text of the recipe's `HAS prompt:`, verified against its pin.
    pub prompt: Option<String>,
    pub basis: String,
    pub inputs: Vec<RefreshInput>,
    pub input_cap: Option<u32>,
    /// For `analyze`: the relations the producer may write.
    #[serde(default)]
    pub vocabulary: Vec<VocabularyEntry>,
    /// What the store already holds about the inputs, as claim text.
    #[serde(default)]
    pub known: String,
}

impl RefreshContract {
    /// The rev a refresh at this basis is recorded as: `g` and the basis's
    /// first 12 hex digits.
    pub fn rev(&self) -> String {
        format!("g{}", &self.basis[..self.basis.len().min(12)])
    }

    /// `P REFRESHES node @basis:B @rev:R`, as claim text.
    pub fn refreshes(&self, rev: &str) -> String {
        format!("{} LIKELY REFRESHES {} @basis:{} @rev:{rev}", self.producer, self.node, self.basis)
    }

    /// The refresh revision of the node with `content`, reading the basis.
    pub fn revision(&self, rev: &str, content: Vec<u8>) -> Produced {
        Produced {
            node: self.node.clone(),
            rev: rev.to_string(),
            parents: self.head.iter().cloned().collect(),
            content,
            inputs: self.inputs.iter().map(|i| RevPoint { node: i.node.clone(), rev: i.rev.clone() }).collect(),
        }
    }
}

/// One batch of an extraction under way, and where to continue after it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub claims: String,
    #[serde(default)]
    pub revisions: Vec<Produced>,
    pub checkpoint: String,
}

/// The line a process writes for a batch while `extract` runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchLine {
    pub batch: Batch,
}

/// `extract`'s params under `taggart-source/3`: the revision, and the
/// checkpoint to continue from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractParams {
    #[serde(flatten)]
    pub revision: Revision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
}

/// What an extractor reads: a revision, and where to continue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub revision: Revision,
    resume: Option<String>,
}

impl Input {
    pub fn new(revision: Revision, resume: Option<String>) -> Input {
        Input { revision, resume }
    }

    /// The checkpoint of the last batch the store committed, when this
    /// extraction continues one that stopped: skip what came before it.
    pub fn resume(&self) -> Option<&str> {
        self.resume.as_deref()
    }

    /// The revisions the input was produced from (`HAS context: inputs`).
    pub fn context(&self) -> &[Revision] {
        &self.revision.context
    }
}

type SendBatch<'a> = Box<dyn FnMut(Batch) -> Result<(), String> + 'a>;

/// Where an extraction's batches go: to the host as they come, or kept for
/// a host that takes one answer.
pub struct Emitter<'a> {
    send: Option<SendBatch<'a>>,
    kept: Output,
}

impl<'a> Emitter<'a> {
    /// Keeps its batches, to go with the last.
    pub fn buffered() -> Emitter<'a> {
        Emitter { send: None, kept: Output::default() }
    }

    /// Hands each batch to `send`.
    pub fn sending(send: impl FnMut(Batch) -> Result<(), String> + 'a) -> Emitter<'a> {
        Emitter { send: Some(Box::new(send)), kept: Output::default() }
    }

    /// Reports `output` as one batch; an extraction that continues after it
    /// starts from `checkpoint`. An error means the host wants the
    /// extraction to stop: return it.
    pub fn batch(&mut self, output: Output, checkpoint: impl Into<String>) -> Result<(), String> {
        match &mut self.send {
            Some(send) => send(Batch { claims: output.claims, revisions: output.revisions, checkpoint: checkpoint.into() }),
            None => {
                join(&mut self.kept, output);
                Ok(())
            }
        }
    }

    /// The batches it kept, then `last`.
    /// Sends a whole extraction's `output` in batches of `size` claims,
    /// the revisions with the first, skipping what `resume` (a checkpoint
    /// this sent) says the store has; what it returns is the last batch.
    /// The extraction must give the same output each time it runs.
    pub fn in_batches(&mut self, output: Output, size: usize, resume: Option<&str>) -> Result<Output, String> {
        let skip = resume.and_then(|r| r.strip_prefix("claims:")).and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        let blocks = claim_blocks(&output.claims);
        let mut revisions = if skip == 0 { output.revisions } else { Vec::new() };
        let mut sent = skip.min(blocks.len());
        while blocks.len() - sent > size.max(1) {
            let end = sent + size.max(1);
            let claims = blocks[sent..end].concat();
            self.batch(Output { claims, revisions: std::mem::take(&mut revisions) }, format!("claims:{end}"))?;
            sent = end;
        }
        Ok(Output { claims: blocks[sent..].concat(), revisions })
    }

    pub fn finish(mut self, last: Output) -> Output {
        join(&mut self.kept, last);
        self.kept
    }
}

/// Claim text split into its claims: each a line that starts a claim,
/// with the indented lines under it.
fn claim_blocks(text: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if !line.starts_with([' ', '\t']) && !line.trim().is_empty() {
            starts.push(at);
        }
        at += line.len();
    }
    let mut out: Vec<&str> = Vec::new();
    for (i, &s) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(text.len());
        out.push(&text[s..end]);
    }
    if let (Some(first), Some(&s)) = (out.first_mut(), starts.first()) {
        *first = &text[..s + first.len()];
    }
    out
}

fn join(into: &mut Output, more: Output) {
    if !more.claims.is_empty() {
        if !into.claims.is_empty() && !into.claims.ends_with('\n') {
            into.claims.push('\n');
        }
        into.claims.push_str(&more.claims);
    }
    into.revisions.extend(more.revisions);
}

/// Reads revisions of the node types it is registered for. Implement
/// [`Extractor::extract`], or, to report in batches,
/// [`Extractor::extract_batched`].
pub trait Extractor {
    fn extract(input: Revision, config: Option<&[u8]>) -> Result<Output, String> {
        let mut emit = Emitter::buffered();
        let last = Self::extract_batched(Input::new(input, None), config, &mut emit)?;
        Ok(emit.finish(last))
    }

    /// Extracts in batches through `emit`, continuing after
    /// `input.resume()` when it is set; what it returns is the last batch.
    fn extract_batched(input: Input, config: Option<&[u8]>, emit: &mut Emitter<'_>) -> Result<Output, String> {
        let _ = emit;
        Self::extract(input.revision, config)
    }
}

/// Handles deliveries on the `react` hook, and `became stale` events.
pub trait Producer {
    fn deliver(delivery: Delivery, config: Option<&[u8]>) -> Result<Output, String>;

    /// Refreshes a stale node. The default refreshes nothing.
    fn stale(contract: RefreshContract, config: Option<&[u8]>) -> Result<Output, String> {
        let _ = (contract, config);
        Ok(Output::default())
    }
}

/// One request line: `{"id", "method", "params"}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

/// One response line: `{"id", "result"}` or `{"id", "error"}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `init`'s params: sent once, before any other request. Its answer is
/// `{"protocol"}`: the one the rest of the session speaks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Init {
    pub protocol: String,
    /// The source's name in the store: `extractor:text`.
    pub name: String,
    #[serde(default, with = "base64_bytes::option")]
    pub config: Option<Vec<u8>>,
    /// A later protocol the host also speaks, for a source that does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade: Option<String>,
}

/// Bytes as one base64 string, not an array of numbers.
mod base64_bytes {
    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&B64.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        B64.decode(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }

    pub mod option {
        use super::B64;
        use base64::Engine as _;
        use serde::{Deserialize, Deserializer, Serializer};

        pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
            match bytes {
                Some(b) => s.serialize_some(&B64.encode(b)),
                None => s.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
            Option::<String>::deserialize(d)?.map(|s| B64.decode(s).map_err(serde::de::Error::custom)).transpose()
        }
    }
}

/// The line a process writes while a call runs, to say it is still working:
/// each restarts the call's timeout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    pub progress: String,
}

/// Says the call in hand is still working, with what it is doing. It
/// writes to stdout, so it means something only under [`serve_stdio`], from
/// any thread; a WASI component has no use for it.
pub fn progress(text: impl Into<String>) {
    if cfg!(target_arch = "wasm32") {
        return;
    }
    let _ = write_line(&mut std::io::stdout().lock(), &Progress { progress: text.into() });
}

/// `value` as one JSON line, in one write, so lines from threads never mix.
fn write_line(output: &mut impl Write, value: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    line.push(b'\n');
    output.write_all(&line)?;
    output.flush()
}

type ExtractFn = fn(Input, Option<&[u8]>, &mut Emitter<'_>) -> Result<Output, String>;
type DeliverFn = fn(Delivery, Option<&[u8]>) -> Result<Output, String>;
type StaleFn = fn(RefreshContract, Option<&[u8]>) -> Result<Output, String>;

/// What a process serves: an extractor, a producer, or both.
#[derive(Clone, Copy, Default)]
pub struct Handlers {
    extract: Option<ExtractFn>,
    deliver: Option<DeliverFn>,
    stale: Option<StaleFn>,
}

impl Handlers {
    pub fn extractor<E: Extractor>() -> Handlers {
        Handlers::default().with_extractor::<E>()
    }

    pub fn producer<P: Producer>() -> Handlers {
        Handlers::default().with_producer::<P>()
    }

    pub fn with_extractor<E: Extractor>(mut self) -> Handlers {
        self.extract = Some(E::extract_batched);
        self
    }

    pub fn with_producer<P: Producer>(mut self) -> Handlers {
        self.deliver = Some(P::deliver);
        self.stale = Some(P::stale);
        self
    }
}

/// Serves requests from stdin until it closes, one response line per request.
pub fn serve_stdio(handlers: Handlers) -> std::io::Result<()> {
    let stdin = std::io::stdin();
    serve(handlers, stdin.lock(), &mut std::io::stdout())
}

/// [`serve_stdio`] over any line reader and writer.
pub fn serve(handlers: Handlers, input: impl BufRead, output: &mut impl Write) -> std::io::Result<()> {
    let mut session = Session { config: None, protocol: None };
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Request>(&line) {
            Err(e) => Response { id: 0, result: None, error: Some(format!("not a request: {e}")) },
            Ok(req) => {
                let result = handle(&handlers, &req, &mut session, output);
                match result {
                    Ok(v) => Response { id: req.id, result: Some(v), error: None },
                    Err(e) => Response { id: req.id, result: None, error: Some(e) },
                }
            }
        };
        write_line(output, &response)?;
    }
    Ok(())
}

/// What `init` set up.
struct Session {
    config: Option<Vec<u8>>,
    /// The protocol agreed, once `init` has come.
    protocol: Option<&'static str>,
}

fn handle(h: &Handlers, req: &Request, session: &mut Session, output: &mut impl Write) -> Result<serde_json::Value, String> {
    let params = |req: &Request| req.params.clone();
    let encode = |o: Output| serde_json::to_value(o).map_err(|e| e.to_string());
    let config = session.config.clone();
    let config = config.as_deref();
    match req.method.as_str() {
        "init" => {
            let init: Init = serde_json::from_value(params(req)).map_err(|e| format!("bad init: {e}"))?;
            let protocol = match (init.protocol.as_str(), init.upgrade.as_deref()) {
                (PROTOCOL, _) | (PROTOCOL_V2, Some(PROTOCOL)) => PROTOCOL,
                (PROTOCOL_V2, _) => PROTOCOL_V2,
                (other, _) => return Err(format!("this source speaks {PROTOCOL} and {PROTOCOL_V2}, not {other}")),
            };
            session.config = init.config;
            session.protocol = Some(protocol);
            Ok(serde_json::json!({ "protocol": protocol }))
        }
        _ if session.protocol.is_none() => Err("`init` must come first".into()),
        "extract" => {
            let f = h.extract.ok_or("this source is not an extractor")?;
            let p: ExtractParams = serde_json::from_value(params(req)).map_err(|e| format!("bad revision: {e}"))?;
            let input = Input::new(p.revision, p.resume);
            if session.protocol == Some(PROTOCOL_V2) {
                let mut emit = Emitter::buffered();
                let last = f(input, config, &mut emit)?;
                return encode(emit.finish(last));
            }
            let mut emit = Emitter::sending(|batch| write_line(output, &BatchLine { batch }).map_err(|e| format!("the host stopped reading: {e}")));
            let last = f(input, config, &mut emit)?;
            encode(last)
        }
        "deliver" => {
            let f = h.deliver.ok_or("this source is not a producer")?;
            let d: Delivery = serde_json::from_value(params(req)).map_err(|e| format!("bad delivery: {e}"))?;
            encode(f(d, config)?)
        }
        "stale" => {
            let f = h.stale.ok_or("this source is not a producer")?;
            let c: RefreshContract = serde_json::from_value(params(req)).map_err(|e| format!("bad refresh contract: {e}"))?;
            encode(f(c, config)?)
        }
        other => Err(format!("unknown method `{other}`")),
    }
}

#[cfg(all(target_arch = "wasm32", any(feature = "extractor", feature = "batched-extractor", feature = "producer")))]
#[doc(hidden)]
pub use wit_bindgen;

#[cfg(all(target_arch = "wasm32", feature = "extractor"))]
#[doc(hidden)]
pub mod extractor_bindings {
    wit_bindgen::generate!({
        path: "../../wit/source",
        world: "extractor-package",
        pub_export_macro: true,
        export_macro_name: "__export_extractor_package",
        default_bindings_module: "taggart_source_sdk::extractor_bindings",
        runtime_path: "taggart_source_sdk::wit_bindgen::rt",
    });

    use exports::taggart::source::extractor as w;

    pub fn revision(r: w::Revision) -> crate::Revision {
        crate::Revision { node: r.node, rev: r.rev, parents: r.parents, content: r.content, context: Vec::new() }
    }

    pub fn output(o: crate::Output) -> w::Output {
        let produced = |p: crate::Produced| w::Produced {
            node: p.node,
            rev: p.rev,
            parents: p.parents,
            content: p.content,
            inputs: p.inputs.into_iter().map(|i| w::RevPoint { node: i.node, rev: i.rev }).collect(),
        };
        w::Output { claims: o.claims, revisions: o.revisions.into_iter().map(produced).collect() }
    }
}

#[cfg(all(target_arch = "wasm32", feature = "batched-extractor"))]
#[doc(hidden)]
pub mod batched_bindings {
    wit_bindgen::generate!({
        path: "../../wit/source",
        world: "batched-extractor-package",
        pub_export_macro: true,
        export_macro_name: "__export_batched_extractor_package",
        default_bindings_module: "taggart_source_sdk::batched_bindings",
        runtime_path: "taggart_source_sdk::wit_bindgen::rt",
    });

    use exports::taggart::source::batched_extractor as w;
    use taggart::source::emitter as e;

    pub fn revision(r: w::Revision) -> crate::Revision {
        crate::Revision { node: r.node, rev: r.rev, parents: r.parents, content: r.content, context: Vec::new() }
    }

    pub fn output(o: crate::Output) -> e::Output {
        let produced = |p: crate::Produced| e::Produced {
            node: p.node,
            rev: p.rev,
            parents: p.parents,
            content: p.content,
            inputs: p.inputs.into_iter().map(|i| e::RevPoint { node: i.node, rev: i.rev }).collect(),
        };
        e::Output { claims: o.claims, revisions: o.revisions.into_iter().map(produced).collect() }
    }

    /// Sends each batch to the host through `emit-batch`.
    pub fn emitter<'a>() -> crate::Emitter<'a> {
        crate::Emitter::sending(|b: crate::Batch| {
            e::emit_batch(&output(crate::Output { claims: b.claims, revisions: b.revisions }), &b.checkpoint)
        })
    }
}

#[cfg(all(target_arch = "wasm32", feature = "producer"))]
#[doc(hidden)]
pub mod producer_bindings {
    wit_bindgen::generate!({
        path: "../../wit/source",
        world: "producer-package",
        pub_export_macro: true,
        export_macro_name: "__export_producer_package",
        default_bindings_module: "taggart_source_sdk::producer_bindings",
        runtime_path: "taggart_source_sdk::wit_bindgen::rt",
    });

    use exports::taggart::source::producer as w;

    pub fn delivery(d: w::Delivery) -> crate::Delivery {
        crate::Delivery { producer: d.producer, seq: d.seq, id: d.id, claim: d.claim, source: d.source, retract: d.retract }
    }

    pub fn contract(c: w::RefreshContract) -> crate::RefreshContract {
        crate::RefreshContract {
            producer: c.producer,
            node: c.node,
            head: c.head,
            recipe: c.recipe,
            mode: c.mode,
            spec: c.spec,
            output: c.output,
            schema: c.schema,
            prompt: c.prompt,
            basis: c.basis,
            inputs: c
                .inputs
                .into_iter()
                .map(|i| crate::RefreshInput { node: i.node, rev: i.rev, content: i.content, truncated: i.truncated })
                .collect(),
            input_cap: c.input_cap,
            vocabulary: c
                .vocabulary
                .into_iter()
                .map(|v| crate::VocabularyEntry {
                    relation: v.relation,
                    gloss: v.gloss,
                    domain: v.domain,
                    range: v.range,
                    modalities: v.modalities,
                })
                .collect(),
            known: c.known,
        }
    }

    pub fn output(o: crate::Output) -> w::Output {
        let produced = |p: crate::Produced| w::Produced {
            node: p.node,
            rev: p.rev,
            parents: p.parents,
            content: p.content,
            inputs: p.inputs.into_iter().map(|i| w::RevPoint { node: i.node, rev: i.rev }).collect(),
        };
        w::Output { claims: o.claims, revisions: o.revisions.into_iter().map(produced).collect() }
    }
}

/// Exports a source as a WASI component: `export_source!(extractor: T)`,
/// `export_source!(batched_extractor: T)` or `export_source!(producer: T)`,
/// with the matching crate feature enabled.
/// Outside `wasm32` it expands to nothing, so the same crate also builds the
/// process binary.
#[macro_export]
macro_rules! export_source {
    (extractor: $t:ty) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            use $crate::extractor_bindings as __b;
            use __b::exports::taggart::source::extractor as __w;

            struct __SourceExports;

            impl __w::Guest for __SourceExports {
                fn extract(input: __w::Revision, config: Option<Vec<u8>>) -> Result<__w::Output, String> {
                    <$t as $crate::Extractor>::extract(__b::revision(input), config.as_deref()).map(__b::output)
                }
            }

            __b::__export_extractor_package!(__SourceExports);
        };
    };
    (batched_extractor: $t:ty) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            use $crate::batched_bindings as __b;
            use __b::exports::taggart::source::batched_extractor as __w;

            struct __SourceExports;

            impl __w::Guest for __SourceExports {
                fn extract(input: __w::Revision, config: Option<Vec<u8>>, resume: Option<String>) -> Result<__w::Output, String> {
                    let mut emit = __b::emitter();
                    let input = $crate::Input::new(__b::revision(input), resume);
                    <$t as $crate::Extractor>::extract_batched(input, config.as_deref(), &mut emit).map(__b::output)
                }
            }

            __b::__export_batched_extractor_package!(__SourceExports);
        };
    };
    (producer: $t:ty) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            use $crate::producer_bindings as __b;
            use __b::exports::taggart::source::producer as __w;

            struct __SourceExports;

            impl __w::Guest for __SourceExports {
                fn deliver(d: __w::Delivery, config: Option<Vec<u8>>) -> Result<__w::Output, String> {
                    <$t as $crate::Producer>::deliver(__b::delivery(d), config.as_deref()).map(__b::output)
                }

                fn stale(c: __w::RefreshContract, config: Option<Vec<u8>>) -> Result<__w::Output, String> {
                    <$t as $crate::Producer>::stale(__b::contract(c), config.as_deref()).map(__b::output)
                }
            }

            __b::__export_producer_package!(__SourceExports);
        };
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Upper;

    impl Extractor for Upper {
        fn extract(input: Revision, config: Option<&[u8]>) -> Result<Output, String> {
            let prefix = config.map(|c| String::from_utf8_lossy(c).into_owned()).unwrap_or_default();
            Ok(Output::claims(format!("{prefix}{}", String::from_utf8_lossy(&input.content).to_uppercase())))
        }
    }

    fn exchange(lines: &[serde_json::Value]) -> Vec<Response> {
        let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let mut out = Vec::new();
        serve(Handlers::extractor::<Upper>(), input.as_bytes(), &mut out).unwrap();
        String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn a_process_answers_each_request_in_order() {
        let rev = serde_json::json!({ "node": "n", "rev": "r1", "parents": [], "content": "YSBpcyBi" });
        let out = exchange(&[
            serde_json::json!({ "id": 1, "method": "extract", "params": rev }),
            serde_json::json!({ "id": 2, "method": "init", "params": { "protocol": PROTOCOL, "name": "x", "config": "PiA=" } }),
            serde_json::json!({ "id": 3, "method": "extract", "params": rev }),
            serde_json::json!({ "id": 4, "method": "deliver", "params": {} }),
        ]);
        assert_eq!(out[0].error.as_deref(), Some("`init` must come first"));
        assert!(out[1].result.is_some());
        let got: Output = serde_json::from_value(out[2].result.clone().unwrap()).unwrap();
        assert_eq!(got.claims, "> A IS B");
        assert_eq!(out[3].error.as_deref(), Some("this source is not a producer"));
        assert_eq!(out.iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn bytes_go_as_base64() {
        let rev = Revision { node: "n".into(), rev: "r1".into(), parents: vec![], content: vec![0, 255, b'a'], context: vec![] };
        let v = serde_json::to_value(&rev).unwrap();
        assert_eq!(v["content"], "AP9h");
        assert_eq!(serde_json::from_value::<Revision>(v).unwrap(), rev);
        let init: Init = serde_json::from_value(serde_json::json!({ "protocol": PROTOCOL, "name": "x" })).unwrap();
        assert_eq!(init.config, None, "a source may be given no config");
        assert!(serde_json::from_value::<Revision>(serde_json::json!({ "node": "n", "rev": "r1", "parents": [], "content": [97] })).is_err());
    }

    #[test]
    fn context_goes_only_when_given() {
        let tree = Revision { node: "repo:x".into(), rev: "abc".into(), content: b"t".to_vec(), ..Revision::default() };
        let mut rev = Revision { node: "link:x".into(), rev: "l1".into(), content: b"{}".to_vec(), ..Revision::default() };
        assert!(serde_json::to_value(&rev).unwrap().get("context").is_none(), "an older source sees what it always saw");
        rev.context.push(tree.clone());
        let params = ExtractParams { revision: rev.clone(), resume: None };
        let v = serde_json::to_value(&params).unwrap();
        assert_eq!(v["context"][0]["node"], "repo:x");
        let back: ExtractParams = serde_json::from_value(v).unwrap();
        assert_eq!(Input::new(back.revision, None).context(), [tree]);
    }

    /// One batch per line of the content, each checkpointed by the lines
    /// sent so far; continues after the checkpoint it is given.
    struct Lines;

    impl Extractor for Lines {
        fn extract_batched(input: Input, _: Option<&[u8]>, emit: &mut Emitter<'_>) -> Result<Output, String> {
            let text = String::from_utf8_lossy(&input.revision.content).into_owned();
            let skip: usize = input.resume().map_or(0, |r| r.parse().unwrap());
            for (i, line) in text.lines().enumerate().skip(skip) {
                emit.batch(Output::claims(line), (i + 1).to_string())?;
            }
            Ok(Output::default())
        }
    }

    fn session(handlers: Handlers, lines: &[serde_json::Value]) -> Vec<serde_json::Value> {
        let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let mut out = Vec::new();
        serve(handlers, input.as_bytes(), &mut out).unwrap();
        String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn a_whole_output_goes_in_batches_and_resumes_after_them() {
        let text = "a:x IS T\nb:x IS T\n  @k:v\nc:x IS T\nd:x IS T\ne:x IS T\n";
        let rev = Produced { node: "f:1".into(), rev: "r1".into(), parents: vec![], content: vec![], inputs: vec![] };
        let output = Output { claims: text.into(), revisions: vec![rev.clone()] };
        let mut sent = Vec::new();
        let last = Emitter::sending(|b: Batch| {
            sent.push(b);
            Ok(())
        })
        .in_batches(output.clone(), 2, None)
        .unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].claims, "a:x IS T\nb:x IS T\n  @k:v\n", "a claim keeps its indented lines");
        assert_eq!(sent[0].revisions, vec![rev], "the revisions go with the first batch");
        assert!(sent[1].revisions.is_empty());
        assert_eq!((sent[0].checkpoint.as_str(), sent[1].checkpoint.as_str()), ("claims:2", "claims:4"));
        assert_eq!(last, Output::claims("e:x IS T\n"));

        let mut again = Vec::new();
        let last = Emitter::sending(|b: Batch| {
            again.push(b);
            Ok(())
        })
        .in_batches(output.clone(), 2, Some("claims:2"))
        .unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].claims, "c:x IS T\nd:x IS T\n");
        assert!(again[0].revisions.is_empty(), "the store has the revisions");
        assert_eq!(last, Output::claims("e:x IS T\n"));
        let mut buffered = Emitter::buffered();
        let last = buffered.in_batches(output.clone(), 2, None).unwrap();
        assert_eq!(buffered.finish(last), output, "buffered, the batches join up again");
    }

    #[test]
    fn a_batched_extraction_sends_batches_and_continues_from_a_checkpoint() {
        let rev = serde_json::json!({ "node": "n", "rev": "r1", "parents": [], "content": "YQpiCmM=" });
        let init = |upgrade: Option<&str>| serde_json::json!({ "id": 1, "method": "init", "params": { "protocol": PROTOCOL_V2, "name": "x", "upgrade": upgrade } });
        let mut resumed = rev.clone();
        resumed["resume"] = "1".into();
        let out = session(Handlers::extractor::<Lines>(), &[init(Some(PROTOCOL)), serde_json::json!({ "id": 2, "method": "extract", "params": resumed })]);
        assert_eq!(out[0]["result"]["protocol"], PROTOCOL, "the host offered taggart-source/3");
        let batches: Vec<(String, String)> = out[1..3]
            .iter()
            .map(|l| serde_json::from_value::<BatchLine>(l.clone()).unwrap().batch)
            .map(|b| (b.claims, b.checkpoint))
            .collect();
        assert_eq!(batches, [("b".to_string(), "2".to_string()), ("c".into(), "3".into())], "after the checkpoint");
        assert_eq!(out[3]["id"], 2);

        let out = session(Handlers::extractor::<Lines>(), &[init(None), serde_json::json!({ "id": 2, "method": "extract", "params": rev })]);
        assert_eq!(out[0]["result"]["protocol"], PROTOCOL_V2);
        let got: Output = serde_json::from_value(out[1]["result"].clone()).unwrap();
        assert_eq!(got.claims, "a\nb\nc", "a taggart-source/2 host gets the batches in one answer");
        assert_eq!(Lines::extract(Revision { node: "n".into(), rev: "r".into(), parents: vec![], content: b"a\nb".to_vec(), context: vec![] }, None).unwrap().claims, "a\nb");
    }

    #[test]
    fn a_process_refuses_another_protocol() {
        let out = exchange(&[serde_json::json!({ "id": 1, "method": "init", "params": { "protocol": "x/9", "name": "x", "config": null } })]);
        assert!(out[0].error.as_deref().unwrap().contains("x/9"));
    }
}
