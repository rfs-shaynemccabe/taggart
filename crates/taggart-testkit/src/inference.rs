//! A stand-in for the Inference-Server's `/v1/prompt`, for `producer:inference`
//! tests. It answers every request from its body alone, and keeps each body:
//!
//! - a `FileSummary` is the words of the module, so it passes an embedding
//!   check against it;
//! - a `Domain` names how many summaries it read and repeats their words;
//! - findings are `<module> LIKELY USES pattern:repository` for a module
//!   that declares a class, and nothing otherwise.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

/// A running stand-in. It serves until the process exits.
pub struct MockInference {
    pub url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    /// Requests being answered now, and the most there have been at once.
    in_flight: Arc<Mutex<(usize, usize)>>,
}

impl MockInference {
    pub fn start() -> MockInference {
        MockInference::slow(Duration::ZERO)
    }

    /// Takes `delay` to answer each request, as a model call would.
    pub fn slow(delay: Duration) -> MockInference {
        let listener = TcpListener::bind("127.0.0.1:0").expect("binding the mock Inference-Server");
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let in_flight: Arc<Mutex<(usize, usize)>> = Arc::default();
        let (seen, flight) = (requests.clone(), in_flight.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (seen, flight) = (seen.clone(), flight.clone());
                std::thread::spawn(move || {
                    let _ = serve(stream, &seen, &flight, delay);
                });
            }
        });
        MockInference { url, requests, in_flight }
    }

    /// Every request body so far.
    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    /// The most requests it has answered at once.
    pub fn most_in_flight(&self) -> usize {
        self.in_flight.lock().unwrap().1
    }

    /// The `producer:inference` config that points at it.
    pub fn config(&self) -> String {
        format!("{{\"url\": \"{}\"}}", self.url)
    }
}

fn serve(stream: std::net::TcpStream, seen: &Mutex<Vec<Value>>, in_flight: &Mutex<(usize, usize)>, delay: Duration) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let (mut length, mut authorized) = (0, false);
    loop {
        let mut h = String::new();
        reader.read_line(&mut h)?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let Some((name, value)) = h.split_once(':') else { continue };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap_or(0),
            "authorization" => authorized = value.trim().starts_with("Bearer ") && value.trim().len() > 7,
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let (status, reply) = match serde_json::from_slice::<Value>(&body) {
        _ if !line.starts_with("POST /v1/prompt ") => (404, json!({ "message": "not found" })),
        _ if !authorized => (401, json!({ "message": "no token" })),
        Ok(v) => {
            {
                let mut f = in_flight.lock().unwrap();
                f.0 += 1;
                f.1 = f.1.max(f.0);
            }
            std::thread::sleep(delay);
            in_flight.lock().unwrap().0 -= 1;
            let reply = answer(&v);
            seen.lock().unwrap().push(v);
            (200, reply)
        }
        Err(e) => (400, json!({ "message": e.to_string() })),
    };
    let text = reply.to_string();
    let mut stream = stream;
    write!(stream, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len())
}

/// Each `## node@rev` section of the user message: the node and its text.
pub fn inputs(body: &Value) -> Vec<(String, String)> {
    let text = body["messages"][0]["content"][0]["text"].as_str().unwrap_or_default();
    let mut out: Vec<(String, String)> = Vec::new();
    for part in text.split("## ").skip(1) {
        let (head, rest) = part.split_once('\n').unwrap_or((part, ""));
        let node = head.split(" (").next().unwrap_or(head);
        let node = node.rsplit_once('@').map_or(node, |(n, _)| n);
        out.push((node.to_string(), rest.trim().to_string()));
    }
    out
}

fn words(text: &str, n: usize) -> String {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).take(n).collect::<Vec<_>>().join(" ")
}

fn answer(body: &Value) -> Value {
    let output = body["customizations"]["extensions"]["outputConfig"]["name"].as_str().unwrap_or_default();
    let inputs = inputs(body);
    let text = match output {
        "Findings" => {
            let claims: Vec<String> = inputs
                .iter()
                .filter(|(node, text)| node.starts_with("mod:") && text.contains("class "))
                .map(|(node, _)| format!("{node} LIKELY USES pattern:repository"))
                .collect();
            json!({ "claims": claims }).to_string()
        }
        "Domain" => {
            let all: Vec<String> = inputs.iter().map(|(_, t)| words(t, 40)).collect();
            json!({ "summary": all.join(" "), "name": format!("a domain of {} parts", inputs.len()) }).to_string()
        }
        _ => {
            let all: Vec<String> = inputs.iter().map(|(_, t)| words(t, 200)).collect();
            json!({ "summary": all.join(" ") }).to_string()
        }
    };
    json!({
        "messages": [
            body["messages"][0].clone(),
            { "role": "assistant", "content": [{ "text": text }] }
        ],
        "usage": { "inputTokens": 100, "outputTokens": 20 }
    })
}
