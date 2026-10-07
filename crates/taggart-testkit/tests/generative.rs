//! kernel/generative end to end: rules that call a mode derive nodes,
//! refreshes are governed writes at the advertised basis, folds keep a
//! reduction tree, and `analyze` refreshes report findings as claims.

use std::cell::RefCell;
use std::rc::Rc;

use taggart_testkit::taggart_engine::{Producer, ProducerOutput, Produced, RefreshContract, SubmitOutcome};
use taggart_testkit::taggart_model::io::RevPoint;
use taggart_testkit::taggart_model::query::FreshnessInfo;
use taggart_testkit::taggart_model::Modality::{Empirical, Observed};
use taggart_testkit::taggart_ports::{BlobPort, LogPort};
use taggart_testkit::Harness;

const DIALECT: &str = r#"
store MUST HAS rule-depth: 3
Module MUST HAS fidelity: 3
Group MUST IS Type
FileSummary MUST IS Type
  HAS fidelity: 2
  HAS schema: `{"type": "object", "required": ["summary"], "properties": {"summary": {"type": "string"}}}`
Domain MUST IS Type
  HAS fidelity: 4
FileFindings MUST IS Type
  EXTENDS Findings
IN-GROUP MUST IS Relation
  HAS gloss: "Module S belongs to group O"
  DOMAIN Module
  RANGE Group
  ADMITS empirical
IN-GROUP MUST ASSERTED-BY Agent @modality:empirical

recipe/file-summary MUST IS Recipe
  HAS spec: "Summarize the module in one sentence"
  HAS mode: derive
  HAS signature: `Module -> FileSummary`
  HAS output: FileSummary
  HAS reads: `content`
  HAS input-cap: 1k tokens
  HAS level: `0 -> 1`
  HAS verify: `embedding >= 0.1`
recipe/domain MUST IS Recipe
  HAS spec: "Name the domain these summaries share"
  HAS mode: integrate
  HAS signature: `Domain, FileSummary -> Domain`
  HAS output: Domain
  HAS branching: 2
  HAS accumulator-kind: bounded
  HAS level: `1 + highest member level`
recipe/file-findings MUST IS Recipe
  HAS spec: "Report what the module requires that static analysis missed"
  HAS mode: analyze
  HAS signature: `Module -> FileFindings`
  HAS output: FileFindings
  HAS prompt: prompt/taggart-claims
  HAS reads: `content, claims(PROVIDES, REQUIRES)`

rule/file-summaries MUST IS Rule
  HAS rule: `?m IS Module => Summary[?m] LIKELY IS FileSummary, derive(recipe/file-summary, Summary[?m], ?m)`
rule/domains MUST IS Rule
  HAS rule: `?m LIKELY IN-GROUP ?g => Domain[?g] LIKELY IS Domain, integrate(recipe/domain, Domain[?g], Summary[?m])`
  HAS pins: inputs
"#;

const FINDINGS_RULE: &str = "rule/file-findings MUST IS Rule
  HAS rule: `?m IS Module => Findings[?m] LIKELY IS FileFindings, analyze(recipe/file-findings, Findings[?m], ?m)`
";

const AGENT: &str = "agent:bob";

fn harness() -> Harness {
    let mut h = Harness::dialect();
    h.install_kernel("kernel/generative");
    install(&mut h, "dialect/summaries", DIALECT);
    h
}

fn install(h: &mut Harness, label: &str, text: &str) {
    let refused: Vec<SubmitOutcome> = h.install(label, text).into_iter().filter(|o| !o.is_committed()).collect();
    assert!(refused.is_empty(), "{refused:#?}");
}

fn module(h: &mut Harness, m: &str, body: &str) {
    let report = h.observe(m, &format!("{m} IS Module\n{body}"));
    assert!(report.outcomes.iter().all(SubmitOutcome::is_committed), "{report:#?}");
}

fn fresh(h: &Harness, node: &str) -> FreshnessInfo {
    h.engine.freshness(node).unwrap_or_else(|| panic!("{node} is not derived"))
}

/// What a well-behaved consumer writes for a contract: a summary of its
/// inputs, or no findings.
fn answer(c: &RefreshContract) -> Vec<u8> {
    let text: String = c.inputs.iter().map(|i| String::from_utf8_lossy(&i.content).replace(['"', '\\', '\n'], " ")).collect();
    match c.mode.as_str() {
        "analyze" => Vec::new(),
        _ => format!("{{\"summary\": \"{}\"}}", text.trim()).into_bytes(),
    }
}

