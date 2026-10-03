//! The supervisor: declared sources, resolved and running.
//!
//! [`Sources::sync`] diffs what the store declares (each source's name,
//! specifier and config) against what it has resolved. A new or changed pin
//! is resolved and verified; a producer is attached to the engine as exactly
//! the artifact it pins; a pin that does not resolve or verify disables the
//! source and raises a `health:` warning. Extractors run only when asked
//! ([`Sources::extract`]), never per revision automatically.

use std::collections::BTreeMap;
use std::sync::Arc;

use taggart_engine::{Engine, RunReport, SourceDecl, SourceKind};
use taggart_ports::{Backend, BlobPort, FactPort, LogPort, ProjectionPort};

use crate::adapter::{self, RunnerProducer};
use crate::exec::{self, Limits, Revision, SourceRunner};
use crate::{Registry, Resolved, Resolver, WasiHost};

enum State {
    /// Verified. An extractor keeps its runner here; a producer's is attached
    /// to the engine.
    Ready { resolved: Resolved, runner: Option<Box<dyn SourceRunner>>, kind: &'static str },
    Disabled(String),
}

struct Slot {
    decl: SourceDecl,
    state: State,
}

/// A declared source, as [`Sources::status`] reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceStatus {
    pub name: String,
    pub kind: SourceKind,
    pub implementation: Option<String>,
    /// The verified fingerprint, when the source is ready.
    pub fingerprint: Option<String>,
    /// Why it is disabled, when it is.
    pub disabled: Option<String>,
    /// `process` or `wasi`, when ready.
    pub runs_as: Option<&'static str>,
    /// Whether a process is up (a component always is).
    pub running: bool,
}

pub struct Sources {
    pub resolver: Resolver,
    pub limits: Limits,
    wasi: Arc<WasiHost>,
    slots: BTreeMap<String, Slot>,
    /// The facts and projection generations the last sync read.
    synced: Option<(u64, u64)>,
    /// The last sync disabled a prompt, whose file may since have appeared.
    prompts_pending: bool,
}

impl Sources {
    pub fn new(resolver: Resolver, wasi: Arc<WasiHost>) -> Sources {
        Sources { resolver, limits: Limits::default(), wasi, slots: BTreeMap::new(), synced: None, prompts_pending: false }
    }

    /// Brings running sources in line with what the store declares. Does
    /// nothing if the store has not changed since the last sync.
    pub fn sync<B: Backend>(&mut self, engine: &mut Engine<B>) {
        let at = (engine.stores().facts.generation(), engine.stores().projection.generation());
        if self.synced == Some(at) && !self.prompts_pending {
            return;
        }
        self.synced = Some(at);
        let declared = engine.sources();
        let resolver = match engine.registry() {
            Some(base) => Resolver { fetcher: crate::Fetcher { registry: Registry::new(base), ..self.resolver.fetcher.clone() }, ..self.resolver.clone() },
            None => self.resolver.clone(),
        };
        let gone: Vec<String> = self.slots.keys().filter(|n| !declared.iter().any(|d| &d.name == *n)).cloned().collect();
        for name in gone {
            self.stop(engine, &name);
        }
        for decl in declared {
            if self.slots.get(&decl.name).is_some_and(|s| s.decl == decl) {
                continue;
            }
            self.stop(engine, &decl.name);
            let state = self.start(engine, &resolver, &decl);
            self.slots.insert(decl.name.clone(), Slot { decl, state });
        }
        self.sync_prompts(engine);
    }

    /// Puts each declared prompt's text in the store, read from its
    /// `file://PATH@sha256:HEX` pin and verified. A prompt that is missing or
    /// does not match its pin stays out, with a `health:` warning, and the
    /// recipes that name it offer no contract.
    fn sync_prompts<B: Backend>(&mut self, engine: &mut Engine<B>) {
        self.prompts_pending = false;
        for (prompt, spec) in engine.prompts() {
            let Some((path, hex)) = spec.strip_prefix("file://").and_then(|s| s.rsplit_once("@sha256:")) else {
                engine.raise_health(&format!("prompt {prompt} is disabled: `{spec}` is not file://PATH@sha256:HEX"));
                self.prompts_pending = true;
                continue;
            };
            let hex = hex.to_ascii_lowercase();
            if engine.stores().blobs.has(&hex) {
                continue;
            }
            let file = self.resolver.fetcher.store_root.join(path);
            match std::fs::read(&file) {
                Ok(bytes) => {
                    let got = taggart_model::sha256_hex(&bytes);
                    if got == hex {
                        engine.put_prompt(&bytes);
                    } else {
                        engine.raise_health(&format!("prompt {prompt} is disabled: {path} is sha256:{got}, not the pinned sha256:{hex}"));
                        self.prompts_pending = true;
                    }
                }
                Err(e) => {
                    engine.raise_health(&format!("prompt {prompt} is disabled: {}: {e}", file.display()));
                    self.prompts_pending = true;
                }
            }
        }
    }

    fn stop<B: Backend>(&mut self, engine: &mut Engine<B>, name: &str) {
        if let Some(slot) = self.slots.remove(name) {
            if slot.decl.kind == SourceKind::Producer {
                engine.detach_producer(name);
            }
        }
    }

