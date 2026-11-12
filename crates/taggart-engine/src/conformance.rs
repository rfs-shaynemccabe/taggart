//! Law conformance suites (ARCHITECTURE D14): golden cases a law must pass before
//! it judges anything.
//!
//! A law declares its suite with `HAS conformance: sha256:<hex>`, a blob
//! resolved like its artifact. Each case gets a throwaway store: the root
//! kernel, booted once, forked, with the `given` claims of the suite and the
//! case stored as axioms, builds the hook input
//! from the case's steps, calls the law through the real host, and checks
//! every `expect` step. A law that fails a case is unresolved. Root laws
//! must have a suite; a plug-in law may omit one.
//!
//! Steps, by hook:
//! - `parse [part]` with text: `expect claims N`, `expect rule`,
//!   `expect error [text]`, or `expect canonical` with one claim per line.
//! - `key`: `claim` with one claim. `expect same-key` or `expect different-key`
//!   with another claim; `expect relation R`; `expect object attr | node X |
//!   value X`; `expect contexts [k:v ...]`.
//! - `register`, `admit`: `write SOURCE [flags]` with one claim; flags are
//!   `anchored` (at the subject's revision `r1`), `anchor:NODE@REV`,
//!   `derived`, `because:C,C` (claim labels or ids, in order), `tag:T`,
//!   `capped`, `retract`, `lineage`, `no-lineage` and `deterministic`.
//!   `expect pass | reject [text] | hold [queue] | cap M | demote TAG [text]`,
//!   where a reason's `text` is contained in it, or `= text` is all of it.
//! - `register` may declare instead: `law LABEL [hook:H] [foreign-hook]
//!   [stability:S] [unvendored] [override:LAW@SCOPE] [cell:REL] [writer:X]
//!   [kernel:K]`; `node NODE [kernel:K]`, with what the install says about
//!   the node as its body; or `bundle [kernel:K]`, with the bundle as its
//!   body. Writers default to `system:principal`, kernels to `fixture`.
//! - `commit`: `write` as above. `expect supports`, `expect pinned-by` and
//!   `expect pins`, each with the claims they are (none if empty); `expect
//!   from N | from commit`, `expect at NODE@REV | at none`, `expect supersede
//!   | no-supersede`.
//! - `replay`: `produced NODE REV [by:SOURCE] [fingerprint:HEX]
//!   [inputs:NODE@REV,... | no-inputs]`, a revision as recorded.
//!   `expect replayable`; `expect refused [text]`.
//! - `fire`: `rule [deterministic] [open-world] [confidence:C]`,
//!   `stated M`, and `premise M [confidence:C] [no-lineage]` steps.
//!   `expect modality M`; `expect confidence C`.
//! - `confront`: `left` and `right` with one claim each, flags `absence`,
//!   `no-lineage` and `anchor:KIND`. `expect outcome [M] RELATION` (observed if M is omitted);
//!   `expect outcomes N`.
//! - `resolve`: `claim` with one claim, `assertion SOURCE [confidence:C]
//!   [negated] [tag:T] [no-lineage] [at:NODE@REV] [rev:N]` steps (a
//!   retraction is `confidence:0`), `show-suggested`, and `view [as-of:N]
//!   [head:NODE@REV ...]` for a filtered read; `view branch` alone is a branch
//!   with no heads. For belief:
//!   `expect live | not-live | negated | not-negated`, `expect confidence C`,
//!   `expect sources [S ...]`. For projection: `expect visible | hidden |
//!   contested | uncontested`, `expect tags [T ...]`.
//! - `resolve` part `freshness` (kernel/generative): `derived NODE recipe:R
//!   mode:M basis:H [waiting:A,B] [cap:N] [tokens:N] [pinned]
//!   [reconstructed] [blocked:WORDS]`, and `refreshed SOURCE basis:H [rev:R]
//!   [seq:N]` steps. `expect state S`, `expect offered | not-offered`,
//!   `expect verification-due | no-verification-due`, `expect why [text]`.
//!
//! Any case may also have `revision NODE REV [PARENT ...] [by:SOURCE]` steps,
//! recorded in the fixture's log in order, `ref NAME NODE@REV ...` steps that
//! move a branch ref, and `install WRITER` steps, whose claim text
//! goes through the fixture's full pipeline before the input is built, for
//! state that only the pipeline creates, such as registered rules. A `said
//! SOURCE [confidence:C] [rules:T] [instructions:T] [model:M] [tool:T]` step
//! stores the source's live assertion of its one claim, under that write
//! context (words in a rule or instruction are joined by hyphens), and
//! `reviewed PRINCIPAL SCOPE N` sets the principal's review load today.
//! For kernel/generative's queries, `fresh NODE state:S recipe:R mode:M
//! basis:H [output:T] [offered] [verification-due] [why:WORDS]` sets what
//! `freshness` answers for the node, `checked NODE REV [to-inputs:P,P]
//! [between:P] [to-previous:P]`, with the revision's content as its body,
//! what `embedding-check` answers (cosines in permille), and `refreshes
//! PRINCIPAL N` the principal's refresh load today.
//!
//! Confidences are written `0.8` or `80%`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use taggart_host::entry;
use taggart_model::io::{
    AdmitInput, AssertionView, CellDecl, CommitInput, ConfrontInput, DeclKind, Declaration, Existence, FireInput,
    FreshnessInput, FreshnessOutput, KeyInput, KeyOutput, LawDecl, OverrideDecl, ParseInput, ParseOutput, PremiseFact,
    RefreshView, ReplayInput, ResolveInput, RevPoint, Side, ValidTime, ViewFilter, WriteView,
};
use taggart_model::query::{FreshnessInfo, RevisionCheck};
use taggart_model::{
    Claim, ClaimId, Confidence, KeyObject, Modality, Verdict, Write, WriteContext, FULL_CONFIDENCE, SYSTEM_PRINCIPAL,
};
use taggart_ports::memory::Memory;
use taggart_ports::{Backend, BlobPort, LogPort};
use taggart_syntax::suite::{Case, Step, Suite};

use crate::pin::MemorySource;
use crate::schema::{self, LawDef};
use crate::{Engine, LoadedLaw};

/// Suite results by [`attestation_key`], per process.
fn results() -> &'static Mutex<HashMap<String, Result<(), String>>> {
    static RESULTS: OnceLock<Mutex<HashMap<String, Result<(), String>>>> = OnceLock::new();
    RESULTS.get_or_init(Default::default)
}

/// Everything a pass of a law's suite depends on, as one hex digest: the
/// engine build that runs the cases, the host that runs the law, the law's
/// package and whole definition (its fuel and reads among them), the suite,
/// and the root kernel each case boots from.
fn attestation_key(build: &str, compatibility: u64, package: &str, def: &LawDef, suite: &str, kernel_text: &str) -> String {
    let parts = [build.to_string(), format!("{compatibility:016x}"), package.to_string(), format!("{def:?}"), suite.to_string(), kernel_text.to_string()];
    let mut joined = Vec::new();
    for part in &parts {
        joined.extend_from_slice(part.as_bytes());
        joined.push(0);
    }
    taggart_model::sha256_hex(&joined)
}

/// Records a pass under `dir`, through a temporary file so a reader never
/// sees half of one. Best effort: a pass that is not recorded is run again.
fn attest(dir: &Path, key: &str, record: &serde_json::Value) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = dir.join(format!(".{key}.{}", std::process::id()));
    if std::fs::write(&tmp, record.to_string()).is_ok() && std::fs::rename(&tmp, dir.join(key)).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

