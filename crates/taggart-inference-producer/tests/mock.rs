//! `producer:inference` against an in-process stand-in for the
//! Inference-Server: the request it sends, and what it makes of the reply.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

use serde_json::{json, Value};
use taggart_inference_producer::{refresh, reply_json, TOKEN_FILE_VAR, TOKEN_VAR, URL_VAR};
use taggart_source_sdk::{RefreshContract, RefreshInput, RevPoint, VocabularyEntry};

/// One request, as the server saw it.
#[derive(Debug)]
struct Seen {
    line: String,
    authorization: Option<String>,
    body: Value,
}

/// Serves one request with `status` and `reply`, and hands back what it saw.
fn serve(status: u16, reply: Value) -> (String, mpsc::Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let (mut length, mut authorization) = (0, None);
        loop {
            let mut h = String::new();
            reader.read_line(&mut h).unwrap();
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            let (name, value) = h.split_once(':').unwrap();
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap(),
                "authorization" => authorization = Some(value.trim().to_string()),
                _ => {}
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        tx.send(Seen { line: line.trim_end().to_string(), authorization, body: serde_json::from_slice(&body).unwrap() }).unwrap();
        let text = reply.to_string();
        let mut stream = stream;
        write!(stream, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len()).unwrap();
    });
    (url, rx)
}

fn env(url: &str) -> impl Fn(&str) -> Option<String> + '_ {
    move |v| match v {
        URL_VAR => Some(url.to_string()),
        TOKEN_VAR => Some("jwt-123".into()),
        _ => None,
    }
}

fn reply(text: &str) -> Value {
    json!({
        "messages": [
            { "role": "user", "content": [{ "text": "..." }] },
            { "role": "assistant", "content": [{ "text": text }] }
        ],
        "usage": { "inputTokens": 120, "outputTokens": 30 }
    })
}

fn summary_contract() -> RefreshContract {
    RefreshContract {
        producer: "producer:inference".into(),
        node: "Summary[mod:src/tax]".into(),
        head: Some("g0123".into()),
        recipe: "recipe/file-summary".into(),
        mode: "derive".into(),
        spec: "Summarize the module in one sentence.".into(),
        output: Some("FileSummary".into()),
        schema: Some(r#"{"type": "object", "required": ["summary"], "properties": {"summary": {"type": "string"}}}"#.into()),
        basis: "abcdef0123456789abcdef".into(),
        inputs: vec![RefreshInput {
            node: "mod:src/tax".into(),
            rev: "f1a2b3c4d5e6".into(),
            content: b"export function tax(total: number) { return total * 0.2; }".to_vec(),
            truncated: false,
        }],
        input_cap: Some(4000),
        ..RefreshContract::default()
    }
}

#[test]
fn a_derive_refresh_posts_the_inputs_with_the_output_schema() {
    let (url, seen) = serve(200, reply("{\n  \"summary\": \"Computes a flat 20% tax.\"\n}"));
    let c = summary_contract();
    let out = refresh(&c, None, env(&url)).unwrap();

    let seen = seen.recv().unwrap();
    assert_eq!(seen.line, "POST /v1/prompt HTTP/1.1");
    assert_eq!(seen.authorization.as_deref(), Some("Bearer jwt-123"));
    let custom = &seen.body["customizations"];
    assert_eq!(custom["agentId"], "ObjectGenerator");
    let system = custom["extensions"]["additionalSystemMessages"].as_array().unwrap();
    assert_eq!(system.len(), 1, "no prompt and no vocabulary: the spec alone");
    assert!(system[0].as_str().unwrap().starts_with("Summarize the module in one sentence."));
    let output = &custom["extensions"]["outputConfig"];
    assert_eq!(output["name"], "FileSummary");
    assert_eq!(output["schema"]["required"], json!(["summary"]));
    assert_eq!(output["schema"]["additionalProperties"], false, "Bedrock refuses an open object");
    let text = seen.body["messages"][0]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("## mod:src/tax@f1a2b3c4d5e6") && text.contains("return total * 0.2"), "{text}");

    assert!(out.claims.is_empty(), "the engine writes the REFRESHES claim");
    let [r] = out.revisions.as_slice() else { panic!("{out:?}") };
    assert_eq!((r.node.as_str(), r.rev.as_str()), ("Summary[mod:src/tax]", "gabcdef012345"));
    assert_eq!(r.parents, ["g0123"]);
    assert_eq!(r.inputs, [RevPoint { node: "mod:src/tax".into(), rev: "f1a2b3c4d5e6".into() }]);
    assert_eq!(r.content, br#"{"summary":"Computes a flat 20% tax."}"#, "canonical JSON");
}

#[test]
fn an_analyze_refresh_sends_the_prompt_verbatim_and_returns_findings() {
    let (url, seen) = serve(
        200,
        reply("```json\n{\"claims\": [\"mod:src/tax LIKELY REQUIRES cap:src/rates#Rates\", \"  \", \"the module probably reads rates\"]}\n```"),
    );
    let prompt = "# Taggart claims\n\nOne claim per line.\n";
    let c = RefreshContract {
        node: "Findings[mod:src/tax]".into(),
        recipe: "recipe/file-findings".into(),
        mode: "analyze".into(),
        output: Some("Findings".into()),
        schema: None,
        prompt: Some(prompt.into()),
        vocabulary: vec![VocabularyEntry {
            relation: "REQUIRES".into(),
            gloss: Some("Module S needs capability O".into()),
            domain: vec!["Module".into()],
            range: vec!["Capability".into()],
            modalities: vec!["empirical".into()],
        }],
        known: "mod:src/tax IS Module".into(),
        ..summary_contract()
    };
    let out = refresh(&c, None, env(&url)).unwrap();

    let seen = seen.recv().unwrap();
    let extensions = &seen.body["customizations"]["extensions"];
    let system = extensions["additionalSystemMessages"].as_array().unwrap();
    assert_eq!(system[0], prompt, "the pinned prompt, verbatim, first");
    assert!(system[1].as_str().unwrap().contains("- REQUIRES: Module S needs capability O (subject: Module) (object: Capability)"), "{system:?}");
    assert_eq!(extensions["outputConfig"]["schema"]["properties"]["claims"]["type"], "array");
    assert_eq!(extensions["outputConfig"]["schema"]["additionalProperties"], false);
    let text = seen.body["messages"][0]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("What the store already holds") && text.contains("mod:src/tax IS Module"), "{text}");

    assert_eq!(out.claims, "mod:src/tax LIKELY REQUIRES cap:src/rates#Rates", "a line that is not claim text is dropped");
    assert_eq!(out.revisions[0].content, out.claims.as_bytes());
}

