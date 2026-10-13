//! Search (kernel/search): the head revisions of nodes whose type declares
//! `HAS index: embedding`, cut into chunks and embedded into the vector
//! index, and the read that ranks those chunks against a query.
//!
//! Recording a revision of an indexed node queues the node. A host drains
//! the queue with [`Engine::index_next`], one node at a time, since each
//! takes an embedding per chunk: the chunks of its head revision replace
//! whatever an older revision left. A vector's key is `node@rev#i`, under
//! the model `search/<embedder>`; the chunk's text is kept beside it, so a
//! hit reads without the revision's content. Vectors are an index, not
//! beliefs: nothing here is in the log, and [`Engine::reindex`] rebuilds them.
//!
//! A type's `HAS index-context: R` puts the title of the nearest titled
//! node reached through R before each chunk. The context a node was embedded under is
//! kept, so a node whose context changes is embedded again, and indexing a
//! node queues the nodes that reach it through R.
//!
//! A node's own `MUST HAS index-as:` takes the place of its types': a node
//! `index-as: unindexed` is passed over by search at once, and dropped from
//! the index when the queue reaches it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use taggart_model::{codec, ClaimId, Modality, Term};
use taggart_ports::{BlobPort, EmbedPort, FactPort, IndexPort, LogPort, StatePort};
use taggart_ports::Backend;

use crate::schema::{self, ClaimView};
use crate::Engine;

/// Nodes whose head is still to be indexed.
pub(crate) const SEARCH_PENDING: &str = "search-pending";
/// Each indexed node's revision, model and chunk count.
const SEARCH_INDEXED: &str = "search-indexed";
/// Each chunk's node, revision, heading and text, by its vector's key.
const SEARCH_CHUNKS: &str = "search-chunks";
/// The context each indexed node was embedded under, its titles one per
/// line; a node without an entry had none.
const SEARCH_CONTEXT: &str = "search-context";
/// A queued node's value that embeds it again even when its head, model
/// and context are what it was embedded with.
const FORCE: &[u8] = b"!reindex";

/// The attribute and the mode that make a type's nodes indexed.
const INDEX: &str = "index";
const EMBEDDING: &str = "embedding";
/// The attribute naming the relation whose objects' titles a chunk is embedded under.
const INDEX_CONTEXT: &str = "index-context";
/// The attribute by which a node is indexed in place of its types.
const INDEX_AS: &str = "index-as";
/// How many titles a context holds. The nearest title says what a chunk is
/// about; the farther ones are shared by most of a tree and pull every
/// chunk under them toward each other.
const CONTEXT_TITLES: usize = 1;
/// How many steps of that relation a context follows to find them.
const CONTEXT_STEPS: usize = 6;

/// About how many words a chunk holds.
pub const CHUNK_WORDS: usize = 300;
/// A chunk shorter than this takes the next section in too.
const MIN_WORDS: usize = 60;

/// One chunk of a revision's text: the heading it falls under and its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chunk {
    pub heading: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Indexed {
    rev: String,
    model: String,
    chunks: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stored {
    node: String,
    rev: String,
    heading: String,
    text: String,
}

/// What indexing one node did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexReport {
    pub node: String,
    /// The revision indexed, or `None` when the node was skipped: it has no
    /// revision, is not of an indexed type, or its head is indexed already.
    pub rev: Option<String>,
    pub chunks: usize,
}

/// A search hit: a node's best chunk.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub node: String,
    pub rev: String,
    /// Which chunk of the revision, from 0.
    pub chunk: usize,
    /// Cosine similarity to the query.
    pub score: f32,
    pub heading: String,
    pub text: String,
    /// The node's `title`, at any modality, if it has one.
    pub title: Option<String>,
}

fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

/// A Markdown heading line's text.
fn heading(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let hashes = t.bytes().take_while(|b| *b == b'#').count();
    (1..=6).contains(&hashes).then(|| &t[hashes..]).filter(|rest| rest.starts_with(' ')).map(str::trim)
}