/// Refreshes every node with an offered contract, until none is.
fn refresh_all(h: &mut Harness) -> usize {
    let mut n = 0;
    for _ in 0..20 {
        let offered: Vec<FreshnessInfo> = h.engine.stale_nodes().into_iter().filter(|f| f.offered).collect();
        if offered.is_empty() {
            return n;
        }
        for f in offered {
            let c = h.engine.contract(AGENT, &f.node).expect("an offered contract");
            let out = h.engine.refresh(AGENT, &f.node, &c.basis, &answer(&c)).unwrap();
            assert!(out[0].is_committed(), "{}: {out:#?}", f.node);
            n += 1;
        }
    }
    panic!("refreshing did not settle");
}

#[test]
fn the_kernel_installs_with_its_laws() {
    let h = harness();
    for label in ["grammar/signature", "law/recipe-contract", "law/freshness", "law/refresh"] {
        let law = h.engine.laws().into_iter().find(|l| l.label == label).unwrap_or_else(|| panic!("{label}"));
        assert!(law.error.is_none() && law.fingerprint.is_some(), "{law:?}");
    }
    assert!(h.engine.warnings().is_empty(), "{:#?}", h.engine.warnings());
}

#[test]
fn a_rule_that_calls_a_mode_derives_a_node() {
    let mut h = harness();
    module(&mut h, "mod:a", "; computes invoice tax totals");
    let d = h.get("Summary[mod:a]", Observed, "DERIVES-FROM", "mod:a").expect("the derivation");
    assert_eq!(d.claim.context("recipe"), Some("recipe/file-summary"));
    let f = fresh(&h, "Summary[mod:a]");
    assert_eq!((f.state.as_str(), f.offered, f.mode.as_str()), ("missing", true, "derive"), "{f:?}");
    assert_eq!(f.inputs, [RevPoint::new("mod:a", "r1")]);
    assert_eq!(h.engine.contract(AGENT, "Summary[mod:a]").unwrap().basis, f.basis);
    let read = h.get("Summary[mod:a]", Empirical, "IS", "FileSummary").expect("the derived node");
    assert_eq!(read.freshness.as_ref().map(|f| f.state.as_str()), Some("missing"), "reads carry freshness");
}

#[test]
fn a_refresh_makes_a_node_fresh_once_per_basis() {
    let mut h = harness();
    module(&mut h, "mod:a", "; computes invoice tax totals");
    let c = h.engine.contract(AGENT, "Summary[mod:a]").unwrap();
    let out = h.engine.refresh(AGENT, "Summary[mod:a]", &c.basis, &answer(&c)).unwrap();
    assert!(out[0].is_committed(), "{out:#?}");
    let f = fresh(&h, "Summary[mod:a]");
    assert_eq!((f.state.as_str(), f.offered), ("fresh", false));
    assert!(h.engine.contract(AGENT, "Summary[mod:a]").is_none(), "no contract for a fresh node");

    let again = h.engine.refresh(AGENT, "Summary[mod:a]", &c.basis, b"{\"summary\": \"invoice tax totals again\"}").unwrap();
    assert_eq!(again[0].law(), Some("law/refresh"));
    assert!(again[0].why().iter().any(|w| w.contains("already fresh")), "{again:#?}");
}

#[test]
fn a_refresh_must_match_its_schema_and_basis() {
    let mut h = harness();
    module(&mut h, "mod:a", "; computes invoice tax totals");
    let c = h.engine.contract(AGENT, "Summary[mod:a]").unwrap();
    let bad = h.engine.refresh(AGENT, "Summary[mod:a]", &c.basis, b"invoice tax totals").unwrap();
    assert!(bad[0].why().iter().any(|w| w.contains("is not JSON")), "{bad:#?}");
    let keyless = h.engine.refresh(AGENT, "Summary[mod:a]", &c.basis, b"{\"topic\": \"tax\"}").unwrap();
    assert!(keyless[0].why().iter().any(|w| w.contains("lacks required")), "{keyless:#?}");
    let elsewhere = h.engine.refresh(AGENT, "Summary[mod:a]", "0000", &answer(&c)).unwrap();
    assert!(elsewhere[0].why().iter().any(|w| w.contains("advertised at basis")), "{elsewhere:#?}");
    let unrelated = h.engine.refresh(AGENT, "Summary[mod:a]", &c.basis, b"{\"summary\": \"weather report sunny\"}").unwrap();
    assert!(unrelated[0].why().iter().any(|w| w.contains("embedding check")), "{unrelated:#?}");
    assert_eq!(fresh(&h, "Summary[mod:a]").state, "missing");
}

