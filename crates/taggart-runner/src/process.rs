//! The process kind: a long-lived child speaking `taggart-source/1` as JSON
//! lines on stdin and stdout.
//!
//! The process starts on the first call, in the artifact's directory, and
//! inherits the environment: a producer owns its credentials (README 5.5).
//! It is not sandboxed: it must keep out of the taggart workspace (README
//! D12), but nothing confines it yet. Each call has a timeout, after which the process is
//! killed; a process that dies mid-call is restarted once and the call
//! retried. stderr lines go to [`ProcessRunner::log`].

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;
use taggart_source_sdk::{Init, Request, Response, PROTOCOL};

use crate::exec::{Output, Revision, SourceRunner, WireContract, WireDelivery};

/// The most stderr lines kept.
const LOG_LINES: usize = 200;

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
    live: Option<Live>,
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
            live: None,
            next: 0,
            log: Arc::default(),
        })
    }

    fn spawn(&mut self) -> Result<(), String> {
        let program = self.dir.join(&self.command[0]);
        let program = if program.is_file() { program.into_os_string() } else { self.command[0].clone().into() };
        let mut child = Command::new(&program)
            .args(&self.command[1..])
            .current_dir(&self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("starting {} ({}): {e}", self.name, self.command.join(" ")))?;
        let stdin = child.stdin.take().unwrap();
        let (tx, lines) = mpsc::channel();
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
        let init = Init { protocol: PROTOCOL.into(), name: self.name.clone(), config: self.config.clone() };
        match self.exchange::<_, serde_json::Value>("init", &init) {
            Ok(_) => Ok(()),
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

    /// One request and its response, on the live process.
    fn exchange<P: Serialize, R: DeserializeOwned>(&mut self, method: &str, params: &P) -> Result<R, CallError> {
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
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match live.lines.recv_timeout(left) {
                Ok(line) => {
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
                Err(RecvTimeoutError::Timeout) => {
                    self.stop();
                    return Err(CallError::Failed(format!("{name} did not answer {method} within {}s, so it was stopped", timeout.as_secs_f32())));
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
            match self.exchange(method, params) {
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

impl SourceRunner for ProcessRunner {
    fn extract(&mut self, input: &Revision) -> Result<Output, String> {
        self.call("extract", input)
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
