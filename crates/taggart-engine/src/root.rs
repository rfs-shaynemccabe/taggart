//! The law root (runner plan 4b): a merkle root over the active laws.
//!
//! There is one leaf per active law, sorted by label, committing to its
//! fingerprint, conformance suite, ABI, lineage and requirements. Hashing
//! follows RFC 6962: a leaf is `sha256(0x00 || canonical JSON)`, a node
//! `sha256(0x01 || left || right)`, and a tree of n leaves splits at the
//! largest power of two below n, so an ordered set has one shape and the
//! empty set a fixed hash. A root that differs is traced to the law whose
//! leaf differs ([`Root::diff`]), and one law's place in a root is shown by
//! an inclusion proof that needs no other leaf ([`verify`]).

use std::fmt;

use sha2::{Digest, Sha256};
use taggart_model::{Modality, Term, Write, STORE_SCOPE, SYSTEM_PRINCIPAL};
use taggart_ports::{Backend, LogPort, LogRecord};
pub use taggart_ports::LawLeaf;

use crate::schema::hex_of;
use crate::Engine;

type Hash = [u8; 32];

fn leaf_hash(leaf: &LawLeaf) -> Hash {
    let json = serde_json::to_vec(leaf).expect("a leaf serializes");
    let mut h = Sha256::new();
    h.update([0u8]);
    h.update(&json);
    h.finalize().into()
}

fn node_hash(left: &Hash, right: &Hash) -> Hash {
    let mut h = Sha256::new();
    h.update([1u8]);
    h.update(left);
    h.update(right);
    h.finalize().into()
}

/// The largest power of two strictly below `n` (n > 1).
fn split(n: usize) -> usize {
    let mut k = 1;
    while k << 1 < n {
        k <<= 1;
    }
    k
}

fn mth(leaves: &[Hash]) -> Hash {
    match leaves.len() {
        0 => Sha256::digest([]).into(),
        1 => leaves[0],
        n => {
            let k = split(n);
            node_hash(&mth(&leaves[..k]), &mth(&leaves[k..]))
        }
    }
}

/// RFC 6962 PATH(m, D[n]): the sibling hashes from leaf m up to the root.
fn path(m: usize, leaves: &[Hash]) -> Vec<Hash> {
    let n = leaves.len();
    if n <= 1 {
        return Vec::new();
    }
    let k = split(n);
    if m < k {
        let mut p = path(m, &leaves[..k]);
        p.push(mth(&leaves[k..]));
        p
    } else {
        let mut p = path(m - k, &leaves[k..]);
        p.push(mth(&leaves[..k]));
        p
    }
}

/// The law set a store runs, as one hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root {
    /// Hex sha256.
    pub hash: String,
    /// Sorted by label.
    pub leaves: Vec<LawLeaf>,
}

/// One law's place in a root: its index, the tree size, and the sibling
/// hashes from its leaf up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    pub index: usize,
    pub size: usize,
    pub path: Vec<Hash>,
}

impl Proof {
    /// The path as hex, leaf end first.
    pub fn hex(&self) -> Vec<String> {
        self.path.iter().map(hex::encode).collect()
    }
}

/// How one law's leaf differs between two roots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeafDiff {
    Added { label: String },
    Removed { label: String },
    Changed { label: String, field: &'static str, from: String, to: String },
}

impl LeafDiff {
    pub fn label(&self) -> &str {
        match self {
            LeafDiff::Added { label } | LeafDiff::Removed { label } | LeafDiff::Changed { label, .. } => label,
        }
    }
}

fn short(fp: &str) -> String {
    if fp.len() > 12 {
        format!("sha256:{}…", &fp[..12])
    } else if fp.is_empty() {
        "none".into()
    } else {
        format!("sha256:{fp}")
    }
}

impl fmt::Display for LeafDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeafDiff::Added { label } => write!(f, "{label}: added"),
            LeafDiff::Removed { label } => write!(f, "{label}: removed"),
            LeafDiff::Changed { label, field, from, to } if matches!(*field, "fingerprint" | "conformance") => {
                write!(f, "{label}: {field} {} -> {}", short(from), short(to))
            }
            LeafDiff::Changed { label, field, from, to } => write!(f, "{label}: {field} {from} -> {to}"),
        }
    }
}

impl Root {
    pub fn new(mut leaves: Vec<LawLeaf>) -> Root {
        leaves.sort_by(|a, b| a.label.cmp(&b.label));
        leaves.dedup_by(|a, b| a.label == b.label);
        let hashes: Vec<Hash> = leaves.iter().map(leaf_hash).collect();
        Root { hash: hex::encode(mth(&hashes)), leaves }
    }