    fn start<B: Backend>(&self, engine: &mut Engine<B>, resolver: &Resolver, decl: &SourceDecl) -> State {
        let name = &decl.name;
        let disable = |engine: &mut Engine<B>, why: String| {
            engine.raise_health(&format!("{name} is disabled: {why}"));
            State::Disabled(why)
        };
        let Some(spec) = decl.implementation.as_deref() else {
            return State::Disabled("it pins no implementation".into());
        };
        let resolved = match resolver.resolve(spec) {
            Ok(r) => r,
            Err(e) => return disable(engine, e.to_string()),
        };
        let config = decl.config.as_deref().map(|c| config_bytes(engine, c));
        let runner = match exec::start(&resolved, name, decl.kind, config.clone(), &self.wasi, self.limits) {
            Ok(r) => r,
            Err(e) => return disable(engine, e),
        };
        let kind = runner.kind();
        match decl.kind {
            SourceKind::Extractor => State::Ready { resolved, runner: Some(runner), kind },
            SourceKind::Producer => {
                let (again, wasi, limits, pool) = (resolved.clone(), self.wasi.clone(), self.limits, name.clone());
                let start = move || exec::start(&again, &pool, SourceKind::Producer, config.clone(), &wasi, limits);
                let producer = RunnerProducer::new(name, runner).pooled(self.limits.producer_concurrency, Box::new(start));
                match engine.attach_producer(name, resolved.fingerprint(), Box::new(producer)) {
                    Ok(()) => State::Ready { resolved, runner: None, kind },
                    Err(why) => State::Disabled(why),
                }
            }
        }
    }

    /// Runs an extractor over a revision of `node` (its head when `rev` is
    /// `None`), records any revisions it wrote, then commits what it reports
    /// as the artifact it pins.
    pub fn extract<B: Backend>(&mut self, engine: &mut Engine<B>, extractor: &str, node: &str, rev: Option<&str>) -> Result<RunReport, String> {
        let slot = self.slots.get_mut(extractor).ok_or_else(|| format!("{extractor} is not a declared source"))?;
        let (resolved, runner) = match &mut slot.state {
            State::Ready { resolved, runner: Some(runner), .. } => (resolved, runner),
            State::Ready { .. } => return Err(format!("{extractor} is a producer, not an extractor")),
            State::Disabled(why) => return Err(format!("{extractor} is disabled: {why}")),
        };
        let log = &engine.stores().log;
        let info = match rev {
            Some(r) => log.revision(node, r),
            None => log.head_revision(node),
        }
        .ok_or_else(|| format!("{node} has no revision{}", rev.map(|r| format!(" {r}")).unwrap_or_default()))?;
        let r = info.revision;
        let content = engine.stores().blobs.get(&r.content_hash).ok_or_else(|| format!("{node}@{} has no content", r.rev))?;
        let input = Revision { node: node.to_string(), rev: r.rev.clone(), parents: r.parents.clone(), content };
        let out = match runner.extract(&input) {
            Ok(o) => o,
            Err(e) => {
                let why = format!("{extractor} failed on {node}@{}: {e}", r.rev);
                engine.raise_health(&why);
                return Err(why);
            }
        };
        let fingerprint = resolved.fingerprint().to_string();
        let out = adapter::output(extractor, out)?;
        for p in &out.revisions {
            if let Err(e) = engine.record_output(extractor, &fingerprint, p) {
                engine.raise_health(&format!("{extractor} wrote {}@{}, which could not be recorded: {e}", p.node, p.rev));
            }
        }
        Ok(engine.run_extractor(extractor, &fingerprint, node, &r.rev, out.claims))
    }

    /// Runs every ready extractor over the head of `node`.
    pub fn extract_all<B: Backend>(&mut self, engine: &mut Engine<B>, node: &str) -> Vec<(String, Result<RunReport, String>)> {
        let names: Vec<String> = self
            .slots
            .iter()
            .filter(|(_, s)| matches!(s.state, State::Ready { runner: Some(_), .. }))
            .map(|(n, _)| n.clone())
            .collect();
        names.into_iter().map(|n| (n.clone(), self.extract(engine, &n, node, None))).collect()
    }

    /// The verified fingerprint a ready source runs.
    pub fn fingerprint(&self, name: &str) -> Option<String> {
        match &self.slots.get(name)?.state {
            State::Ready { resolved, .. } => Some(resolved.fingerprint().to_string()),
            State::Disabled(_) => None,
        }
    }

    pub fn status(&self) -> Vec<SourceStatus> {
        self.slots
            .values()
            .map(|s| {
                let (fingerprint, disabled, runs_as, running) = match &s.state {
                    State::Ready { resolved, runner, kind } => {
                        (Some(resolved.fingerprint().to_string()), None, Some(*kind), runner.as_ref().is_none_or(|r| r.running()))
                    }
                    State::Disabled(why) => (None, Some(why.clone()), None, false),
                };
                SourceStatus {
                    name: s.decl.name.clone(),
                    kind: s.decl.kind,
                    implementation: s.decl.implementation.clone(),
                    fingerprint,
                    disabled,
                    runs_as,
                    running,
                }
            })
            .collect()
    }
}

/// `HAS config:` as bytes: a `blob:sha256:X` the store holds is its blob;
/// anything else is passed as written.
fn config_bytes<B: Backend>(engine: &Engine<B>, config: &str) -> Vec<u8> {
    config
        .strip_prefix("blob:sha256:")
        .and_then(|hex| engine.stores().blobs.get(&hex.to_ascii_lowercase()))
        .unwrap_or_else(|| config.as_bytes().to_vec())
}
