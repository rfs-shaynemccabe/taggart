//! Extraction on each new revision (section 5.4).
//!
//! An extractor says what it runs on with `HAS input:`: `Tree`, a revision
//! whose content is a ustar archive (what `:snapshot` records); `File`, any
//! other revision; or a type, a node that `IS` it. Each may be narrowed by
//! `#glob:<node-glob>`. Recording a revision queues each extractor whose
//! input it matches on the store's job queue, so a reopen keeps what was
//! queued, each after the extractors it declares `HAS after:`.
//! [`Engine::run_jobs_with`] runs them through the host that runs extractors.
//!
//! When its turn comes, a job is skipped if its revision is no longer the
//! node's head (the newer one is queued) or its extractor has already run
//! there. An extractor is skipped where one it runs after did not complete
//! a run, and one `health:` warning names what was skipped and why.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use taggart_model::codec;
use taggart_ports::{Backend, FactPort, JobId, LogPort, ProjectionPort, QueuePort};

use crate::schema::{self, ClaimView};
use crate::{Engine, RunReport, SubmitOutcome};

/// The job kind extraction is queued as.
pub(crate) const EXTRACT: &str = "extract";

/// What runs a queued extractor over a revision: the extractor, the node and
/// the revision, with the engine to commit to.
pub type ExtractHost<'a, B> = dyn FnMut(&mut Engine<B>, &str, &str, &str) -> Result<RunReport, String> + 'a;

/// A declared extractor's inputs and the extractors it runs after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Declared {
    pub name: String,
    pub inputs: Vec<Input>,
    pub after: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Tree,
    File,
    Type(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Input {
    pub kind: Kind,
    pub globs: Vec<String>,
}

impl Input {
    /// `Tree`, `File` or a type, then any `#glob:<node-glob>`, in the text
    /// or as the claim's tags.
    fn parse(text: &str, tags: &[String]) -> Option<Input> {
        let mut words = text.split_whitespace();
        let kind = match words.next()? {
            "Tree" => Kind::Tree,
            "File" => Kind::File,
            ty => Kind::Type(ty.to_string()),
        };
        let globs = words
            .filter_map(|w| w.strip_prefix("#glob:"))
            .chain(tags.iter().filter_map(|t| t.strip_prefix("glob:")))
            .map(str::to_string)
            .collect();
        Some(Input { kind, globs })
    }
}

/// One extractor queued on one revision, and the extractors queued with it
/// that it runs after.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExtractJob {
    pub extractor: String,
    pub node: String,
    pub rev: String,
    pub after: Vec<String>,
}

/// Whether the node name `name` matches `pattern`: `**` for any number of
/// `/`-separated parts, `*` and `?` within one.
fn glob(pattern: &str, name: &str) -> bool {
    fn parts(p: &[&str], s: &[&str]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some((&"**", rest)) => (0..=s.len()).any(|i| parts(rest, &s[i..])),
            Some((p0, rest)) => s.split_first().is_some_and(|(s0, tail)| part(p0.as_bytes(), s0.as_bytes()) && parts(rest, tail)),
        }
    }
    fn part(p: &[u8], s: &[u8]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some((b'*', rest)) => (0..=s.len()).any(|i| part(rest, &s[i..])),
            Some((b'?', rest)) => !s.is_empty() && part(rest, &s[1..]),
            Some((c, rest)) => s.first() == Some(c) && part(rest, &s[1..]),
        }
    }
    let p: Vec<&str> = pattern.split('/').collect();
    let s: Vec<&str> = name.split('/').collect();
    parts(&p, &s)
}

/// The extractors in run order, each with those of them it runs after: an
/// extractor comes after what it names, ties and cycles broken by name.
fn ordered(matched: &[&Declared]) -> Vec<(String, Vec<String>)> {
    let names: BTreeSet<&str> = matched.iter().map(|d| d.name.as_str()).collect();
    let deps: BTreeMap<&str, Vec<String>> = matched
        .iter()
        .map(|d| (d.name.as_str(), d.after.iter().filter(|a| names.contains(a.as_str()) && **a != d.name).cloned().collect()))
        .collect();
    let mut placed: Vec<String> = Vec::new();
    let mut left: BTreeSet<&str> = names.clone();
    while !left.is_empty() {
        let ready = left.iter().copied().find(|n| deps[n].iter().all(|d| placed.contains(d)));
        let next = ready.unwrap_or_else(|| *left.iter().next().unwrap());
        left.remove(next);
        placed.push(next.to_string());
    }
    placed.into_iter().map(|n| (n.clone(), deps[n.as_str()].clone())).collect()
}