#[test]
fn a_new_input_revision_stales_and_unread_parts_do_not() {
    let mut h = harness();
    module(&mut h, "mod:a", "; computes invoice tax totals");
    refresh_all(&mut h);
    let before = fresh(&h, "Summary[mod:a]");
    assert_eq!(before.state, "fresh");

    module(&mut h, "mod:a", "; computes invoice tax totals and discounts");
    let after = fresh(&h, "Summary[mod:a]");
    assert_eq!((after.state.as_str(), after.offered), ("stale", true), "{after:?}");
    assert_ne!(after.basis, before.basis);

    install(
        &mut h,
        "dialect/provides",
        "recipe/provides MUST IS Recipe
  HAS spec: \"List what the module provides\"
  HAS mode: derive
  HAS signature: `Module -> FileSummary`
  HAS output: FileSummary
  HAS reads: `claims(PROVIDES)`
rule/provides MUST IS Rule
  HAS rule: `?m IS Module => Provides[?m] LIKELY IS FileSummary, derive(recipe/provides, Provides[?m], ?m)`
",
    );
    refresh_all(&mut h);
    assert_eq!(fresh(&h, "Provides[mod:a]").state, "fresh");
    module(&mut h, "mod:a", "; computes invoice tax totals, discounts and refunds");
    assert_eq!(fresh(&h, "Summary[mod:a]").state, "stale");
    assert_eq!(fresh(&h, "Provides[mod:a]").state, "fresh", "it reads only PROVIDES claims, which did not change");
}

/// Modules `mod:m0..` in `group:g`, each with a summary.
fn group(h: &mut Harness, n: usize) {
    h.declare("group:g MUST IS Group");
    for i in 0..n {
        let m = format!("mod:m{i}");
        module(h, &m, &format!("; part {i} of the billing domain"));
        assert!(h.say_one(AGENT, &format!("{m} LIKELY IN-GROUP group:g")).is_committed());
    }
}

fn tree(h: &Harness) -> Vec<String> {
    h.engine.derived_nodes().into_iter().filter(|n| n.starts_with("Domain[group:g]")).collect()
}

#[test]
fn a_fold_keeps_a_reduction_tree_and_a_member_change_stales_one_path() {
    let mut h = harness();
    group(&mut h, 6);
    let nodes = tree(&h);
    assert!(nodes.len() > 2, "six members, branching 2, need interior nodes: {nodes:?}");
    for n in nodes.iter().filter(|n| n.contains("/t:")) {
        assert!(h.holds(n, Empirical, "IS", "Domain"), "engine:generative declares {n}");
    }
    let root = fresh(&h, "Domain[group:g]");
    assert!(!root.offered && root.why.iter().any(|w| w.contains("waiting for")), "the fold waits for its members' summaries: {root:?}");
    assert!(root.inputs.len() <= 2);

    refresh_all(&mut h);
    assert!(nodes.iter().all(|n| fresh(&h, n).state == "fresh"));
    let at = |h: &Harness, n: &str| fresh(h, n).refreshed.map(|r| r.seq);
    let before: Vec<Option<u64>> = nodes.iter().map(|n| at(&h, n)).collect();

    module(&mut h, "mod:m3", "; part 3 of the billing domain, now with credit notes");
    refresh_all(&mut h);
    assert_eq!(tree(&h), nodes, "the tree's shape depends only on its members");
    let again: Vec<&String> = nodes.iter().zip(&before).filter(|(n, b)| at(&h, n) != **b).map(|(n, _)| n).collect();
    assert!(again.contains(&&"Domain[group:g]".to_string()), "{again:?}");
    assert!(again.len() < nodes.len(), "only the path from mod:m3's summary to the root: {again:?} of {nodes:?}");
}

#[test]
fn verification_is_due_on_a_pinned_integrate_node() {
    let mut h = harness();
    group(&mut h, 2);
    refresh_all(&mut h);
    let root = fresh(&h, "Domain[group:g]");
    assert_eq!(root.state, "fresh");
    assert!(root.verification_due, "rule/domains pins its inputs, and nobody reconstructed it: {root:?}");
    assert!(!fresh(&h, "Summary[mod:m0]").verification_due, "derive needs no reconstruction");
}

#[test]
fn an_unchanged_summary_leaves_its_fold_fresh() {
    let mut h = harness();
    group(&mut h, 2);
    refresh_all(&mut h);
    let root = fresh(&h, "Domain[group:g]");
    assert_eq!(root.state, "fresh");

    // A new revision of the module that its summary does not reflect.
    module(&mut h, "mod:m0", "; part 0 of the billing domain");
    let s = fresh(&h, "Summary[mod:m0]");
    let head = h.engine.stores().log.head_revision("Summary[mod:m0]").unwrap().revision;
    let same = h.engine.stores().blobs.get(&head.content_hash).unwrap();
    assert_eq!(s.state, "fresh", "the same content is the same basis");
    module(&mut h, "mod:m0", "; part 0 of the billing domain; reformatted");
    let s = fresh(&h, "Summary[mod:m0]");
    assert_eq!(s.state, "stale");
    let out = h.engine.refresh(AGENT, "Summary[mod:m0]", &s.basis, &same).unwrap();
    assert!(out[0].is_committed(), "{out:#?}");
    assert_eq!(fresh(&h, "Summary[mod:m0]").state, "fresh");
    assert_eq!(fresh(&h, "Domain[group:g]").state, "fresh", "early cutoff: the summary's content did not change");
}

