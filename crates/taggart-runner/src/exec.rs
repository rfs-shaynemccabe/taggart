//! Running a resolved source: the two kinds behind one trait.

use std::sync::Arc;
use std::time::Duration;

pub use taggart_engine::SourceKind;
use std::sync::atomic::AtomicBool;

pub use taggart_source_sdk::{
    Batch, Delivery as WireDelivery, Output, Produced, RefreshContract as WireContract, RevPoint, Revision,
};

use crate::manifest::Entry;
use crate::process::ProcessRunner;
use crate::wasi::{WasiHost, WasiRunner};
use crate::Resolved;

/// Where a batched extraction's batches go, and how to stop it.
pub struct Batches {
    /// Takes each batch as it comes; an error stops the extraction.
    pub sink: Box<dyn FnMut(Batch) -> Result<(), String> + Send>,
    /// Set to stop the extraction; a process is killed.
    pub stop: Arc<AtomicBool>,
}

/// A running source: exactly one verified artifact.
pub trait SourceRunner: Send {
    fn extract(&mut self, input: &Revision) -> Result<Output, String>;
    /// Extracts in batches (`taggart-source/3`), continuing after `resume`,
    /// the checkpoint of the last batch committed; returns the last batch.
    /// A source that does not report in batches answers all at once.
    fn extract_batched(&mut self, input: &Revision, resume: Option<&str>, batches: Batches) -> Result<Output, String> {
        let _ = (resume, batches);
        self.extract(input)
    }
    fn deliver(&mut self, delivery: &WireDelivery) -> Result<Output, String>;
    fn stale(&mut self, contract: &WireContract) -> Result<Output, String>;
    /// Whether a process is up (always true for a component, which is
    /// instantiated per call).
    fn running(&self) -> bool;
    /// `process` or `wasi`.
    fn kind(&self) -> &'static str;
}

/// Per-call limits.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// How long a process may take to answer: an extractor reads a whole
    /// tree, which for an embedding model is seconds per hundred files.
    pub timeout: Duration,
    /// How long a producer's process may take to answer: a refresh can be
    /// a model call.
    pub producer_timeout: Duration,
    /// A component's fuel per call.
    pub fuel: u64,
    /// A component's linear memory, in bytes.
    pub memory: usize,
    /// How many refreshes a producer runs at once, each in a process of its
    /// own: a rate limit belongs to whoever runs the producer, not the store.
    pub producer_concurrency: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            timeout: Duration::from_secs(120),
            producer_timeout: Duration::from_secs(300),
            fuel: 10_000_000_000,
            memory: 256 << 20,
            producer_concurrency: 4,
        }
    }
}

/// Starts a runner for a resolved artifact's entry, as the source `name`.
pub fn start(
    resolved: &Resolved,
    name: &str,
    kind: SourceKind,
    config: Option<Vec<u8>>,
    wasi: &Arc<WasiHost>,
    limits: Limits,
) -> Result<Box<dyn SourceRunner>, String> {
    match &resolved.entry {
        Entry::Process { command } => {
            let timeout = if kind == SourceKind::Producer { limits.producer_timeout } else { limits.timeout };
            Ok(Box::new(ProcessRunner::new(&resolved.dir, command.clone(), name, config, timeout)?.with_state(&resolved.state)))
        }
        Entry::Wasi { component } => {
            let path = resolved.dir.join(component);
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(Box::new(WasiRunner::new(wasi.clone(), &bytes, resolved.fingerprint(), kind, config, limits)?))
        }
        Entry::Law { .. } => Err(format!("{name} pins a law package, not a source: its `{}` entry is a law", resolved.entry_name)),
    }
}