impl<B: Backend> Engine<B> {
    /// Each declared extractor that says what it runs on, by name.
    pub(crate) fn declared_extractors(&self) -> Vec<Declared> {
        let at = (self.stores.facts.generation(), self.stores.projection.generation());
        if let Some((held, d)) = &*self.extract_memo.borrow() {
            if *held == at {
                return d.clone();
            }
        }
        let view = self.view();
        let declared = |node: &str, attr: &str| -> Vec<taggart_model::Claim> {
            view.about_relation(node, attr)
                .into_iter()
                .map(|(_, c)| c)
                .filter(|c| c.via_has && !c.negated && c.modality == taggart_model::Modality::Must)
                .collect()
        };
        let mut out = Vec::new();
        for name in schema::instances(&view, "Extractor") {
            let chain: Vec<String> = std::iter::once(name.clone()).chain(schema::types(&view, &name)).collect();
            let inputs: Vec<Input> = chain
                .iter()
                .flat_map(|n| declared(n, "input"))
                .filter_map(|c| Input::parse(&schema::text(&c.object), &c.tags))
                .collect();
            if inputs.is_empty() {
                continue;
            }
            let after = chain.iter().flat_map(|n| declared(n, "after")).map(|c| schema::text(&c.object)).collect();
            out.push(Declared { name, inputs, after });
        }
        *self.extract_memo.borrow_mut() = Some((at, out.clone()));
        out
    }

    fn input_matches(&self, input: &Input, node: &str, content: &[u8]) -> bool {
        let tree = content.get(257..262) == Some(b"ustar".as_slice());
        let kind = match &input.kind {
            Kind::Tree => tree,
            Kind::File => !tree,
            Kind::Type(ty) => schema::types(&self.view(), node).iter().any(|t| t == ty),
        };
        kind && (input.globs.is_empty() || input.globs.iter().any(|g| glob(g, node)))
    }

    /// Queues each extractor whose input a newly recorded revision matches,
    /// other than the one that wrote it.
    pub(crate) fn queue_extraction(&mut self, node: &str, rev: &str, content: &[u8], author: Option<&str>) {
        let declared = self.declared_extractors();
        let matched: Vec<&Declared> = declared
            .iter()
            .filter(|d| author != Some(d.name.as_str()) && d.inputs.iter().any(|i| self.input_matches(i, node, content)))
            .collect();
        for (extractor, after) in ordered(&matched) {
            let job = ExtractJob { extractor, node: node.to_string(), rev: rev.to_string(), after };
            self.stores.queue.enqueue(EXTRACT, codec::encode(&job), self.now);
        }
    }

    /// Whether `extractor` declares `HAS context: inputs`: it reads, with a
    /// revision, the revisions that revision was produced from.
    pub fn reads_inputs(&self, extractor: &str) -> bool {
        let view = self.view();
        std::iter::once(extractor.to_string()).chain(schema::types(&view, extractor)).any(|n| {
            view.about_relation(&n, "context")
                .into_iter()
                .any(|(_, c)| c.via_has && !c.negated && c.modality == taggart_model::Modality::Must && schema::text(&c.object) == "inputs")
        })
    }

    /// Extractions still queued, oldest first: extractor, node, revision.
    pub fn pending_extractions(&self) -> Vec<(String, String, String)> {
        self.stores
            .queue
            .pending()
            .into_iter()
            .filter(|j| j.kind == EXTRACT)
            .filter_map(|j| codec::decode::<ExtractJob>(&j.payload).ok())
            .map(|j| (j.extractor, j.node, j.rev))
            .collect()
    }

    fn ran_on(&self, extractor: &str, node: &str, rev: &str) -> bool {
        self.runs.get(&(extractor.to_string(), node.to_string())).is_some_and(|r| r.rev == rev)
    }

    /// Runs the queued extractions through `host`, oldest first.
    pub(crate) fn drain_extractions(&mut self, host: &mut ExtractHost<'_, B>) -> Vec<SubmitOutcome> {
        let mut out = Vec::new();
        let mut skipped = Skipped::default();
        self.release_extraction_leases();
        while let Some(j) = self.lease_extraction(&mut skipped) {
            match host(self, &j.extractor, &j.node, &j.rev) {
                Ok(report) => {
                    out.extend(report.outcomes);
                    out.extend(report.retracted);
                }
                Err(why) => self.raise_health(&why),
            }
            self.complete_extraction(j.job);
        }
        self.report_skipped(skipped);
        out
    }

