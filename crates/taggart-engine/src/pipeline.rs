//! The write pipeline (D11): intake, key, block, register, admit, commit.

use std::collections::BTreeSet;

use taggart_model::io::{
    AdmitInput, CellDecl, CommitInput, DeclKind, Declaration, Existence, KeyOutput, LawDecl, NodeDecl, OverrideDecl,
    ParseInput, ParseOutput, RevPoint, Shape, ValidTime, WriteView,
};
use taggart_model::{codec, Claim, ClaimId, Modality, Term, Verdict, Write, FULL_CONFIDENCE, STORE_SCOPE, SYSTEM_PRINCIPAL};
use taggart_ports::{
    Assertion, Backend, BlobPort, Edge, Effect, FactPort, LawArtifact, LawUse, LogPort, LogRecord, ProjectionPort, ProposalId,
    QueuePort, Seq, SupportKind,
};

use taggart_host::{entry, Entry};

use crate::extract::ExtractHost;
use crate::require::Requirement;
use crate::schema::{self, BootView, ClaimView, LawDef, Matcher};
use crate::{Blocked, Engine, EngineError, Held, LoadedLaw};

/// How many times one write may be capped and re-admitted.
const MAX_CAPS: usize = 4;
/// How deep a law may split its input.
const MAX_SPLIT_DEPTH: usize = 8;

/// An entry point whose laws return verdicts.
pub(crate) trait Verdicts: Entry<Output = Verdict> {}

impl<E: Entry<Output = Verdict>> Verdicts for E {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    Committed { proposal: ProposalId, id: ClaimId, claim: Claim },
    Rejected { proposal: ProposalId, law: String, why: Vec<String> },
    Held { proposal: ProposalId, law: String, queue: String, why: Vec<String> },
    Blocked { proposal: ProposalId, law: String },
}

impl SubmitOutcome {
    pub fn proposal(&self) -> ProposalId {
        match self {
            SubmitOutcome::Committed { proposal, .. }
            | SubmitOutcome::Rejected { proposal, .. }
            | SubmitOutcome::Held { proposal, .. }
            | SubmitOutcome::Blocked { proposal, .. } => *proposal,
        }
    }

    pub fn id(&self) -> Option<&ClaimId> {
        match self {
            SubmitOutcome::Committed { id, .. } => Some(id),
            _ => None,
        }
    }

    /// The committed claim, with its final modality and tags.
    pub fn claim(&self) -> Option<&Claim> {
        match self {
            SubmitOutcome::Committed { claim, .. } => Some(claim),
            _ => None,
        }
    }

    pub fn is_committed(&self) -> bool {
        matches!(self, SubmitOutcome::Committed { .. })
    }

    /// The law that rejected, held, or blocked the write.
    pub fn law(&self) -> Option<&str> {
        match self {
            SubmitOutcome::Committed { .. } => None,
            SubmitOutcome::Rejected { law, .. } | SubmitOutcome::Held { law, .. } | SubmitOutcome::Blocked { law, .. } => {
                Some(law)
            }
        }
    }

    pub fn why(&self) -> &[String] {
        match self {
            SubmitOutcome::Rejected { why, .. } | SubmitOutcome::Held { why, .. } => why,
            _ => &[],
        }
    }
}

/// What [`Engine::check`] found a write would get.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// As `submit` would answer it, with proposal 0.
    pub outcome: SubmitOutcome,
    /// The caps and demotions it would get, by law.
    pub judged: Vec<(String, Verdict)>,
}

enum Admission {
    Admit { write: Write, key: KeyOutput, capped: bool },
    Stop(SubmitOutcome),
}

enum Admitted {
    Admit { write: Write, key: KeyOutput, capped: bool },
    /// `by_law` when an admit law's own verdict, which is logged with the rest.
    Refused { law: String, why: Vec<String>, by_law: bool },
    Held { write: Write, law: String, queue: String, why: Vec<String> },
}

impl<B: Backend> Engine<B> {
    /// Proposes one write and runs everything it sets off to a fixpoint.
    pub fn submit(&mut self, write: Write) -> SubmitOutcome {
        let outcome = self.propose(write);
        self.settle();
        outcome
    }

    /// Parses text with `grammar/claim` and proposes each claim, with the
    /// `@kernel` context set to `kernel`. Declarations take effect when the
    /// whole text has been processed.
    pub fn install(&mut self, kernel: &str, writer: &str, text: &str) -> Result<Vec<SubmitOutcome>, EngineError> {
        let parsed: ParseOutput = self
            .computing::<entry::Parse>(Some("claim"), &ParseInput { part: "claim".into(), text: text.into() })
            .map_err(EngineError::Law)?;
        let claims = match parsed {
            ParseOutput::Claims(c) => c,
            ParseOutput::Error(f) => {
                return Err(EngineError::Parse { message: f.message, line: f.span.line, col: f.span.col })
            }
            ParseOutput::Rule(_) => return Err(EngineError::Law("grammar/claim returned a rule".into())),
        };
        let claims: Vec<Claim> = claims
            .into_iter()
            .map(|p| {
                let mut claim = p.claim;
                claim.set_context("kernel", kernel);
                claim
            })
            .collect();
        self.batch = Some(claims.clone());
        self.depth += 1;
        let outcomes = claims.into_iter().map(|claim| self.propose(Write::new(claim, writer))).collect();
        self.depth -= 1;
        self.batch = None;
        self.refused_nodes.clear();
        self.demoted_nodes.clear();
        self.activation_pending = true;
        self.settle();
        Ok(outcomes)
    }

    /// Logs a write at intake and takes it through the pipeline. Consequences
    /// (rule firings, confront outcomes) run when the engine settles.
    pub(crate) fn propose(&mut self, write: Write) -> SubmitOutcome {
        let proposal = self.new_proposal();
        let _ = self.stores.log.append(LogRecord::Proposal { id: proposal, write: write.clone() });
        self.count_refresh(&write);
        self.process(proposal, write)
    }