#[test]
fn the_store_caps_levels_and_recipes_cap_fanout() {
    let mut h = harness();
    install(&mut h, "dialect/levels", "store MUST HAS max-level: 1\n");
    group(&mut h, 2);
    refresh_all(&mut h);
    let root = fresh(&h, "Domain[group:g]");
    assert!(!root.offered && root.why.iter().any(|w| w.contains("max-level 1")), "{root:?}");

    install(
        &mut h,
        "dialect/fanout",
        "recipe/tagline MUST IS Recipe
  HAS spec: \"A tagline\"
  HAS mode: derive
  HAS signature: `Module -> FileSummary`
  HAS output: FileSummary
  HAS fanout: 1
rule/taglines MUST IS Rule
  HAS rule: `?m IS Module => TaglineA[?m] LIKELY IS FileSummary, TaglineB[?m] LIKELY IS FileSummary, derive(recipe/tagline, TaglineA[?m], ?m), derive(recipe/tagline, TaglineB[?m], ?m)`
",
    );
    let fed: Vec<String> = h.engine.derived_nodes().into_iter().filter(|n| n.starts_with("Tagline") && n.ends_with("[mod:m0]")).collect();
    assert_eq!(fed, ["TaglineA[mod:m0]"], "mod:m0 feeds one output of recipe/tagline");
}

#[test]
fn a_retracted_premise_drops_the_derivation() {
    let mut h = harness();
    module(&mut h, "mod:a", "; computes invoice tax totals");
    assert!(h.engine.freshness("Summary[mod:a]").is_some());
    let report = h.observe("mod:a", "; no longer a module");
    assert!(report.outcomes.iter().all(SubmitOutcome::is_committed), "{report:#?}");
    assert!(h.engine.freshness("Summary[mod:a]").is_none(), "the rule no longer fires");
    assert!(h.get("Summary[mod:a]", Observed, "DERIVES-FROM", "mod:a").is_none());
}

#[test]
fn refreshes_replay_from_the_record() {
    let mut h = harness();
    group(&mut h, 3);
    refresh_all(&mut h);
    let replayed = h.engine.replay().unwrap();
    assert!(replayed.unreplayable.is_empty(), "{:?}", replayed.unreplayable);
    assert!(replayed.mismatches(&h.engine).is_empty(), "{:?}", replayed.mismatches(&h.engine));
    assert_eq!(replayed.engine.freshness("Domain[group:g]").map(|f| f.state), Some("fresh".into()));
}

// ---------------------------------------------------------------- producers

const FINGERPRINT: &str = "4444444444444444444444444444444444444444444444444444444444444444";

fn producer_decl(recipes: &str) -> String {
    format!(
        "producer:sum MUST IS Producer
  HAS hook: react
  HAS matches: `became stale: {recipes}`
  HAS implementation: `@acme/sum@1.0.0#sum@sha256:{FINGERPRINT}`
REFRESHES MUST ASSERTED-BY producer:sum @modality:empirical
REQUIRES MUST ASSERTED-BY producer:sum @modality:empirical
"
    )
}

/// Answers every contract with [`answer`], or with what `findings` says for
/// an analyze contract, and keeps each contract it got.
struct Summarizer {
    seen: Rc<RefCell<Vec<RefreshContract>>>,
    findings: Rc<RefCell<String>>,
}

impl Producer for Summarizer {
    fn deliver(&mut self, _: &taggart_testkit::taggart_engine::Delivery) -> Result<ProducerOutput, String> {
        Ok(ProducerOutput::default())
    }

    fn stale(&mut self, c: &RefreshContract) -> Result<ProducerOutput, String> {
        self.seen.borrow_mut().push(c.clone());
        let content = if c.mode == "analyze" { self.findings.borrow().clone().into_bytes() } else { answer(c) };
        let claims = if c.mode == "analyze" { taggart_testkit::claims(&self.findings.borrow()) } else { Vec::new() };
        let inputs = c.inputs.iter().filter(|i| !i.rev.is_empty()).map(|i| RevPoint::new(i.node.clone(), i.rev.clone())).collect();
        Ok(ProducerOutput {
            claims,
            revisions: vec![Produced { node: c.node.clone(), rev: "p1".into(), parents: Vec::new(), content, inputs }],
        })
    }
}

fn attach(h: &mut Harness, recipes: &str) -> (Rc<RefCell<Vec<RefreshContract>>>, Rc<RefCell<String>>) {
    install(h, "dialect/producer", &producer_decl(recipes));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let findings = Rc::new(RefCell::new(String::new()));
    let p = Summarizer { seen: seen.clone(), findings: findings.clone() };
    h.engine.attach_producer("producer:sum", FINGERPRINT, Box::new(p)).expect("attach");
    (seen, findings)
}