/// Cuts `text` into chunks of about [`CHUNK_WORDS`] words: at headings,
/// once a chunk has [`MIN_WORDS`]; at paragraphs, when the next would
/// overflow it; and a paragraph longer than a chunk at lines, then words.
/// A fenced code block is one paragraph, and `#` lines in it are not
/// headings.
pub fn chunks(text: &str) -> Vec<Chunk> {
    let mut paragraphs: Vec<(String, String)> = Vec::new();
    let (mut under, mut para, mut fenced) = (String::new(), String::new(), false);
    let end = |under: &str, para: &mut String, out: &mut Vec<(String, String)>| {
        if !para.trim().is_empty() {
            out.push((under.to_string(), para.trim_end().to_string()));
        }
        para.clear();
    };
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        match heading(line).filter(|_| !fenced) {
            Some(h) => {
                end(&under, &mut para, &mut paragraphs);
                under = h.to_string();
                paragraphs.push((under.clone(), line.trim().to_string()));
            }
            None if line.trim().is_empty() && !fenced => end(&under, &mut para, &mut paragraphs),
            None => {
                para.push_str(line);
                para.push('\n');
            }
        }
    }
    end(&under, &mut para, &mut paragraphs);

    let mut out: Vec<Chunk> = Vec::new();
    let mut cur: Option<Chunk> = None;
    let flush = |cur: &mut Option<Chunk>, out: &mut Vec<Chunk>| {
        if let Some(c) = cur.take() {
            if c.text.lines().any(|l| heading(l).is_none() && !l.trim().is_empty()) {
                out.push(c);
            }
        }
    };
    for (under, p) in paragraphs {
        let n = words(&p);
        let at_heading = heading(&p).is_some();
        let have = cur.as_ref().map_or(0, |c| words(&c.text));
        if (at_heading && have >= MIN_WORDS) || have + n > CHUNK_WORDS {
            flush(&mut cur, &mut out);
        }
        if n > CHUNK_WORDS {
            flush(&mut cur, &mut out);
            for piece in split_long(&p) {
                out.push(Chunk { heading: under.clone(), text: piece });
            }
            continue;
        }
        match &mut cur {
            Some(c) => {
                c.text.push_str("\n\n");
                c.text.push_str(&p);
            }
            None => cur = Some(Chunk { heading: under.clone(), text: p }),
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// A paragraph longer than a chunk: by lines, and a line longer than a
/// chunk by words.
fn split_long(p: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in p.lines() {
        if words(line) > CHUNK_WORDS {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            let ws: Vec<&str> = line.split_whitespace().collect();
            out.extend(ws.chunks(CHUNK_WORDS).map(|c| c.join(" ")));
            continue;
        }
        if words(&cur) + words(line) > CHUNK_WORDS && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.push_str(line);
        cur.push('\n');
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim_end().to_string());
    }
    out
}

/// What is embedded for a chunk: its context, the document's title and the
/// chunk's heading, then its text.
fn passage(context: &[String], title: Option<&str>, chunk: &Chunk) -> String {
    let body = match title {
        Some(t) if t != chunk.heading && !chunk.heading.is_empty() => format!("{t} - {}\n\n{}", chunk.heading, chunk.text),
        Some(t) => format!("{t}\n\n{}", chunk.text),
        None => chunk.text.clone(),
    };
    if context.is_empty() {
        body
    } else {
        format!("{} > {body}", context.join(" > "))
    }
}

/// The query as the model embeds it: BGE models rank passages for a query
/// written with their instruction.
fn query(model: &str, text: &str) -> String {
    if model.contains("bge") {
        format!("Represent this sentence for searching relevant passages: {text}")
    } else {
        text.to_string()
    }
}

/// The index's model for an embedder.
fn index_model(embedder: &dyn EmbedPort) -> String {
    format!("search/{}", embedder.model())
}

fn chunk_key(node: &str, rev: &str, i: usize) -> String {
    format!("{node}@{rev}#{i}")
}

/// The types that declare `MUST HAS index: embedding`.
pub(crate) fn indexed_types(view: &dyn ClaimView) -> BTreeSet<String> {
    view.with_relation(INDEX)
        .into_iter()
        .map(|(_, c)| c)
        .filter(|c| c.via_has && c.modality == Modality::Must && !c.negated && schema::text(&c.object) == EMBEDDING)
        .map(|c| c.subject_id())
        .collect()
}

/// The mode a node declares for itself with `MUST HAS index-as:`.
fn own_mode(view: &dyn ClaimView, node: &str) -> Option<String> {
    (view.about_relation(node, INDEX_AS).into_iter())
        .find(|(_, c)| c.via_has && c.modality == Modality::Must && !c.negated)
        .map(|(_, c)| schema::text(&c.object))
}

fn is_indexed(view: &dyn ClaimView, indexed: &BTreeSet<String>, node: &str) -> bool {
    match own_mode(view, node) {
        Some(mode) => mode == EMBEDDING,
        None => !indexed.is_empty() && schema::types(view, node).iter().any(|t| indexed.contains(t)),
    }
}

/// The nodes that declare `MUST HAS index-as: embedding`.
fn indexed_nodes(view: &dyn ClaimView) -> BTreeSet<String> {
    view.with_relation(INDEX_AS)
        .into_iter()
        .map(|(_, c)| c)
        .filter(|c| c.via_has && c.modality == Modality::Must && !c.negated && schema::text(&c.object) == EMBEDDING)
        .map(|c| c.subject_id())
        .collect()
}

/// The relations a type declares with `MUST HAS index-context:`.
fn context_relations_of(view: &dyn ClaimView, ty: &str) -> Vec<String> {
    (view.about_relation(ty, INDEX_CONTEXT).into_iter())
        .filter(|(_, c)| c.via_has && c.modality == Modality::Must && !c.negated)
        .map(|(_, c)| schema::text(&c.object))
        .collect()
}

/// The titles of the nearest [`CONTEXT_TITLES`] nodes `node` reaches
/// through its types' context relations, farthest first. Where it reaches
/// several, the least by name is followed; a node without a title is
/// passed through.
fn context(view: &dyn ClaimView, node: &str) -> Vec<String> {
    let relations: BTreeSet<String> = schema::types(view, node).iter().flat_map(|t| context_relations_of(view, t)).collect();
    let mut titles = Vec::new();
    let mut seen = BTreeSet::from([node.to_string()]);
    let mut at = node.to_string();
    for _ in 0..CONTEXT_STEPS {
        if titles.len() == CONTEXT_TITLES {
            break;
        }
        let next = (relations.iter())
            .flat_map(|r| view.about_relation(&at, r))
            .filter(|(_, c)| !c.via_has && !c.negated && matches!(c.object, Term::Node(_)))
            .map(|(_, c)| c.object_id())
            .filter(|o| !seen.contains(o))
            .min();
        let Some(next) = next else { break };
        titles.extend(schema::attr_values(view, &next, "title").into_iter().next());
        seen.insert(next.clone());
        at = next;
    }
    titles.reverse();
    titles
}

/// The nodes that reach `node` in one step of a context relation.
fn context_dependents(view: &dyn ClaimView, node: &str) -> BTreeSet<String> {
    let relations: BTreeSet<String> = (view.with_relation(INDEX_CONTEXT).into_iter())
        .filter(|(_, c)| c.via_has && c.modality == Modality::Must && !c.negated)
        .map(|(_, c)| schema::text(&c.object))
        .collect();
    relations.iter().flat_map(|r| view.with_object(r, node)).filter(|(_, c)| !c.negated).map(|(_, c)| c.subject_id()).collect()
}

/// The first `# ` heading of a text.
fn title_of(text: &str) -> Option<&str> {
    text.lines().find_map(|l| l.strip_prefix("# ")).map(str::trim).filter(|t| !t.is_empty())
}

impl<B: Backend> Engine<B> {
    /// Queues `node` for indexing when it is of an indexed type.
    pub(crate) fn queue_index(&mut self, node: &str, rev: &str) {
        let view = self.view();
        let indexed = indexed_types(&view);
        if is_indexed(&view, &indexed, node) {
            self.stores.state.put(SEARCH_PENDING, node, Some(rev.as_bytes().to_vec()));
        }
    }

    /// Queues the subject of an `index-as` claim that opened or closed, so
    /// the queue indexes or drops it.
    pub(crate) fn note_index_as(&mut self, id: &ClaimId) {
        let Some(s) = self.stores.facts.claim(id) else { return };
        if !s.claim.via_has || s.claim.relation != INDEX_AS {
            return;
        }
        let node = s.claim.subject_id();
        if self.stores.log.head_revision(&node).is_some() && self.stores.state.get(SEARCH_PENDING, &node).is_none() {
            self.stores.state.put(SEARCH_PENDING, &node, Some(Vec::new()));
        }
    }

    /// Whether there is an embedder to index and search with.
    pub fn can_embed(&self) -> bool {
        self.embedder.is_some()
    }

    /// How many nodes wait to be indexed.
    pub fn index_pending(&self) -> usize {
        self.stores.state.load(SEARCH_PENDING).len()
    }

    /// Indexes the next queued node's head revision, and makes it durable.
    /// `None` when nothing is queued, or there is no embedder to index with
    /// (the queue keeps until there is one).
    pub fn index_next(&mut self) -> Option<Result<IndexReport, String>> {
        let embedder = self.embedder.clone()?;
        let (node, queued) = self.stores.state.load(SEARCH_PENDING).into_iter().next()?;
        self.stores.state.put(SEARCH_PENDING, &node, None);
        let report = self.index_node(&*embedder, &node, queued == FORCE);
        self.sync();
        Some(report)
    }

    /// Queues every node of an indexed type, or that declares itself
    /// indexed, that has a revision, to be embedded again, and every node
    /// the index holds, to be dropped if it is no longer indexed. Returns
    /// how many.
    pub fn reindex(&mut self) -> usize {
        let view = self.view();
        let mut nodes: BTreeSet<String> = indexed_types(&view).iter().flat_map(|t| schema::instances(&view, t)).collect();
        nodes.extend(indexed_nodes(&view));
        nodes.extend(self.stores.state.load(SEARCH_INDEXED).into_iter().map(|(node, _)| node));
        let mut queued = 0;
        for node in nodes {
            if self.stores.log.head_revision(&node).is_none() {
                continue;
            }
            self.stores.state.put(SEARCH_PENDING, &node, Some(FORCE.to_vec()));
            queued += 1;
        }
        self.sync();
        queued
    }

    fn indexed(&self, node: &str) -> Option<Indexed> {
        codec::decode(&self.stores.state.get(SEARCH_INDEXED, node)?).ok()
    }

    /// Drops what the index holds of `node`.
    fn unindex(&mut self, node: &str) {
        let Some(old) = self.indexed(node) else { return };
        for i in 0..old.chunks {
            let key = chunk_key(node, &old.rev, i);
            self.stores.index.remove(&old.model, &key);
            self.stores.state.put(SEARCH_CHUNKS, &key, None);
        }
        self.stores.state.put(SEARCH_INDEXED, node, None);
        self.stores.state.put(SEARCH_CONTEXT, node, None);
    }

    fn index_node(&mut self, embedder: &dyn EmbedPort, node: &str, force: bool) -> Result<IndexReport, String> {
        let skipped = || Ok(IndexReport { node: node.to_string(), rev: None, chunks: 0 });
        let view = self.view();
        let indexed = indexed_types(&view);
        let typed = is_indexed(&view, &indexed, node);
        let around = context(&view, node);
        let Some(head) = self.stores.log.head_revision(node) else { return skipped() };
        if !typed {
            self.unindex(node);
            return skipped();
        }
        let model = index_model(embedder);
        let rev = head.revision.rev;
        let kept = self.stores.state.get(SEARCH_CONTEXT, node).unwrap_or_default();
        let unchanged = self.indexed(node).is_some_and(|i| i.rev == rev && i.model == model) && kept == around.join("\n").as_bytes();
        if unchanged && !force {
            return skipped();
        }
        let content = (self.stores.blobs.get(&head.revision.content_hash))
            .ok_or_else(|| format!("{node}@{rev} has no content to index; it was evicted"))?;
        let text = String::from_utf8_lossy(&content);
        let title = title_of(&text);
        let cut = chunks(&text);
        let mut vectors = Vec::with_capacity(cut.len());
        for c in &cut {
            vectors.push(embedder.embed(&passage(&around, title, c)).map_err(|e| format!("indexing {node}@{rev}: {e}"))?);
        }
        self.unindex(node);
        for (i, (c, v)) in cut.iter().zip(vectors).enumerate() {
            let key = chunk_key(node, &rev, i);
            self.stores.index.upsert(&model, &key, v);
            let stored = Stored { node: node.to_string(), rev: rev.clone(), heading: c.heading.clone(), text: c.text.clone() };
            self.stores.state.put(SEARCH_CHUNKS, &key, Some(codec::encode(&stored)));
        }
        let entry = Indexed { rev: rev.clone(), model, chunks: cut.len() };
        self.stores.state.put(SEARCH_INDEXED, node, Some(codec::encode(&entry)));
        if !around.is_empty() {
            self.stores.state.put(SEARCH_CONTEXT, node, Some(around.join("\n").into_bytes()));
        }
        let view = self.view();
        let dependents: Vec<String> =
            context_dependents(&view, node).into_iter().filter(|d| is_indexed(&view, &indexed, d)).collect();
        for dependent in dependents {
            if self.stores.state.get(SEARCH_PENDING, &dependent).is_none() {
                self.stores.state.put(SEARCH_PENDING, &dependent, Some(Vec::new()));
            }
        }
        Ok(IndexReport { node: node.to_string(), rev: Some(rev), chunks: cut.len() })
    }

    /// The `k` nodes whose indexed chunks are nearest `text`, best first,
    /// each with its best chunk; only nodes of one of `types`, when any are
    /// given. Chunks of a revision that is no longer indexed are passed over.
    pub fn search(&self, text: &str, k: usize, types: &[String]) -> Result<Vec<SearchHit>, String> {
        let embedder = (self.embedder.as_ref())
            .ok_or("search needs an embedding model: start taggartd with --embed (built with `--features embed`)")?;
        let model = index_model(&**embedder);
        let q = embedder.embed(&query(&embedder.model(), text))?;
        let view = self.view();
        let indexed = indexed_types(&view);
        let wanted: BTreeSet<&str> = types.iter().map(String::as_str).collect();
        let mut best: BTreeMap<String, SearchHit> = BTreeMap::new();
        let mut fetch = k.max(1) * 8;
        loop {
            let near = self.stores.index.nearest(&model, &q, fetch);
            for (key, score) in &near {
                let Some(stored) = self.stores.state.get(SEARCH_CHUNKS, key).and_then(|b| codec::decode::<Stored>(&b).ok()) else { continue };
                if best.contains_key(&stored.node) || self.indexed(&stored.node).is_none_or(|i| i.rev != stored.rev) {
                    continue;
                }
                if !wanted.is_empty() && !schema::types(&view, &stored.node).iter().any(|t| wanted.contains(t.as_str())) {
                    continue;
                }
                if !is_indexed(&view, &indexed, &stored.node) {
                    continue;
                }
                let chunk = key.rsplit_once('#').and_then(|(_, i)| i.parse().ok()).unwrap_or(0);
                let title = schema::attr_values(&view, &stored.node, "title").into_iter().next();
                best.insert(
                    stored.node.clone(),
                    SearchHit { node: stored.node, rev: stored.rev, chunk, score: *score, heading: stored.heading, text: stored.text, title },
                );
            }
            if best.len() >= k || near.len() < fetch {
                break;
            }
            fetch *= 4;
        }
        let mut hits: Vec<SearchHit> = best.into_values().collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.node.cmp(&b.node)));
        hits.truncate(k);
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n_words(n: usize, w: &str) -> String {
        vec![w; n].join(" ")
    }

    #[test]
    fn chunks_follow_headings_once_they_hold_enough() {
        let text = format!(
            "# Pick Order\n\n## Overview\n\n{}\n\n## Steps\n\n{}\n\n### Tiny\n\nfew words\n\n## Short\n\nalso few",
            n_words(80, "overview"),
            n_words(50, "step")
        );
        let got = chunks(&text);
        let headings: Vec<&str> = got.iter().map(|c| c.heading.as_str()).collect();
        assert_eq!(headings, ["Pick Order", "Steps"], "Overview holds enough for its own chunk; Steps takes the small sections after it");
        assert!(got[0].text.contains("## Overview") && got[0].text.contains("overview"));
        assert!(got[1].text.contains("### Tiny") && got[1].text.contains("also few"));
    }

    #[test]
    fn long_sections_split_at_paragraphs_lines_and_words() {
        let para = n_words(200, "alpha");
        let text = format!("# T\n\n{para}\n\n{para}\n\n{}", n_words(700, "omega"));
        let got = chunks(&text);
        assert!(got.iter().all(|c| words(&c.text) <= CHUNK_WORDS + 2), "{:?}", got.iter().map(|c| words(&c.text)).collect::<Vec<_>>());
        assert_eq!(got.iter().filter(|c| c.text.contains("omega")).count(), 3, "700 words of one line are three chunks");
        assert_eq!(got.iter().filter(|c| c.text.contains("alpha")).count(), 2, "two 200-word paragraphs do not fit one chunk");
    }

    #[test]
    fn fenced_code_is_not_headings_or_paragraph_breaks() {
        let text = "# Doc\n\nIntro text here.\n\n```\n# not a heading\n\nstill code\n```\n";
        let got = chunks(text);
        assert_eq!(got.len(), 1);
        assert!(got[0].text.contains("# not a heading\n\nstill code"));
        assert_eq!(got[0].heading, "Doc");
    }

    #[test]
    fn headings_alone_are_no_chunk() {
        assert!(chunks("# Only a title\n\n## And a heading\n").is_empty());
        assert_eq!(chunks("no headings at all").len(), 1);
    }

    #[test]
    fn passages_carry_the_title_and_heading() {
        let c = Chunk { heading: "Steps".into(), text: "scan".into() };
        assert_eq!(passage(&[], Some("Pick Order"), &c), "Pick Order - Steps\n\nscan");
        assert_eq!(passage(&[], Some("Steps"), &c), "Steps\n\nscan");
        let under = ["NetSuite".to_string(), "Receive Order".to_string()];
        assert_eq!(passage(&under, Some("Performance Specs"), &c), "NetSuite > Receive Order > Performance Specs - Steps\n\nscan");
        assert_eq!(title_of("# Pick Order\n\nbody"), Some("Pick Order"));
        assert!(query("bge-small-en-v1.5", "q").starts_with("Represent"));
        assert_eq!(query("hash-256", "q"), "q");
    }
}