    pub(crate) fn process(&mut self, proposal: ProposalId, mut write: Write) -> SubmitOutcome {
        let start = self.stores.log.head();
        if write.claim.confidence == Some(0) {
            // Retraction is an append at 0% (ARCHITECTURE 3.3).
            write.retract = true;
        }
        // Within an install, a refused declaration refuses the rest of what
        // the text says about its node, and a demoted one demotes it.
        let subject = write.claim.subject_id();
        if let Some((law, why)) = self.refused_nodes.get(&subject).cloned() {
            return self.rejected(proposal, &law, why);
        }
        if let Some(tag) = self.demoted_nodes.get(&subject).cloned() {
            write.claim.add_tag(&tag);
        }
        let key = match self.key(&write.claim) {
            Ok(k) => k,
            Err(e) => return self.rejected(proposal, "law/claim-key", vec![e]),
        };
        if let Some(why) = self.root_check(&write, &key.key.relation) {
            return self.rejected(proposal, "law/root", why);
        }
        if let Some(why) = self.dismissal_check(&write, &key) {
            return self.rejected(proposal, "law/dismissal", why);
        }
        if let Some(law) = self.blocking_law(&write, &key.id) {
            return self.block(proposal, write, Some(key.id), law);
        }
        if !write.retract {
            if let Some(stop) = self.register(proposal, &mut write, &key) {
                return stop;
            }
        }
        let (write, key, capped) = match self.admit(proposal, write, key) {
            Admission::Admit { write, key, capped } => (write, key, capped),
            Admission::Stop(outcome) => return outcome,
        };
        match self.commit(proposal, &write, &key, capped, start) {
            Ok(()) => SubmitOutcome::Committed { proposal, id: key.id, claim: write.claim },
            Err(why) => self.rejected(proposal, "core", vec![why]),
        }
    }

    fn rejected(&mut self, proposal: ProposalId, law: &str, why: Vec<String>) -> SubmitOutcome {
        let verdict = Verdict::Reject { why: why.clone() };
        let _ = self.stores.log.append(LogRecord::Verdict { proposal, law: law.into(), verdict });
        SubmitOutcome::Rejected { proposal, law: law.into(), why }
    }

    fn block(&mut self, proposal: ProposalId, write: Write, key: Option<ClaimId>, law: String) -> SubmitOutcome {
        let _ = self.stores.log.append(LogRecord::Blocked { proposal, law: law.clone() });
        self.blocked.push(Blocked { proposal, write, key, law: law.clone() });
        SubmitOutcome::Blocked { proposal, law }
    }

    /// A write waits if a law that would judge it is still unresolved, or if an
    /// earlier proposal on the same key is waiting.
    fn blocking_law(&self, write: &Write, id: &ClaimId) -> Option<String> {
        if let Some(b) = self.blocked.iter().find(|b| b.key.as_ref() == Some(id)) {
            return Some(b.law.clone());
        }
        self.laws
            .values()
            .find(|l| l.package.is_none() && self.matches(&l.def.matches, write))
            .map(|l| l.def.label.clone())
    }

    pub(crate) fn matches(&self, matchers: &[Matcher], write: &Write) -> bool {
        let view = self.view();
        matchers.iter().any(|m| match m {
            Matcher::All => true,
            Matcher::Using(r) => schema::canonical(&view, &write.claim.relation) == schema::canonical(&view, r),
            Matcher::By(s) => &write.source == s || schema::types(&view, &write.source).contains(s),
            Matcher::Stale(_) => false,
        })
    }

    /// The declarations a write makes: a rule (`HAS rule:`), a grant (`R MUST
    /// ASSERTED-BY S`), a law (`L MUST IS Law`), and, within an install, a
    /// node (`X MUST IS T`), checked against its types' shapes.
    pub(crate) fn declaration(&mut self, write: &Write, key: &KeyOutput) -> Result<Vec<Declaration>, (String, Vec<String>)> {
        let c = &write.claim;
        if c.modality != Modality::Must || c.negated {
            return Ok(Vec::new());
        }
        let decl = |kind| Declaration { writer: write.source.clone(), kernel: c.context("kernel").unwrap_or_default().into(), kind };
        if !c.via_has && key.key.relation == "IS" {
            let node = c.subject_id();
            let mut out = Vec::new();
            if c.object == Term::node("Law") {
                out.push(decl(DeclKind::Law(self.law_decl(&node, c))));
            }
            if self.batch.is_some() {
                out.push(decl(DeclKind::Node(self.node_decl(&node))));
            }
            return Ok(out);
        }
        self.single_declaration(write, key).map(|d| d.into_iter().collect())
    }

    fn single_declaration(&self, write: &Write, key: &KeyOutput) -> Result<Option<Declaration>, (String, Vec<String>)> {
        let c = &write.claim;
        let decl = |kind| Declaration { writer: write.source.clone(), kernel: c.context("kernel").unwrap_or_default().into(), kind };
        if c.via_has && key.key.relation == "rule" {
            let text = schema::text(&c.object);
            let parsed: ParseOutput = self
                .computing::<entry::Parse>(Some("rule-text"), &ParseInput { part: "rule-text".into(), text: text.clone() })
                .map_err(|e| ("grammar/rule".to_string(), vec![e]))?;
            return match parsed {
                ParseOutput::Rule(rule) => Ok(Some(decl(DeclKind::Rule { label: c.subject_id(), text, rule }))),
                ParseOutput::Error(f) => Err((
                    "grammar/rule".into(),
                    vec![format!("{}: {} at column {}", c.subject_id(), f.message, f.span.col)],
                )),
                ParseOutput::Claims(_) => Err(("grammar/rule".into(), vec!["grammar/rule returned claims".into()])),
            };
        }
        if !c.via_has && key.key.relation == "ASSERTED-BY" {
            let view = self.view();
            let modality = c.context("modality").and_then(Modality::from_name).unwrap_or(Modality::Observed);
            let relation = schema::canonical(&view, &c.subject_id());
            return Ok(Some(decl(DeclKind::Grant { relation, grantee: c.object_id(), modality })));
        }
        Ok(None)
    }

