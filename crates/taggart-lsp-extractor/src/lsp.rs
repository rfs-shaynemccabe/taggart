//! A minimal LSP client: JSON-RPC over a language server's stdin and stdout,
//! each message framed by a `Content-Length` header.
//!
//! The server's output is read on its own thread, so a server that logs a
//! lot while it is being fed documents never blocks on a full pipe.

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
}

impl Client {
    /// Starts `command` in `cwd`. Each request must be answered within
    /// `timeout`.
    pub fn start(command: &[String], cwd: &Path, timeout: Duration) -> Result<Client, String> {
        let (program, args) = command.split_first().ok_or("no language server command")?;
        let mut child = Command::new(program)
            .args(args)
            .current_dir(cwd)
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
        Ok(Client { child, stdin, messages, timeout, next: 0 })
    }

    /// Sends a request and waits for its result, answering the requests the
    /// server makes of the client meanwhile.
    pub fn request(&mut self, method: &str, params: Option<Value>) -> Result<Value, String> {
        Ok(self.requests(method, vec![params])?.remove(0))
    }

    /// Sends a batch of requests at once, so the server can work on them
    /// together, and waits for all their results, in order. The timeout is
    /// how long the server may go without answering any.
    pub fn requests(&mut self, method: &str, batch: Vec<Option<Value>>) -> Result<Vec<Value>, String> {
        let first = self.next + 1;
        for params in batch {
            self.next += 1;
            let mut msg = json!({ "jsonrpc": "2.0", "id": self.next, "method": method });
            if let Some(p) = params {
                msg["params"] = p;
            }
            self.send(&msg)?;
        }
        let mut results: Vec<Option<Value>> = vec![None; (self.next + 1 - first) as usize];
        let mut left = results.len();
        let mut deadline = Instant::now() + self.timeout;
        while left > 0 {
            let m = match self.messages.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!(
                        "the language server answered {} of {} {method} requests, then nothing for {}s",
                        results.len() - left,
                        results.len(),
                        self.timeout.as_secs()
                    ))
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
                    }
                    *slot = Some(m.get("result").cloned().unwrap_or(Value::Null));
                    deadline = Instant::now() + self.timeout;
                }
                (_, Some(asked)) if m.get("id").is_some() => {
                    let i = m["id"].clone();
                    let result = match asked {
                        "workspace/configuration" => {
                            let items = m.pointer("/params/items").and_then(Value::as_array).map_or(0, Vec::len);
                            Value::Array(vec![Value::Null; items])
                        }
                        _ => Value::Null,
                    };
                    self.send(&json!({ "jsonrpc": "2.0", "id": i, "result": result }))?;
                }
                _ => {}
            }
        }
        Ok(results.into_iter().map(Option::unwrap).collect())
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
        let body = serde_json::to_vec(msg).map_err(|e| e.to_string())?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        self.stdin
            .write_all(header.as_bytes())
            .and_then(|_| self.stdin.write_all(&body))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("writing to the language server: {e}"))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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
}
