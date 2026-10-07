//! The process kind: a long-lived child speaking `taggart-source/3` as JSON
//! lines on stdin and stdout, or `taggart-source/2` if that is all it speaks.
//!
//! The process starts on the first call, in the artifact's directory, and
//! inherits the environment: a producer owns its credentials (ARCHITECTURE 5.5).
//! It is not sandboxed: it must keep out of the taggart workspace (ARCHITECTURE
//! D12), but nothing confines it yet. Each call has a timeout, which each
//! `{"progress"}` line the process writes starts again; after it the process
//! is killed. A process that dies mid-call is restarted once and the call
//! retried. Under `taggart-source/3` an extraction may write `{"batch"}`
//! lines before its answer; each is handed on as it comes, and counts as
//! progress. Stdout is read only as fast as batches are taken, so a host that
//! stops taking them stops the process writing. stderr lines go to
//! [`ProcessRunner::log`]. A process may keep
//! what it learns between runs in `TAGGART_SOURCE_STATE`, a directory
//! outside the workspace that belongs to its artifact's fingerprint.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use taggart_source_sdk::{Batch, BatchLine, ExtractParams, Init, Progress, Request, Response, PROTOCOL, PROTOCOL_V2};

use crate::exec::{Batches, Output, Revision, SourceRunner, WireContract, WireDelivery};

/// The most stderr lines kept.
const LOG_LINES: usize = 200;
/// The most stdout lines read ahead of the host.
const READ_AHEAD: usize = 16;
/// How often a call looks at whether it was told to stop.
const STOP_POLL: Duration = Duration::from_millis(100);

struct Live {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

pub struct ProcessRunner {
    dir: PathBuf,
    command: Vec<String>,
    name: String,
    config: Option<Vec<u8>>,
    timeout: Duration,
    state: Option<PathBuf>,
    live: Option<Live>,
    /// The protocol the live process agreed to.
    protocol: &'static str,
    next: u64,
    /// stderr, most recent last.
    pub log: Arc<Mutex<Vec<String>>>,
}

enum CallError {
    /// The process exited or closed stdout: worth one restart.
    Died(String),
    Failed(String),
}

impl ProcessRunner {
    pub fn new(dir: &Path, command: Vec<String>, name: &str, config: Option<Vec<u8>>, timeout: Duration) -> Result<ProcessRunner, String> {
        if command.is_empty() {
            return Err(format!("{name}'s process entry has an empty command"));
        }
        Ok(ProcessRunner {
            dir: dir.to_path_buf(),
            command,
            name: name.to_string(),
            config,
            timeout,
            state: None,
            live: None,
            protocol: PROTOCOL_V2,
            next: 0,
            log: Arc::default(),
        })
    }

    /// Gives the process `dir` as `TAGGART_SOURCE_STATE`, created when it starts.
    pub fn with_state(mut self, dir: &Path) -> ProcessRunner {
        self.state = Some(dir.to_path_buf());
        self
    }