impl<B: Backend> Engine<B> {
    /// Runs a resolved law's conformance suite; a law that fails it, or whose
    /// suite is missing, becomes unresolved.
    pub(crate) fn verify(&mut self, law: &mut LoadedLaw) {
        if !self.conformance || law.package.is_none() {
            return;
        }
        let label = law.def.label.clone();
        let Some(fp) = law.def.conformance.clone() else {
            if law.def.kernel.as_deref() == Some(self.kernel.as_str()) {
                law.package = None;
                law.error = Some(format!("{label} is a root law with no conformance suite (`HAS conformance:`)"));
            }
            return;
        };
        let Some(bytes) = self.stores.blobs.get(&fp).or_else(|| self.source.blob(&fp)) else {
            let missing = self.missing(law.def.clone(), format!("conformance suite sha256:{fp} for {label} is not available"));
            *law = missing;
            return;
        };
        let result = self.check_suite(law, &fp, &bytes);
        if let Err(e) = result {
            law.package = None;
            law.error = Some(format!("{label} fails its conformance suite: {e}"));
        }
    }

    pub(crate) fn check_suite(&mut self, law: &LoadedLaw, fp: &str, bytes: &[u8]) -> Result<(), String> {
        let actual = taggart_model::sha256_hex(bytes);
        if actual != fp {
            return Err(format!("the suite is sha256:{actual}, not the pinned sha256:{fp}"));
        }
        if !self.read_only {
            self.stores.blobs.put(bytes.to_vec());
            let _ = self.stores.blobs.pin(fp, &law.def.label);
        }
        let package = law.package.as_ref().map(|p| p.fingerprint().to_string()).unwrap_or_default();
        let build = env!("TAGGART_ENGINE_BUILD");
        let key = attestation_key(build, self.host.compatibility(), &package, &law.def, fp, &self.kernel_text);
        if let Some(r) = results().lock().unwrap().get(&key) {
            return r.clone();
        }
        // Passes recorded beside the compiled-code cache are trusted as it is.
        let dir = self.host.cache_dir().map(|d| d.join("conformance"));
        if dir.as_ref().is_some_and(|d| d.join(&key).is_file()) {
            results().lock().unwrap().insert(key, Ok(()));
            return Ok(());
        }
        if self.fixture_base.is_none() {
            let source = Box::new(MemorySource::default());
            let base = Engine::<Memory>::boot(Memory::open(), self.host.clone(), source, &self.kernel, &self.kernel_text, self.packages.clone(), false)
                .map_err(|e| format!("the kernel does not boot as a fixture: {e}"))?;
            self.fixture_base = Some(Box::new(base));
        }
        let result = self.run_suite(law, bytes);
        if let (Ok(()), Some(dir)) = (&result, &dir) {
            attest(dir, &key, &serde_json::json!({ "law": law.def.label, "package": package, "suite": fp, "engine_build": build }));
        }
        results().lock().unwrap().insert(key, result.clone());
        result
    }

    fn run_suite(&self, law: &LoadedLaw, bytes: &[u8]) -> Result<(), String> {
        let text = std::str::from_utf8(bytes).map_err(|_| "the suite is not UTF-8".to_string())?;
        let suite: Suite = taggart_syntax::parse_suite(text).map_err(|e| format!("the suite does not parse: {e}"))?;
        if suite.law != law.def.label {
            return Err(format!("the suite is for {}", suite.law));
        }
        if suite.cases.is_empty() {
            return Err("the suite has no cases".into());
        }
        for case in &suite.cases {
            self.run_case(law, &suite, case).map_err(|e| format!("case `{}` (line {}): {e}", case.title, case.line))?;
        }
        Ok(())
    }

    /// A throwaway store: the root kernel, with the fixture claims as axioms.
    fn fixture(&self, suite: &Suite, case: &Case) -> Result<Engine<Memory>, String> {
        let mut f = self.fixture_base.as_ref().expect("the fixture base is booted").fork();
        let given: String = suite.steps.iter().chain(&case.steps).filter(|s| s.keyword == "given").map(|s| s.body.as_str()).collect();
        f.add_axioms(&given).map_err(|e| format!("the fixture does not boot: {e}"))?;
        Ok(f)
    }

    fn run_case(&self, law: &LoadedLaw, suite: &Suite, case: &Case) -> Result<(), String> {
        let mut f = self.fixture(suite, case)?;
        for s in case.steps("revision") {
            let (node, rev) = (s.arg(0).ok_or("`revision` needs a node")?, s.arg(1).ok_or("`revision` needs a revision")?);
            let parents: Vec<&str> = s.args[2..].iter().map(String::as_str).filter(|a| !a.starts_with("by:")).collect();
            f.record_revision_by(node, rev, &parents, s.body.as_bytes(), opt(s, "by"))
                .map_err(|e| format!("line {}: {e}", s.line))?;
        }
        for s in case.steps("ref") {
            let name = s.arg(0).ok_or("`ref` needs a name")?;
            let heads = s.args[1..]
                .iter()
                .map(|p| p.rsplit_once('@').ok_or_else(|| format!("`{p}` is not NODE@REV")))
                .collect::<Result<Vec<_>, _>>()?;
            f.set_ref(name, &heads).map_err(|e| format!("line {}: {e}", s.line))?;
        }
        for s in case.steps("install") {
            let writer = s.arg(0).ok_or("`install` needs a writer")?;
            let out = f.install("fixture", writer, &s.body).map_err(|e| format!("line {}: {e}", s.line))?;
            if let Some(refused) = out.iter().find(|o| !o.is_committed()) {
                return Err(format!("line {}: the install was refused: {refused:?}", s.line));
            }
        }
        for s in case.steps("said") {
            f.said(s).map_err(|e| format!("line {}: {e}", s.line))?;
        }
        for s in case.steps("reviewed") {
            let (principal, scope) = (s.arg(0).ok_or("`reviewed` needs a principal")?, s.arg(1).ok_or("`reviewed` needs a scope")?);
            let n: u32 = s.arg(2).and_then(|n| n.parse().ok()).ok_or("`reviewed` needs a count")?;
            f.reviews.insert((f.now / crate::DAY, principal.to_string(), scope.to_string()), n);
        }
        for s in case.steps("fresh") {
            let info = fresh_info(s)?;
            f.gen.stubs.freshness.insert(info.node.clone(), info);
        }
        for s in case.steps("checked") {
            let (node, rev) = (s.arg(0).ok_or("`checked` needs a node")?, s.arg(1).ok_or("`checked` needs a revision")?);
            let check = RevisionCheck {
                content: Some(s.body.trim_end().to_string()),
                to_inputs: opt(s, "to-inputs").map(permilles).transpose()?.unwrap_or_default(),
                between_inputs: opt(s, "between").map(|v| v.parse().map_err(|_| format!("`{v}` is not permille"))).transpose()?,
                to_previous: opt(s, "to-previous").map(|v| v.parse().map_err(|_| format!("`{v}` is not permille"))).transpose()?,
            };
            f.gen.stubs.checks.insert((node.to_string(), rev.to_string()), check);
        }
        for s in case.steps("refreshes") {
            let principal = s.arg(0).ok_or("`refreshes` needs a principal")?;
            let n: u32 = s.arg(1).and_then(|n| n.parse().ok()).ok_or("`refreshes` needs a count")?;
            f.gen.stubs.loads.insert(principal.to_string(), n);
        }
        let expects: Vec<&Step> = case.steps("expect").collect();
        if expects.is_empty() {
            return Err("no `expect` step".into());
        }
        let check = |r: Result<(), String>, s: &Step| r.map_err(|e| format!("line {}: expect {}: {e}", s.line, s.rest(0)));
        match (law.def.hook.as_str(), law.def.part.as_deref()) {
            ("parse", part) => {
                let s = need(case, "parse")?;
                let part = s.arg(0).or(part).unwrap_or("claim").to_string();
                let out = f.call::<entry::Parse>(law, &ParseInput { part, text: s.body.clone() })?;
                expects.iter().try_for_each(|e| check(expect_parse(&out, e), e))
            }
            ("key", _) => {
                let claim = one_claim(need(case, "claim")?)?;
                let out = f.call::<entry::Key>(law, &KeyInput { claim })?;
                expects.iter().try_for_each(|e| check(expect_key(&f, law, &out, e), e))
            }
            ("register", _) => {
                let decls = f.case_declarations(case)?;
                if decls.is_empty() {
                    return Err("the case declares nothing".into());
                }
                let mut v = Verdict::Pass;
                for decl in &decls {
                    let next = f.judge::<entry::Register>(law, decl, 0);
                    if next.severity() > v.severity() {
                        v = next;
                    }
                }
                expects.iter().try_for_each(|e| check(expect_verdict(&v, e), e))
            }
            ("admit", _) => {
                let input = AdmitInput { write: f.case_view(case)? };
                let v = f.judge::<entry::Admit>(law, &input, 0);
                expects.iter().try_for_each(|e| check(expect_verdict(&v, e), e))
            }
            ("commit", part) => {
                let input = CommitInput { write: f.case_view(case)?, rev: f.stores.log.head() + 1 };
                if part == Some("visibility") {
                    let out = f.call::<entry::Visibility>(law, &input)?;
                    return expects.iter().try_for_each(|e| check(expect_valid(&out, input.rev, e), e));
                }
                let out = f.call::<entry::Support>(law, &input)?;
                expects.iter().try_for_each(|e| check(expect_supports(&f, &out, e), e))
            }
            ("replay", _) => {
                let input = replay_input(need(case, "produced")?)?;
                let out = f.call::<entry::Replay>(law, &input)?;
                expects.iter().try_for_each(|e| check(expect_replay(&out.refused, e), e))
            }
            ("fire", part) => {
                let input = fire_input(case)?;
                if part == Some("confidence") {
                    let c = f.call::<entry::Confidence>(law, &input)?;
                    return expects.iter().try_for_each(|e| check(expect_confidence(c, e, "confidence"), e));
                }
                let m = f.call::<entry::Rank>(law, &input)?;
                expects.iter().try_for_each(|e| check(expect_modality(m, e), e))
            }
            ("confront", _) => {
                let input = f.confront_input(law, case)?;
                let out = f.call::<entry::Confront>(law, &input)?;
                expects.iter().try_for_each(|e| check(expect_outcomes(&out.outcomes, e), e))
            }
            ("resolve", Some("freshness")) => {
                let input = freshness_input(case)?;
                let out = f.call::<entry::Freshness>(law, &input)?;
                expects.iter().try_for_each(|e| check(expect_freshness(&out, e), e))
            }
            ("resolve", part) => {
                let input = f.resolve_input(case)?;
                if part == Some("projection") {
                    let p = f.call::<entry::Projection>(law, &input)?;
                    return expects.iter().try_for_each(|e| check(expect_projection(&p, e), e));
                }
                let b = f.call::<entry::Belief>(law, &input)?;
                expects.iter().try_for_each(|e| check(expect_belief(&b, e), e))
            }
            (hook, _) => Err(format!("no conformance runner for hook {hook}")),
        }
    }
}