#[test]
fn a_producer_refreshes_what_became_stale() {
    let mut h = harness();
    let (seen, _) = attach(&mut h, "recipe/file-summary");
    module(&mut h, "mod:a", "; computes invoice tax totals");
    assert_eq!(h.engine.pending_stale("producer:sum").len(), 1);
    h.engine.run_jobs();
    assert_eq!(seen.borrow().len(), 1);
    let f = fresh(&h, "Summary[mod:a]");
    assert_eq!(f.state, "fresh", "{f:?} {:#?}", h.engine.warnings());
    assert_eq!(f.refreshed.as_ref().map(|r| r.source.as_str()), Some("producer:sum"));
    assert!(h.engine.pending_stale("producer:sum").is_empty());

    module(&mut h, "mod:a", "; computes invoice tax totals and discounts");
    assert_eq!(h.engine.pending_stale("producer:sum").len(), 1, "the new basis queues one event");
    h.engine.run_jobs();
    assert_eq!(fresh(&h, "Summary[mod:a]").state, "fresh");
    assert_eq!(seen.borrow().len(), 2);
}

/// Fails every refresh of the nodes in `failing`, and answers the rest.
struct Flaky {
    failing: Vec<&'static str>,
    inner: Summarizer,
}

impl Producer for Flaky {
    fn deliver(&mut self, d: &taggart_testkit::taggart_engine::Delivery) -> Result<ProducerOutput, String> {
        self.inner.deliver(d)
    }

    fn stale(&mut self, c: &RefreshContract) -> Result<ProducerOutput, String> {
        if self.failing.contains(&c.node.as_str()) {
            return Err("the model is down".into());
        }
        self.inner.stale(c)
    }
}

#[test]
fn a_failing_refresh_waits_while_the_others_go_ahead() {
    let mut h = harness();
    install(&mut h, "dialect/producer", &producer_decl("recipe/file-summary"));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let inner = Summarizer { seen: seen.clone(), findings: Rc::new(RefCell::new(String::new())) };
    let failing = vec!["Summary[mod:a]", "Summary[mod:c]", "Summary[mod:d]", "Summary[mod:e]"];
    h.engine.attach_producer("producer:sum", FINGERPRINT, Box::new(Flaky { failing, inner })).expect("attach");
    for m in ["a", "b", "c", "d", "e", "f"] {
        module(&mut h, &format!("mod:{m}"), &format!("; module {m} computes invoice totals"));
    }

    h.engine.run_jobs();
    assert_eq!(fresh(&h, "Summary[mod:b]").state, "fresh", "mod:a's failure does not hold mod:b back");
    assert_eq!(fresh(&h, "Summary[mod:f]").state, "missing", "three failures in a row end the pass");
    assert_eq!(h.engine.pending_stale("producer:sum").len(), 5);

    h.engine.run_jobs();
    assert_eq!(fresh(&h, "Summary[mod:f]").state, "fresh", "the next pass skips what is backing off");
    assert_eq!(h.engine.pending_stale("producer:sum").len(), 4);
    assert_eq!(h.engine.warnings().iter().filter(|w| w.contains("the model is down")).count(), 4);
}

// ---------------------------------------------------------------- partitions

/// Runs `inner` a partition of `size` at a time, logging each partition's
/// nodes. After answering `Summary[mod:a]` it also writes a new revision of
/// `mod:b`, when `rewrite` is set.
struct Batched<P: Producer> {
    inner: P,
    size: usize,
    partitions: Rc<RefCell<Vec<Vec<String>>>>,
    rewrite: bool,
}

impl<P: Producer> Producer for Batched<P> {
    fn deliver(&mut self, d: &taggart_testkit::taggart_engine::Delivery) -> Result<ProducerOutput, String> {
        self.inner.deliver(d)
    }

    fn stale(&mut self, c: &RefreshContract) -> Result<ProducerOutput, String> {
        let mut out = self.inner.stale(c)?;
        if self.rewrite && c.node == "Summary[mod:a]" {
            self.rewrite = false;
            let content = b"mod:b IS Module\n; module b computes invoice totals, rewritten".to_vec();
            out.revisions.push(Produced { node: "mod:b".into(), rev: "r9".into(), parents: Vec::new(), content, inputs: Vec::new() });
        }
        Ok(out)
    }

    fn concurrency(&self) -> usize {
        self.size
    }

    fn stale_batch(&mut self, contracts: &[RefreshContract], done: &mut dyn FnMut(usize, Result<ProducerOutput, String>)) {
        self.partitions.borrow_mut().push(contracts.iter().map(|c| c.node.clone()).collect());
        for (i, c) in contracts.iter().enumerate() {
            done(i, self.stale(c));
        }
    }
}