    /// What changed from `self` to `other`, law by law.
    pub fn diff(&self, other: &Root) -> Vec<LeafDiff> {
        let mut out = Vec::new();
        for a in &self.leaves {
            match other.leaves.iter().find(|b| b.label == a.label) {
                None => out.push(LeafDiff::Removed { label: a.label.clone() }),
                Some(b) => out.extend(changes(a, b)),
            }
        }
        for b in &other.leaves {
            if !self.leaves.iter().any(|a| a.label == b.label) {
                out.push(LeafDiff::Added { label: b.label.clone() });
            }
        }
        out.sort_by(|x, y| x.label().cmp(y.label()));
        out
    }

    pub fn leaf(&self, label: &str) -> Option<&LawLeaf> {
        self.leaves.iter().find(|l| l.label == label)
    }

    /// An inclusion proof for one law.
    pub fn proof(&self, label: &str) -> Option<Proof> {
        let index = self.leaves.iter().position(|l| l.label == label)?;
        let hashes: Vec<Hash> = self.leaves.iter().map(leaf_hash).collect();
        Some(Proof { index, size: hashes.len(), path: path(index, &hashes) })
    }
}

fn changes(a: &LawLeaf, b: &LawLeaf) -> Vec<LeafDiff> {
    let label = || a.label.clone();
    let opt = |o: &Option<String>| o.clone().unwrap_or_default();
    let list = |l: &[String]| l.join(", ");
    let mut out = Vec::new();
    let mut field = |field: &'static str, from: String, to: String| {
        if from != to {
            out.push(LeafDiff::Changed { label: label(), field, from, to });
        }
    };
    field("fingerprint", a.fingerprint.clone(), b.fingerprint.clone());
    field("conformance", opt(&a.conformance), opt(&b.conformance));
    field("abi", opt(&a.abi), opt(&b.abi));
    field("supersedes", list(&a.supersedes), list(&b.supersedes));
    field("requires", list(&a.requires), list(&b.requires));
    out
}

/// Whether `leaf` is in the tree whose root is `root` (hex), by its proof
/// alone.
pub fn verify(root: &str, leaf: &LawLeaf, proof: &Proof) -> bool {
    fn walk(m: usize, n: usize, hash: Hash, path: &[Hash]) -> Option<Hash> {
        if n <= 1 {
            return path.is_empty().then_some(hash);
        }
        let (sibling, rest) = path.split_last()?;
        let k = split(n);
        if m < k {
            walk(m, k, hash, rest).map(|h| node_hash(&h, sibling))
        } else {
            walk(m - k, n - k, hash, rest).map(|h| node_hash(sibling, &h))
        }
    }
    proof.index < proof.size && walk(proof.index, proof.size, leaf_hash(leaf), &proof.path).is_some_and(|h| hex::encode(h) == root)
}

impl<B: Backend> Engine<B> {
    /// The root over the laws declared now, whether or not recorded.
    fn current_root(&self) -> Root {
        let leaves = self.laws.values().filter_map(|l| {
            let pin = l.def.pin.as_ref().ok()?;
            Some(LawLeaf {
                label: l.def.label.clone(),
                fingerprint: pin.fingerprint.clone(),
                conformance: l.def.conformance.clone(),
                abi: l.def.abi.clone(),
                supersedes: l.def.supersedes.clone(),
                requires: l.def.requires.clone(),
            })
        });
        Root::new(leaves.collect())
    }

    /// Logs the law root when it changed. A fixture store records none.
    pub(crate) fn record_root(&mut self) {
        if !self.conformance {
            return;
        }
        let root = self.current_root();
        let prev = self.roots.last().map(|r| r.hash.clone());
        if prev.as_deref() == Some(root.hash.as_str()) {
            return;
        }
        let _ = self.stores.log.append(LogRecord::Laws { root: root.hash.clone(), prev, leaves: root.leaves.clone() });
        self.roots.push(root);
    }

    /// The law root the store runs.
    pub fn root(&self) -> Root {
        self.roots.last().cloned().unwrap_or_else(|| self.current_root())
    }

    /// Every law root the store has recorded, oldest first.
    pub fn roots(&self) -> &[Root] {
        &self.roots
    }

    /// `law/root` at genesis: the first `system:principal X MUST OWNS store`
    /// must cite the root the store runs as `@kernel-root`. The reasons it
    /// is rejected, if it is.
    pub(crate) fn root_check(&self, write: &Write, relation: &str) -> Option<Vec<String>> {
        let c = &write.claim;
        let genesis = self.conformance
            && !write.retract
            && write.source == SYSTEM_PRINCIPAL
            && relation == "OWNS"
            && c.modality == Modality::Must
            && c.object == Term::node(STORE_SCOPE);
        if !genesis || self.stores.log.since(0).iter().any(|(_, r)| matches!(r, LogRecord::Genesis { .. })) {
            return None;
        }
        let root = self.root();
        let Some(cited) = c.context("kernel-root").map(hex_of) else {
            return Some(vec![format!("the genesis claim cites no law root; the store runs @kernel-root:{}", root.hash)]);
        };
        if cited == root.hash {
            return None;
        }
        let mut why = vec![format!("the genesis claim cites law root sha256:{cited}, but the store runs sha256:{}", root.hash)];
        match self.roots.iter().find(|r| r.hash == cited) {
            Some(old) => why.extend(old.diff(&root).iter().map(|d| format!("law root differs at {d}"))),
            None => why.push(format!("sha256:{cited} is not a law root this store has held")),
        }
        Some(why)
    }