    fn register(&mut self, proposal: ProposalId, write: &mut Write, key: &KeyOutput) -> Option<SubmitOutcome> {
        let decls = match self.declaration(write, key) {
            Ok(d) => d,
            Err((law, why)) => return Some(self.rejected(proposal, &law, why)),
        };
        let subject = write.claim.subject_id();
        let installing = self.batch.is_some();
        for decl in decls {
            let (verdict, law) = self.run_verdicts::<entry::Register>(proposal, write, &decl);
            match verdict {
                Verdict::Reject { why } => {
                    if installing {
                        self.refused_nodes.insert(subject, (law.clone(), why.clone()));
                    }
                    return Some(SubmitOutcome::Rejected { proposal, law, why });
                }
                Verdict::Hold { queue, why } => return Some(self.hold(proposal, write.clone(), law, queue, why)),
                Verdict::Demote { tag, .. } => {
                    write.claim.add_tag(&tag);
                    if installing {
                        self.demoted_nodes.insert(subject.clone(), tag);
                    }
                }
                _ => {}
            }
            if let DeclKind::Rule { label, rule, .. } = decl.kind {
                self.pending_rules.insert(label, rule);
            }
        }
        None
    }

    /// What a law declaration says, with its artifact vendored: fetched,
    /// fingerprint-checked, and run against its conformance suite.
    fn law_decl(&mut self, label: &str, claim: &Claim) -> LawDecl {
        let extra = self.batch.clone().unwrap_or_else(|| vec![claim.clone()]);
        let (mut decl, def) = {
            let live = self.view();
            let view = schema::Layered(&live, &extra);
            // An install that declares the law says all of it: a re-pin is
            // judged by its new pin, not the live one.
            let decls = self
                .batch
                .as_deref()
                .map(|b| schema::declarations(&BootView(b), label))
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| schema::declarations(&view, label));
            let hook = schema::attr_text(&decls, "hook").unwrap_or_default();
            let overrides = schema::overrides(&decls)
                .into_iter()
                .map(|(target, scope)| OverrideDecl { target_stability: schema::law_stability(&view, &target), target, scope })
                .collect();
            let def = schema::laws(&BootView(&decls)).and_then(|d| d.into_iter().next().ok_or_else(|| format!("{label} is a core law")));
            let cells = def
                .as_ref()
                .map(|d| d.cells.iter().map(|c| CellDecl { relation: c.relation.clone(), declared_by: schema::declared_by(&view, &c.relation) }).collect())
                .unwrap_or_default();
            let decl = LawDecl {
                label: label.to_string(),
                hook_in_root: self.hooks.contains_key(&hook),
                hook_kind: self.hooks.get(&hook).map(|h| h.kind.name().to_string()),
                hook,
                stability: schema::attr_text(&decls, "stability"),
                vendor_error: None,
                overrides,
                cells,
            };
            (decl, def)
        };
        decl.vendor_error = match def {
            Err(e) => Some(e),
            Ok(def) => self.vendor(def),
        };
        decl
    }

    /// Fetches, verifies, and suite-checks a law's artifact without waiting
    /// for one that is missing. The error, if any.
    fn vendor(&mut self, def: LawDef) -> Option<String> {
        let pin = match &def.pin {
            Ok(p) => p.clone(),
            Err(e) => return Some(e.clone()),
        };
        let have = self.packages.contains_key(&pin.fingerprint)
            || self.stores.blobs.get(&pin.fingerprint).is_some()
            || self.source.fetch(&pin).is_some();
        if !have {
            return Some(format!("artifact sha256:{} for {} is not available", pin.fingerprint, pin.package));
        }
        if let Some(fp) = def.conformance.as_deref().filter(|_| self.conformance) {
            if self.stores.blobs.get(fp).is_none() && self.source.blob(fp).is_none() {
                return Some(format!("conformance suite sha256:{fp} for {} is not available", def.label));
            }
        }
        let law = self.load_law(def);
        if law.error.is_some() {
            return law.error;
        }
        // The laws it names, as the install in progress declares them.
        let mut laws = self.laws.clone();
        let named = |label: &str| law.def.requires.iter().any(|r| Requirement::parse(r).is_ok_and(|q| q.law() == label));
        let batch = self.batch.clone().unwrap_or_default();
        for sibling in schema::laws(&BootView(&batch)).unwrap_or_default() {
            if sibling.label != law.def.label && named(&sibling.label) {
                let loaded = self.load_law(sibling);
                laws.insert(loaded.def.label.clone(), loaded);
            }
        }
        self.requirement_error(&law, &laws)
    }

    /// A node an install declares, with its types' `EXPECTS` shapes.
    pub(crate) fn node_decl(&self, node: &str) -> NodeDecl {
        let batch = self.batch.as_deref().unwrap_or_default();
        let live = self.view();
        let view = schema::Layered(&live, batch);
        let types = schema::types(&view, node);
        let inherited = types.iter().flat_map(|t| schema::declarations(&view, t)).filter(|c| c.via_has).collect();
        let mut seen = BTreeSet::new();
        let shapes = types
            .iter()
            .flat_map(|t| view.about_relation(t, "EXPECTS").into_iter().map(move |(id, c)| (t, id, c)))
            .filter(|(_, _, c)| !c.via_has && !c.negated && c.relation == "EXPECTS" && matches!(c.modality, Modality::Must | Modality::Should))
            .filter_map(|(t, id, c)| {
                let claim = id.or_else(|| self.key(&c).ok().map(|k| k.id))?;
                seen.insert(claim.clone()).then_some(())?;
                Some(Shape { on: t.clone(), text: schema::text(&c.object), modality: c.modality, claim })
            })
            .collect();
        NodeDecl {
            node: node.to_string(),
            claims: batch.iter().filter(|c| c.subject_id() == node).cloned().collect(),
            inherited,
            shapes,
        }
    }

    fn hold(&mut self, proposal: ProposalId, write: Write, law: String, queue: String, why: Vec<String>) -> SubmitOutcome {
        self.held.push(Held { proposal, write, law: law.clone(), queue: queue.clone(), why: why.clone() });
        SubmitOutcome::Held { proposal, law, queue, why }
    }

    fn admit(&mut self, proposal: ProposalId, write: Write, key: KeyOutput) -> Admission {
        let (admitted, verdicts) = self.admission(write, key);
        for (law, verdict) in verdicts {
            let _ = self.stores.log.append(LogRecord::Verdict { proposal, law, verdict });
        }
        Admission::Stop(match admitted {
            Admitted::Admit { write, key, capped } => return Admission::Admit { write, key, capped },
            Admitted::Refused { law, why, by_law: true } => SubmitOutcome::Rejected { proposal, law, why },
            Admitted::Refused { law, why, by_law: false } => self.rejected(proposal, &law, why),
            Admitted::Held { write, law, queue, why } => self.hold(proposal, write, law, queue, why),
        })
    }

    /// Runs the admit laws a stratum at a time, so each stratum sees the
    /// tags the ones before it added. A reject or hold stops the write;
    /// demotions add tags; a cap lowers the modality, re-keys, and admits
    /// again from the first stratum. Logs nothing: the laws' verdicts come
    /// back in the order they were given.
    fn admission(&self, mut write: Write, mut key: KeyOutput) -> (Admitted, Vec<(String, Verdict)>) {
        let mut capped = false;
        let mut given = Vec::new();
        let strata: BTreeSet<i64> =
            self.laws.values().filter(|l| l.def.hook == entry::Admit::HOOK).map(|l| l.def.stratum).collect();
        'caps: for _ in 0..=MAX_CAPS {
            for &stratum in &strata {
                let input = AdmitInput { write: self.write_view(&write, &key, capped) };
                let verdicts = self.judged_in::<entry::Admit>(&write, &input, Some(stratum));
                given.extend(verdicts.iter().cloned());
                if let Some((law, Verdict::Reject { why })) = verdicts.iter().find(|(_, v)| matches!(v, Verdict::Reject { .. })) {
                    return (Admitted::Refused { law: law.clone(), why: why.clone(), by_law: true }, given);
                }
                if let Some((law, Verdict::Hold { queue, why })) = verdicts.iter().find(|(_, v)| matches!(v, Verdict::Hold { .. })) {
                    let (law, queue, why) = (law.clone(), queue.clone(), why.clone());
                    return (Admitted::Held { write, law, queue, why }, given);
                }
                for (_, v) in &verdicts {
                    if let Verdict::Demote { tag, .. } = v {
                        write.claim.add_tag(tag);
                    }
                }
                let cap = verdicts.iter().find_map(|(_, v)| match v {
                    Verdict::Cap { modality, .. } if *modality != write.claim.modality => Some(*modality),
                    _ => None,
                });
                if let Some(modality) = cap {
                    write.claim.modality = modality;
                    key = match self.key(&write.claim) {
                        Ok(k) => k,
                        Err(e) => return (Admitted::Refused { law: "law/claim-key".into(), why: vec![e], by_law: false }, given),
                    };
                    capped = true;
                    continue 'caps;
                }
            }
            return (Admitted::Admit { write, key, capped }, given);
        }
        let why = vec!["the write was capped too many times".into()];
        (Admitted::Refused { law: "core".into(), why, by_law: false }, given)
    }

    /// What the laws would make of a write, found without proposing it:
    /// nothing is logged, held or committed, and nothing settles. A law
    /// declaration's artifact is not vendored, and a node is not checked
    /// against its types' shapes, since both happen only in an install.
    pub fn check(&self, mut write: Write) -> Check {
        let proposal = ProposalId(0);
        let refused = |law: &str, why: Vec<String>| Check {
            outcome: SubmitOutcome::Rejected { proposal, law: law.into(), why },
            judged: Vec::new(),
        };
        if write.claim.confidence == Some(0) {
            write.retract = true;
        }
        let key = match self.key(&write.claim) {
            Ok(k) => k,
            Err(e) => return refused("law/claim-key", vec![e]),
        };
        if let Some(why) = self.root_check(&write, &key.key.relation) {
            return refused("law/root", why);
        }
        if let Some(why) = self.dismissal_check(&write, &key) {
            return refused("law/dismissal", why);
        }
        if let Some(law) = self.blocking_law(&write, &key.id) {
            return Check { outcome: SubmitOutcome::Blocked { proposal, law }, judged: Vec::new() };
        }
        let mut judged = Vec::new();
        let declares = !write.retract && write.claim.modality == Modality::Must && !write.claim.negated;
        if declares {
            match self.single_declaration(&write, &key) {
                Err((law, why)) => return refused(&law, why),
                Ok(None) => {}
                Ok(Some(decl)) => {
                    let mut worst = (Verdict::Pass, String::new());
                    for (law, v) in self.judged_in::<entry::Register>(&write, &decl, None) {
                        if v.severity() > worst.0.severity() {
                            worst = (v, law);
                        }
                    }
                    match worst {
                        (Verdict::Reject { why }, law) => return refused(&law, why),
                        (Verdict::Hold { queue, why }, law) => {
                            return Check { outcome: SubmitOutcome::Held { proposal, law, queue, why }, judged }
                        }
                        (Verdict::Demote { tag, why }, law) => {
                            write.claim.add_tag(&tag);
                            judged.push((law, Verdict::Demote { tag, why }));
                        }
                        _ => {}
                    }
                }
            }
        }
        let (admitted, verdicts) = self.admission(write, key);
        judged.extend(verdicts.into_iter().filter(|(_, v)| matches!(v, Verdict::Cap { .. } | Verdict::Demote { .. })));
        let outcome = match admitted {
            Admitted::Admit { write, key, .. } => SubmitOutcome::Committed { proposal, id: key.id, claim: write.claim },
            Admitted::Refused { law, why, .. } => SubmitOutcome::Rejected { proposal, law, why },
            Admitted::Held { law, queue, why, .. } => SubmitOutcome::Held { proposal, law, queue, why },
        };
        Check { outcome, judged }
    }

    /// The single most severe verdict of a hook's laws, with the law that gave it.
    fn run_verdicts<E: Verdicts>(&mut self, proposal: ProposalId, write: &Write, input: &E::Input) -> (Verdict, String) {
        let mut worst = (Verdict::Pass, String::new());
        for (law, v) in self.verdicts::<E>(proposal, write, input) {
            if v.severity() > worst.0.severity() {
                worst = (v, law);
            }
        }
        worst
    }

    /// Every applicable law's verdict, in stratum order, logged. Splits are
    /// resolved into their parts' combined verdict.
    fn verdicts<E: Verdicts>(&mut self, proposal: ProposalId, write: &Write, input: &E::Input) -> Vec<(String, Verdict)> {
        self.verdicts_in::<E>(proposal, write, input, None)
    }

    /// As [`Engine::verdicts`], for the laws of one stratum only.
    fn verdicts_in<E: Verdicts>(
        &mut self,
        proposal: ProposalId,
        write: &Write,
        input: &E::Input,
        stratum: Option<i64>,
    ) -> Vec<(String, Verdict)> {
        let out = self.judged_in::<E>(write, input, stratum);
        for (law, verdict) in &out {
            let _ = self.stores.log.append(LogRecord::Verdict { proposal, law: law.clone(), verdict: verdict.clone() });
        }
        out
    }

    /// The verdicts of the laws that apply, unlogged, up to the first reject.
    fn judged_in<E: Verdicts>(&self, write: &Write, input: &E::Input, stratum: Option<i64>) -> Vec<(String, Verdict)> {
        let subject = write.claim.subject_id();
        let mut laws: Vec<&LoadedLaw> = self
            .laws
            .values()
            .filter(|l| l.def.hook == E::HOOK && self.matches(&l.def.matches, write) && self.applies(&l.def.label, &subject))
            .filter(|l| stratum.is_none_or(|s| l.def.stratum == s))
            .collect();
        laws.sort_by(|a, b| (a.def.stratum, &a.def.label).cmp(&(b.def.stratum, &b.def.label)));
        let mut out = Vec::new();
        for law in laws {
            if law.package.is_none() {
                continue;
            }
            let v = self.judge::<E>(law, input, 0);
            let stop = matches!(v, Verdict::Reject { .. });
            out.push((law.def.label.clone(), v));
            if stop {
                break;
            }
        }
        out
    }

    /// One law's verdict. A failing law rejects the write it was judging, and
    /// only that write.
    pub(crate) fn judge<E: Verdicts>(&self, law: &LoadedLaw, input: &E::Input, depth: usize) -> Verdict {
        let label = &law.def.label;
        match self.call::<E>(law, input) {
            Err(e) => Verdict::Reject { why: vec![format!("{label} failed: {e}")] },
            Ok(Verdict::Split { parts, why }) => {
                if depth >= MAX_SPLIT_DEPTH {
                    return Verdict::Reject { why: vec![format!("{label} split more than {MAX_SPLIT_DEPTH} levels deep")] };
                }
                let size = codec::encode(input).len();
                let mut worst = Verdict::Pass;
                for part in &parts {
                    if part.len() >= size {
                        return Verdict::Reject { why: vec![format!("{label} split into a part no smaller than its input")] };
                    }
                    let Ok(part) = codec::decode::<E::Input>(part) else {
                        return Verdict::Reject { why: vec![format!("{label} split into a part that is not its input type")] };
                    };
                    let v = self.judge::<E>(law, &part, depth + 1);
                    if v.severity() > worst.severity() {
                        worst = v;
                    }
                }
                match worst {
                    Verdict::Reject { why: mut inner } => {
                        inner.extend(why);
                        Verdict::Reject { why: inner }
                    }
                    other => other,
                }
            }
            Ok(v) => v,
        }
    }

    pub(crate) fn write_view(&self, write: &Write, key: &KeyOutput, capped: bool) -> WriteView {
        let view = self.view();
        WriteView {
            claim: write.claim.clone(),
            key: key.key.clone(),
            id: key.id.clone(),
            source: write.source.clone(),
            source_types: schema::types(&view, &write.source),
            deterministic: schema::deterministic(&view, &write.source),
            lineage: self.write_lineage(write),
            anchor: write.anchor.as_deref().and_then(RevPoint::parse),
            derived: write.derivation.is_some(),
            because: write.derivation.as_ref().map(|d| d.because.clone()).unwrap_or_default(),
            capped,
            retract: write.retract,
        }
    }

    /// Lineage to genesis (D5).
    fn write_lineage(&self, write: &Write) -> bool {
        if write.source == SYSTEM_PRINCIPAL || write.source == self.kernel {
            return true;
        }
        if let Some(d) = &write.derivation {
            // Only observed premises carry lineage; the fire and confront laws
            // already rank conclusions from empirical premises as empirical.
            return d.because.iter().all(|p| {
                let observed = self.stores.facts.claim(p).is_some_and(|s| s.key.modality == Modality::Observed);
                !observed || self.claim_lineage(p)
            });
        }
        if let Some(anchor) = &write.anchor {
            return anchor.rsplit_once('@').is_some_and(|(node, rev)| self.lineage(node, rev).broken.is_none());
        }
        write.claim.modality.is_normative() && schema::owner(&self.view()).as_deref() == Some(write.source.as_str())
    }

    pub(crate) fn claim_lineage(&self, id: &ClaimId) -> bool {
        self.stores.facts.series(id).iter().any(|a| !a.retracted && a.lineage)
    }

    /// The laws that admitted a write: those that judged its proposal since
    /// `start`, the key law, and the commit laws, with their artifacts.
    fn admitting_laws(&self, proposal: ProposalId, start: Seq) -> Vec<LawArtifact> {
        let mut labels: BTreeSet<String> = self
            .stores
            .log
            .since(start)
            .into_iter()
            .filter_map(|(_, r)| match r {
                LogRecord::Verdict { proposal: p, law, .. } if p == proposal => Some(law),
                _ => None,
            })
            .collect();
        for (hook, part) in [("key", Some("key")), ("commit", Some("support")), ("commit", Some("visibility"))] {
            if let Ok(law) = self.law_for(hook, part) {
                labels.insert(law.def.label.clone());
            }
        }
        LawArtifact::group(labels.into_iter().filter_map(|law| {
            let fingerprint = self.laws.get(&law)?.def.pin.as_ref().ok()?.fingerprint.clone();
            Some(LawUse { law, fingerprint })
        }))
    }

    fn commit(&mut self, proposal: ProposalId, write: &Write, key: &KeyOutput, capped: bool, start: Seq) -> Result<(), String> {
        let id = &key.id;
        let known = self.stores.facts.claim(id).is_some();
        if write.retract && !known {
            return Err(format!("{} has nothing to retract", write.claim.pattern().canonical()));
        }
        self.touch_claim(&key.key.relation, &write.claim, write.anchor.as_deref());
        let rev = self.stores.log.head() + 1;
        let view = self.write_view(write, key, capped);
        if !write.retract {
            self.stores.facts.upsert_claim(id, &key.key, &write.claim, rev);
        }
        let input = CommitInput { write: view.clone(), rev };
        let existence: Existence = if write.retract { Existence::default() } else { self.computing::<entry::Support>(Some("support"), &input)? };
        let valid: ValidTime = self.computing::<entry::Visibility>(Some("visibility"), &input)?;
        if let Some(p) = &valid.at {
            if self.stores.log.revision(&p.node, &p.rev).is_none() {
                return Err(format!("{} is valid from revision {p}, which is not recorded", write.claim.pattern().canonical()));
            }
        }

        let c = &write.claim;
        let assertion = Assertion {
            source: write.source.clone(),
            seq: rev,
            claim: c.clone(),
            confidence: if write.retract { 0 } else { c.confidence.unwrap_or(FULL_CONFIDENCE) },
            negated: c.negated,
            tags: c.tags.clone(),
            lineage: view.lineage,
            anchor: write.anchor.clone(),
            valid_at: valid.at.clone(),
            retracted: write.retract,
            context: write.context.clone(),
        };
        let superseded = if valid.supersede { self.superseded(write, key, rev, &valid.at) } else { Vec::new() };
        let mut removed: Vec<Edge> = Vec::new();
        for (o, _) in &superseded {
            let theirs = self.stores.facts.supports(o).into_iter().filter(|s| s.kind == SupportKind::Asserted && s.via == write.source);
            removed.extend(theirs.map(|s| Edge::from(&s)));
        }
        let mut added: Vec<Edge> = Vec::new();
        let edge = |claim: &ClaimId, kind, via: &str, because: &[ClaimId]| Edge {
            claim: claim.clone(),
            kind,
            via: via.to_string(),
            because: because.to_vec(),
        };
        if write.retract {
            let mine = |s: &taggart_ports::Support| match &write.derivation {
                Some(d) => s.kind == SupportKind::Derivation && s.via == d.via && s.because == d.because,
                None => s.kind == SupportKind::Asserted && s.via == write.source,
            };
            removed.extend(self.stores.facts.supports(id).iter().filter(|s| mine(s)).map(Edge::from));
        } else {
            added.push(match &write.derivation {
                Some(d) => edge(id, SupportKind::Derivation, &d.via, &d.because),
                None => edge(id, SupportKind::Asserted, &write.source, &[]),
            });
            for e in &existence.supports {
                added.push(edge(id, SupportKind::Existence, "law/existence", std::slice::from_ref(e)));
            }
            for p in &existence.pinned_by {
                added.push(edge(id, SupportKind::Pin, "law/existence", std::slice::from_ref(p)));
            }
            for target in existence.pins.iter().filter(|t| *t != id) {
                added.push(edge(target, SupportKind::Pin, "law/existence", std::slice::from_ref(id)));
            }
        }
        let effect = Effect {
            key: key.key.clone(),
            stores: !write.retract,
            assertion,
            superseded,
            removed,
            added,
        };

        let laws = self.admitting_laws(proposal, start);
        let seq = self
            .stores
            .log
            .append(LogRecord::Commit { proposal, claim: id.clone(), laws: laws.clone(), effect: Some(Box::new(effect.clone())) })
            .map_err(|e| e.to_string())?;
        debug_assert_eq!(seq, rev, "the commit lands where its effect was computed");
        for l in &laws {
            let _ = self.stores.blobs.pin(&l.fingerprint, &format!("commit:{seq}"));
        }
        self.apply_effect(id, seq, &effect).map_err(|e| e.to_string())?;

        if !write.retract {
            let genesis = write.source == SYSTEM_PRINCIPAL
                && key.key.relation == "OWNS"
                && c.modality == Modality::Must
                && c.object == Term::node(STORE_SCOPE);
            if genesis {
                self.stores
                    .log
                    .append(LogRecord::Genesis { claim: id.clone(), writer: write.source.clone() })
                    .map_err(|e| e.to_string())?;
            }
            if c.modality.is_normative() {
                self.activation_pending = true;
            }
            self.charge_review(write, key);
        }
        // Another source on a live claim changes what its sources amount to.
        if key.key.modality == Modality::Empirical {
            self.changed.insert(id.clone());
        }
        if self.continues_from.contains(&key.key.subject) {
            self.continuing.insert(key.key.subject.clone());
        }
        self.react(seq, write, id);
        Ok(())
    }

    /// Applies what a commit did to the fact store, then brings liveness in
    /// line: at commit, and again, from the record alone, on replay.
    pub(crate) fn apply_effect(&mut self, id: &ClaimId, seq: Seq, effect: &Effect) -> Result<(), taggart_ports::PortError> {
        if effect.stores {
            self.stores.facts.upsert_claim(id, &effect.key, &effect.assertion.claim, seq);
        }
        self.stores.facts.assert(id, effect.assertion.clone())?;
        for (o, a) in &effect.superseded {
            self.stores.facts.assert(o, a.clone())?;
        }
        for e in &effect.removed {
            self.remove_edge(e);
        }
        for e in &effect.added {
            self.stores.facts.add_support(&e.claim, e.kind, &e.via, &e.because);
        }
        for (o, _) in &effect.superseded {
            self.recheck(o);
        }
        self.recheck(id);
        for e in effect.added.iter().filter(|e| &e.claim != id) {
            self.recheck(&e.claim);
        }
        Ok(())
    }

    pub(crate) fn remove_edge(&mut self, e: &Edge) {
        for s in self.stores.facts.supports(&e.claim) {
            if s.kind == e.kind && s.via == e.via && s.because == e.because {
                self.stores.facts.remove_support(s.id);
            }
        }
    }

    /// Withdraws a support outside a commit, logged so replay withdraws it too.
    pub(crate) fn withdraw_support(&mut self, s: &taggart_ports::Support) {
        let _ = self.stores.log.append(LogRecord::Withdrawn(Edge::from(s)));
        self.stores.facts.remove_support(s.id);
    }

    /// A new value on a functional relation retracts the source's other values
    /// for the same subject at the same point (`law/valid-time`): the claims
    /// superseded, each with its retraction.
    fn superseded(&self, write: &Write, key: &KeyOutput, seq: Seq, at: &Option<RevPoint>) -> Vec<(ClaimId, Assertion)> {
        let old: Vec<ClaimId> = self
            .stores
            .facts
            .with_subject_relation(&key.key.subject, &key.key.relation)
            .into_iter()
            .filter(|o| o != &key.id)
            .filter(|o| {
                self.stores.facts.claim(o).is_some_and(|s| {
                    let k = &s.key;
                    k.subject == key.key.subject
                        && k.relation == key.key.relation
                        && k.modality == key.key.modality
                        && k.contexts == key.key.contexts
                        && !s.claim.via_has
                })
            })
            .collect();
        let mut out = Vec::new();
        for o in old {
            let series = self.stores.facts.series(&o);
            let Some(last) = series.iter().rev().find(|a| a.source == write.source) else { continue };
            if last.retracted {
                continue;
            }
            let assertion = Assertion { seq, confidence: 0, retracted: true, valid_at: at.clone(), anchor: write.anchor.clone(), ..last.clone() };
            out.push((o, assertion));
        }
        out
    }

    /// Runs rule firings, re-evaluations, confront, and declaration activation
    /// until nothing changes. Nested batches settle when the outermost ends.
    pub(crate) fn settle(&mut self) {
        if self.depth > 0 || self.settling {
            return;
        }
        self.settle_unsynced();
        self.sync();
    }

    /// Settles as [`Engine::settle`] does, without syncing.
    pub(crate) fn settle_unsynced(&mut self) {
        self.settling = true;
        loop {
            if self.activation_pending {
                self.activation_pending = false;
                self.activate();
                continue;
            }
            if let Some(id) = self.delta.pop_front() {
                self.fire_delta(&id);
                continue;
            }
            if let Some(rule) = self.reeval.pop_first() {
                self.full_eval(&rule);
                continue;
            }
            if !self.unless_delta.is_empty() {
                self.unless_pass();
                continue;
            }
            if !self.changed.is_empty() || !self.touched.is_empty() {
                self.confront_pass();
                continue;
            }
            if let Some(node) = self.continuing.pop_first() {
                self.continue_node(&node);
                continue;
            }
            if self.generative_due() {
                self.generative_pass();
                continue;
            }
            break;
        }
        self.settling = false;
    }

    /// Retries unresolved laws whose backoff has passed. A law that resolves is
    /// logged as released, and the proposals it blocked re-enter in intake order.
    /// Then the writes `law/review` holds re-enter in rank order: a refilled
    /// budget or new evidence releases them. Last, attached producers get
    /// what is due to them on `react`. Queued extractions stay queued for a
    /// host that runs extractors ([`Engine::run_jobs_with`]).
    pub fn run_jobs(&mut self) -> Vec<SubmitOutcome> {
        self.run_jobs_in(None)
    }

    /// [`Engine::run_jobs`], and after the law retries, the extractions
    /// queued on new revisions, each run through `extract`.
    pub fn run_jobs_with(&mut self, extract: &mut ExtractHost<'_, B>) -> Vec<SubmitOutcome> {
        self.run_jobs_in(Some(extract))
    }

    fn run_jobs_in(&mut self, extract: Option<&mut ExtractHost<'_, B>>) -> Vec<SubmitOutcome> {
        let mut out = self.retry_laws();
        if let Some(extract) = extract {
            out.extend(self.drain_extractions(extract));
            self.settle();
        }
        out.extend(self.finish_jobs());
        out
    }

    /// The first part of [`Engine::run_jobs`]: the law retries.
    pub fn retry_laws(&mut self) -> Vec<SubmitOutcome> {
        let mut out = Vec::new();
        while let Some(job) = self.stores.queue.lease(Some("law-retry"), self.now) {
            let label = String::from_utf8_lossy(&job.payload).into_owned();
            let Some(law) = self.laws.get(&label) else {
                let _ = self.stores.queue.complete(job.id);
                self.retrying.remove(&label);
                continue;
            };
            if law.package.is_some() {
                let _ = self.stores.queue.complete(job.id);
                self.retrying.remove(&label);
                continue;
            }
            let def = law.def.clone();
            let reloaded = self.load_law(def);
            if reloaded.missing {
                let backoff = 1u64 << job.attempts.min(16);
                let _ = self.stores.queue.retry(job.id, self.now + backoff);
                self.laws.get_mut(&label).unwrap().error = reloaded.error;
                continue;
            }
            if reloaded.error.is_some() {
                let _ = self.stores.queue.complete(job.id);
                self.retrying.remove(&label);
                self.laws.insert(label, reloaded);
                continue;
            }
            let _ = self.stores.queue.complete(job.id);
            self.retrying.remove(&label);
            let fingerprint = reloaded.package.as_ref().map(|p| p.fingerprint().to_string()).unwrap_or_default();
            self.laws.insert(label.clone(), reloaded);
            self.restructure();
            let _ = self.stores.log.append(LogRecord::Release { law: label.clone(), fingerprint });

            let (released, kept): (Vec<Blocked>, Vec<Blocked>) =
                std::mem::take(&mut self.blocked).into_iter().partition(|b| b.law == label);
            self.blocked = kept;
            self.depth += 1;
            for b in released {
                out.push(self.process(b.proposal, b.write));
            }
            self.depth -= 1;
        }
        self.settle();
        out
    }

    /// The last part of [`Engine::run_jobs`]: held writes re-enter, then
    /// producers get what is due to them.
    pub fn finish_jobs(&mut self) -> Vec<SubmitOutcome> {
        self.settle();
        let mut out = self.release_reviews();
        self.settle();
        out.extend(self.deliver_reactions());
        out
    }

    /// Opens a claim at the head.
    pub(crate) fn open_claim(&mut self, id: &ClaimId) {
        let seq = self.stores.log.head();
        if self.stores.projection.open(id, seq).is_ok() {
            self.on_open(id);
        }
    }

    pub(crate) fn close(&mut self, id: &ClaimId) {
        let seq = self.stores.log.head();
        if self.stores.projection.close(id, seq).is_ok() {
            self.on_close(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::pin::{MemorySource, Pin};
    use crate::schema::LawDef;

    /// The shipped kernel, plus one test law loaded outside any declaration.
    fn engine_with(export: &str) -> (Engine, LoadedLaw) {
        let kernel = taggart_lawbuild::build("kernel-laws").unwrap();
        let tests = taggart_lawbuild::build("test-laws").unwrap();
        let root = taggart_lawbuild::workspace_root();
        let text = taggart_kernel::stamped(&[(&kernel.name, &kernel.fingerprint)]);
        let source = MemorySource::default();
        source.insert(kernel.bytes().unwrap());
        for (_, suite) in taggart_kernel::suites() {
            source.insert(suite.as_bytes().to_vec());
        }
        let host = Arc::new(taggart_host::Host::new().unwrap().with_cache_dir(root.join("target/law-cache")));
        let engine: Engine = Engine::bootstrap(host.clone(), Box::new(source), "kernel@1", &text).unwrap();
        let package = host.load(&tests.bytes().unwrap(), &tests.fingerprint).unwrap();
        let def = LawDef {
            label: export.into(),
            hook: "admit".into(),
            part: None,
            stratum: 0,
            pin: Ok(Pin {
                package: "@rfsmart/taggart-test-laws".into(),
                version: "0.1.0".into(),
                export: export.into(),
                fingerprint: tests.fingerprint.clone(),
            }),
            reads: vec![],
            matches: vec![Matcher::All],
            fuel: taggart_host::DEFAULT_FUEL,
            cells: vec![],
            abi: None,
            conformance: None,
            kernel: None,
            stability: "stable".into(),
            overrides: vec![],
            requires: vec![],
            supersedes: vec![],
        };
        (engine, LoadedLaw { def, package: Some(package), error: None, missing: false })
    }

    fn tagged(engine: &Engine, tags: &[&str]) -> AdmitInput {
        let mut write = Write::new(Claim::new(Term::node("a"), Modality::Observed, "USES", Term::node("b")), "agent:x");
        write.claim.tags = tags.iter().map(|t| t.to_string()).collect();
        let key = engine.key(&write.claim).unwrap();
        AdmitInput { write: engine.write_view(&write, &key, false) }
    }

    #[test]
    fn a_split_is_as_severe_as_its_worst_part() {
        let (engine, law) = engine_with("law/test-split");
        assert_eq!(engine.judge::<entry::Admit>(&law, &tagged(&engine, &["1", "2", "3", "4"]), 0), Verdict::Pass);
        match engine.judge::<entry::Admit>(&law, &tagged(&engine, &["1", "2", "13", "4"]), 0) {
            Verdict::Reject { why } => assert!(why.iter().any(|w| w.contains("13 is unlucky")), "{why:?}"),
            other => panic!("expected a reject, got {other:?}"),
        }
    }

    #[test]
    fn a_split_must_shrink_its_input() {
        let (engine, law) = engine_with("law/test-split-forever");
        match engine.judge::<entry::Admit>(&law, &tagged(&engine, &[]), 0) {
            Verdict::Reject { why } => assert!(why[0].contains("no smaller"), "{why:?}"),
            other => panic!("expected a reject, got {other:?}"),
        }
    }

    #[test]
    fn a_failing_law_rejects() {
        let (engine, mut law) = engine_with("law/test-spin");
        law.def.fuel = 100_000;
        match engine.judge::<entry::Admit>(&law, &tagged(&engine, &[]), 0) {
            Verdict::Reject { why } => assert!(why[0].starts_with("law/test-spin failed"), "{why:?}"),
            other => panic!("expected a reject, got {other:?}"),
        }
    }
}