impl Engine<Memory> {
    /// What a register case declares: a `law`, `node` or `bundle` step, or
    /// the declarations its `write` makes.
    fn case_declarations(&mut self, case: &Case) -> Result<Vec<Declaration>, String> {
        let decl = |s: &Step, kind| Declaration {
            writer: opt(s, "writer").unwrap_or(SYSTEM_PRINCIPAL).to_string(),
            kernel: opt(s, "kernel").unwrap_or("fixture").to_string(),
            kind,
        };
        if let Some(s) = case.step("law") {
            let label = s.arg(0).ok_or("`law` needs a label")?.to_string();
            let hook = opt(s, "hook").unwrap_or("admit").to_string();
            let view = self.view();
            let overrides = s
                .args
                .iter()
                .filter_map(|a| a.strip_prefix("override:"))
                .map(|o| {
                    let (target, scope) = match o.split_once('@') {
                        Some((t, s)) => (t.to_string(), Some(s.to_string())),
                        None => (o.to_string(), None),
                    };
                    OverrideDecl { target_stability: schema::law_stability(&view, &target), target, scope }
                })
                .collect();
            let cells = s
                .args
                .iter()
                .filter_map(|a| a.strip_prefix("cell:"))
                .map(|r| CellDecl { relation: r.to_string(), declared_by: schema::declared_by(&view, r) })
                .collect();
            let law = LawDecl {
                label: label.clone(),
                hook_in_root: !s.has("foreign-hook") && self.hooks.contains_key(&hook),
                hook_kind: self.hooks.get(&hook).map(|h| h.kind.name().to_string()),
                hook,
                stability: opt(s, "stability").map(str::to_string),
                vendor_error: s.has("unvendored").then(|| format!("artifact sha256:0000 for {label} is not available")),
                overrides,
                cells,
            };
            return Ok(vec![decl(s, DeclKind::Law(law))]);
        }
        if let Some(s) = case.step("node") {
            let node = s.arg(0).ok_or("`node` needs a node")?;
            let kernel = opt(s, "kernel").unwrap_or("fixture");
            let mut body = claims(&s.body).map_err(|e| format!("line {}: {e}", s.line))?;
            body.iter_mut().for_each(|c| c.set_context("kernel", kernel));
            self.batch = Some(body);
            let n = self.node_decl(node);
            self.batch = None;
            return Ok(vec![decl(s, DeclKind::Node(n))]);
        }
        if let Some(s) = case.step("bundle") {
            let kernel = opt(s, "kernel").unwrap_or("fixture");
            let mut body = claims(&s.body).map_err(|e| format!("line {}: {e}", s.line))?;
            body.iter_mut().for_each(|c| c.set_context("kernel", kernel));
            return Ok(vec![decl(s, DeclKind::Bundle { claims: body })]);
        }
        let (write, key) = self.case_write(case)?;
        self.declaration(&write, &key).map_err(|(law, why)| format!("{law} refused the declaration: {}", why.join("; ")))
    }

    fn case_write(&self, case: &Case) -> Result<(Write, KeyOutput), String> {
        let s = need(case, "write")?;
        let source = s.arg(0).ok_or("`write` needs a source")?;
        let mut write = Write::new(one_claim(s)?, source);
        write.retract = s.has("retract");
        let key = self.key(&write.claim)?;
        Ok((write, key))
    }

    fn case_view(&self, case: &Case) -> Result<WriteView, String> {
        let s = need(case, "write")?;
        let (write, key) = self.case_write(case)?;
        let mut view = self.write_view(&write, &key, s.has("capped"));
        if s.has("anchored") {
            view.anchor = Some(RevPoint::new(key.key.subject.clone(), "r1"));
        }
        if let Some(p) = opt(s, "anchor") {
            view.anchor = Some(RevPoint::parse(p).ok_or_else(|| format!("`{p}` is not NODE@REV"))?);
        }
        view.derived |= s.has("derived");
        view.deterministic |= s.has("deterministic");
        for tag in s.args.iter().filter_map(|a| a.strip_prefix("tag:")) {
            view.claim.add_tag(tag);
        }
        if let Some(because) = opt(s, "because") {
            view.because = because.split(',').map(|c| self.claim_of(c).unwrap_or_else(|| ClaimId(c.to_string()))).collect();
        }
        if s.has("lineage") {
            view.lineage = true;
        }
        if s.has("no-lineage") {
            view.lineage = false;
        }
        Ok(view)
    }

