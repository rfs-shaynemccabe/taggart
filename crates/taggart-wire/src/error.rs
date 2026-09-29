//! Why a request failed, in a shape a model can act on.

use serde::{Deserialize, Serialize};
use taggart_model::ClaimId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The line or the conversation is wrong: not JSON, no `hello`, another protocol.
    Protocol,
    /// The operation or its parameters are wrong.
    BadRequest,
    NotFound,
    /// A reference names more than one claim; `candidates` lists them.
    Ambiguous,
    /// The operation's class is above the connection's tier.
    Forbidden,
    /// What the request was computed from has moved on.
    Stale,
    /// A law or check refused it before anything was written.
    Refused,
    Engine,
    /// Other connections are in the way.
    Busy,
}

/// A claim an ambiguous reference could mean.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub id: ClaimId,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    /// What to do instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Whether the same request might succeed if sent again unchanged.
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<Candidate>,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Error {
        Error { code, message: message.into(), hint: None, retryable: false, candidates: Vec::new() }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Error {
        self.hint = Some(hint.into());
        self
    }

    pub fn retryable(mut self) -> Error {
        self.retryable = true;
        self
    }

    pub fn candidates(mut self, candidates: Vec<Candidate>) -> Error {
        self.candidates = candidates;
        self
    }

    pub fn bad_request(message: impl Into<String>) -> Error {
        Error::new(ErrorCode::BadRequest, message)
    }

    pub fn not_found(message: impl Into<String>) -> Error {
        Error::new(ErrorCode::NotFound, message)
    }

    pub fn engine(message: impl Into<String>) -> Error {
        Error::new(ErrorCode::Engine, message)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}
