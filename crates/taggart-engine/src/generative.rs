//! Generative derivation (kernel/generative, ARCHITECTURE 5.2 to 5.5).
//!
//! Taggart generates nothing. A rule head that calls a mode,
//! `derive(recipe/r, Out, In)`, concludes `Out DERIVES-FROM In @recipe:r`
//! like any other head, so support, `BECAUSE`, retraction and replay are the
//! rule machinery's. From those claims the engine computes, for each derived
//! node:
//!
//! - its basis inputs: the inputs themselves, or for a fold (`Acc, Member ->
//!   Acc`) at most `branching` children of a reduction tree, a k-ary trie
//!   over member hashes whose interior nodes are `Out/t:<digits>`;
//! - each input's revision: a derived input's effective revision (the latest
//!   refresh whose content changed, past the recipe's cutoff), a base
//!   input's latest `SETTLED` revision, or its head;
//! - its basis: `hash(recipe hash, each input's read projection)`;
//! - its level (0 for a base node, one above its inputs, and for a fold one
//!   above its members) against the recipe's range and `store HAS max-level:`;
//! - and, from its live `REFRESHES` claims, its freshness, which
//!   `law/freshness` decides.
//!
//! After each settle, a node whose contract became offered, or moved to a
//! new basis, queues a `became stale` event for the producers matching its
//! recipe. `law/refresh` admits a refresh; this module only answers its
//! queries.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use taggart_host::entry;
use taggart_model::generative::{self as g, Cutoff, Level, Read, Signature};
use taggart_model::io::{FreshnessInput, FreshnessOutput, ParseInput, ParseOutput, RefreshView, RevPoint};
use taggart_model::query::{FreshnessInfo, RevisionCheck};
use taggart_model::{codec, sha256_hex, Claim, ClaimId, Modality, Term, Write};
use taggart_ports::{Assertion, Backend, BlobPort, FactPort, LogPort, ProjectionPort, QueuePort, SupportKind};

use crate::react::{stale_queue, StaleEvent};
use crate::schema::{self, ClaimView};
use crate::{Engine, EngineError, ExtractorRun, SubmitOutcome};

pub(crate) const REFRESHES: &str = "REFRESHES";
pub(crate) const DERIVES_FROM: &str = "DERIVES-FROM";
/// Writes the interior nodes of reduction trees.
pub(crate) const GENERATIVE: &str = "engine:generative";
const RECIPE: &str = "Recipe";
const FN_MODE: &str = "FnMode";
/// A rough token count: bytes over four.
const BYTES_PER_TOKEN: usize = 4;
/// What `embedding-check` shows a law of a revision's content.
const CHECK_CONTENT_CAP: usize = 64 * 1024;
/// What the embedder reads of one text.
const EMBED_CAP: usize = 16 * 1024;
/// The widest reduction tree: digits are base-36 characters.
const MAX_BRANCHING: u32 = 36;

/// Answers conformance fixtures give kernel/generative's queries.
#[derive(Clone, Default)]
pub(crate) struct Stubs {
    pub freshness: BTreeMap<String, FreshnessInfo>,
    pub checks: BTreeMap<(String, String), RevisionCheck>,
    pub loads: BTreeMap<String, u32>,
}

type Derivations = Arc<BTreeMap<String, Derived>>;
/// The derived nodes reading each input.
type Readers = Arc<HashMap<String, BTreeSet<String>>>;
type Recipes = HashMap<String, Result<Recipe, String>>;

/// kernel/generative's working state. The caches are keyed by content or
/// by log head, so a fork or a replay computes the same answers.
#[derive(Clone, Default)]
pub(crate) struct State {
    /// Content vectors by text hash, for the embedder in use.
    pub vectors: RefCell<HashMap<String, Vec<f32>>>,
    signatures: RefCell<HashMap<String, Result<Signature, String>>>,
    verdicts: RefCell<HashMap<String, FreshnessOutput>>,
    /// Derived nodes, and the derived nodes reading each input, at a
    /// structure generation.
    derived: RefCell<Option<(u64, Derivations, Readers)>>,
    /// Recipes by name, at a structure generation.
    recipes: RefCell<(u64, Recipes)>,
    /// Whether each derived node's contract was offered, and at which basis,
    /// when the engine last looked: a change queues `became stale`.
    last: BTreeMap<String, (bool, String)>,
    /// Nodes a commit, a revision or a change of liveness named since the
    /// last pass: derived nodes reading them are looked at again.
    pub touched: BTreeSet<String>,
    /// A declaration or a derivation changed since the last pass: every
    /// derived node is looked at again.
    pub structure: bool,
    /// Bumped with each structure change; the caches above are keyed by it.
    generation: u64,
    /// A pass has run: until then every one is full.
    passed: bool,
    /// `last` was seeded on reopening and no pass has run since: a change
    /// of embedder seeds it again.
    pub reseed: bool,
    /// Check each incremental pass against a full one (tests).
    pub verify: bool,
    /// Interior tree nodes engine:generative declared, by node.
    trees: BTreeMap<String, String>,
    trees_loaded: bool,
    /// Refreshes proposed, by day and principal.
    pub loads: BTreeMap<(u64, String), u32>,
    pub stubs: Stubs,
}

/// One basis input: its revision, with content cut at the recipe's input limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshInput {
    pub node: String,
    pub rev: String,
    pub content: Vec<u8>,
    pub truncated: bool,
}

/// A relation an `analyze` producer may write, as its grants allow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VocabularyEntry {
    pub relation: String,
    pub gloss: Option<String>,
    pub domain: Vec<String>,
    pub range: Vec<String>,
    pub modalities: Vec<String>,
}

/// A derived node that is stale or missing, and what refreshing it takes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshContract {
    pub producer: String,
    pub node: String,
    /// The node's head revision, the parent of a refresh.
    pub head: Option<String>,
    pub recipe: String,
    pub mode: String,
    pub spec: String,
    pub output: Option<String>,
    pub schema: Option<String>,
    pub prompt: Option<String>,
    pub basis: String,
    pub inputs: Vec<RefreshInput>,
    pub input_cap: Option<u32>,
    pub vocabulary: Vec<VocabularyEntry>,
    pub known: String,
}

/// A recipe's contract, as its declarations state it.
#[derive(Clone, Debug)]
pub(crate) struct Recipe {
    pub label: String,
    pub mode: String,
    pub spec: String,
    pub signature: Signature,
    pub output: String,
    pub reads: Vec<Read>,
    pub input_cap: Option<u32>,
    pub level: Option<Level>,
    pub fanout: Option<u32>,
    pub branching: u32,
    pub cutoff: Cutoff,
    /// The prompt's text, or why it is not available.
    pub prompt: Option<Result<String, String>>,
    pub schema: Option<String>,
    pub hash: String,
    /// A curried recipe's bound node (`HAS binds:`): its base's first input,
    /// read before the inputs a rule gives.
    pub bound: Option<String>,
}