fn batched<P: Producer + 'static>(h: &mut Harness, inner: P, size: usize, rewrite: bool) -> Rc<RefCell<Vec<Vec<String>>>> {
    install(h, "dialect/producer", &producer_decl("recipe/file-summary"));
    let partitions = Rc::new(RefCell::new(Vec::new()));
    let p = Batched { inner, size, partitions: partitions.clone(), rewrite };
    h.engine.attach_producer("producer:sum", FINGERPRINT, Box::new(p)).expect("attach");
    partitions
}

fn summarizer() -> (Summarizer, Rc<RefCell<Vec<RefreshContract>>>) {
    let seen = Rc::new(RefCell::new(Vec::new()));
    (Summarizer { seen: seen.clone(), findings: Rc::new(RefCell::new(String::new())) }, seen)
}

#[test]
fn stale_events_are_handed_over_a_partition_at_a_time_and_commit_in_order() {
    let mut h = harness();
    let (inner, _) = summarizer();
    let partitions = batched(&mut h, inner, 3, false);
    for i in 0..10 {
        module(&mut h, &format!("mod:m{i}"), &format!("; module {i} computes invoice totals"));
    }
    assert_eq!(h.engine.pending_stale("producer:sum").len(), 10);
    h.engine.run_jobs();
    let sizes: Vec<usize> = partitions.borrow().iter().map(Vec::len).collect();
    assert_eq!(sizes, [3, 3, 3, 1], "never the whole queue");
    let order: Vec<String> = partitions.borrow().concat();
    let seqs: Vec<u64> = order.iter().map(|n| fresh(&h, n).refreshed.expect("refreshed").seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "refreshes commit in the order they were handed over: {order:?} {seqs:?}");
    assert!(h.engine.pending_stale("producer:sum").is_empty());
}

#[test]
fn a_result_whose_node_moved_during_its_partition_is_dropped() {
    let mut h = harness();
    let (inner, seen) = summarizer();
    let partitions = batched(&mut h, inner, 2, true);
    module(&mut h, "mod:a", "; module a computes invoice totals");
    module(&mut h, "mod:b", "; module b computes invoice totals");
    let outs = h.engine.run_jobs();
    let refused: Vec<&SubmitOutcome> = outs.iter().filter(|o| !o.is_committed()).collect();
    assert!(refused.is_empty(), "the result for the old basis is not proposed, to be refused: {refused:#?}");
    let asked: Vec<String> = seen.borrow().iter().filter(|c| c.node == "Summary[mod:b]").map(|c| c.basis.clone()).collect();
    assert_eq!(asked.len(), 2, "asked again at the basis mod:b moved to: {:?}", partitions.borrow());
    assert_ne!(asked[0], asked[1]);
    let b = fresh(&h, "Summary[mod:b]");
    assert_eq!((b.state.as_str(), b.basis.as_str()), ("fresh", asked[1].as_str()), "{b:?}");
    assert_eq!(b.inputs, [RevPoint::new("mod:b", "r9")]);
    let refreshes = h.engine.find_all("producer:sum", "REFRESHES", "Summary[mod:b]", true);
    assert_eq!(refreshes.len(), 1, "the result for the old basis was never proposed: {refreshes:#?}");
    assert!(h.engine.warnings().is_empty(), "{:#?}", h.engine.warnings());
}

#[test]
fn failures_in_a_row_across_partitions_stop_the_pass() {
    let mut h = harness();
    let (inner, _) = summarizer();
    let failing = vec!["Summary[mod:a]", "Summary[mod:b]", "Summary[mod:c]", "Summary[mod:d]"];
    let partitions = batched(&mut h, Flaky { failing, inner }, 2, false);
    for m in ["a", "b", "c", "d", "e", "f"] {
        module(&mut h, &format!("mod:{m}"), &format!("; module {m} computes invoice totals"));
    }
    h.engine.run_jobs();
    assert_eq!(partitions.borrow().len(), 2, "four failures in two partitions end the pass: {:?}", partitions.borrow());
    assert_eq!(fresh(&h, "Summary[mod:e]").state, "missing");
    h.engine.run_jobs();
    assert_eq!(fresh(&h, "Summary[mod:e]").state, "fresh", "the next pass skips what is backing off");
    assert_eq!(fresh(&h, "Summary[mod:f]").state, "fresh");
}

// ---------------------------------------------------------------- analyze

fn analyzing() -> (Harness, Rc<RefCell<Vec<RefreshContract>>>, Rc<RefCell<String>>) {
    let mut h = harness();
    install(&mut h, "dialect/findings", FINDINGS_RULE);
    let (seen, findings) = attach(&mut h, "recipe/file-findings");
    module(&mut h, "mod:b", "cap:mod_b#post IS Capability\nmod:b PROVIDES cap:mod_b#post");
    (h, seen, findings)
}