    /// A `said` step: the source's live assertion of the claim, under the
    /// context its flags describe, stored in the fixture.
    fn said(&mut self, s: &Step) -> Result<(), String> {
        use taggart_ports::{Assertion, FactPort, ProjectionPort, SupportKind};
        let source = s.arg(0).ok_or("`said` needs a source")?;
        let claim = one_claim(s)?;
        let key = self.key(&claim)?;
        let context = WriteContext {
            rules: opt(s, "rules").into_iter().map(str::to_string).collect(),
            instructions: opt(s, "instructions").into_iter().map(str::to_string).collect(),
            model: opt(s, "model").map(str::to_string),
            tool: opt(s, "tool").map(str::to_string),
            as_of: None,
        };
        let seq = self.stores.log.head();
        self.stores.facts.upsert_claim(&key.id, &key.key, &claim, seq);
        let assertion = Assertion {
            source: source.to_string(),
            seq,
            confidence: opt(s, "confidence").map(confidence).transpose()?.unwrap_or(FULL_CONFIDENCE),
            negated: claim.negated,
            tags: claim.tags.clone(),
            lineage: true,
            anchor: None,
            valid_at: None,
            retracted: false,
            context: (context != WriteContext::default()).then_some(context),
            claim,
        };
        self.stores.facts.assert(&key.id, assertion).map_err(|e| e.to_string())?;
        self.stores.facts.add_support(&key.id, SupportKind::Asserted, source, &[]);
        if !self.stores.projection.is_live(&key.id) {
            self.stores.projection.open(&key.id, seq).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// The id a claim keys to in the fixture, as a fixture axiom would.
    fn fixture_id(&self, mut claim: Claim) -> Result<ClaimId, String> {
        claim.set_context("kernel", &self.kernel);
        Ok(self.key(&claim)?.id)
    }

    fn side(&self, s: &Step) -> Result<Side, String> {
        let claim = one_claim(s)?;
        let id = self.key(&claim)?.id;
        Ok(Side { id, claim, absence: s.has("absence"), lineage: !s.has("no-lineage"), anchor: opt(s, "anchor").map(str::to_string) })
    }

    fn confront_input(&self, law: &LoadedLaw, case: &Case) -> Result<ConfrontInput, String> {
        let left = self.side(need(case, "left")?)?;
        let right = self.side(need(case, "right")?)?;
        let relation = self.key(&left.claim)?.key.relation;
        let (l, r) = (left.claim.modality.class(), right.claim.modality.class());
        let pick = |exact: bool| {
            law.def.cells.iter().find_map(|c| {
                let fits = if exact { c.relation == relation } else { c.relation == "*" };
                match fits {
                    true if c.left == l && c.right == r => Some((c.clone(), false)),
                    true if c.left == r && c.right == l => Some((c.clone(), true)),
                    _ => None,
                }
            })
        };
        let (cell, swap) = pick(true).or_else(|| pick(false)).ok_or_else(|| format!("{} has no cell for these sides", law.def.label))?;
        let (left, right) = if swap { (right, left) } else { (left, right) };
        Ok(ConfrontInput { cell, left, right })
    }

    fn resolve_input(&self, case: &Case) -> Result<ResolveInput, String> {
        let key = self.key(&one_claim(need(case, "claim")?)?)?;
        let series = case
            .steps("assertion")
            .enumerate()
            .map(|(i, s)| {
                Ok(AssertionView {
                    source: s.arg(0).ok_or("`assertion` needs a source")?.to_string(),
                    confidence: opt(s, "confidence").map(confidence).transpose()?.unwrap_or(FULL_CONFIDENCE),
                    negated: s.has("negated"),
                    tags: s.args.iter().filter_map(|a| a.strip_prefix("tag:")).map(str::to_string).collect(),
                    rev: match opt(s, "rev") {
                        Some(n) => n.parse().map_err(|_| format!("`{n}` is not a revision"))?,
                        None => i as u64 + 1,
                    },
                    lineage: !s.has("no-lineage"),
                    at: opt(s, "at").map(|p| RevPoint::parse(p).ok_or_else(|| format!("`{p}` is not NODE@REV"))).transpose()?,
                })
            })
            .collect::<Result<_, String>>()?;
        let view = match case.step("view") {
            None => ViewFilter::default(),
            Some(v) => {
                let heads: Vec<RevPoint> = v
                    .args
                    .iter()
                    .filter_map(|a| a.strip_prefix("head:"))
                    .map(|p| RevPoint::parse(p).ok_or_else(|| format!("`{p}` is not NODE@REV")))
                    .collect::<Result<_, String>>()?;
                let branch = v.has("branch") || !heads.is_empty();
                ViewFilter {
                    as_of: opt(v, "as-of").map(|n| n.parse().map_err(|_| format!("`{n}` is not a revision"))).transpose()?,
                    heads: branch.then_some(heads),
                }
            }
        };
        Ok(ResolveInput { id: key.id, key: key.key, series, show_suggested: case.step("show-suggested").is_some(), view })
    }
}

fn need<'a>(case: &'a Case, keyword: &str) -> Result<&'a Step, String> {
    case.step(keyword).ok_or_else(|| format!("no `{keyword}` step"))
}

fn one_claim(s: &Step) -> Result<Claim, String> {
    let mut claims = claims(&s.body).map_err(|e| format!("line {}: {e}", s.line))?;
    if claims.len() != 1 {
        return Err(format!("line {}: `{}` needs exactly one claim", s.line, s.keyword));
    }
    Ok(claims.remove(0))
}

fn claims(text: &str) -> Result<Vec<Claim>, String> {
    Ok(taggart_syntax::parse_claims(text).map_err(|e| e.to_string())?.into_iter().map(|p| p.claim).collect())
}

/// A `key:value` argument.
fn opt<'a>(s: &'a Step, key: &str) -> Option<&'a str> {
    s.args.iter().find_map(|a| a.strip_prefix(key).and_then(|r| r.strip_prefix(':')))
}

fn confidence(text: &str) -> Result<Confidence, String> {
    let bad = || format!("`{text}` is not a confidence");
    let value: f64 = match text.strip_suffix('%') {
        Some(p) => p.parse::<f64>().map_err(|_| bad())? / 100.0,
        None => text.parse().map_err(|_| bad())?,
    };
    if !(0.0..=1.0).contains(&value) {
        return Err(bad());
    }
    Ok((value * FULL_CONFIDENCE as f64).round() as Confidence)
}

fn modality(text: Option<&str>) -> Result<Modality, String> {
    let text = text.ok_or("a modality is missing")?;
    Modality::from_name(text).or_else(|| Modality::from_keyword(text)).ok_or_else(|| format!("`{text}` is not a modality"))
}