/// A derived node: a rule's output, or an interior node of a fold's tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Derived {
    pub node: String,
    pub recipe: String,
    /// The basis inputs: the inputs, or a fold node's children.
    pub inputs: Vec<String>,
    /// A fold's members under this node; empty otherwise.
    pub members: Vec<String>,
    /// The rule deriving it declares `HAS pins: inputs`.
    pub pinned: bool,
    /// The fold root, for an interior node.
    pub root: Option<String>,
}

/// One input as a basis reads it.
#[derive(Clone, Debug)]
struct InputRead {
    node: String,
    rev: Option<String>,
    text: String,
}

#[derive(Clone, Debug)]
struct Basis {
    hash: String,
    inputs: Vec<InputRead>,
    waiting: Vec<String>,
    level: u32,
}

fn short(hex: &str) -> &str {
    &hex[..hex.len().min(12)]
}

fn cap_text(text: &str, bytes: usize) -> (&str, bool) {
    if text.len() <= bytes {
        return (text, false);
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

/// A trie digit: base-36, one character per level.
fn digit(d: u32) -> char {
    std::char::from_digit(d, 36).unwrap_or('z')
}

impl<B: Backend> Engine<B> {
    /// kernel/generative is installed: `Recipe` is a type.
    pub(crate) fn generative_installed(&self) -> bool {
        schema::types(&self.view(), RECIPE).iter().any(|t| t == "Type")
    }

    /// A rule head calling `name(…)` declares a derivation.
    pub(crate) fn is_fn_mode(&self, name: &str) -> bool {
        schema::types(&self.view(), name).iter().any(|t| t == FN_MODE)
    }

    /// A signature through `grammar/signature`, memoized by text.
    fn signature(&self, text: &str) -> Result<Signature, String> {
        if let Some(s) = self.gen.signatures.borrow().get(text) {
            return s.clone();
        }
        let parsed = self
            .computing::<entry::Parse>(Some("signature"), &ParseInput { part: "signature".into(), text: text.into() })
            .and_then(|out| match out {
                ParseOutput::Claims(cs) => {
                    let attr = |name: &str| -> Vec<String> {
                        cs.iter().filter(|c| c.claim.relation == name).map(|c| schema::text(&c.claim.object)).collect()
                    };
                    let output = attr("output").into_iter().next().ok_or("grammar/signature named no output")?;
                    Ok(Signature { inputs: attr("input"), output })
                }
                ParseOutput::Error(f) => Err(f.message),
                ParseOutput::Rule(_) => Err("grammar/signature returned a rule".into()),
            });
        self.gen.signatures.borrow_mut().insert(text.to_string(), parsed.clone());
        parsed
    }

    /// A blob's text, from `blob:sha256:HEX` or `…@sha256:HEX`.
    fn pinned_text(&self, spec: &str) -> Result<String, String> {
        let hex = spec.rsplit_once("sha256:").map(|(_, h)| h.trim().to_ascii_lowercase()).ok_or_else(|| format!("`{spec}` pins no sha256"))?;
        let bytes = self.stores.blobs.get(&hex).ok_or_else(|| format!("sha256:{} is not in the store", short(&hex)))?;
        String::from_utf8(bytes).map_err(|_| format!("sha256:{} is not UTF-8 text", short(&hex)))
    }

    /// A recipe as its declarations state it now, memoized until they may
    /// have changed.
    pub(crate) fn recipe(&self, label: &str) -> Result<Recipe, String> {
        let generation = self.gen.generation;
        let mut memo = self.gen.recipes.borrow_mut();
        if memo.0 != generation {
            *memo = (generation, HashMap::new());
        }
        if let Some(r) = memo.1.get(label) {
            return r.clone();
        }
        drop(memo);
        let r = self.compute_recipe(label);
        self.gen.recipes.borrow_mut().1.insert(label.to_string(), r.clone());
        r
    }

    fn compute_recipe(&self, label: &str) -> Result<Recipe, String> {
        let view = self.view();
        if !schema::types(&view, label).iter().any(|t| t == RECIPE) {
            return Err(format!("{label} is not a declared Recipe"));
        }
        let latest = |name: &str| schema::latest_attr(&view, label, name);
        if let Some(base) = latest("curries") {
            return self.curried(label, &base, latest("binds"));
        }
        let mode = latest("mode").ok_or_else(|| format!("{label} declares no mode"))?;
        let spec = latest("spec").ok_or_else(|| format!("{label} declares no spec"))?;
        let spec = if spec.starts_with("blob:") { self.pinned_text(&spec).map_err(|e| format!("{label}'s spec: {e}"))? } else { spec };
        let sig_text = latest("signature").ok_or_else(|| format!("{label} declares no signature"))?;
        let signature = self.signature(&sig_text).map_err(|e| format!("{label}: {e}"))?;
        let output = latest("output").unwrap_or_else(|| signature.output.clone());
        let reads_text: Vec<String> = schema::attr_values(&view, label, "reads");
        let mut reads = Vec::new();
        for r in &reads_text {
            reads.extend(g::parse_reads(r).map_err(|e| format!("{label}: {e}"))?);
        }
        if reads.is_empty() {
            reads.push(Read::Content);
        }
        let input_cap = latest("input-cap").map(|t| g::parse_tokens(&t)).transpose().map_err(|e| format!("{label}: {e}"))?;
        let level = latest("level").map(|t| g::parse_level(&t)).transpose().map_err(|e| format!("{label}: {e}"))?;
        let number = |name: &str| latest(name).and_then(|t| t.trim().parse::<u32>().ok());
        let cutoff = latest("cutoff").map(|t| g::parse_cutoff(&t)).transpose().map_err(|e| format!("{label}: {e}"))?.unwrap_or_default();
        let prompt = latest("prompt").map(|p| match schema::latest_attr(&view, &p, "text") {
            None => Err(format!("prompt {p} has no text")),
            Some(spec) => self.pinned_text(&spec).map_err(|e| format!("prompt {p}'s text {e}")),
        });
        let schema = schema::latest_attr(&view, &output, "schema");
        let mut sorted = reads_text.clone();
        sorted.sort();
        let prompt_hash = match &prompt {
            Some(Ok(t)) => sha256_hex(t.as_bytes()),
            _ => String::new(),
        };
        let hashed = [
            label.to_string(),
            mode.clone(),
            spec.clone(),
            sig_text,
            output.clone(),
            sorted.join("\u{1f}"),
            latest("input-cap").unwrap_or_default(),
            latest("branching").unwrap_or_default(),
            schema.clone().unwrap_or_default(),
            prompt_hash,
        ]
        .join("\u{1e}");
        Ok(Recipe {
            label: label.to_string(),
            mode,
            spec,
            output,
            reads,
            input_cap,
            level,
            fanout: number("fanout"),
            branching: number("branching").unwrap_or(2).clamp(2, MAX_BRANCHING),
            cutoff,
            prompt,
            schema,
            hash: sha256_hex(hashed.as_bytes()),
            signature,
            bound: None,
        })
    }

    /// A partially applied recipe (ARCHITECTURE 5.5): `base` with its first input
    /// bound to `bound`. It is the base's contract over one input fewer, and
    /// its hash is the base's and the bound node's, whose revision then
    /// enters each basis as the first input read.
    fn curried(&self, label: &str, base: &str, bound: Option<String>) -> Result<Recipe, String> {
        let bound = bound.ok_or_else(|| format!("{label} curries {base} and binds nothing"))?;
        if schema::latest_attr(&self.view(), base, "curries").is_some() {
            return Err(format!("{label} curries {base}, which is itself curried"));
        }
        let mut r = self.recipe(base).map_err(|e| format!("{label} curries {base}: {e}"))?;
        if r.signature.is_fold() || r.signature.inputs.len() < 2 {
            return Err(format!("{label} curries {base}, which takes no input to spare"));
        }
        r.signature.inputs.remove(0);
        r.hash = sha256_hex(format!("{}\u{1e}{bound}", r.hash).as_bytes());
        r.label = label.to_string();
        r.bound = Some(bound);
        Ok(r)
    }

    // ------------------------------------------------------------ derived nodes

    /// Every derived node, from live `DERIVES-FROM` claims, with fan-out
    /// applied and folds expanded into their trees. Cached until a
    /// declaration or a derivation changes.
    pub(crate) fn derivations(&self) -> Derivations {
        self.derived_with_readers().0
    }

    /// [`Engine::derivations`], and the derived nodes reading each input.
    fn derived_with_readers(&self) -> (Derivations, Readers) {
        let generation = self.gen.generation;
        if let Some((at, d, r)) = self.gen.derived.borrow().as_ref() {
            if *at == generation {
                return (d.clone(), r.clone());
            }
        }
        let d = self.compute_derivations();
        let mut readers: HashMap<String, BTreeSet<String>> = HashMap::new();
        for x in d.values() {
            let bound = self.recipe(&x.recipe).ok().and_then(|r| r.bound);
            for i in bound.iter().chain(&x.inputs) {
                readers.entry(i.clone()).or_default().insert(x.node.clone());
            }
        }
        let (d, r) = (Arc::new(d), Arc::new(readers));
        *self.gen.derived.borrow_mut() = Some((generation, d.clone(), r.clone()));
        (d, r)
    }

    /// Notes what a claim's change may re-base: the nodes it names, or, for
    /// a declaration or a derivation, every derived node.
    pub(crate) fn touch_claim(&mut self, relation: &str, claim: &Claim, anchor: Option<&str>) {
        if relation == DERIVES_FROM || claim.modality.is_normative() {
            self.restructure();
        }
        self.gen.touched.insert(claim.subject_id());
        if let Some(o) = claim.object.as_node() {
            self.gen.touched.insert(o.to_string());
        }
        if let Some((node, _)) = anchor.and_then(|a| a.rsplit_once('@')) {
            self.gen.touched.insert(node.to_string());
        }
    }

    /// [`Engine::touch_claim`] for a stored claim.
    pub(crate) fn touch_id(&mut self, id: &ClaimId) {
        if let Some(s) = self.stores.facts.claim(id) {
            self.touch_claim(&s.key.relation, &s.claim, None);
        }
    }

    /// Every derived node needs looking at again, and the caches keyed by
    /// the store's declarations are dropped.
    pub(crate) fn restructure(&mut self) {
        self.gen.structure = true;
        self.gen.generation += 1;
    }

    /// Whether the generative pass has anything to look at.
    pub(crate) fn generative_due(&self) -> bool {
        self.gen.structure || !self.gen.touched.is_empty()
    }

    fn compute_derivations(&self) -> BTreeMap<String, Derived> {
        let view = self.view();
        // (recipe, out) -> [(input, confidence)], and the rules deriving each out.
        let mut edges: BTreeMap<(String, String), Vec<(String, u16)>> = BTreeMap::new();
        let mut pinned: BTreeSet<String> = BTreeSet::new();
        for id in self.stores.facts.with_relation(DERIVES_FROM) {
            let Some(s) = self.usable(&id) else { continue };
            let Some(recipe) = s.claim.context("recipe").map(str::to_string) else { continue };
            let out = s.claim.subject_id();
            let confidence = s.claim.confidence.unwrap_or(taggart_model::FULL_CONFIDENCE);
            for sup in self.stores.facts.supports(&id) {
                if sup.kind == SupportKind::Derivation
                    && schema::attr_values(&view, &sup.via, "pins").iter().any(|p| p.trim() == "inputs")
                {
                    pinned.insert(out.clone());
                }
            }
            edges.entry((recipe, out)).or_default().push((s.claim.object_id(), confidence));
        }
        let mut recipes: BTreeMap<String, Option<Recipe>> = BTreeMap::new();
        for (r, _) in edges.keys() {
            recipes.entry(r.clone()).or_insert_with(|| self.recipe(r).ok());
        }
        // Fan-out: an input feeds at most `fanout` outputs of one recipe, the
        // most confident first, then by id.
        let mut feeds: BTreeMap<(String, String), Vec<(u16, String)>> = BTreeMap::new();
        for ((r, out), ins) in &edges {
            for (i, c) in ins {
                feeds.entry((r.clone(), i.clone())).or_default().push((*c, out.clone()));
            }
        }
        let mut dropped: BTreeSet<(String, String, String)> = BTreeSet::new();
        for ((r, i), outs) in &mut feeds {
            let Some(b) = recipes.get(r).and_then(|x| x.as_ref()).and_then(|x| x.fanout) else { continue };
            outs.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            for (_, out) in outs.iter().skip(b as usize) {
                dropped.insert((r.clone(), out.clone(), i.clone()));
            }
        }
        let mut out: BTreeMap<String, Derived> = BTreeMap::new();
        for ((r, node), ins) in edges {
            if out.contains_key(&node) {
                continue;
            }
            let mut inputs: Vec<String> =
                ins.into_iter().map(|(i, _)| i).filter(|i| !dropped.contains(&(r.clone(), node.clone(), i.clone()))).collect();
            inputs.sort();
            inputs.dedup();
            if inputs.is_empty() {
                continue;
            }
            let fold = recipes.get(&r).and_then(|x| x.as_ref()).filter(|x| x.signature.is_fold()).map(|x| x.branching);
            let pinned = pinned.contains(&node);
            match fold {
                Some(k) => self.expand_fold(&node, &r, inputs, k, pinned, &mut out),
                None => {
                    out.insert(node.clone(), Derived { node, recipe: r, inputs, members: Vec::new(), pinned, root: None });
                }
            }
        }
        out
    }

    /// A fold's reduction tree: members sorted by hash, split by one hash
    /// digit per level until each node has at most `k` children. A group
    /// of one is the member itself.
    fn expand_fold(&self, root: &str, recipe: &str, members: Vec<String>, k: u32, pinned: bool, out: &mut BTreeMap<String, Derived>) {
        let mut hashed: Vec<(Vec<u8>, String)> =
            members.into_iter().map(|m| (hex::decode(sha256_hex(m.as_bytes())).unwrap_or_default(), m)).collect();
        hashed.sort();
        fn build(
            node: &str,
            root: &str,
            prefix: &str,
            depth: usize,
            group: &[(Vec<u8>, String)],
            k: u32,
            recipe: &str,
            pinned: bool,
            out: &mut BTreeMap<String, Derived>,
        ) {
            let members: Vec<String> = group.iter().map(|(_, m)| m.clone()).collect();
            let inputs = if group.len() <= k as usize || depth >= 32 {
                members.clone()
            } else {
                let mut buckets: BTreeMap<u32, Vec<(Vec<u8>, String)>> = BTreeMap::new();
                for (h, m) in group {
                    buckets.entry(h.get(depth).copied().unwrap_or(0) as u32 % k).or_default().push((h.clone(), m.clone()));
                }
                let mut children = Vec::new();
                for (d, bucket) in buckets {
                    if bucket.len() == 1 {
                        children.push(bucket[0].1.clone());
                        continue;
                    }
                    let p = format!("{prefix}{}", digit(d));
                    let child = format!("{root}/t:{p}");
                    build(&child, root, &p, depth + 1, &bucket, k, recipe, pinned, out);
                    children.push(child);
                }
                children
            };
            out.insert(
                node.to_string(),
                Derived {
                    node: node.to_string(),
                    recipe: recipe.to_string(),
                    inputs,
                    members,
                    pinned,
                    root: (node != root).then(|| root.to_string()),
                },
            );
        }
        build(root, root, "", 0, &hashed, k, recipe, pinned, out);
    }

    /// Live refreshes of a node, oldest first.
    fn refreshes(&self, node: &str) -> Vec<RefreshView> {
        let mut out: Vec<RefreshView> = self
            .stores
            .facts
            .with_object(node, REFRESHES)
            .into_iter()
            .filter_map(|id| {
                let s = self.stores.facts.claim(&id)?;
                if s.key.relation != REFRESHES || s.claim.object_id() != node || !self.stores.projection.is_live(&id) {
                    return None;
                }
                let seq = self.stores.facts.series(&id).iter().rev().find(|a| !a.retracted).map(|a| a.seq)?;
                Some(RefreshView {
                    source: s.claim.subject_id(),
                    basis: s.claim.context("basis").unwrap_or_default().to_string(),
                    rev: s.claim.context("rev").map(str::to_string),
                    seq,
                })
            })
            .collect();
        out.sort_by_key(|r| r.seq);
        out
    }

    fn content_at(&self, node: &str, rev: &str) -> Option<(String, Vec<u8>)> {
        let info = self.stores.log.revision(node, rev)?;
        let bytes = self.stores.blobs.get(&info.revision.content_hash)?;
        Some((info.revision.content_hash, bytes))
    }

    /// A derived node's effective revision: the latest refresh whose content
    /// changed from the one before it by the recipe's cutoff.
    fn effective_rev(&self, node: &str, cutoff: Cutoff) -> Option<String> {
        let mut eff: Option<(String, String, Vec<u8>)> = None;
        for r in self.refreshes(node) {
            let Some(rev) = r.rev else { continue };
            let Some((hash, bytes)) = self.content_at(node, &rev) else { continue };
            let moved = match &eff {
                None => true,
                Some((_, h, _)) if *h == hash => false,
                Some((_, _, prev)) => match cutoff.epsilon {
                    Some(eps) => self
                        .cosine(&String::from_utf8_lossy(prev), &String::from_utf8_lossy(&bytes))
                        .is_none_or(|c| 1000 - c > eps),
                    None => true,
                },
            };
            if moved {
                eff = Some((rev, hash, bytes));
            }
        }
        eff.map(|(rev, _, _)| rev)
    }

    /// A base node's revision for a basis: its latest `SETTLED` revision,
    /// or its head.
    fn settled_rev(&self, node: &str) -> Option<String> {
        let settled = self
            .stores
            .facts
            .with_object(node, "SETTLED")
            .into_iter()
            .filter_map(|id| self.usable(&id))
            .filter(|s| s.key.relation == "SETTLED" && s.claim.object_id() == node)
            .filter_map(|s| {
                let rev = s.claim.context("rev")?.to_string();
                let seq = self.stores.log.revision(node, &rev)?.seq;
                Some((seq, rev))
            })
            .max();
        settled.map(|(_, r)| r).or_else(|| self.stores.log.head_revision(node).map(|h| h.revision.rev))
    }

    /// True when the claim is only a finding of `derived`: its last analyze
    /// refresh reported it, no other run did, and no other source asserts it.
    fn found_by(&self, id: &ClaimId, derived: &str) -> bool {
        let Some(runs) = self.emitters.get(id) else { return false };
        let mut finders = BTreeSet::new();
        for (source, node) in runs {
            if node != derived {
                return false;
            }
            finders.insert(source.as_str());
        }
        let mut latest: BTreeMap<String, Assertion> = BTreeMap::new();
        for a in self.stores.facts.series(id) {
            latest.insert(a.source.clone(), a);
        }
        !finders.is_empty() && latest.values().filter(|a| !a.retracted).all(|a| finders.contains(a.source.as_str()))
    }

    /// What a recipe reads of one input at one revision, for `derived`,
    /// whose own findings are left out so they cannot stale it.
    fn projection(&self, node: &str, rev: Option<&str>, reads: &[Read], derived: &str) -> String {
        let mut out = String::new();
        for r in reads {
            match r {
                Read::Content => {
                    let text = rev.and_then(|rev| self.content_at(node, rev)).map(|(_, b)| String::from_utf8_lossy(&b).into_owned());
                    out.push_str(&text.unwrap_or_default());
                    out.push('\n');
                }
                Read::Claims(rels) => {
                    let mut lines: Vec<String> = rels
                        .iter()
                        .flat_map(|r| self.stores.facts.with_subject_relation(node, r))
                        .filter_map(|id| self.usable(&id))
                        .filter(|s| s.key.subject == node && rels.iter().any(|r| *r == s.key.relation))
                        .filter(|s| !self.found_by(&s.id, derived))
                        .map(|s| taggart_syntax::print::claim(&s.claim))
                        .collect();
                    lines.sort();
                    lines.dedup();
                    out.push_str(&format!("claims({}):\n", rels.join(", ")));
                    for l in lines {
                        out.push_str(&l);
                        out.push('\n');
                    }
                }
                Read::Attr(a) => {
                    let mut vs = schema::attr_values(&self.view(), node, a);
                    vs.sort();
                    out.push_str(&format!("{a}: {}\n", vs.join(", ")));
                }
            }
        }
        out
    }

    fn level(&self, all: &BTreeMap<String, Derived>, node: &str, seen: &mut BTreeSet<String>) -> u32 {
        let Some(d) = all.get(node) else { return 0 };
        if !seen.insert(node.to_string()) {
            return 0;
        }
        let over = if d.members.is_empty() { &d.inputs } else { &d.members };
        let l = 1 + over.iter().map(|i| self.level(all, i, seen)).max().unwrap_or(0);
        seen.remove(node);
        l
    }

    fn basis(&self, all: &BTreeMap<String, Derived>, d: &Derived, recipe: &Recipe) -> Basis {
        let mut inputs = Vec::new();
        let mut waiting = Vec::new();
        let mut hashed = recipe.hash.clone();
        for i in recipe.bound.iter().chain(&d.inputs) {
            let rev = match all.get(i) {
                Some(input) => {
                    let cutoff = self.recipe(&input.recipe).map(|r| r.cutoff).unwrap_or_default();
                    let rev = self.effective_rev(i, cutoff);
                    if rev.is_none() {
                        waiting.push(i.clone());
                    }
                    rev
                }
                None => self.settled_rev(i),
            };
            let text = self.projection(i, rev.as_deref(), &recipe.reads, &d.node);
            hashed.push_str(&format!("\u{1e}{i}\u{1f}{}", sha256_hex(text.as_bytes())));
            inputs.push(InputRead { node: i.clone(), rev, text });
        }
        let level = self.level(all, &d.node, &mut BTreeSet::new());
        Basis { hash: sha256_hex(hashed.as_bytes()), inputs, waiting, level }
    }

    fn freshness_verdict(&self, input: &FreshnessInput) -> Result<FreshnessOutput, String> {
        let key = sha256_hex(&codec::encode(input));
        if let Some(out) = self.gen.verdicts.borrow().get(&key) {
            return Ok(out.clone());
        }
        let out: FreshnessOutput = self.computing::<entry::Freshness>(Some("freshness"), input)?;
        self.gen.verdicts.borrow_mut().insert(key, out.clone());
        Ok(out)
    }

    /// Why no contract can be offered, whatever the node's state.
    fn blocked_by(&self, recipe: &Recipe, basis: &Basis) -> Vec<String> {
        let mut why = Vec::new();
        if let Some(Err(e)) = &recipe.prompt {
            why.push(format!("{}'s {e}", recipe.label));
        }
        let max = schema::latest_attr(&self.view(), taggart_model::STORE_SCOPE, "max-level").and_then(|t| t.trim().parse::<u32>().ok());
        if let Some(max) = max.filter(|m| basis.level > *m) {
            why.push(format!("level {} is above the store's max-level {max}", basis.level));
        }
        if let Some(Level::Range { to, .. }) = recipe.level {
            if basis.level != to {
                why.push(format!("{} makes level {to} nodes, and this one is level {}", recipe.label, basis.level));
            }
        }
        why
    }

    fn freshness_of(&self, all: &BTreeMap<String, Derived>, d: &Derived) -> (FreshnessInfo, Option<(Recipe, Basis)>) {
        let refreshes = self.refreshes(&d.node);
        let latest = refreshes.last().cloned();
        let recipe = match self.recipe(&d.recipe) {
            Ok(r) => r,
            Err(e) => {
                let info = FreshnessInfo {
                    node: d.node.clone(),
                    recipe: d.recipe.clone(),
                    state: if latest.is_some() { "stale" } else { "missing" }.into(),
                    refreshed: latest,
                    why: vec![e],
                    ..FreshnessInfo::default()
                };
                return (info, None);
            }
        };
        let basis = self.basis(all, d, &recipe);
        let reconstructed = latest.as_ref().and_then(|r| r.rev.as_ref()).is_some_and(|rev| {
            self.stores.facts.with_subject_relation(&d.node, "reconstructs").into_iter().filter_map(|id| self.usable(&id)).any(|s| {
                s.key.subject == d.node && s.claim.via_has && s.key.relation == "reconstructs" && s.claim.context("rev") == Some(rev)
            })
        });
        let tokens = basis.inputs.iter().map(|i| (i.text.len() / BYTES_PER_TOKEN) as u32).max().unwrap_or(0);
        let points: Vec<RevPoint> = basis.inputs.iter().filter_map(|i| Some(RevPoint::new(i.node.clone(), i.rev.clone()?))).collect();
        let input = FreshnessInput {
            node: d.node.clone(),
            recipe: recipe.label.clone(),
            mode: recipe.mode.clone(),
            basis: basis.hash.clone(),
            inputs: points.clone(),
            waiting: basis.waiting.clone(),
            refreshes,
            input_cap: recipe.input_cap,
            input_tokens: tokens,
            pinned: d.pinned,
            reconstructed,
            blocked: self.blocked_by(&recipe, &basis),
        };
        let out = self.freshness_verdict(&input).unwrap_or_else(|e| FreshnessOutput {
            state: if latest.is_some() { "stale" } else { "missing" }.into(),
            offered: false,
            verification_due: false,
            why: vec![e],
        });
        let info = FreshnessInfo {
            node: d.node.clone(),
            recipe: recipe.label.clone(),
            mode: recipe.mode.clone(),
            output: Some(recipe.output.clone()),
            state: out.state,
            basis: basis.hash.clone(),
            inputs: points,
            offered: out.offered,
            verification_due: out.verification_due,
            refreshed: latest,
            why: out.why,
        };
        (info, Some((recipe, basis)))
    }

    /// A derived node's freshness; `None` if no recipe derives it.
    pub fn freshness(&self, node: &str) -> Option<FreshnessInfo> {
        if let Some(s) = self.gen.stubs.freshness.get(node) {
            return Some(s.clone());
        }
        let all = self.derivations();
        let d = all.get(node)?;
        Some(self.freshness_of(&all, d).0)
    }

    /// After each incremental generative pass, check every derived node
    /// against a full pass, and panic on a difference. For tests: it costs
    /// what the incremental pass saves.
    pub fn verify_incremental(&mut self, on: bool) {
        self.gen.verify = on;
    }

    /// Every derived node, in id order.
    pub fn derived_nodes(&self) -> Vec<String> {
        self.derivations().keys().cloned().collect()
    }

    /// Every derived node that is not fresh, with its freshness.
    pub fn stale_nodes(&self) -> Vec<FreshnessInfo> {
        let all = self.derivations();
        all.values().map(|d| self.freshness_of(&all, d).0).filter(|f| f.state != "fresh").collect()
    }

    /// [`Engine::stale_nodes`] a page at a time: of the derived nodes after
    /// `after`, in id order, the first `want` that are not fresh, and
    /// whether one more is left after them.
    pub fn stale_after(&self, after: Option<&str>, want: usize) -> (Vec<FreshnessInfo>, bool) {
        let all = self.derivations();
        let from = after.map_or(std::ops::Bound::Unbounded, |a| std::ops::Bound::Excluded(a.to_string()));
        let mut out = Vec::new();
        for d in all.range((from, std::ops::Bound::Unbounded)).map(|(_, d)| d) {
            let f = self.freshness_of(&all, d).0;
            if f.state == "fresh" {
                continue;
            }
            if out.len() == want {
                return (out, true);
            }
            out.push(f);
        }
        (out, false)
    }

    /// The refresh contract a producer would get for a node now: `None` if
    /// none is offered.
    pub fn contract(&self, producer: &str, node: &str) -> Option<RefreshContract> {
        let all = self.derivations();
        let d = all.get(node)?;
        let (info, rb) = self.freshness_of(&all, d);
        let (recipe, basis) = rb?;
        if !info.offered {
            return None;
        }
        let cap = recipe.input_cap.map(|t| t as usize * BYTES_PER_TOKEN);
        let inputs = basis
            .inputs
            .iter()
            .map(|i| {
                let (text, truncated) = cap.map(|c| cap_text(&i.text, c)).unwrap_or((i.text.as_str(), false));
                RefreshInput { node: i.node.clone(), rev: i.rev.clone().unwrap_or_default(), content: text.as_bytes().to_vec(), truncated }
            })
            .collect();
        let analyze = recipe.mode == "analyze";
        Some(RefreshContract {
            producer: producer.to_string(),
            node: node.to_string(),
            head: self.stores.log.head_revision(node).map(|h| h.revision.rev),
            recipe: recipe.label.clone(),
            mode: recipe.mode.clone(),
            spec: recipe.spec.clone(),
            output: Some(recipe.output.clone()),
            schema: recipe.schema.clone(),
            prompt: recipe.prompt.clone().and_then(Result::ok),
            basis: basis.hash,
            inputs,
            input_cap: recipe.input_cap,
            vocabulary: if analyze { self.vocabulary(producer) } else { Vec::new() },
            known: if analyze { self.known(&d.inputs, node) } else { String::new() },
        })
    }

    /// The relations a source holds grants for, other than `REFRESHES` and
    /// `reconstructs`.
    fn vocabulary(&self, producer: &str) -> Vec<VocabularyEntry> {
        let view = self.view();
        let mine: BTreeSet<String> = std::iter::once(producer.to_string()).chain(schema::types(&view, producer)).collect();
        let mut out: BTreeMap<String, VocabularyEntry> = BTreeMap::new();
        for (_, c) in view.with_relation("ASSERTED-BY") {
            if c.modality != Modality::Must || !mine.contains(&c.object_id()) {
                continue;
            }
            let relation = schema::canonical(&view, &c.subject_id());
            if relation == REFRESHES || relation == "reconstructs" || out.contains_key(&relation) {
                continue;
            }
            let Some(info) = schema::relation_info(&view, &relation) else { continue };
            let granted = c.context("modality").and_then(Modality::from_name).unwrap_or(Modality::Observed);
            let modalities = if info.admits.is_empty() { vec![granted] } else { info.admits.clone() };
            out.insert(
                relation.clone(),
                VocabularyEntry {
                    gloss: schema::attr_text(&schema::declarations(&view, &relation), "gloss"),
                    domain: info.domain,
                    range: info.range,
                    modalities: modalities.iter().map(|m| m.name().to_string()).collect(),
                    relation,
                },
            );
        }
        out.into_values().collect()
    }

    /// What the store already says about the inputs, as claim text, less
    /// `derived`'s own findings: a refresh reports those afresh, or they go.
    fn known(&self, inputs: &[String], derived: &str) -> String {
        let mut out = String::new();
        for i in inputs {
            let mut lines: Vec<String> = self
                .stores
                .facts
                .with_subject(i)
                .into_iter()
                .filter_map(|id| self.usable(&id))
                .filter(|s| s.key.subject == *i && s.key.relation != DERIVES_FROM)
                .filter(|s| !self.found_by(&s.id, derived))
                .map(|s| taggart_syntax::print::claim(&s.claim))
                .collect();
            lines.sort();
            lines.dedup();
            for l in lines.into_iter().take(200) {
                out.push_str(&l);
                out.push('\n');
            }
        }
        out
    }

    fn vector(&self, text: &str) -> Option<Vec<f32>> {
        let embedder = self.embedder.as_ref()?;
        let (text, _) = cap_text(text, EMBED_CAP);
        let key = sha256_hex(text.as_bytes());
        if let Some(v) = self.gen.vectors.borrow().get(&key) {
            return Some(v.clone());
        }
        let v = embedder.embed(text).ok()?;
        self.gen.vectors.borrow_mut().insert(key, v.clone());
        Some(v)
    }

    /// Cosine similarity in permille, if there is an embedder.
    fn cosine(&self, a: &str, b: &str) -> Option<i32> {
        let (a, b) = (self.vector(a)?, self.vector(b)?);
        Some((taggart_ports::cosine(&a, &b) * 1000.0).round() as i32)
    }

    /// A recorded revision of a derived node, measured against its basis.
    pub(crate) fn revision_check(&self, node: &str, rev: &str) -> Option<RevisionCheck> {
        if let Some(c) = self.gen.stubs.checks.get(&(node.to_string(), rev.to_string())) {
            return Some(c.clone());
        }
        let (_, bytes) = self.content_at(node, rev)?;
        let text = String::from_utf8(bytes).ok();
        let mut check = RevisionCheck {
            content: text.as_deref().map(|t| cap_text(t, CHECK_CONTENT_CAP).0.to_string()),
            ..RevisionCheck::default()
        };
        let (Some(text), Some(_)) = (text, self.embedder.as_ref()) else { return Some(check) };
        let all = self.derivations();
        let Some(d) = all.get(node) else { return Some(check) };
        let Ok(recipe) = self.recipe(&d.recipe) else { return Some(check) };
        let basis = self.basis(&all, d, &recipe);
        check.to_inputs = basis.inputs.iter().filter_map(|i| self.cosine(&text, &i.text)).collect();
        if let [a, b] = basis.inputs.as_slice() {
            check.between_inputs = self.cosine(&a.text, &b.text);
        }
        let previous = self.refreshes(node).into_iter().rev().filter_map(|r| r.rev).find(|r| r != rev);
        if let Some((_, prev)) = previous.and_then(|p| self.content_at(node, &p)) {
            check.to_previous = self.cosine(&text, &String::from_utf8_lossy(&prev));
        }
        Some(check)
    }

    /// Refreshes the principal proposed today, this one included.
    pub(crate) fn refresh_load(&self, principal: &str) -> u32 {
        if let Some(n) = self.gen.stubs.loads.get(principal) {
            return *n;
        }
        self.gen.loads.get(&(self.now / crate::DAY, principal.to_string())).copied().unwrap_or(0)
    }

    /// Counts a refresh at intake, so a refused one counts too.
    pub(crate) fn count_refresh(&mut self, write: &Write) {
        if write.claim.relation == REFRESHES && !write.retract {
            *self.gen.loads.entry((self.now / crate::DAY, write.source.clone())).or_default() += 1;
        }
    }

    // ------------------------------------------------------------ the pass after each settle

    /// Declares the interior nodes of reduction trees, then queues `became
    /// stale` for each derived node whose contract became offered or moved
    /// to a new basis. Returns whether it proposed anything.
    pub(crate) fn generative_pass(&mut self) -> bool {
        self.gen.reseed = false;
        if !self.generative_installed() {
            self.gen.touched.clear();
            self.gen.structure = false;
            return false;
        }
        // What it proposes is touched in turn, and looked at by the next pass.
        if self.sync_trees() {
            return true;
        }
        let touched = std::mem::take(&mut self.gen.touched);
        let full = std::mem::take(&mut self.gen.structure) || !self.gen.passed;
        self.gen.passed = true;
        let (all, readers) = self.derived_with_readers();
        let recipes_of: Vec<(String, Vec<String>)> =
            self.bindings.iter().map(|b| (b.producer.clone(), b.stale_recipes().cloned().collect())).collect();
        let mut last = std::mem::take(&mut self.gen.last);
        let mut next = BTreeMap::new();
        let affected: Vec<&Derived> = if full {
            all.values().collect()
        } else {
            let mut nodes: BTreeSet<&String> = BTreeSet::new();
            for t in &touched {
                if all.contains_key(t) {
                    nodes.insert(t);
                }
                nodes.extend(readers.get(t).into_iter().flatten());
            }
            nodes.into_iter().filter_map(|n| all.get(n)).collect()
        };
        for d in affected {
            let (info, _) = self.freshness_of(&all, d);
            let now = (info.offered, info.basis.clone());
            let changed = last.remove(&d.node).is_none_or(|(offered, basis)| !offered || basis != info.basis);
            if info.offered && changed {
                for (producer, recipes) in &recipes_of {
                    if recipes.iter().any(|r| *r == d.recipe) {
                        let event = StaleEvent { node: d.node.clone(), basis: info.basis.clone() };
                        self.stores.queue.enqueue(&stale_queue(producer), codec::encode(&event), self.now);
                    }
                }
            }
            next.insert(d.node.clone(), now);
        }
        if !full {
            next.extend(last);
        }
        self.gen.last = next;
        if self.gen.verify && !full {
            self.verify_pass(&all);
        }
        false
    }

    /// What the last pass saw, for a reopened store: each derived node as a
    /// full pass sees it now, with nothing queued. The pass before the store
    /// closed queued what these changes called for.
    pub(crate) fn seed_generative(&mut self) {
        self.gen.touched.clear();
        self.gen.structure = false;
        if !self.generative_installed() {
            return;
        }
        let (all, _) = self.derived_with_readers();
        let last = all
            .values()
            .map(|d| {
                let (info, _) = self.freshness_of(&all, d);
                (d.node.clone(), (info.offered, info.basis))
            })
            .collect();
        self.gen.last = last;
        self.gen.passed = true;
        self.gen.reseed = true;
    }

    /// Panics if a full pass would have seen any derived node differently
    /// from what the incremental passes left.
    fn verify_pass(&self, all: &BTreeMap<String, Derived>) {
        for d in all.values() {
            let (info, _) = self.freshness_of(all, d);
            let full = (info.offered, info.basis);
            let incremental = self.gen.last.get(&d.node);
            assert_eq!(incremental, Some(&full), "the incremental generative pass missed a change to {}", d.node);
        }
        let gone: Vec<&String> = self.gen.last.keys().filter(|n| !all.contains_key(*n)).collect();
        assert!(gone.is_empty(), "the incremental generative pass kept nodes no longer derived: {gone:?}");
    }

    /// Keeps one `LIKELY IS` claim, by engine:generative, per interior tree
    /// node, typed as its fold's output.
    fn sync_trees(&mut self) -> bool {
        if !self.gen.trees_loaded {
            self.gen.trees_loaded = true;
            for id in self.stores.facts.with_relation("IS") {
                let Some(s) = self.usable(&id) else { continue };
                let mine = self.stores.facts.supports(&id).iter().any(|s| s.kind == SupportKind::Asserted && s.via == GENERATIVE);
                if mine {
                    self.gen.trees.insert(s.claim.subject_id(), s.claim.object_id());
                }
            }
        }
        let all = self.derivations();
        let want: BTreeMap<String, String> = all
            .values()
            .filter(|d| d.root.is_some())
            .filter_map(|d| Some((d.node.clone(), self.recipe(&d.recipe).ok()?.output)))
            .collect();
        let mut proposed = false;
        let gone: Vec<(String, String)> =
            self.gen.trees.iter().filter(|(n, t)| want.get(*n) != Some(*t)).map(|(n, t)| (n.clone(), t.clone())).collect();
        for (node, ty) in gone {
            self.gen.trees.remove(&node);
            let claim = Claim::new(Term::node(node), Modality::Empirical, "IS", Term::node(ty));
            self.propose(Write::new(claim, GENERATIVE).retraction());
            proposed = true;
        }
        for (node, ty) in want {
            if self.gen.trees.get(&node) == Some(&ty) {
                continue;
            }
            let claim = Claim::new(Term::node(node.clone()), Modality::Empirical, "IS", Term::node(ty.clone()));
            match self.propose(Write::new(claim, GENERATIVE)) {
                SubmitOutcome::Committed { .. } => {}
                o => self.warnings.push(format!("{GENERATIVE} could not declare tree node {node}: {}", o.why().join("; "))),
            }
            self.gen.trees.insert(node, ty);
            proposed = true;
        }
        proposed
    }

    // ------------------------------------------------------------ prompts

    /// Each declared prompt and the specifier of its text.
    pub fn prompts(&self) -> Vec<(String, String)> {
        let view = self.view();
        let mut out: Vec<(String, String)> = view
            .with_object("IS", "Prompt")
            .into_iter()
            .filter_map(|(_, c)| {
                let p = c.subject_id();
                Some((p.clone(), schema::latest_attr(&view, &p, "text")?))
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Puts a prompt's text in the blob store, kept while the store is. The
    /// caller has checked it against its pin. Returns its hash.
    pub fn put_prompt(&mut self, text: &[u8]) -> String {
        let hash = self.stores.blobs.put(text.to_vec());
        let _ = self.stores.blobs.pin(&hash, "prompt");
        self.restructure();
        self.sync();
        hash
    }

    // ------------------------------------------------------------ refreshing

    /// Records a refresh of a derived node that `source` wrote, at the
    /// basis it read, then proposes `source LIKELY REFRESHES node @basis
    /// @rev`. An `analyze` refresh's content is claim text, whose claims are
    /// admitted as the source's findings if the refresh commits.
    pub fn refresh(&mut self, source: &str, node: &str, basis: &str, content: &[u8]) -> Result<Vec<SubmitOutcome>, EngineError> {
        let info = self.freshness(node).ok_or_else(|| EngineError::Law(format!("{node} is not derived by any recipe")))?;
        let inputs = info.inputs.clone();
        let rev = format!("g{}", short(&sha256_hex(content)));
        let fingerprint = self.pinned_fingerprint(source);
        let produced = crate::Produced { node: node.to_string(), rev, parents: Vec::new(), content: content.to_vec(), inputs };
        let rev = self.record_refresh(source, fingerprint, &produced)?;
        let findings = if info.mode == "analyze" {
            let text = String::from_utf8_lossy(content);
            taggart_syntax::parse_claims(&text)
                .map_err(|e| EngineError::Law(format!("{node}@{rev} is not claim text: {e}")))?
                .into_iter()
                .map(|p| p.claim)
                .collect()
        } else {
            Vec::new()
        };
        self.depth += 1;
        let mut out = vec![self.propose(Write::new(self.refresh_claim(source, node, basis, &rev), source))];
        if info.mode == "analyze" && out[0].is_committed() {
            out.extend(self.run_findings(source, node, &rev, findings));
        }
        self.depth -= 1;
        self.settle();
        Ok(out)
    }

    pub(crate) fn refresh_claim(&self, source: &str, node: &str, basis: &str, rev: &str) -> Claim {
        let mut claim = Claim::new(Term::node(source), Modality::Empirical, REFRESHES, Term::node(node));
        claim.set_context("basis", basis);
        claim.set_context("rev", rev);
        claim
    }

    /// Records a refresh revision; the head again, unchanged, is not
    /// recorded twice. Returns the rev it is recorded as.
    pub(crate) fn record_refresh(&mut self, source: &str, fingerprint: Option<String>, p: &crate::Produced) -> Result<String, EngineError> {
        let hash = sha256_hex(&p.content);
        let head = self.stores.log.head_revision(&p.node).map(|h| h.revision);
        if let Some(h) = head.as_ref().filter(|h| h.content_hash == hash) {
            return Ok(h.rev.clone());
        }
        let mut rev = p.rev.clone();
        let mut n = 1;
        while self.stores.log.revision(&p.node, &rev).is_some() {
            n += 1;
            rev = format!("{}.{n}", p.rev);
        }
        let parents: Vec<String> = head.map(|h| vec![h.rev]).unwrap_or_default();
        let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
        self.record(&p.node, &rev, &parents, &p.content, Some(source), fingerprint, Some(p.inputs.clone()))?;
        Ok(rev)
    }

    /// Admits an `analyze` refresh's findings as the producer's claims,
    /// anchored to the refresh revision. Findings are closed-world per
    /// producer and node: what the last refresh reported and this one does
    /// not is retracted. A finding that is refused is a warning.
    pub(crate) fn run_findings(&mut self, producer: &str, node: &str, rev: &str, claims: Vec<Claim>) -> Vec<SubmitOutcome> {
        let anchor = format!("{node}@{rev}");
        let mut emitted = BTreeSet::new();
        let mut out = Vec::new();
        for claim in claims {
            let text = claim.pattern().canonical();
            let o = self.propose(Write::new(claim, producer).anchored(anchor.clone()));
            match &o {
                SubmitOutcome::Committed { id, .. } => {
                    emitted.insert(id.clone());
                }
                SubmitOutcome::Rejected { law, why, .. } => {
                    self.warnings.push(format!("{producer} found `{text}` in {node}, which {law} rejected: {}", why.join("; ")))
                }
                SubmitOutcome::Held { law, queue, why, .. } => self.warnings.push(format!(
                    "{producer} found `{text}` in {node}, which {law} held for {queue}: {}",
                    why.join("; ")
                )),
                SubmitOutcome::Blocked { law, .. } => {
                    self.warnings.push(format!("{producer} found `{text}` in {node}, which {law} blocked"))
                }
            }
            out.push(o);
        }
        let key = (producer.to_string(), node.to_string());
        let previous = self.runs.get(&key).map(|r| r.emitted.clone()).unwrap_or_default();
        for id in previous.difference(&emitted) {
            let Some(stored) = self.stores.facts.claim(id) else { continue };
            out.push(self.propose(Write::new(stored.claim, producer).anchored(anchor.clone()).retraction()));
        }
        self.set_run(key, ExtractorRun { rev: rev.to_string(), emitted });
        out
    }
}
