use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::claim::{Claim, Confidence, FULL_CONFIDENCE};
use crate::codec;
use crate::key::{sha256_hex, ClaimId};

/// A pending write. Every write becomes a proposal before admission (D11).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Write {
    pub claim: Claim,
    /// The writing source: a principal, extractor, rule, or law label.
    pub source: String,
    /// The artifact revision hash the claim is anchored to, if any.
    pub anchor: Option<String>,
    /// A retraction appends the claim at 0% for this source.
    pub retract: bool,
    /// For rule conclusions and confront outcomes: what fired it.
    pub derivation: Option<Derivation>,
    /// What the source wrote under, recorded in provenance (README 8.4).
    #[serde(default)]
    pub context: Option<WriteContext>,
}

impl Write {
    pub fn new(claim: Claim, source: impl Into<String>) -> Write {
        Write { claim, source: source.into(), anchor: None, retract: false, derivation: None, context: None }
    }

    pub fn anchored(mut self, revision: impl Into<String>) -> Write {
        self.anchor = Some(revision.into());
        self
    }

    pub fn retraction(mut self) -> Write {
        self.retract = true;
        self
    }

    pub fn under(mut self, context: WriteContext) -> Write {
        self.context = Some(context);
        self
    }
}

/// `VIA` the rule (or confront law), `BECAUSE` of these claims.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Derivation {
    pub via: String,
    pub because: Vec<ClaimId>,
}

/// The context a write was produced in: the rules and instructions in force,
/// the model and tool, and the revision the source read the store as of.
/// Two writes whose contexts are near-identical are not independent evidence
/// (README 8.4).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WriteContext {
    pub rules: Vec<String>,
    pub instructions: Vec<String>,
    pub model: Option<String>,
    pub tool: Option<String>,
    pub as_of: Option<u64>,
}

impl WriteContext {
    /// A digest of the whole context.
    pub fn fingerprint(&self) -> String {
        sha256_hex(&codec::encode(self))
    }

    /// What the context says, as features: three-word shingles of each rule
    /// and instruction (the whole text if shorter), and the model and tool.
    /// `as_of` is when, not what, so it is not a feature.
    pub fn features(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for text in self.rules.iter().chain(&self.instructions) {
            let words: Vec<String> = text
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(|w| w.to_lowercase())
                .collect();
            if words.len() < 3 {
                if !words.is_empty() {
                    out.insert(words.join(" "));
                }
                continue;
            }
            for w in words.windows(3) {
                out.insert(w.join(" "));
            }
        }
        out.extend(self.model.iter().map(|m| format!("model:{m}")));
        out.extend(self.tool.iter().map(|t| format!("tool:{t}")));
        out
    }

    /// Jaccard similarity of the two contexts' features, in permille. Two
    /// contexts with no features say nothing about each other: 0.
    pub fn similarity(&self, other: &WriteContext) -> Confidence {
        let (a, b) = (self.features(), other.features());
        let union = a.union(&b).count();
        if union == 0 {
            return 0;
        }
        let shared = a.intersection(&b).count();
        ((shared as u64 * FULL_CONFIDENCE as u64) / union as u64) as Confidence
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(rules: &[&str], model: &str) -> WriteContext {
        WriteContext {
            rules: rules.iter().map(|r| r.to_string()).collect(),
            model: Some(model.into()),
            ..WriteContext::default()
        }
    }

    #[test]
    fn identical_contexts_are_fully_similar_and_share_a_fingerprint() {
        let a = ctx(&["review every change to the billing module"], "m1");
        assert_eq!(a.similarity(&a.clone()), FULL_CONFIDENCE);
        assert_eq!(a.fingerprint(), a.clone().fingerprint());
    }

    #[test]
    fn different_models_and_rules_are_dissimilar() {
        let a = ctx(&["review every change to the billing module"], "m1");
        let b = ctx(&["summarise the release notes for customers"], "m2");
        assert_eq!(a.similarity(&b), 0);
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn empty_contexts_say_nothing() {
        assert_eq!(WriteContext::default().similarity(&WriteContext::default()), 0);
    }
}
