//! `taggart/1`: the protocol between `taggartd` and its clients.
//!
//! One UTF-8 JSON object per `\n`-terminated line, over the store's Unix
//! socket ([`paths::socket`]) or in process. A request is
//! `{"id": 7, "op": "find", "params": {...}}`; its response is
//! `{"id": 7, "result": {"type": ..., "value": ...}, "notes": [...]}` or
//! `{"id": 7, "error": {...}}`. The first request on a connection is
//! `hello`, which fixes the connection's principal and tier. A line that
//! does not parse gets `id: 0`. Frames without an `id` are reserved for
//! events the daemon may push later.
//!
//! The operations are the same for every client: the REPL, the MCP shim,
//! and SDKs. Each has a [`Class`], and a connection may only call those at
//! or below its tier.

pub mod client;
pub mod error;
pub mod paths;
pub mod request;
pub mod response;

use std::io::{self, BufRead, Read, Write};

pub use client::{connect_or_spawn, Client, Spawn, Transport, LOCKED_EXIT};
pub use error::{Candidate, Error, ErrorCode};
pub use request::{Class, ClaimInput, ClaimRef, Content, Hello, Page, Request, StructuredClaim, View};
pub use response::*;

pub const PROTOCOL: &str = "taggart/1";

/// The largest frame either side reads.
pub const MAX_FRAME: usize = 64 << 20;

/// The bytes a client puts in one `put_chunk`: as base64, well inside a frame.
pub const CHUNK: usize = 8 << 20;

/// Writes `value` as one line and flushes.
pub fn write_frame<W: Write, T: serde::Serialize>(w: &mut W, value: &T) -> io::Result<()> {
    let mut line = serde_json::to_vec(value).map_err(io::Error::other)?;
    line.push(b'\n');
    w.write_all(&line)?;
    w.flush()
}

/// The next line, without its newline; `None` at the end of the stream.
/// A line longer than [`MAX_FRAME`] is an error, after which the stream is
/// out of step and should be closed.
pub fn read_frame<R: BufRead>(r: &mut R) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let n = r.by_ref().take(MAX_FRAME as u64 + 1).read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    } else if buf.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a frame is longer than {MAX_FRAME} bytes")));
    }
    String::from_utf8(buf).map(Some).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a frame is not UTF-8"))
}

/// A request as its line.
pub fn encode_request(id: u64, request: &Request) -> String {
    let mut v = serde_json::to_value(request).expect("a request serializes");
    if let serde_json::Value::Object(m) = &mut v {
        m.insert("id".into(), id.into());
    }
    v.to_string()
}

/// A request line: its id and request, or the id to answer and why it
/// could not be read.
pub fn decode_request(line: &str) -> Result<(u64, Request), (u64, Error)> {
    let mut v: serde_json::Value = serde_json::from_str(line)
        .map_err(|e| (0, Error::new(ErrorCode::Protocol, format!("not a request: {e}")).hint("send one JSON object per line")))?;
    let Some(m) = v.as_object_mut() else {
        return Err((0, Error::new(ErrorCode::Protocol, "not a request: a request is a JSON object")));
    };
    let id = match m.remove("id") {
        Some(serde_json::Value::Number(n)) if n.is_u64() => n.as_u64().unwrap_or(0),
        _ => return Err((0, Error::new(ErrorCode::Protocol, "not a request: `id` must be an unsigned integer"))),
    };
    let as_of = v.pointer("/params/view/as_of").cloned();
    let op = v.get("op").and_then(|o| o.as_str()).unwrap_or_default().to_string();
    let request = serde_json::from_value::<Request>(v.clone()).or_else(|e| {
        // No params and empty params mean the same: an operation without
        // parameters, or with defaults for all of them.
        let mut other = v;
        let m = other.as_object_mut().expect("an object");
        match m.get("params") {
            Some(serde_json::Value::Object(p)) if p.is_empty() => {
                m.remove("params");
            }
            None => {
                m.insert("params".into(), serde_json::json!({}));
            }
            _ => return Err(e),
        }
        serde_json::from_value::<Request>(other).map_err(|_| e)
    });
    let request = request.map_err(|e| {
        let hint = match as_of {
            Some(a) if !a.is_u64() && !a.is_null() => {
                "`as_of` is a log sequence number, not a time: read `head`, or find one with `log`".to_string()
            }
            _ if e.to_string().contains("unknown field `view`") => format!(
                "`{op}` reads the head and takes no view; `find`, `get`, `about` and `lookup` take one, and every read's response \
                 says which view it answered in"
            ),
            _ => "check the operation's name and its parameters' names and types".to_string(),
        };
        (id, Error::new(ErrorCode::BadRequest, format!("bad request: {e}")).hint(hint))
    })?;
    Ok((id, request))
}