#[test]
fn an_analyze_contract_carries_the_prompt_and_vocabulary() {
    let (mut h, seen, _) = analyzing();
    module(&mut h, "mod:a", "; posts invoices to the ledger");
    h.engine.run_jobs();
    let c = seen.borrow().iter().find(|c| c.node == "Findings[mod:a]").cloned().expect("a findings contract");
    let prompt = std::fs::read_to_string(taggart_testkit::fixtures_dir().join("../../taggart-generative-laws/prompts/taggart-claims.md")).unwrap();
    assert_eq!(c.prompt.as_deref(), Some(prompt.as_str()), "the pinned prompt, verbatim");
    let relations: Vec<&str> = c.vocabulary.iter().map(|v| v.relation.as_str()).collect();
    assert_eq!(relations, ["REQUIRES"], "what producer:sum is granted, less REFRESHES");
    assert!(c.vocabulary[0].gloss.is_some() && c.vocabulary[0].modalities == ["empirical"], "{:?}", c.vocabulary);
    assert!(c.known.contains("mod:a IS Module"), "{}", c.known);
    assert_eq!(fresh(&h, "Findings[mod:a]").state, "fresh");
}

#[test]
fn findings_are_admitted_under_grants_and_closed_world_per_node() {
    let (mut h, seen, findings) = analyzing();
    h.engine.run_jobs();
    *findings.borrow_mut() = "mod:a LIKELY REQUIRES cap:mod_b#post @src:L3\nmod:a LIKELY PROVIDES cap:mod_b#post".into();
    module(&mut h, "mod:a", "; posts invoices to the ledger");
    let outs = h.engine.run_jobs();
    assert!(h.holds("mod:a", Empirical, "REQUIRES", "cap:mod_b#post"), "{:#?}", h.engine.warnings());
    assert!(!h.holds("mod:a", Empirical, "PROVIDES", "cap:mod_b#post"));
    let provides = outs.iter().filter_map(SubmitOutcome::claim).find(|c| c.relation == "PROVIDES").expect("the finding");
    assert!(provides.tags.iter().any(|t| t == "suggested"), "an ungranted finding is only a suggestion: {provides:?}");
    let head = h.engine.stores().log.head_revision("Findings[mod:a]").unwrap().revision;
    assert_eq!(fresh(&h, "Findings[mod:a]").refreshed.and_then(|r| r.rev), Some(head.rev));
    assert_eq!(fresh(&h, "Findings[mod:a]").state, "fresh");
    let asked = seen.borrow().iter().filter(|c| c.node == "Findings[mod:a]").count();
    assert_eq!(asked, 1, "the node reads REQUIRES, but its own findings do not stale it");

    *findings.borrow_mut() = String::new();
    module(&mut h, "mod:a", "; posts invoices to the ledger, in batches");
    h.engine.run_jobs();
    let last = seen.borrow().last().cloned().unwrap();
    assert_eq!(last.node, "Findings[mod:a]");
    assert!(!last.known.contains("REQUIRES"), "its own findings are reported afresh, not shown as known: {}", last.known);
    assert_eq!(fresh(&h, "Findings[mod:a]").state, "fresh");
    assert!(!h.holds("mod:a", Empirical, "REQUIRES", "cap:mod_b#post"), "the next refresh no longer reports it");
}

#[test]
fn a_finding_meets_what_the_extractor_observed() {
    let (mut h, _, findings) = analyzing();
    *findings.borrow_mut() = "mod:a LIKELY REQUIRES cap:mod_b#post".into();
    module(&mut h, "mod:a", "mod:a REQUIRES cap:mod_b#post");
    h.engine.run_jobs();
    let r = h.get("mod:a", Empirical, "REQUIRES", "cap:mod_b#post").expect("the finding");
    assert!(h.holds("mod:a", Observed, "REQUIRES", "cap:mod_b#post"));
    assert_eq!(r.belief.sources, ["producer:sum"], "{r:?}");
}

#[test]
fn a_missing_prompt_disables_its_recipes_and_a_new_prompt_stales_them() {
    let mut h = harness();
    install(&mut h, "dialect/findings", FINDINGS_RULE);
    module(&mut h, "mod:a", "; posts invoices to the ledger");
    let before = fresh(&h, "Findings[mod:a]");
    assert!(before.offered, "{before:?}");

    install(&mut h, "dialect/prompt", "prompt/taggart-claims MUST HAS text: `file://prompts/other.md@sha256:0000000000000000000000000000000000000000000000000000000000000000`\n");
    let blocked = fresh(&h, "Findings[mod:a]");
    assert!(!blocked.offered && blocked.why.iter().any(|w| w.contains("is not in the store")), "{blocked:?}");
    assert!(h.engine.contract(AGENT, "Findings[mod:a]").is_none());

    let text = b"Report findings as claims, one per line.\n";
    let hex = h.engine.put_prompt(text);
    install(&mut h, "dialect/prompt", &format!("prompt/taggart-claims MUST HAS text: `file://prompts/other.md@sha256:{hex}`\n"));
    let after = fresh(&h, "Findings[mod:a]");
    assert!(after.offered, "{after:?}");
    assert_ne!(after.basis, before.basis, "the prompt's hash is part of the recipe hash");
}

