//! The WASI kind: a `wasm32-wasip2` component exporting the extractor or
//! producer world of `wit/source`, run under wasmtime.
//!
//! Each call gets a fresh instance with a WASI context that has no
//! preopened directories, no network, no environment and no arguments;
//! stderr is inherited. Fuel and a memory cap bound each call. Compiled code
//! is cached by fingerprint. An extractor that exports the
//! `batched-extractor-package` world reports batches through the
//! `emit-batch` import as it goes; a call stops when its sink refuses one.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::exec::{Batch, Batches, Limits, Output, Produced, RevPoint, Revision, SourceKind, SourceRunner, WireContract, WireDelivery};

mod bindings {
    pub mod extractor {
        wasmtime::component::bindgen!({ path: "../../wit/source", world: "extractor-package" });
    }
    pub mod producer {
        wasmtime::component::bindgen!({ path: "../../wit/source", world: "producer-package" });
    }
    pub mod batched {
        wasmtime::component::bindgen!({ path: "../../wit/source", world: "batched-extractor-package" });
    }
}

use bindings::batched::exports::taggart::source::batched_extractor as bat;
use bindings::batched::taggart::source::emitter as emit;

use bindings::extractor::exports::taggart::source::extractor as ext;
use bindings::producer::exports::taggart::source::producer as prod;

macro_rules! output {
    ($m:ident, $o:expr) => {{
        let o: $m::Output = $o;
        Output {
            claims: o.claims,
            revisions: o
                .revisions
                .into_iter()
                .map(|p| Produced {
                    node: p.node,
                    rev: p.rev,
                    parents: p.parents,
                    content: p.content,
                    inputs: p.inputs.into_iter().map(|i| RevPoint { node: i.node, rev: i.rev }).collect(),
                })
                .collect(),
        }
    }};
}

type Sink = Box<dyn FnMut(Batch) -> Result<(), String> + Send>;

pub struct State {
    ctx: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    /// Where a batched call's batches go.
    sink: Option<Sink>,
}

impl emit::Host for State {
    fn emit_batch(&mut self, batch: emit::Output, checkpoint: String) -> Result<(), String> {
        let Some(sink) = self.sink.as_mut() else { return Err("this call takes no batches".into()) };
        let out = output!(emit, batch);
        sink(Batch { claims: out.claims, revisions: out.revisions, checkpoint })
    }
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView { ctx: &mut self.ctx, table: &mut self.table }
    }
}

/// One wasmtime engine and WASI linker for every source component.
pub struct WasiHost {
    engine: Engine,
    linker: Linker<State>,
    compiled: Mutex<HashMap<String, Component>>,
}

impl WasiHost {
    pub fn new() -> Result<WasiHost, String> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.consume_fuel(true);
        let engine = Engine::new(&config).map_err(|e| format!("{e:#}"))?;
        let mut linker = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(|e| format!("{e:#}"))?;
        emit::add_to_linker::<State, wasmtime::component::HasSelf<State>>(&mut linker, |s| s).map_err(|e| format!("{e:#}"))?;
        Ok(WasiHost { engine, linker, compiled: Mutex::default() })
    }

    fn compile(&self, bytes: &[u8], fingerprint: &str) -> Result<Component, String> {
        if let Some(c) = self.compiled.lock().unwrap().get(fingerprint) {
            return Ok(c.clone());
        }
        let c = Component::new(&self.engine, bytes).map_err(|e| format!("not a component: {e:#}"))?;
        self.compiled.lock().unwrap().insert(fingerprint.to_string(), c.clone());
        Ok(c)
    }

    fn store(&self, limits: &Limits) -> Store<State> {
        let ctx = WasiCtxBuilder::new().inherit_stderr().allow_tcp(false).allow_udp(false).allow_ip_name_lookup(false).build();
        let state = State { ctx, table: ResourceTable::new(), limits: StoreLimitsBuilder::new().memory_size(limits.memory).build(), sink: None };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_fuel(limits.fuel).expect("fuel is enabled");
        store
    }
}

enum Pre {
    Extractor(bindings::extractor::ExtractorPackagePre<State>),
    Batched(bindings::batched::BatchedExtractorPackagePre<State>),
    Producer(bindings::producer::ProducerPackagePre<State>),
}

pub struct WasiRunner {
    host: Arc<WasiHost>,
    pre: Pre,
    config: Option<Vec<u8>>,
    limits: Limits,
}

impl WasiRunner {
    pub fn new(
        host: Arc<WasiHost>,
        bytes: &[u8],
        fingerprint: &str,
        kind: SourceKind,
        config: Option<Vec<u8>>,
        limits: Limits,
    ) -> Result<WasiRunner, String> {
        let component = host.compile(bytes, fingerprint)?;
        let instance = host.linker.instantiate_pre(&component).map_err(|e| format!("the component cannot be linked: {e:#}"))?;
        let not = |e: wasmtime::Error| format!("the component is not a {} package: {e:#}", kind.name());
        let pre = match kind {
            SourceKind::Extractor => match bindings::batched::BatchedExtractorPackagePre::new(instance.clone()) {
                Ok(batched) => Pre::Batched(batched),
                Err(_) => Pre::Extractor(bindings::extractor::ExtractorPackagePre::new(instance).map_err(not)?),
            },
            SourceKind::Producer => Pre::Producer(bindings::producer::ProducerPackagePre::new(instance).map_err(not)?),
        };
        Ok(WasiRunner { host, pre, config, limits })
    }
}

