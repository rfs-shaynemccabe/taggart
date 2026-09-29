//! The source contract (`wit/source/source.wit`), for extractors and
//! producers written in Rust.
//!
//! A source implements [`Extractor`] or [`Producer`]. The same code runs two
//! ways, as the artifact's `taggart.json` says:
//!
//! - **process**: a binary whose `main` calls [`serve_stdio`], speaking the
//!   `taggart-source/1` protocol as JSON lines on stdin and stdout;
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

extern crate self as taggart_source_sdk;

use std::io::{BufRead, Write};

use serde::{Deserialize, Serialize};

/// The process protocol's name, which `init` carries.
pub const PROTOCOL: &str = "taggart-source/1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevPoint {
    pub node: String,
    pub rev: String,
}

/// One revision of an artifact node, with its content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub node: String,
    pub rev: String,
    pub parents: Vec<String>,
    pub content: Vec<u8>,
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

/// Reads revisions of the node types it is registered for.
pub trait Extractor {
    fn extract(input: Revision, config: Option<&[u8]>) -> Result<Output, String>;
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

/// `init`'s params: sent once, before any other request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Init {
    pub protocol: String,
    /// The source's name in the store: `extractor:text`.
    pub name: String,
    pub config: Option<Vec<u8>>,
}

type ExtractFn = fn(Revision, Option<&[u8]>) -> Result<Output, String>;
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
        self.extract = Some(E::extract);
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
    let mut stdout = std::io::stdout().lock();
    serve(handlers, stdin.lock(), &mut stdout)
}

/// [`serve_stdio`] over any line reader and writer.
pub fn serve(handlers: Handlers, input: impl BufRead, output: &mut impl Write) -> std::io::Result<()> {
    let mut config: Option<Vec<u8>> = None;
    let mut ready = false;
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Request>(&line) {
            Err(e) => Response { id: 0, result: None, error: Some(format!("not a request: {e}")) },
            Ok(req) => {
                let result = handle(&handlers, &req, &mut config, &mut ready);
                match result {
                    Ok(v) => Response { id: req.id, result: Some(v), error: None },
                    Err(e) => Response { id: req.id, result: None, error: Some(e) },
                }
            }
        };
        serde_json::to_writer(&mut *output, &response)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    Ok(())
}

fn handle(h: &Handlers, req: &Request, config: &mut Option<Vec<u8>>, ready: &mut bool) -> Result<serde_json::Value, String> {
    let params = |req: &Request| req.params.clone();
    let encode = |o: Output| serde_json::to_value(o).map_err(|e| e.to_string());
    match req.method.as_str() {
        "init" => {
            let init: Init = serde_json::from_value(params(req)).map_err(|e| format!("bad init: {e}"))?;
            if init.protocol != PROTOCOL {
                return Err(format!("this source speaks {PROTOCOL}, not {}", init.protocol));
            }
            *config = init.config;
            *ready = true;
            Ok(serde_json::json!({ "protocol": PROTOCOL }))
        }
        _ if !*ready => Err("`init` must come first".into()),
        "extract" => {
            let f = h.extract.ok_or("this source is not an extractor")?;
            let input: Revision = serde_json::from_value(params(req)).map_err(|e| format!("bad revision: {e}"))?;
            encode(f(input, config.as_deref())?)
        }
        "deliver" => {
            let f = h.deliver.ok_or("this source is not a producer")?;
            let d: Delivery = serde_json::from_value(params(req)).map_err(|e| format!("bad delivery: {e}"))?;
            encode(f(d, config.as_deref())?)
        }
        "stale" => {
            let f = h.stale.ok_or("this source is not a producer")?;
            let c: RefreshContract = serde_json::from_value(params(req)).map_err(|e| format!("bad refresh contract: {e}"))?;
            encode(f(c, config.as_deref())?)
        }
        other => Err(format!("unknown method `{other}`")),
    }
}

#[cfg(all(target_arch = "wasm32", any(feature = "extractor", feature = "producer")))]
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
        crate::Revision { node: r.node, rev: r.rev, parents: r.parents, content: r.content }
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

/// Exports a source as a WASI component: `export_source!(extractor: T)` or
/// `export_source!(producer: T)`, with the matching crate feature enabled.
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
        let rev = serde_json::json!({ "node": "n", "rev": "r1", "parents": [], "content": b"a is b".to_vec() });
        let out = exchange(&[
            serde_json::json!({ "id": 1, "method": "extract", "params": rev }),
            serde_json::json!({ "id": 2, "method": "init", "params": { "protocol": PROTOCOL, "name": "x", "config": b"> ".to_vec() } }),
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
    fn a_process_refuses_another_protocol() {
        let out = exchange(&[serde_json::json!({ "id": 1, "method": "init", "params": { "protocol": "x/9", "name": "x", "config": null } })]);
        assert!(out[0].error.as_deref().unwrap().contains("x/9"));
    }
}