    /// `law/root` on a log: each `Laws` record hashes to its leaves, links to
    /// the one before, and matches the root the store held at that point.
    /// What differs, naming the law.
    pub fn verify_roots<'a>(&self, records: impl IntoIterator<Item = &'a LogRecord>) -> Vec<String> {
        let mut out = Vec::new();
        let mut prev: Option<String> = None;
        let mut n = 0;
        for record in records {
            let LogRecord::Laws { root, prev: linked, leaves } = record else { continue };
            let recomputed = Root::new(leaves.clone());
            if recomputed.hash != *root {
                out.push(format!("the law root sha256:{root} does not hash to its leaves (sha256:{})", recomputed.hash));
            }
            if *linked != prev {
                let name = |h: &Option<String>| h.as_ref().map_or("none".to_string(), |h| format!("sha256:{h}"));
                out.push(format!("the law root sha256:{root} links to {}, not {}", name(linked), name(&prev)));
            }
            match self.roots.get(n) {
                Some(held) => out.extend(held.diff(&recomputed).iter().map(|d| format!("law root differs at {d}"))),
                None => out.push(format!("the law root sha256:{root} is not one this store held")),
            }
            prev = Some(root.clone());
            n += 1;
        }
        if n < self.roots.len() {
            out.push(format!("the log records {n} law roots; the store held {}", self.roots.len()));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(label: &str, fp: char) -> LawLeaf {
        LawLeaf {
            label: label.into(),
            fingerprint: fp.to_string().repeat(64),
            conformance: None,
            abi: None,
            supersedes: vec![],
            requires: vec![],
        }
    }

    fn leaves(n: usize) -> Vec<LawLeaf> {
        (0..n).map(|i| leaf(&format!("law/{i:02}"), char::from_digit((i % 16) as u32, 16).unwrap())).collect()
    }

    #[test]
    fn the_root_is_the_rfc_6962_hash_and_ignores_order() {
        assert_eq!(Root::new(vec![]).hash, hex::encode(Sha256::digest([])));
        let one = leaf("law/a", 'a');
        assert_eq!(Root::new(vec![one.clone()]).hash, hex::encode(leaf_hash(&one)));
        let mut l = leaves(5);
        let root = Root::new(l.clone());
        l.reverse();
        assert_eq!(Root::new(l).hash, root.hash, "sorted by label");
        let h: Vec<Hash> = root.leaves.iter().map(leaf_hash).collect();
        let expect = node_hash(&node_hash(&node_hash(&h[0], &h[1]), &node_hash(&h[2], &h[3])), &h[4]);
        assert_eq!(root.hash, hex::encode(expect), "splits at the largest power of two below n");
    }

    #[test]
    fn a_diff_names_the_law_that_changed() {
        let a = Root::new(leaves(3));
        let mut changed = leaves(3);
        changed[1].fingerprint = "f".repeat(64);
        changed.push(leaf("law/new", 'e'));
        changed.remove(0);
        let b = Root::new(changed);
        let d = a.diff(&b);
        assert_eq!(d.len(), 3, "{d:?}");
        assert_eq!(d[0], LeafDiff::Removed { label: "law/00".into() });
        assert_eq!(d[1].to_string(), "law/01: fingerprint sha256:111111111111… -> sha256:ffffffffffff…");
        assert_eq!(d[2], LeafDiff::Added { label: "law/new".into() });
        assert!(a.diff(&a).is_empty());
    }

    #[test]
    fn inclusion_proofs_verify_and_fail_for_a_tampered_leaf() {
        for n in 1..=9 {
            let root = Root::new(leaves(n));
            for l in &root.leaves {
                let p = root.proof(&l.label).unwrap();
                assert!(verify(&root.hash, l, &p), "n={n} {}", l.label);
                let mut t = l.clone();
                t.fingerprint = "9".repeat(64);
                assert!(!verify(&root.hash, &t, &p), "n={n}: a tampered leaf fails");
                if n > 1 {
                    let wrong = Proof { index: (p.index + 1) % n, ..p.clone() };
                    assert!(!verify(&root.hash, l, &wrong), "n={n}: at another index it fails");
                }
            }
        }
    }
}
