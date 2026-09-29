//! The WASI kind: a `wasm32-wasip2` component exporting the extractor or
//! producer world of `wit/source`, run under wasmtime.
//!
//! Each call gets a fresh instance with a WASI context that has no
//! preopened directories, no network, no environment and no arguments;
//! stderr is inherited. Fuel and a memory cap bound each call. Compiled code
//! is cached by fingerprint.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::exec::{Limits, Output, Produced, RevPoint, Revision, SourceKind, SourceRunner, WireContract, WireDelivery};

mod bindings {
    pub mod extractor {
        wasmtime::component::bindgen!({ path: "../../wit/source", world: "extractor-package" });
    }
    pub mod producer {
        wasmtime::component::bindgen!({ path: "../../wit/source", world: "producer-package" });
    }
}

use bindings::extractor::exports::taggart::source::extractor as ext;
use bindings::producer::exports::taggart::source::producer as prod;

pub struct State {
    ctx: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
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
        let state = State { ctx, table: ResourceTable::new(), limits: StoreLimitsBuilder::new().memory_size(limits.memory).build() };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_fuel(limits.fuel).expect("fuel is enabled");
        store
    }
}

enum Pre {
    Extractor(bindings::extractor::ExtractorPackagePre<State>),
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
            SourceKind::Extractor => Pre::Extractor(bindings::extractor::ExtractorPackagePre::new(instance).map_err(not)?),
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

impl SourceRunner for WasiRunner {
    fn extract(&mut self, input: &Revision) -> Result<Output, String> {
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
