extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::modality::Modality;

/// The object part of a claim key (`law/claim-key`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum KeyObject {
    /// A node object: its id is part of the key.
    Node(String),
    /// A functional attribute: one value per subject, so the value is not in the key.
    Attr,
    /// A non-functional attribute: each value is its own key.
    Value(String),
}

/// A claim key. It excludes polarity, confidence, provenance, and tags (D2).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ClaimKey {
    pub subject: String,
    /// The canonical base relation, after aliases.
    pub relation: String,
    pub modality: Modality,
    pub object: KeyObject,
    /// Key-forming contexts only, sorted.
    pub contexts: Vec<(String, String)>,
}

/// A claim's canonical id: hex sha256 of the key's canonical bytes (`$sha256:…`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ClaimId(pub String);

impl ClaimId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn short(&self) -> &str {
        &self.0[..self.0.len().min(12)]
    }
}

impl core::fmt::Display for ClaimId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "sha256:{}", self.0)
    }
}

fn put(out: &mut Vec<u8>, field: &[u8]) {
    out.extend_from_slice(&(field.len() as u32).to_be_bytes());
    out.extend_from_slice(field);
}

impl ClaimKey {
    /// A length-prefixed encoding that does not depend on any serializer's format.
    /// Changing it re-keys every store, which is why `law/claim-key` is frozen.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put(&mut out, b"taggart-key/1");
        put(&mut out, self.subject.as_bytes());
        put(&mut out, self.relation.as_bytes());
        put(&mut out, self.modality.name().as_bytes());
        match &self.object {
            KeyObject::Node(n) => {
                put(&mut out, b"node");
                put(&mut out, n.as_bytes());
            }
            KeyObject::Attr => put(&mut out, b"attr"),
            KeyObject::Value(v) => {
                put(&mut out, b"value");
                put(&mut out, v.as_bytes());
            }
        }
        let mut contexts = self.contexts.clone();
        contexts.sort();
        put(&mut out, &(contexts.len() as u32).to_be_bytes());
        for (k, v) in &contexts {
            put(&mut out, k.as_bytes());
            put(&mut out, v.as_bytes());
        }
        out
    }

    pub fn id(&self) -> ClaimId {
        let digest = Sha256::digest(self.canonical_bytes());
        ClaimId(hex::encode(digest))
    }
}

/// Hex sha256 of arbitrary bytes, as used for artifact fingerprints and revisions.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> ClaimKey {
        ClaimKey {
            subject: "mod:a".into(),
            relation: "REQUIRES".into(),
            modality: Modality::Observed,
            object: KeyObject::Node("cap:x".into()),
            contexts: Vec::new(),
        }
    }

    #[test]
    fn modality_is_part_of_the_key() {
        let mut other = key();
        other.modality = Modality::Empirical;
        assert_ne!(key().id(), other.id());
    }

    #[test]
    fn context_order_does_not_change_the_id() {
        let mut a = key();
        a.contexts = alloc::vec![("b".into(), "2".into()), ("a".into(), "1".into())];
        let mut b = key();
        b.contexts = alloc::vec![("a".into(), "1".into()), ("b".into(), "2".into())];
        assert_eq!(a.id(), b.id());
    }

    #[test]
    fn id_is_stable() {
        assert_eq!(key().id(), key().id());
        assert_eq!(key().id().0.len(), 64);
    }
}