/// A response line.
pub fn decode_response(line: &str) -> Result<Response, String> {
    serde_json::from_str(line).map_err(|e| format!("not a taggart/1 response: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frames_are_lines() {
        let mut out = Vec::new();
        write_frame(&mut out, &serde_json::json!({"a": 1})).unwrap();
        write_frame(&mut out, &serde_json::json!({"b": "x\ny"})).unwrap();
        let mut r = Cursor::new(out);
        assert_eq!(read_frame(&mut r).unwrap().as_deref(), Some(r#"{"a":1}"#));
        assert_eq!(read_frame(&mut r).unwrap().as_deref(), Some(r#"{"b":"x\ny"}"#));
        assert_eq!(read_frame(&mut r).unwrap(), None);
    }

    #[test]
    fn a_frame_over_the_cap_is_an_error() {
        let mut r = Cursor::new(vec![b'x'; MAX_FRAME + 2]);
        let e = read_frame(&mut r).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_line_that_does_not_parse_is_answered_as_id_zero() {
        let (id, e) = decode_request("{not json").unwrap_err();
        assert_eq!(id, 0);
        assert_eq!(e.code, ErrorCode::Protocol);
        let (id, e) = decode_request(r#"{"op":"head"}"#).unwrap_err();
        assert_eq!((id, e.code), (0, ErrorCode::Protocol));
    }

    #[test]
    fn an_unknown_op_keeps_its_id() {
        let (id, e) = decode_request(r#"{"id":4,"op":"drop_everything"}"#).unwrap_err();
        assert_eq!(id, 4);
        assert_eq!(e.code, ErrorCode::BadRequest);
    }

    #[test]
    fn a_time_for_as_of_gets_a_hint() {
        let line = r#"{"id":9,"op":"find","params":{"view":{"as_of":"2026-09-27"},"subject":"a","relation":"R","object":"b"}}"#;
        let (id, e) = decode_request(line).unwrap_err();
        assert_eq!((id, e.code), (9, ErrorCode::BadRequest));
        assert!(e.hint.unwrap().contains("log sequence number"));
    }

    #[test]
    fn a_parameter_an_operation_does_not_take_is_refused() {
        for line in [
            r#"{"id":3,"op":"find","params":{"subject":"a","relation":"R","object":"b","limit":5}}"#,
            r#"{"id":3,"op":"find","params":{"view":{"asof":4},"subject":"a","relation":"R","object":"b"}}"#,
            r#"{"id":3,"op":"write","params":{"claims":[{"subject":"a","modality":"MUST","relation":"R","object":"b","confidence":1}]}}"#,
            r#"{"id":3,"op":"head","params":{"view":{}}}"#,
            r#"{"id":3,"op":"head","parms":{}}"#,
        ] {
            let (id, e) = decode_request(line).expect_err(line);
            assert_eq!((id, e.code), (3, ErrorCode::BadRequest), "{line}");
        }
        let (_, e) = decode_request(r#"{"id":3,"op":"find","params":{"subject":"a","relation":"R","object":"b","limit":5}}"#).unwrap_err();
        assert!(e.message.contains("`limit`"), "{}", e.message);
    }

    #[test]
    fn params_may_be_empty_or_left_out() {
        for (line, want) in [
            (r#"{"id":1,"op":"head","params":{}}"#, Request::Head),
            (r#"{"id":1,"op":"head"}"#, Request::Head),
            (r#"{"id":1,"op":"rules"}"#, Request::Rules { page: Page::default() }),
            (r#"{"id":1,"op":"rules","params":{}}"#, Request::Rules { page: Page::default() }),
        ] {
            let (_, r) = decode_request(line).unwrap_or_else(|(_, e)| panic!("{line}: {}", e.message));
            assert_eq!(r, want, "{line}");
        }
    }

    #[test]
    fn a_view_on_a_head_only_read_says_which_reads_take_one() {
        let line = r#"{"id":5,"op":"query","params":{"pattern":"?a IS ?b","view":{"as_of":3}}}"#;
        let (id, e) = decode_request(line).unwrap_err();
        assert_eq!((id, e.code), (5, ErrorCode::BadRequest));
        let hint = e.hint.unwrap();
        assert!(hint.contains("`query` reads the head") && hint.contains("`lookup`"), "{hint}");
    }

    #[test]
    fn requests_round_trip_through_their_lines() {
        for (i, r) in request::examples().into_iter().enumerate() {
            let line = encode_request(i as u64 + 1, &r);
            assert!(!line.contains('\n'));
            let (id, back) = decode_request(&line).unwrap_or_else(|(_, e)| panic!("{line}: {}", e.message));
            assert_eq!(id, i as u64 + 1);
            assert_eq!(back, r, "{line}");
        }
    }

    #[test]
    fn every_request_has_a_class() {
        for r in request::examples() {
            let _ = r.class();
        }
        assert_eq!(Request::Head.class(), Class::Read);
        assert_eq!(Request::Shutdown.class(), Class::Operator);
        assert!(Class::Operator > Class::Test && Class::Test > Class::Govern && Class::Govern > Class::Write && Class::Write > Class::Read);
    }

    #[test]
    fn reads_extract_and_chunks_are_safe_to_resend_and_other_writes_say_how_to_check() {
        for r in request::examples() {
            let resendable = matches!(
                r,
                Request::Extract { .. } | Request::PutChunk { .. } | Request::Pause { .. } | Request::Resume { .. } | Request::Cancel { .. }
            );
            assert_eq!(r.retry_safe(), r.class() == Class::Read || resendable, "{}", r.op());
            if r.class() == Class::Write && !resendable {
                assert!(r.landed_by().is_some(), "{}: a write that is not resent says how to tell whether it landed", r.op());
            }
        }
    }

    #[test]
    fn responses_round_trip() {
        for r in response::examples() {
            let line = serde_json::to_string(&r).unwrap();
            assert_eq!(decode_response(&line).unwrap(), r, "{line}");
        }
    }

    #[test]
    fn content_is_text_or_base64() {
        assert_eq!(Content::Text("hi".into()).bytes().unwrap(), b"hi");
        let b = Content::from_bytes(vec![0, 159, 146, 150]);
        assert!(matches!(b, Content::Base64(_)));
        assert_eq!(b.bytes().unwrap(), vec![0, 159, 146, 150]);
        assert!(matches!(Content::from_bytes(b"text".to_vec()), Content::Text(_)));
        assert!(Content::Base64("***".into()).bytes().is_err());
    }
}