    fn spawn(&mut self) -> Result<(), String> {
        let program = self.dir.join(&self.command[0]);
        let program = if program.is_file() { program.into_os_string() } else { self.command[0].clone().into() };
        let mut command = Command::new(&program);
        command.args(&self.command[1..]).current_dir(&self.dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(state) = &self.state {
            std::fs::create_dir_all(state).map_err(|e| format!("creating {}'s state directory {}: {e}", self.name, state.display()))?;
            command.env("TAGGART_SOURCE_STATE", state);
        }
        let mut child = command.spawn().map_err(|e| format!("starting {} ({}): {e}", self.name, self.command.join(" ")))?;
        let stdin = child.stdin.take().unwrap();
        let (tx, lines) = mpsc::sync_channel(READ_AHEAD);
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = child.stderr.take().unwrap();
        let log = self.log.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                let mut log = log.lock().unwrap();
                if log.len() >= LOG_LINES {
                    log.remove(0);
                }
                log.push(line);
            }
        });
        self.live = Some(Live { child, stdin, lines });
        let init = Init { protocol: PROTOCOL_V2.into(), name: self.name.clone(), config: self.config.clone(), upgrade: Some(PROTOCOL.into()) };
        match self.exchange::<_, serde_json::Value>("init", &init, None) {
            Ok(agreed) => {
                self.protocol = if agreed.get("protocol").and_then(|p| p.as_str()) == Some(PROTOCOL) { PROTOCOL } else { PROTOCOL_V2 };
                Ok(())
            }
            Err(CallError::Died(e) | CallError::Failed(e)) => {
                self.stop();
                Err(format!("{} did not start: {e}", self.name))
            }
        }
    }

    fn stop(&mut self) {
        if let Some(mut live) = self.live.take() {
            let _ = live.child.kill();
            let _ = live.child.wait();
        }
    }

    /// One request and its response, on the live process. Batch lines go to
    /// `batches`, if it is given.
    fn exchange<P: Serialize, R: DeserializeOwned>(&mut self, method: &str, params: &P, mut batches: Option<&mut Batching<'_>>) -> Result<R, CallError> {
        self.next += 1;
        let id = self.next;
        let timeout = self.timeout;
        let name = self.name.clone();
        let live = self.live.as_mut().ok_or_else(|| CallError::Died("not running".into()))?;
        let params = serde_json::to_value(params).map_err(|e| CallError::Failed(e.to_string()))?;
        let line = serde_json::to_string(&Request { id, method: method.into(), params }).unwrap();
        if writeln!(live.stdin, "{line}").and_then(|_| live.stdin.flush()).is_err() {
            return Err(CallError::Died(format!("{name} closed its input")));
        }
        let mut deadline = std::time::Instant::now() + timeout;
        let mut last: Option<String> = None;
        loop {
            if batches.as_ref().is_some_and(|b| b.stop.load(Ordering::Relaxed)) {
                self.stop();
                return Err(CallError::Failed(format!("{name} was stopped while answering {method}")));
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let wait = if batches.is_some() { left.min(STOP_POLL) } else { left };
            match live.lines.recv_timeout(wait) {
                Ok(line) => {
                    if let Ok(p) = serde_json::from_str::<Progress>(&line) {
                        deadline = std::time::Instant::now() + timeout;
                        last = Some(p.progress);
                        continue;
                    }
                    if let Ok(b) = serde_json::from_str::<BatchLine>(&line) {
                        let Some(batching) = batches.as_mut() else { continue };
                        last = Some(format!("a batch to {}", b.batch.checkpoint));
                        batching.sent = true;
                        if let Err(e) = (batching.sink)(b.batch) {
                            self.stop();
                            return Err(CallError::Failed(e));
                        }
                        deadline = std::time::Instant::now() + timeout;
                        continue;
                    }
                    let Ok(resp) = serde_json::from_str::<Response>(&line) else { continue };
                    if resp.id != id {
                        continue;
                    }
                    return match (resp.result, resp.error) {
                        (_, Some(e)) => Err(CallError::Failed(e)),
                        (Some(v), None) => serde_json::from_value(v)
                            .map_err(|e| CallError::Failed(format!("{name} answered {method} with something else: {e}"))),
                        (None, None) => Err(CallError::Failed(format!("{name} answered {method} with neither result nor error"))),
                    };
                }
                Err(RecvTimeoutError::Timeout) if std::time::Instant::now() < deadline => continue,
                Err(RecvTimeoutError::Timeout) => {
                    self.stop();
                    let secs = timeout.as_secs_f32();
                    return Err(CallError::Failed(match last {
                        None => format!("{name} did not answer {method} within {secs}s, so it was stopped"),
                        Some(p) => format!("{name} said nothing for {secs}s while answering {method}, after `{p}`, so it was stopped"),
                    }));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let status = live.child.wait().map(|s| s.to_string()).unwrap_or_else(|e| e.to_string());
                    self.live = None;
                    return Err(CallError::Died(format!("{name} exited ({status})")));
                }
            }
        }
    }

    fn call<P: Serialize>(&mut self, method: &str, params: &P) -> Result<Output, String> {
        let mut restarted = false;
        loop {
            if self.live.is_none() {
                self.spawn()?;
            }
            match self.exchange(method, params, None) {
                Ok(out) => return Ok(out),
                Err(CallError::Failed(e)) => return Err(e),
                Err(CallError::Died(e)) if restarted => return Err(format!("{e}, again after a restart")),
                Err(CallError::Died(_)) => {
                    self.stop();
                    restarted = true;
                }
            }
        }
    }
}

/// A batched call's sink and stop flag, and whether a batch has gone.
struct Batching<'a> {
    sink: &'a mut (dyn FnMut(Batch) -> Result<(), String> + Send),
    stop: &'a AtomicBool,
    sent: bool,
}

impl SourceRunner for ProcessRunner {
    fn extract(&mut self, input: &Revision) -> Result<Output, String> {
        self.call("extract", input)
    }

    fn extract_batched(&mut self, input: &Revision, resume: Option<&str>, mut batches: Batches) -> Result<Output, String> {
        let mut restarted = false;
        loop {
            if self.live.is_none() {
                self.spawn()?;
            }
            if self.protocol == PROTOCOL_V2 {
                return self.call("extract", input);
            }
            let params = ExtractParams { revision: input.clone(), resume: resume.map(str::to_string) };
            let mut batching = Batching { sink: batches.sink.as_mut(), stop: &batches.stop, sent: false };
            match self.exchange("extract", &params, Some(&mut batching)) {
                Ok(out) => return Ok(out),
                Err(CallError::Failed(e)) => return Err(e),
                // A batch already went: the caller continues from its checkpoint.
                Err(CallError::Died(e)) if restarted || batching.sent => return Err(e),
                Err(CallError::Died(_)) => {
                    self.stop();
                    restarted = true;
                }
            }
        }
    }

    fn deliver(&mut self, delivery: &WireDelivery) -> Result<Output, String> {
        self.call("deliver", delivery)
    }

    fn stale(&mut self, contract: &WireContract) -> Result<Output, String> {
        self.call("stale", contract)
    }

    fn running(&self) -> bool {
        self.live.is_some()
    }

    fn kind(&self) -> &'static str {
        "process"
    }
}

impl Drop for ProcessRunner {
    fn drop(&mut self) {
        self.stop();
    }
}