    /// Returns extractions leased by a drain that did not finish, which a
    /// lease outlives only when the process stopped mid-run.
    pub fn release_extraction_leases(&mut self) {
        for stale in self.stores.queue.pending().into_iter().filter(|j| j.kind == EXTRACT && j.leased) {
            let _ = self.stores.queue.retry(stale.id, self.now);
        }
    }

    /// Leases the next queued extraction that should run. One whose
    /// revision is no longer the node's head, or that already ran there, is
    /// completed; one whose extractor runs after one that did not complete
    /// a run there is completed and noted in `skipped`.
    pub fn lease_extraction(&mut self, skipped: &mut Skipped) -> Option<LeasedExtraction> {
        while let Some(job) = self.stores.queue.lease(Some(EXTRACT), self.now) {
            let Ok(j) = codec::decode::<ExtractJob>(&job.payload) else {
                let _ = self.stores.queue.complete(job.id);
                continue;
            };
            let head = self.stores.log.head_revision(&j.node).map(|h| h.revision.rev);
            if head.as_deref() != Some(j.rev.as_str()) || self.ran_on(&j.extractor, &j.node, &j.rev) {
                let _ = self.stores.queue.complete(job.id);
                continue;
            }
            if let Some(first) = j.after.iter().find(|a| !self.ran_on(a, &j.node, &j.rev)) {
                skipped.0.entry((j.node.clone(), j.rev.clone(), first.clone())).or_default().push(j.extractor.clone());
                let _ = self.stores.queue.complete(job.id);
                continue;
            }
            return Some(LeasedExtraction { job: job.id, extractor: j.extractor, node: j.node, rev: j.rev });
        }
        None
    }

    pub fn complete_extraction(&mut self, job: JobId) {
        let _ = self.stores.queue.complete(job);
    }

    /// One `health:` warning for each extractor that was skipped, naming
    /// what it runs after.
    pub fn report_skipped(&mut self, skipped: Skipped) {
        for ((node, rev, first), names) in skipped.0 {
            let they = if names.len() == 1 { "it runs" } else { "they run" };
            self.raise_health(&format!("{} did not run on {node}@{rev}: {first}, which {they} after, did not complete a run there", names.join(", ")));
        }
    }
}

/// The extractions a drain skipped: by node, revision and the extractor
/// that did not run, those skipped for it.
#[derive(Clone, Debug, Default)]
pub struct Skipped(BTreeMap<(String, String, String), Vec<String>>);

/// A queued extraction, leased to run ([`Engine::lease_extraction`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeasedExtraction {
    pub job: JobId,
    pub extractor: String,
    pub node: String,
    pub rev: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(name: &str, after: &[&str]) -> Declared {
        Declared { name: name.into(), inputs: Vec::new(), after: after.iter().map(|a| a.to_string()).collect() }
    }

    #[test]
    fn inputs_parse_with_globs() {
        assert_eq!(Input::parse("Tree", &[]), Some(Input { kind: Kind::Tree, globs: Vec::new() }));
        let openapi = Input::parse("File #glob:**/openapi.yaml", &[]).unwrap();
        assert_eq!(openapi, Input { kind: Kind::File, globs: vec!["**/openapi.yaml".into()] });
        assert_eq!(Input::parse("Module", &["glob:mod:app/*".into()]).unwrap().globs, vec!["mod:app/*".to_string()]);
        assert_eq!(Input::parse("  ", &[]), None);
    }

    #[test]
    fn globs_match_node_names() {
        assert!(glob("**/openapi.yaml", "doc:app/api/openapi.yaml"));
        assert!(glob("**/openapi.yaml", "openapi.yaml"));
        assert!(!glob("**/openapi.yaml", "doc:app/api/openapi.yml"));
        assert!(glob("app:*", "app:shop"));
        assert!(!glob("app:*", "app:shop/x"));
        assert!(glob("app:sh?p", "app:shop"));
    }

    #[test]
    fn extractors_run_after_what_they_name() {
        let (lsp, rust, cluster, json) =
            (declared("extractor:lsp", &[]), declared("extractor:lsp-rust", &[]), declared("extractor:cluster", &["extractor:lsp", "extractor:lsp-rust", "extractor:gone"]), declared("extractor:lsp-json", &[]));
        let order = ordered(&[&cluster, &json, &lsp, &rust]);
        let names: Vec<&str> = order.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["extractor:lsp", "extractor:lsp-json", "extractor:lsp-rust", "extractor:cluster"]);
        assert_eq!(order[3].1, ["extractor:lsp", "extractor:lsp-rust"], "only what is queued with it");
        let (a, b) = (declared("x:a", &["x:b"]), declared("x:b", &["x:a"]));
        assert_eq!(ordered(&[&a, &b]).len(), 2, "a cycle still runs both");
    }
}
