//! A minimal LSP client: JSON-RPC over a language server's stdin and stdout,
//! each message framed by a `Content-Length` header.
//!
//! The server's output is read on its own thread, so a server that logs a
//! lot while it is being fed documents never blocks on a full pipe.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub struct Client {
    child: Child,
    stdin: ChildStdin,
    messages: Receiver<Value>,
    timeout: Duration,
    next: u64,
    /// What `workspace/configuration` is answered with, by section.
    settings: Value,
    /// The last `experimental/serverStatus` `quiescent` (rust-analyzer).
    quiescent: Option<bool>,
    /// Work-done progress begun and not yet ended.
    working: BTreeSet<String>,
    progressed: bool,
    last_heard: Instant,
    /// When the runner was last told how far the work has got.
    reported: Instant,
}

/// How often a long wait tells the runner it is still working.
const REPORT_EVERY: Duration = Duration::from_secs(5);

/// How many requests of a batch the server is working on at once. tsc
/// answers thousands sent together more slowly than one at a time, and can
/// stop answering at all.
const IN_FLIGHT: usize = 32;

impl Client {
    /// Starts `command` in `cwd`. Each request must be answered within
    /// `timeout`.
    pub fn start(command: &[String], cwd: &Path, timeout: Duration) -> Result<Client, String> {
        let (program, args) = command.split_first().ok_or("no language server command")?;
        let mut child = Command::new(program)
            .args(args)
            .current_dir(cwd)
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .env("DOTNET_NOLOGO", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("starting the language server ({}): {e}", command.join(" ")))?;
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, messages) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some(m)) = read_message(&mut stdout) {
                if tx.send(m).is_err() {
                    break;
                }
            }
        });
        Ok(Client {
            child,
            stdin,
            messages,
            timeout,
            next: 0,
            settings: Value::Null,
            quiescent: None,
            working: BTreeSet::new(),
            progressed: false,
            last_heard: Instant::now(),
            reported: Instant::now(),
        })
    }

    /// What the client answers `workspace/configuration` with: `settings`
    /// holds one value per section, as `{"rust-analyzer": {...}}`.
    pub fn set_settings(&mut self, settings: Value) {
        self.settings = settings;
    }

    /// Tells the runner how far a long wait has got, at most every
    /// [`REPORT_EVERY`].
    fn report(&mut self, text: impl FnOnce() -> String) {
        if self.reported.elapsed() >= REPORT_EVERY {
            self.reported = Instant::now();
            taggart_source_sdk::progress(text());
        }
    }

    /// Sends a request and waits for its result, answering the requests the
    /// server makes of the client meanwhile.
    pub fn request(&mut self, method: &str, params: Option<Value>) -> Result<Value, String> {
        Ok(self.requests(method, vec![params])?.remove(0))
    }

    /// Sends a batch of requests, [`IN_FLIGHT`] at a time so the server can
    /// work on several together, and waits for all their results, in order.
    /// The timeout is how long the server may go without answering any.
    pub fn requests(&mut self, method: &str, batch: Vec<Option<Value>>) -> Result<Vec<Value>, String> {
        let first = self.next + 1;
        let asked: Vec<Option<String>> = batch.iter().map(|p| p.as_ref().map(where_at)).collect();
        self.next += batch.len() as u64;
        let mut unsent = batch.into_iter().enumerate();
        let mut send_next = |client: &mut Client| -> Result<(), String> {
            if let Some((i, params)) = unsent.next() {
                let mut msg = json!({ "jsonrpc": "2.0", "id": first + i as u64, "method": method });
                if let Some(p) = params {
                    msg["params"] = p;
                }
                client.send(&msg)?;
            }
            Ok(())
        };
        for _ in 0..IN_FLIGHT {
            send_next(self)?;
        }
        let mut results: Vec<Option<Value>> = vec![None; (self.next + 1 - first) as usize];
        let mut left = results.len();
        let mut deadline = Instant::now() + self.timeout;
        while left > 0 {
            let total = results.len();
            self.report(|| format!("{method}: {} of {total} answered", total - left));
            let wait = deadline.saturating_duration_since(Instant::now()).min(REPORT_EVERY);
            let m = match self.messages.recv_timeout(wait) {
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    let waiting = results.iter().position(Option::is_none).and_then(|i| asked[i].clone()).unwrap_or_default();
                    return Err(format!(
                        "the language server answered {} of {} {method} requests, then nothing for {}s{waiting}",
                        results.len() - left,
                        results.len(),
                        self.timeout.as_secs()
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => return Err(format!("the language server exited during {method}")),
            };
            match (m.get("id").and_then(Value::as_u64), m.get("method").and_then(Value::as_str)) {
                (Some(id), None) if (first..=self.next).contains(&id) => {
                    if let Some(e) = m.get("error") {
                        let why = e.get("message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| e.to_string());
                        return Err(format!("{method}: {why}"));
                    }
                    let slot = &mut results[(id - first) as usize];
                    if slot.is_none() {
                        left -= 1;
                        send_next(self)?;
                    }
                    *slot = Some(m.get("result").cloned().unwrap_or(Value::Null));
                    deadline = Instant::now() + self.timeout;
                }
                _ => self.handle(&m)?,
            }
        }
        Ok(results.into_iter().map(Option::unwrap).collect())
    }

    /// Waits until the server has finished loading the tree, so what it
    /// answers covers all of it:
    ///
    /// - a server that reports `experimental/serverStatus` (rust-analyzer)
    ///   is done when it is quiescent with no progress under way;
    /// - one that reports work-done progress is done when all of it has
    ///   ended and it has been quiet for `QUIET`;
    /// - one that reports neither within `GRACE` is taken as ready.
    ///
    /// Fails when it is still loading after `bound`.
    pub fn settle(&mut self, bound: Duration) -> Result<(), String> {
        const QUIET: Duration = Duration::from_millis(1500);
        const GRACE: Duration = Duration::from_secs(5);
        let start = Instant::now();
        loop {
            let done = match self.quiescent {
                Some(q) => q && self.working.is_empty(),
                None if self.progressed => self.working.is_empty() && self.last_heard.elapsed() >= QUIET,
                None => start.elapsed() >= GRACE,
            };
            if done {
                return Ok(());
            }
            if start.elapsed() >= bound {
                return Err(format!("the language server was still loading the tree after {}s", bound.as_secs()));
            }
            self.report(|| format!("the language server is loading the tree, {}s in", start.elapsed().as_secs()));
            match self.messages.recv_timeout(Duration::from_millis(200)) {
                Ok(m) => self.handle(&m)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("the language server exited while loading the tree".into()),
            }
        }
    }

    /// A message that is not the answer to a request: a request from the
    /// server, which is answered, or a notification, which may say how far
    /// the server has got.
    fn handle(&mut self, m: &Value) -> Result<(), String> {
        let Some(method) = m.get("method").and_then(Value::as_str) else { return Ok(()) };
        self.last_heard = Instant::now();
        if let Some(id) = m.get("id") {
            let result = match method {
                "workspace/configuration" => {
                    let items = m.pointer("/params/items").and_then(Value::as_array).cloned().unwrap_or_default();
                    Value::Array(
                        items
                            .iter()
                            .map(|i| i.get("section").and_then(Value::as_str).map_or(Value::Null, |s| section(&self.settings, s)))
                            .collect(),
                    )
                }
                _ => Value::Null,
            };
            return self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
        }
        match method {
            "experimental/serverStatus" => {
                self.quiescent = m.pointer("/params/quiescent").and_then(Value::as_bool);
            }
            "$/progress" => {
                let token = m.pointer("/params/token").map(|t| t.to_string()).unwrap_or_default();
                match m.pointer("/params/value/kind").and_then(Value::as_str) {
                    Some("begin") => {
                        self.progressed = true;
                        self.working.insert(token);
                    }
                    Some("end") => {
                        self.working.remove(&token);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn notify(&mut self, method: &str, params: Option<Value>) -> Result<(), String> {
        let mut msg = json!({ "jsonrpc": "2.0", "method": method });
        if let Some(p) = params {
            msg["params"] = p;
        }
        self.send(&msg)
    }

    /// `shutdown`, then `exit`.
    pub fn shutdown(mut self) {
        if self.request("shutdown", None).is_ok() {
            let _ = self.notify("exit", None);
        }
    }

    fn send(&mut self, msg: &Value) -> Result<(), String> {
        write_message(&mut self.stdin, msg).map_err(|e| format!("writing to the language server: {e}"))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A dotted section of the settings: `rust-analyzer.cargo` is
/// `settings["rust-analyzer"]["cargo"]`.
fn section(settings: &Value, name: &str) -> Value {
    name.split('.').try_fold(settings, |v, part| v.get(part)).cloned().unwrap_or(Value::Null)
}

/// One framed message, or `None` at the end of the stream.
pub fn read_message(input: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let length = length.ok_or_else(|| std::io::Error::other("a message without Content-Length"))?;
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    serde_json::from_slice(&body).map(Some).map_err(std::io::Error::other)
}

/// Writes one framed message and flushes it.
pub fn write_message(out: &mut impl Write, msg: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
    out.write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())?;
    out.write_all(&body)?;
    out.flush()
}

/// What a request asks about, for a message: `, first unanswered at <file>:<line>:<column>`.
fn where_at(params: &Value) -> String {
    let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) else { return String::new() };
    let file = crate::decode(uri.strip_prefix("file://").unwrap_or(uri));
    match (params.pointer("/position/line").and_then(Value::as_u64), params.pointer("/position/character").and_then(Value::as_u64)) {
        (Some(l), Some(c)) => format!(", first unanswered at {file}:{}:{}", l + 1, c + 1),
        _ => format!(", first unanswered on {file}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_read_by_their_length() {
        let a = r#"{"id":1,"result":"é"}"#;
        let b = r#"{"method":"x"}"#;
        let stream = format!("Content-Length: {}\r\nContent-Type: x\r\n\r\n{a}content-length: {}\r\n\r\n{b}", a.len(), b.len());
        let mut input = stream.as_bytes();
        assert_eq!(read_message(&mut input).unwrap(), Some(json!({ "id": 1, "result": "é" })));
        assert_eq!(read_message(&mut input).unwrap(), Some(json!({ "method": "x" })));
        assert_eq!(read_message(&mut input).unwrap(), None);
    }

    #[test]
    fn written_messages_read_back() {
        let mut out = Vec::new();
        write_message(&mut out, &json!({ "id": 2, "result": [1, "ü"] })).unwrap();
        assert_eq!(read_message(&mut out.as_slice()).unwrap(), Some(json!({ "id": 2, "result": [1, "ü"] })));
    }

    #[test]
    fn configuration_is_answered_by_section() {
        let s = json!({ "rust-analyzer": { "cargo": { "sysroot": null, "buildScripts": { "enable": false } } } });
        assert_eq!(section(&s, "rust-analyzer.cargo.buildScripts"), json!({ "enable": false }));
        assert_eq!(section(&s, "csharp"), Value::Null);
    }
}