#[test]
fn the_config_url_wins_over_the_environment() {
    let (url, seen) = serve(200, reply("{\"summary\": \"x\"}"));
    let config = format!("{{\"url\": \"{url}/\", \"agentId\": \"Summaries\"}}");
    refresh(&summary_contract(), Some(config.as_bytes()), env("http://127.0.0.1:1")).unwrap();
    assert_eq!(seen.recv().unwrap().body["customizations"]["agentId"], "Summaries");
}

#[test]
fn every_object_in_a_schema_is_closed_unless_it_says_otherwise() {
    let schema = json!({
        "type": "object",
        "properties": {
            "topics": { "type": "array", "items": { "type": ["object", "null"], "properties": { "name": { "type": "string" } } } },
            "extra": { "type": "object", "additionalProperties": { "type": "string" } },
            "loose": { "properties": {} }
        }
    });
    let c = taggart_inference_producer::closed(&schema);
    assert_eq!(c["additionalProperties"], false);
    assert_eq!(c["properties"]["topics"]["items"]["additionalProperties"], false);
    assert_eq!(c["properties"]["extra"]["additionalProperties"], json!({ "type": "string" }), "an explicit value stands");
    assert_eq!(c["properties"]["loose"]["additionalProperties"], false, "properties alone make an object");
    assert!(c["properties"]["topics"].get("additionalProperties").is_none(), "arrays are left alone");
}

#[test]
fn without_structured_output_the_schema_is_only_in_the_instructions() {
    let (url, seen) = serve(200, reply("```json\n{\"summary\": \"x\"}\n```"));
    let out = refresh(&summary_contract(), Some(br#"{"structuredOutput": false}"#), env(&url)).unwrap();
    let extensions = seen.recv().unwrap().body["customizations"]["extensions"].clone();
    assert!(extensions.get("outputConfig").is_none(), "{extensions}");
    assert!(extensions["additionalSystemMessages"][0].as_str().unwrap().contains("\"required\":[\"summary\"]"), "{extensions}");
    assert_eq!(out.revisions[0].content, br#"{"summary":"x"}"#);
}

#[test]
fn a_failed_request_or_a_missing_token_is_an_error() {
    let (url, _seen) = serve(500, json!({ "message": "Prompt request failed" }));
    let e = refresh(&summary_contract(), None, env(&url)).unwrap_err();
    assert!(e.contains("500") && e.contains("Prompt request failed"), "{e}");

    let e = refresh(&summary_contract(), None, |v| (v == URL_VAR).then(|| "http://127.0.0.1:1".to_string())).unwrap_err();
    assert!(e.contains(TOKEN_VAR), "{e}");

    let file = std::env::temp_dir().join(format!("taggart-inference-token-{}", std::process::id()));
    std::fs::write(&file, "jwt-from-file\n").unwrap();
    let (url, seen) = serve(200, reply("{\"summary\": \"x\"}"));
    let path = file.display().to_string();
    refresh(&summary_contract(), None, |v| match v {
        URL_VAR => Some(url.clone()),
        TOKEN_FILE_VAR => Some(path.clone()),
        _ => None,
    })
    .unwrap();
    assert_eq!(seen.recv().unwrap().authorization.as_deref(), Some("Bearer jwt-from-file"), "read from the file, trimmed");
    let _ = std::fs::remove_file(&file);

    let (url, _seen) = serve(200, reply("I cannot summarize this."));
    let e = refresh(&summary_contract(), None, env(&url)).unwrap_err();
    assert!(e.contains("not JSON") && e.contains("Summary[mod:src/tax]"), "{e}");
}

#[test]
fn json_is_found_in_fences_and_prose() {
    assert_eq!(reply_json("{\"a\": 1}").unwrap(), json!({"a": 1}));
    assert_eq!(reply_json("```json\n{\"a\": 1}\n```").unwrap(), json!({"a": 1}));
    assert_eq!(reply_json("Here it is: {\"a\": 1} as asked.").unwrap(), json!({"a": 1}));
    assert!(reply_json("no json").is_err());
}
