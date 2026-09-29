//! `law/claim-key` (hook `key`). Frozen: changing it re-keys every store.
//!
//! The key is the subject, the canonical relation (after `ALIAS` and
//! `RENAMED-TO`, so a renamed verb's old and new claims read one series), the
//! modality, the object (or nothing, for a functional attribute), and the
//! key-forming contexts. `kernel` is always key-forming. A subtree scope
//! `path:x/**` keys as its scope node `path:x/`.

use taggart_law_sdk::query;
use taggart_model::io::{KeyInput, KeyOutput};
use taggart_model::term::scope_node;
use taggart_model::{ClaimId, ClaimKey, KeyObject, Term};

/// A node term's canonical text, with a subtree scope written as its scope node.
fn canonical(t: &Term) -> String {
    match t {
        Term::Node(n) => scope_node(n).unwrap_or_else(|_| n.clone()),
        other => other.canonical(),
    }
}

pub fn claim_key(KeyInput { claim }: KeyInput) -> KeyOutput {
    let info = query::relation(&claim.relation);
    let (relation, attribute, functional, mut key_contexts) = match &info {
        Some(i) => (i.canonical.clone(), i.attribute, i.functional, i.key_contexts.clone()),
        None => (claim.relation.clone(), claim.via_has, false, Vec::new()),
    };
    if !key_contexts.iter().any(|k| k == "kernel") {
        key_contexts.push("kernel".into());
    }
    let object = match (attribute, functional) {
        (true, true) => KeyObject::Attr,
        (true, false) => KeyObject::Value(claim.object.canonical()),
        _ => KeyObject::Node(canonical(&claim.object)),
    };
    let contexts = claim.contexts.iter().filter(|(k, _)| key_contexts.contains(k)).cloned().collect();
    let key = ClaimKey { subject: canonical(&claim.subject), relation, modality: claim.modality, object, contexts };
    let id: ClaimId = key.id();
    KeyOutput { key, id }
}
