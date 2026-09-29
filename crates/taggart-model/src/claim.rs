extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use serde::{Deserialize, Serialize};

use crate::modality::Modality;
use crate::term::Term;

/// Confidence in permille (0..=1000), so keys and arithmetic stay integral.
pub type Confidence = u16;
pub const FULL_CONFIDENCE: Confidence = 1000;

/// One claim, after sugar is expanded: `HAS a: v` is the claim `(S a v)`, and
/// comma lists and indented lines are separate claims.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Claim {
    pub label: Option<String>,
    pub subject: Term,
    pub negated: bool,
    pub modality: Modality,
    /// The verb, or the attribute name for `HAS` sugar.
    pub relation: String,
    pub object: Term,
    /// Written with `HAS a: v` sugar; printed back the same way.
    pub via_has: bool,
    /// `@k:v` contexts, sorted by key.
    pub contexts: Vec<(String, String)>,
    pub confidence: Option<Confidence>,
    pub tags: Vec<String>,
}

impl Claim {
    pub fn new(subject: Term, modality: Modality, relation: impl Into<String>, object: Term) -> Claim {
        Claim {
            label: None,
            subject,
            negated: false,
            modality,
            relation: relation.into(),
            object,
            via_has: false,
            contexts: Vec::new(),
            confidence: None,
            tags: Vec::new(),
        }
    }

    /// Adds or replaces a context, keeping contexts sorted.
    pub fn with_context(mut self, key: &str, value: &str) -> Claim {
        self.set_context(key, value);
        self
    }

    pub fn set_context(&mut self, key: &str, value: &str) {
        self.contexts.retain(|(k, _)| k != key);
        self.contexts.push((key.into(), value.into()));
        self.contexts.sort();
    }

    pub fn context(&self, key: &str) -> Option<&str> {
        self.contexts.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t == tag)
    }

    pub fn add_tag(&mut self, tag: &str) {
        if !self.has_tag(tag) {
            self.tags.push(tag.into());
            self.tags.sort();
        }
    }

    pub fn subject_id(&self) -> String {
        self.subject.canonical()
    }

    pub fn object_id(&self) -> String {
        self.object.canonical()
    }

    /// The pattern part, used by `$(…)` references.
    pub fn pattern(&self) -> ClaimPattern {
        ClaimPattern {
            subject: self.subject.clone(),
            negated: self.negated,
            modality: self.modality,
            relation: self.relation.clone(),
            object: self.object.clone(),
        }
    }
}

/// The inside of an inline claim reference, `$(S VERB O)`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ClaimPattern {
    pub subject: Term,
    pub negated: bool,
    pub modality: Modality,
    pub relation: String,
    pub object: Term,
}

impl ClaimPattern {
    pub fn canonical(&self) -> String {
        let mut out = self.subject.canonical();
        if self.negated {
            out.push_str(" NOT");
        }
        if let Some(k) = self.modality.keyword() {
            out.push(' ');
            out.push_str(k);
        }
        out.push_str(&format!(" {} {}", self.relation, self.object.canonical()));
        out
    }
}

/// A source position, for diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub line: u32,
    pub col: u32,
}