const CURRIED: &str = "domain:billing MUST IS Domain
recipe/summarize-in-domain MUST IS Recipe
  HAS spec: \"Summarize the module for the domain\"
  HAS mode: derive
  HAS signature: `Domain, Module -> FileSummary`
  HAS output: FileSummary
  HAS reads: `content`
recipe/summarize-for-billing MUST IS Recipe
  HAS curries: recipe/summarize-in-domain
  HAS binds: domain:billing
rule/billing MUST IS Rule
  HAS rule: `?m IS Module => Billing[?m] LIKELY IS FileSummary, derive(recipe/summarize-for-billing, Billing[?m], ?m)`
";

/// The summaries dialect, a recipe curried over `domain:billing`, and `mod:a`.
fn curried() -> Harness {
    let mut h = harness();
    install(&mut h, "dialect/billing", CURRIED);
    h.commit("domain:billing", "billing: invoices, tax and refunds");
    module(&mut h, "mod:a", "; computes invoice tax totals");
    h
}

#[test]
fn a_curried_recipe_derives_from_one_input_and_its_contract_reads_the_bound_one_first() {
    let mut h = curried();
    let d = h.get("Billing[mod:a]", Observed, "DERIVES-FROM", "mod:a").expect("the derivation");
    assert_eq!(d.claim.context("recipe"), Some("recipe/summarize-for-billing"));
    let f = fresh(&h, "Billing[mod:a]");
    assert_eq!((f.state.as_str(), f.offered, f.mode.as_str()), ("missing", true, "derive"), "{f:?}");
    assert_eq!(f.inputs, [RevPoint::new("domain:billing", "r1"), RevPoint::new("mod:a", "r1")]);

    let c = h.engine.contract(AGENT, "Billing[mod:a]").unwrap();
    assert_eq!(c.recipe, "recipe/summarize-for-billing");
    assert_eq!(c.spec, "Summarize the module for the domain", "the base recipe's contract");
    let inputs: Vec<(&str, String)> = c.inputs.iter().map(|i| (i.node.as_str(), String::from_utf8_lossy(&i.content).into_owned())).collect();
    assert_eq!(inputs[0], ("domain:billing", "billing: invoices, tax and refunds\n".to_string()));
    assert_eq!(inputs[1].0, "mod:a");
    let out = h.engine.refresh(AGENT, "Billing[mod:a]", &c.basis, &answer(&c)).unwrap();
    assert!(out[0].is_committed(), "{out:#?}");
    assert_eq!(fresh(&h, "Billing[mod:a]").state, "fresh");
}

#[test]
fn a_new_revision_of_the_bound_node_stales_what_the_curried_recipe_derived() {
    let mut h = curried();
    refresh_all(&mut h);
    let before = fresh(&h, "Billing[mod:a]");
    assert_eq!(before.state, "fresh");
    h.commit("domain:billing", "billing: invoices, tax, refunds and dunning");
    let after = fresh(&h, "Billing[mod:a]");
    assert_eq!((after.state.as_str(), after.offered), ("stale", true), "{after:?}");
    assert_ne!(after.basis, before.basis);
    assert_eq!(fresh(&h, "Summary[mod:a]").state, "fresh", "the uncurried summary does not read domain:billing");
}

#[test]
fn the_contract_law_refuses_currying_a_fold_or_one_input_and_widening() {
    let mut h = harness();
    install(&mut h, "dialect/billing", CURRIED);
    let refused = |h: &mut Harness, text: &str, why: &str| {
        let outs = h.install("dialect/more", text);
        let o = outs.iter().find(|o| !o.is_committed()).unwrap_or_else(|| panic!("{text} was admitted: {outs:#?}"));
        assert_eq!(o.law(), Some("law/recipe-contract"), "{o:#?}");
        assert!(o.why().iter().any(|w| w.contains(why)), "{o:#?}");
    };
    refused(&mut h, "recipe/x MUST IS Recipe\n  HAS curries: recipe/domain\n  HAS binds: domain:billing\n", "a fold");
    refused(&mut h, "recipe/y MUST IS Recipe\n  HAS curries: recipe/file-summary\n  HAS binds: domain:billing\n", "takes one input");
    refused(
        &mut h,
        "recipe/z MUST IS Recipe\n  HAS curries: recipe/summarize-in-domain\n  HAS binds: domain:billing\n  HAS input-cap: 64k tokens\n",
        "takes its `input-cap`",
    );
}