fn trapped(e: wasmtime::Error) -> String {
    match e.downcast_ref::<wasmtime::Trap>() {
        Some(wasmtime::Trap::OutOfFuel) => "the component ran out of fuel".into(),
        _ => format!("the component trapped: {e:#}"),
    }
}

impl SourceRunner for WasiRunner {
    fn extract(&mut self, input: &Revision) -> Result<Output, String> {
        if let Pre::Batched(_) = &self.pre {
            let kept: Arc<Mutex<Vec<Batch>>> = Arc::default();
            let into = kept.clone();
            let sink: Sink = Box::new(move |b| {
                into.lock().unwrap().push(b);
                Ok(())
            });
            let last = self.extract_batched(input, None, Batches { sink, stop: Arc::default() })?;
            let kept = std::mem::take(&mut *kept.lock().unwrap());
            let mut out = Output::default();
            for b in kept.into_iter().map(|b| Output { claims: b.claims, revisions: b.revisions }).chain([last]) {
                if !b.claims.is_empty() {
                    if !out.claims.is_empty() && !out.claims.ends_with('\n') {
                        out.claims.push('\n');
                    }
                    out.claims.push_str(&b.claims);
                }
                out.revisions.extend(b.revisions);
            }
            return Ok(out);
        }
        let Pre::Extractor(pre) = &self.pre else { return Err("this component is a producer, not an extractor".into()) };
        let mut store = self.host.store(&self.limits);
        let pkg = pre.instantiate(&mut store).map_err(trapped)?;
        let rev = ext::Revision {
            node: input.node.clone(),
            rev: input.rev.clone(),
            parents: input.parents.clone(),
            content: input.content.clone(),
        };
        let out = pkg.taggart_source_extractor().call_extract(&mut store, &rev, self.config.as_deref()).map_err(trapped)?;
        out.map(|o| output!(ext, o))
    }

    fn extract_batched(&mut self, input: &Revision, resume: Option<&str>, batches: Batches) -> Result<Output, String> {
        let Pre::Batched(pre) = &self.pre else {
            return self.extract(input);
        };
        let mut store = self.host.store(&self.limits);
        let Batches { mut sink, stop } = batches;
        store.data_mut().sink = Some(Box::new(move |b| {
            if stop.load(Ordering::Relaxed) {
                return Err("the extraction was stopped".into());
            }
            sink(b)
        }));
        let pkg = pre.instantiate(&mut store).map_err(trapped)?;
        let rev = bat::Revision {
            node: input.node.clone(),
            rev: input.rev.clone(),
            parents: input.parents.clone(),
            content: input.content.clone(),
        };
        let resume = resume.map(str::to_string);
        let out = pkg.taggart_source_batched_extractor().call_extract(&mut store, &rev, self.config.as_deref(), resume.as_deref()).map_err(trapped)?;
        out.map(|o| output!(emit, o))
    }

    fn deliver(&mut self, d: &WireDelivery) -> Result<Output, String> {
        let Pre::Producer(pre) = &self.pre else { return Err("this component is an extractor, not a producer".into()) };
        let mut store = self.host.store(&self.limits);
        let pkg = pre.instantiate(&mut store).map_err(trapped)?;
        let delivery = prod::Delivery {
            producer: d.producer.clone(),
            seq: d.seq,
            id: d.id.clone(),
            claim: d.claim.clone(),
            source: d.source.clone(),
            retract: d.retract,
        };
        let out = pkg.taggart_source_producer().call_deliver(&mut store, &delivery, self.config.as_deref()).map_err(trapped)?;
        out.map(|o| output!(prod, o))
    }

    fn stale(&mut self, c: &WireContract) -> Result<Output, String> {
        let Pre::Producer(pre) = &self.pre else { return Err("this component is an extractor, not a producer".into()) };
        let mut store = self.host.store(&self.limits);
        let pkg = pre.instantiate(&mut store).map_err(trapped)?;
        let contract = prod::RefreshContract {
            producer: c.producer.clone(),
            node: c.node.clone(),
            head: c.head.clone(),
            recipe: c.recipe.clone(),
            mode: c.mode.clone(),
            spec: c.spec.clone(),
            output: c.output.clone(),
            schema: c.schema.clone(),
            prompt: c.prompt.clone(),
            basis: c.basis.clone(),
            inputs: c
                .inputs
                .iter()
                .map(|i| prod::RefreshInput { node: i.node.clone(), rev: i.rev.clone(), content: i.content.clone(), truncated: i.truncated })
                .collect(),
            input_cap: c.input_cap,
            vocabulary: c
                .vocabulary
                .iter()
                .map(|v| prod::VocabularyEntry {
                    relation: v.relation.clone(),
                    gloss: v.gloss.clone(),
                    domain: v.domain.clone(),
                    range: v.range.clone(),
                    modalities: v.modalities.clone(),
                })
                .collect(),
            known: c.known.clone(),
        };
        let out = pkg.taggart_source_producer().call_stale(&mut store, &contract, self.config.as_deref()).map_err(trapped)?;
        out.map(|o| output!(prod, o))
    }

    fn running(&self) -> bool {
        true
    }

    fn kind(&self) -> &'static str {
        "wasi"
    }
}