fn fire_input(case: &Case) -> Result<FireInput, String> {
    let rule = case.step("rule");
    let premises = case
        .steps("premise")
        .enumerate()
        .map(|(i, s)| {
            Ok(PremiseFact {
                id: ClaimId(format!("premise-{i}")),
                modality: modality(s.arg(0))?,
                confidence: opt(s, "confidence").map(confidence).transpose()?.unwrap_or(FULL_CONFIDENCE),
                lineage: !s.has("no-lineage"),
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(FireInput {
        rule: rule.and_then(|s| s.args.iter().find(|a| !a.contains(':') && !matches!(a.as_str(), "deterministic" | "open-world"))).cloned().unwrap_or_else(|| "rule/case".into()),
        stated: modality(need(case, "stated")?.arg(0))?,
        premises,
        rule_confidence: rule.and_then(|s| opt(s, "confidence")).map(confidence).transpose()?.unwrap_or(FULL_CONFIDENCE),
        rule_deterministic: rule.is_some_and(|s| s.has("deterministic")),
        unless_open_world: rule.is_some_and(|s| s.has("open-world")),
    })
}

fn permilles(list: &str) -> Result<Vec<i32>, String> {
    list.split(',').filter(|v| !v.is_empty()).map(|v| v.parse().map_err(|_| format!("`{v}` is not permille"))).collect()
}

/// Words joined by hyphens in a flag, as text.
fn words(v: &str) -> String {
    v.replace('-', " ")
}

/// A `fresh NODE state:S recipe:R mode:M basis:H [output:T] [offered]
/// [verification-due] [why:WORDS]` step: what the engine answers for the
/// node's freshness in this case.
fn fresh_info(s: &Step) -> Result<FreshnessInfo, String> {
    Ok(FreshnessInfo {
        node: s.arg(0).ok_or("`fresh` needs a node")?.to_string(),
        recipe: opt(s, "recipe").unwrap_or("recipe/case").to_string(),
        mode: opt(s, "mode").unwrap_or("derive").to_string(),
        output: opt(s, "output").map(str::to_string),
        state: opt(s, "state").unwrap_or("missing").to_string(),
        basis: opt(s, "basis").unwrap_or_default().to_string(),
        inputs: Vec::new(),
        offered: s.has("offered"),
        verification_due: s.has("verification-due"),
        refreshed: None,
        why: opt(s, "why").map(words).into_iter().collect(),
    })
}

/// A `derived NODE recipe:R mode:M basis:H [waiting:A,B] [cap:N] [tokens:N]
/// [pinned] [reconstructed] [blocked:WORDS]` step, with its `refreshed
/// SOURCE basis:H [rev:R] [seq:N]` steps.
fn freshness_input(case: &Case) -> Result<FreshnessInput, String> {
    let s = need(case, "derived")?;
    let number = |k: &str| opt(s, k).map(|v| v.parse::<u32>().map_err(|_| format!("`{v}` is not a number"))).transpose();
    let refreshes = case
        .steps("refreshed")
        .enumerate()
        .map(|(i, r)| {
            Ok(RefreshView {
                source: r.arg(0).ok_or("`refreshed` needs a source")?.to_string(),
                basis: opt(r, "basis").ok_or("`refreshed` needs a basis")?.to_string(),
                rev: opt(r, "rev").map(str::to_string),
                seq: match opt(r, "seq") {
                    Some(n) => n.parse().map_err(|_| format!("`{n}` is not a sequence number"))?,
                    None => i as u64 + 1,
                },
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(FreshnessInput {
        node: s.arg(0).ok_or("`derived` needs a node")?.to_string(),
        recipe: opt(s, "recipe").unwrap_or("recipe/case").to_string(),
        mode: opt(s, "mode").unwrap_or("derive").to_string(),
        basis: opt(s, "basis").unwrap_or_default().to_string(),
        inputs: Vec::new(),
        waiting: opt(s, "waiting").map(|w| w.split(',').map(str::to_string).collect()).unwrap_or_default(),
        refreshes,
        input_cap: number("cap")?,
        input_tokens: number("tokens")?.unwrap_or(0),
        pinned: s.has("pinned"),
        reconstructed: s.has("reconstructed"),
        blocked: opt(s, "blocked").map(words).into_iter().collect(),
    })
}

fn expect_freshness(out: &FreshnessOutput, e: &Step) -> Result<(), String> {
    let text = e.rest(1);
    let ok = match e.arg(0) {
        Some("state") => e.arg(1) == Some(out.state.as_str()),
        Some("offered") => out.offered,
        Some("not-offered") => !out.offered,
        Some("verification-due") => out.verification_due,
        Some("no-verification-due") => !out.verification_due,
        Some("why") => out.why.iter().any(|w| w.contains(&text)),
        _ => return Err(format!("`{}` is not a freshness expectation", e.rest(0))),
    };
    if ok { Ok(()) } else { fail(e.rest(0), out) }
}

fn replay_input(s: &Step) -> Result<ReplayInput, String> {
    let point = |p: &str| RevPoint::parse(p).ok_or_else(|| format!("`{p}` is not NODE@REV"));
    let inputs = match opt(s, "inputs") {
        Some(list) => Some(list.split(',').filter(|p| !p.is_empty()).map(point).collect::<Result<Vec<_>, _>>()?),
        None if s.has("no-inputs") => Some(Vec::new()),
        None => None,
    };
    Ok(ReplayInput {
        node: s.arg(0).ok_or("`produced` needs a node")?.to_string(),
        rev: s.arg(1).ok_or("`produced` needs a revision")?.to_string(),
        author: opt(s, "by").map(str::to_string),
        fingerprint: opt(s, "fingerprint").map(str::to_string),
        inputs,
    })
}

fn expect_replay(refused: &[String], e: &Step) -> Result<(), String> {
    let text = e.rest(1);
    let ok = match e.arg(0) {
        Some("replayable") => refused.is_empty(),
        Some("refused") => !refused.is_empty() && (text.is_empty() || refused.iter().any(|r| r.contains(&text))),
        _ => return Err("replay expects `replayable` or `refused [text]`".into()),
    };
    if ok { Ok(()) } else { fail(e.rest(0), refused) }
}

fn fail<T>(expected: impl std::fmt::Display, got: impl std::fmt::Debug) -> Result<T, String> {
    Err(format!("expected {expected}, got {got:?}"))
}

/// Whether a verdict's reasons say `text`: any of them containing it, or,
/// written `= text`, one of them being exactly it.
fn says(why: &[String], text: &str) -> bool {
    match text.strip_prefix("= ") {
        Some(exact) => why.iter().any(|w| w == exact),
        None => text.is_empty() || why.iter().any(|w| w.contains(text)),
    }
}

fn expect_verdict(v: &Verdict, e: &Step) -> Result<(), String> {
    let text = e.rest(1);
    let ok = match (e.arg(0), v) {
        (Some("pass"), Verdict::Pass) => true,
        (Some("reject"), Verdict::Reject { why }) => says(why, &text),
        (Some("hold"), Verdict::Hold { queue, .. }) => text.is_empty() || *queue == text,
        (Some("cap"), Verdict::Cap { modality: m, .. }) => modality(e.arg(1))? == *m,
        (Some("demote"), Verdict::Demote { tag, why }) => e.arg(1) == Some(tag.as_str()) && says(why, &e.rest(2)),
        (Some("pass" | "reject" | "hold" | "cap" | "demote"), _) => false,
        (other, _) => return Err(format!("`{}` is not a verdict", other.unwrap_or_default())),
    };
    if ok { Ok(()) } else { fail(e.rest(0), v) }
}

fn expect_parse(out: &ParseOutput, e: &Step) -> Result<(), String> {
    match (e.arg(0), out) {
        (Some("claims"), ParseOutput::Claims(cs)) => {
            let n: usize = e.arg(1).and_then(|n| n.parse().ok()).ok_or("`claims` needs a count")?;
            if cs.len() == n { Ok(()) } else { fail(format!("{n} claims"), cs.len()) }
        }
        (Some("canonical"), ParseOutput::Claims(cs)) => {
            let got: Vec<String> = cs.iter().map(|c| taggart_syntax::print::claim(&c.claim)).collect();
            let want: Vec<String> = e.body.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
            if got == want { Ok(()) } else { fail(format!("{want:?}"), got) }
        }
        (Some("rule"), ParseOutput::Rule(_)) => Ok(()),
        (Some("error"), ParseOutput::Error(f)) if f.message.contains(&e.rest(1)) => Ok(()),
        _ => fail(e.rest(0), out),
    }
}

fn expect_key(f: &Engine<Memory>, law: &LoadedLaw, out: &KeyOutput, e: &Step) -> Result<(), String> {
    match e.arg(0) {
        Some(same @ ("same-key" | "different-key")) => {
            let other = f.call::<entry::Key>(law, &KeyInput { claim: one_claim(e)? })?;
            if (other.id == out.id) == (same == "same-key") { Ok(()) } else { fail(format!("{same} as {:?}", other.key), &out.key) }
        }
        Some("relation") if e.arg(1) == Some(out.key.relation.as_str()) => Ok(()),
        Some("object") => {
            let want = match (e.arg(1), e.rest(2)) {
                (Some("attr"), _) => KeyObject::Attr,
                (Some("node"), x) => KeyObject::Node(x),
                (Some("value"), x) => KeyObject::Value(x),
                _ => return Err("`object` is attr, node X or value X".into()),
            };
            if out.key.object == want { Ok(()) } else { fail(e.rest(0), &out.key.object) }
        }
        Some("contexts") => {
            let got: Vec<String> = out.key.contexts.iter().map(|(k, v)| format!("{k}:{v}")).collect();
            if got == e.args[1..] { Ok(()) } else { fail(e.rest(0), got) }
        }
        _ => fail(e.rest(0), &out.key),
    }
}

fn expect_supports(f: &Engine<Memory>, out: &Existence, e: &Step) -> Result<(), String> {
    let got = match e.arg(0) {
        Some("supports") => &out.supports,
        Some("pinned-by") => &out.pinned_by,
        Some("pins") => &out.pins,
        _ => return Err("commit support expects `supports`, `pinned-by` or `pins`".into()),
    };
    let mut want = claims(&e.body)?.into_iter().map(|c| f.fixture_id(c)).collect::<Result<Vec<_>, _>>()?;
    let mut got = got.clone();
    want.sort();
    got.sort();
    if got == want { Ok(()) } else { fail(format!("{} {want:?}", e.rest(0)), got) }
}

fn expect_valid(v: &ValidTime, rev: u64, e: &Step) -> Result<(), String> {
    match (e.arg(0), e.arg(1)) {
        (Some("from"), Some(n)) => {
            let want = if n == "commit" { rev } else { n.parse().map_err(|_| format!("`{n}` is not a revision"))? };
            if v.from == want { Ok(()) } else { fail(e.rest(0), v.from) }
        }
        (Some("at"), Some("none")) => if v.at.is_none() { Ok(()) } else { fail(e.rest(0), &v.at) },
        (Some("at"), Some(p)) => {
            let want = RevPoint::parse(p).ok_or_else(|| format!("`{p}` is not NODE@REV"))?;
            if v.at.as_ref() == Some(&want) { Ok(()) } else { fail(e.rest(0), &v.at) }
        }
        (Some("supersede"), None) => if v.supersede { Ok(()) } else { fail(e.rest(0), v) },
        (Some("no-supersede"), None) => if !v.supersede { Ok(()) } else { fail(e.rest(0), v) },
        _ => Err("commit visibility expects `from N | from commit`, `at NODE@REV | at none`, or `supersede | no-supersede`".into()),
    }
}

fn expect_confidence(c: Confidence, e: &Step, word: &str) -> Result<(), String> {
    if e.arg(0) != Some(word) {
        return Err(format!("expects `{word} C`"));
    }
    let want = confidence(e.arg(1).ok_or("a confidence is missing")?)?;
    if c == want { Ok(()) } else { fail(e.rest(0), c) }
}

fn expect_modality(m: Modality, e: &Step) -> Result<(), String> {
    if e.arg(0) != Some("modality") {
        return Err("fire rank expects `modality M`".into());
    }
    if modality(e.arg(1))? == m { Ok(()) } else { fail(e.rest(0), m) }
}

fn expect_outcomes(outcomes: &[taggart_model::io::Outcome], e: &Step) -> Result<(), String> {
    let shown: Vec<String> = outcomes.iter().map(|o| format!("{} {}", o.modality.name(), o.relation)).collect();
    match e.arg(0) {
        Some("outcomes") => {
            let n: usize = e.arg(1).and_then(|n| n.parse().ok()).ok_or("`outcomes` needs a count")?;
            if outcomes.len() == n { Ok(()) } else { fail(e.rest(0), shown) }
        }
        Some("outcome") => {
            let (m, relation) = match (e.arg(1), e.arg(2)) {
                (Some(m), Some(r)) => (modality(Some(m))?, r),
                (Some(r), None) => (Modality::Observed, r),
                _ => return Err("`outcome` needs a relation".into()),
            };
            if outcomes.iter().any(|o| o.modality == m && o.relation == relation) {
                Ok(())
            } else {
                fail(format!("{} {relation}", m.name()), shown)
            }
        }
        _ => Err("confront expects `outcome` or `outcomes N`".into()),
    }
}

fn expect_belief(b: &taggart_model::io::Belief, e: &Step) -> Result<(), String> {
    let ok = match e.arg(0) {
        Some("live") => b.live,
        Some("not-live") => !b.live,
        Some("negated") => b.negated,
        Some("not-negated") => !b.negated,
        Some("confidence") => return expect_confidence(b.confidence, e, "confidence"),
        Some("sources") => b.sources == e.args[1..],
        _ => return Err(format!("`{}` is not a belief expectation", e.rest(0))),
    };
    if ok { Ok(()) } else { fail(e.rest(0), b) }
}

fn expect_projection(p: &taggart_model::io::Projection, e: &Step) -> Result<(), String> {
    let ok = match e.arg(0) {
        Some("visible") => p.visible,
        Some("hidden") => !p.visible,
        Some("contested") => p.tags.iter().any(|t| t == "contested"),
        Some("uncontested") => !p.tags.iter().any(|t| t == "contested"),
        Some("tags") => p.tags == e.args[1..],
        _ => return Err(format!("`{}` is not a projection expectation", e.rest(0))),
    };
    if ok { Ok(()) } else { fail(e.rest(0), p) }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use taggart_host::Host;
    use taggart_syntax::suite::STEP_KEYWORDS;

    use super::{attestation_key, results};
    use crate::pin::{MemorySource, Pin};
    use crate::schema::{LawDef, Matcher};
    use crate::{Engine, EngineError};

    /// The shipped kernel's text, made distinct by `tag` so that no other
    /// test shares its suite results, and the laws and suites it needs.
    fn kernel(tag: &str) -> (String, MemorySource) {
        let laws = taggart_lawbuild::build("kernel-laws").unwrap();
        let text = format!("{}\n; {tag}\n", taggart_kernel::stamped(&[(&laws.name, &laws.fingerprint)]));
        let source = MemorySource::default();
        source.insert(laws.bytes().unwrap());
        for (_, suite) in taggart_kernel::suites() {
            source.insert(suite.as_bytes().to_vec());
        }
        (text, source)
    }

    /// A host whose cache is a fresh directory, seeded with the compiled
    /// code the workspace's cache holds so the laws are not compiled again.
    fn host_in(cache: &Path) -> Arc<Host> {
        if let Ok(entries) = std::fs::read_dir(taggart_lawbuild::workspace_root().join("target/law-cache")) {
            for path in entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "cwasm")) {
                let _ = std::fs::copy(&path, cache.join(path.file_name().unwrap()));
            }
        }
        Arc::new(Host::new().unwrap().with_cache_dir(cache))
    }

    fn attestations(cache: &Path) -> Vec<serde_json::Value> {
        let Ok(entries) = std::fs::read_dir(cache.join("conformance")) else { return Vec::new() };
        entries.map(|e| serde_json::from_slice(&std::fs::read(e.unwrap().path()).unwrap()).unwrap()).collect()
    }

    #[test]
    fn a_pass_is_recorded_and_trusted_by_the_next_boot() {
        let cache = tempfile::tempdir().unwrap();
        let host = host_in(cache.path());
        let (text, source) = kernel("a_pass_is_recorded");
        let first: Engine = Engine::bootstrap(host.clone(), Box::new(source), "kernel@1", &text).unwrap();
        assert!(first.fixture_base.is_some(), "the first boot runs the suites");
        let recorded = attestations(cache.path());
        assert_eq!(recorded.len(), taggart_kernel::suites().len(), "{recorded:#?}");
        assert!(recorded.iter().all(|r| r["engine_build"] == env!("TAGGART_ENGINE_BUILD")));

        results().lock().unwrap().clear();
        let (_, source) = kernel("a_pass_is_recorded");
        let second: Engine = Engine::bootstrap(host, Box::new(source), "kernel@1", &text).unwrap();
        assert!(second.fixture_base.is_none(), "the second boot runs no suite");
        assert_eq!(attestations(cache.path()).len(), recorded.len());
    }

    #[test]
    fn a_failure_is_not_recorded() {
        let cache = tempfile::tempdir().unwrap();
        let host = host_in(cache.path());
        let (text, source) = kernel("a_failure_is_not_recorded");
        let suite = taggart_kernel::suites().iter().find(|(n, _)| *n == "law-lineage").unwrap().1;
        let wrong = suite.replacen("expect cap empirical", "expect pass", 1);
        let (pinned, failing) = (taggart_model::sha256_hex(suite.as_bytes()), taggart_model::sha256_hex(wrong.as_bytes()));
        source.insert(wrong.into_bytes());
        let text = text.replace(&pinned, &failing);
        let err = Engine::<taggart_ports::memory::Memory>::bootstrap(host, Box::new(source), "kernel@1", &text).err().expect("bootstrap fails");
        assert!(matches!(&err, EngineError::KernelLaw { law, .. } if law == "law/lineage"), "{err}");
        assert!(attestations(cache.path()).iter().all(|r| r["suite"] != failing.as_str()));
    }

    #[test]
    fn the_key_names_everything_a_pass_depends_on() {
        let def = LawDef {
            label: "law/x".into(),
            hook: "admit".into(),
            part: None,
            stratum: 0,
            pin: Ok(Pin { package: "@rfsmart/taggart-x".into(), version: "0.1.0".into(), export: "x".into(), fingerprint: "ab".repeat(32) }),
            reads: vec![],
            matches: vec![Matcher::All],
            fuel: 1_000,
            cells: vec![],
            abi: None,
            conformance: Some("cd".repeat(32)),
            kernel: None,
            stability: "stable".into(),
            overrides: vec![],
            requires: vec![],
            supersedes: vec![],
        };
        let key = attestation_key;
        let base = key("build", 1, "pkg", &def, "suite", "kernel");
        assert_eq!(base, key("build", 1, "pkg", &def, "suite", "kernel"));
        let more_fuel = LawDef { fuel: 2_000, ..def.clone() };
        let other_reads = LawDef { reads: vec!["claims".into()], ..def.clone() };
        for other in [
            key("other build", 1, "pkg", &def, "suite", "kernel"),
            key("build", 2, "pkg", &def, "suite", "kernel"),
            key("build", 1, "other pkg", &def, "suite", "kernel"),
            key("build", 1, "pkg", &more_fuel, "suite", "kernel"),
            key("build", 1, "pkg", &other_reads, "suite", "kernel"),
            key("build", 1, "pkg", &def, "other suite", "kernel"),
            key("build", 1, "pkg", &def, "suite", "other kernel"),
        ] {
            assert_ne!(base, other);
        }
    }

    /// The live view answers `with_object` from the store's object index: it
    /// agrees with the scan it replaces, and `instances` with `types`.
    #[test]
    fn lookups_by_object_agree_with_scans_at_the_head() {
        use std::collections::{BTreeSet, HashMap};

        use taggart_model::Term;
        use taggart_ports::memory::Memory;
        use taggart_ports::Backend;

        use crate::schema::{self, ClaimView, THING};

        let cache = tempfile::tempdir().unwrap();
        let (text, source) = kernel("lookups_by_object");
        let host = host_in(cache.path());
        let e = Engine::<Memory>::boot(Memory::open(), host, Box::new(source), "kernel@1", &text, HashMap::new(), false).unwrap();
        let view = e.view();

        for r in ["IS", "EXTENDS", "DEPRECATES", "INVERSE"] {
            let all = view.with_relation(r);
            let objects: BTreeSet<String> = all.iter().filter(|(_, c)| matches!(c.object, Term::Node(_))).map(|(_, c)| c.object_id()).collect();
            for o in objects {
                let scanned: Vec<_> = all.iter().filter(|(_, c)| schema::has_object(c, &o)).map(|(id, _)| id.clone()).collect();
                let looked: Vec<_> = view.with_object(r, &o).into_iter().map(|(id, _)| id).collect();
                assert_eq!(looked, scanned, "{r} {o}");
            }
        }

        let subjects: BTreeSet<String> = view.with_relation("IS").into_iter().filter(|(_, c)| !c.via_has).map(|(_, c)| c.subject_id()).collect();
        let mut tys = BTreeSet::from([THING.to_string(), "Claim".to_string()]);
        for r in ["IS", "EXTENDS"] {
            tys.extend(view.with_relation(r).into_iter().filter(|(_, c)| matches!(c.object, Term::Node(_))).map(|(_, c)| c.object_id()));
        }
        for ty in &tys {
            let found = schema::instances(&view, ty);
            for n in &subjects {
                assert_eq!(found.contains(n), schema::types(&view, n).contains(ty), "{n} as {ty}");
            }
        }
        assert!(schema::instances(&view, "Source").len() > 10, "the kernel's laws are sources");
        assert!(!schema::hooks(&view, "kernel@1").unwrap().is_empty());
    }

    /// An install's batch-aware view never answers from the live view's cache.
    #[test]
    fn a_layered_view_does_not_answer_from_the_live_cache() {
        use std::collections::HashMap;

        use taggart_model::{Claim, Modality, Term};
        use taggart_ports::memory::Memory;
        use taggart_ports::Backend;

        use crate::schema::{self, Layered};

        let cache = tempfile::tempdir().unwrap();
        let (text, source) = kernel("a_layered_view");
        let host = host_in(cache.path());
        let e = Engine::<Memory>::boot(Memory::open(), host, Box::new(source), "kernel@1", &text, HashMap::new(), false).unwrap();
        let live = e.view();
        assert_eq!(schema::relation_info(&live, "NEW-REL"), None);
        assert!(schema::types(&live, "x").is_empty());

        let must = |s: &str, r: &str, o: &str| Claim::new(Term::node(s), Modality::Must, r, Term::node(o));
        let batch = [must("NEW-REL", "IS", "Relation"), must("x", "IS", "Producer")];
        let layered = Layered(&live, &batch);
        assert!(schema::relation_info(&layered, "NEW-REL").is_some_and(|i| i.declared));
        assert!(schema::types(&layered, "x").iter().any(|t| t == "Producer"));
        assert!(schema::instances(&layered, "Producer").contains("x"));
        assert_eq!(schema::relation_info(&live, "NEW-REL"), None, "the live answer is unchanged");
    }

    /// Laws are cached per law, and any change to a claim one was read from
    /// (added, opened, rewritten, closed) is seen; so is a fork's.
    #[test]
    fn cached_laws_follow_the_claims_they_were_read_from() {
        use std::collections::HashMap;

        use taggart_model::{Claim, Modality, Term};
        use taggart_ports::memory::Memory;
        use taggart_ports::{Backend, FactPort, ProjectionPort};

        use crate::schema::{self, Layered};

        let cache = tempfile::tempdir().unwrap();
        let (text, source) = kernel("cached_laws");
        let host = host_in(cache.path());
        let mut e = Engine::<Memory>::boot(Memory::open(), host, Box::new(source), "kernel@1", &text, HashMap::new(), false).unwrap();
        let cached = |e: &Engine<Memory>| format!("{:?}", schema::laws(&e.view()));
        let uncached = |e: &Engine<Memory>| format!("{:?}", schema::laws(&Layered(&e.view(), &[])));
        let using_foo = |e: &Engine<Memory>, label: &str| {
            schema::laws(&e.view()).unwrap().iter().any(|l| l.label == label && l.matches.contains(&Matcher::Using("FOO".into())))
        };
        let check = |e: &Engine<Memory>, why: &str| assert_eq!(cached(e), uncached(e), "{why}");
        check(&e, "at boot");
        check(&e, "from the cache");

        let label = schema::laws(&e.view()).unwrap().into_iter().find(|l| l.matches == vec![Matcher::All]).expect("a law matching all").label;
        let mut claim = Claim::new(Term::node(&label), Modality::Must, "matches", Term::Text("writes using FOO".into()));
        claim.via_has = true;
        let key = e.key(&claim).unwrap();
        e.stores.facts.upsert_claim(&key.id, &key.key, &claim, 1_000);
        check(&e, "a claim not yet live");
        assert!(!using_foo(&e, &label));
        e.stores.projection.open(&key.id, 1_000).unwrap();
        check(&e, "opened");
        assert!(using_foo(&e, &label), "a claim that opens is seen");
        let mut suggested = claim.clone();
        suggested.add_tag("suggested");
        e.stores.facts.upsert_claim(&key.id, &key.key, &suggested, 1_001);
        check(&e, "rewritten");
        assert!(!using_foo(&e, &label), "a claim rewritten as a suggestion is not usable");
        e.stores.facts.upsert_claim(&key.id, &key.key, &claim, 1_002);
        assert!(using_foo(&e, &label));
        let fork = e.fork();
        check(&fork, "a fork");
        assert!(using_foo(&fork, &label));
        e.stores.projection.close(&key.id, 1_003).unwrap();
        check(&e, "closed");
        assert!(!using_foo(&e, &label), "a claim that closes is gone");
        assert!(using_foo(&fork, &label), "and the fork is its own store");
    }

    /// Relation answers are kept across writes, and any change to a claim one
    /// was read from is seen: about the relation, about what it aliases, or
    /// naming it as object.
    #[test]
    fn cached_relations_follow_the_claims_they_were_read_from() {
        use std::collections::HashMap;

        use taggart_model::{Claim, Modality, Term};
        use taggart_ports::memory::Memory;
        use taggart_ports::{Backend, FactPort, ProjectionPort};

        use crate::schema::{self, Layered};

        let cache = tempfile::tempdir().unwrap();
        let (text, source) = kernel("cached_relations");
        let host = host_in(cache.path());
        let mut e = Engine::<Memory>::boot(Memory::open(), host, Box::new(source), "kernel@1", &text, HashMap::new(), false).unwrap();
        let info = |e: &Engine<Memory>, r: &str| schema::relation_info(&e.view(), r);
        let check = |e: &Engine<Memory>, why: &str| {
            for r in ["NEW-REL", "OLD-REL"] {
                let uncached = schema::relation_info(&Layered(&e.view(), &[]), r);
                assert_eq!(format!("{:?}", info(e, r)), format!("{uncached:?}"), "{r}: {why}");
            }
        };
        let mut seq = 1_000;
        let mut add = |e: &mut Engine<Memory>, claim: Claim| {
            let key = e.key(&claim).unwrap();
            e.stores.facts.upsert_claim(&key.id, &key.key, &claim, seq);
            e.stores.projection.open(&key.id, seq).unwrap();
            seq += 1;
            key.id
        };
        let must = |s: &str, r: &str, o: &str| Claim::new(Term::node(s), Modality::Must, r, Term::node(o));
        check(&e, "at boot");

        add(&mut e, must("NEW-REL", "IS", "Relation"));
        check(&e, "declared");
        add(&mut e, must("OLD-REL", "ALIAS", "NEW-REL"));
        check(&e, "aliased");
        assert_eq!(info(&e, "OLD-REL").map(|i| i.canonical), Some("NEW-REL".into()));
        check(&e, "from the cache");

        let mut transitive = Claim::new(Term::node("NEW-REL"), Modality::Must, "property", Term::Text("transitive".into()));
        transitive.via_has = true;
        let property = add(&mut e, transitive);
        check(&e, "the alias target changed");
        assert!(info(&e, "OLD-REL").is_some_and(|i| i.transitive), "seen through the alias");

        let deprecates = add(&mut e, must("NEWER-REL", "DEPRECATES", "NEW-REL"));
        check(&e, "named as object");
        assert!(info(&e, "NEW-REL").is_some_and(|i| i.deprecated));
        e.stores.projection.close(&deprecates, seq).unwrap();
        check(&e, "closed as object");
        assert!(info(&e, "NEW-REL").is_some_and(|i| !i.deprecated));
        e.stores.projection.open(&deprecates, seq + 1).unwrap();
        assert!(info(&e, "NEW-REL").is_some_and(|i| i.deprecated));

        let fork = e.fork();
        e.stores.projection.close(&property, seq).unwrap();
        check(&e, "closed");
        assert!(info(&e, "OLD-REL").is_some_and(|i| !i.transitive), "a claim that closes is gone");
        check(&fork, "a fork");
        assert!(info(&fork, "OLD-REL").is_some_and(|i| i.transitive), "and the fork is its own store");
    }

    /// Editors read `STEP_KEYWORDS` to know a suite's steps, so it lists
    /// exactly the keywords this runner reads.
    #[test]
    fn the_step_keywords_are_the_ones_the_runner_reads() {
        let src = include_str!("conformance.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests follow the runner")];
        let mut read = std::collections::BTreeSet::new();
        for lead in ["steps(\"", "step(\"", "need(case, \"", "keyword == \""] {
            for (i, _) in src.match_indices(lead) {
                let rest = &src[i + lead.len()..];
                read.insert(&rest[..rest.find('"').expect("a closing quote")]);
            }
        }
        let listed: std::collections::BTreeSet<&str> = STEP_KEYWORDS.iter().map(|(k, _)| *k).collect();
        assert_eq!(read, listed);
    }

    #[test]
    fn the_flags_are_the_ones_the_runner_reads() {
        let src = include_str!("conformance.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests follow the runner")];
        let quoted = |rest: &str| rest[..rest.find('"').expect("a closing quote")].to_string();
        let mut read = std::collections::BTreeSet::new();
        for (i, _) in src.match_indices("opt(") {
            let call = &src[i + 4..];
            let call = &call[..call.find(')').expect("a closing paren")];
            if let Some(at) = call.find(", \"") {
                read.insert(quoted(&call[at + 3..]));
            }
        }
        for (i, _) in src.match_indices("number(\"") {
            read.insert(quoted(&src[i + 8..]));
        }
        for (i, _) in src.match_indices("strip_prefix(\"") {
            let key = quoted(&src[i + 14..]);
            if let Some(key) = key.strip_suffix(':') {
                read.insert(key.to_string());
            }
        }
        let listed: std::collections::BTreeSet<String> = taggart_syntax::suite::FLAGS.iter().map(|f| f.to_string()).collect();
        assert_eq!(read, listed);
    }
}
