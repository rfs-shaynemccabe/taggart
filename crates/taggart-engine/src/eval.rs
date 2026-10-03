//! The rule evaluator and support-based liveness.
//!
//! Rules run semi-naively: a newly live claim is joined against the rest of
//! each rule body, with that claim fixed in one premise position. A rule is
//! re-evaluated in full when it is registered, or when a relation it reads
//! under `UNLESS` changes; the firings are diffed against the ones recorded.
//!
//! A claim is live while it has an asserted support, or a derivation whose
//! premises are all live, and every existence support's premise is live.
//! Deletion is DRed: over-delete everything that transitively depends on the
//! lost claim, rederive what still has independent support, close the rest.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use taggart_host::entry;
use taggart_model::io::{FireInput, PremiseFact};
use taggart_model::query::{RelationInfo, RuleGraph};
use taggart_model::rule::CmpOp;
use taggart_model::{
    Claim, ClaimId, Cond, Confidence, Derivation, Head, HeadMod, Modality, Premise, PremiseMod, RTerm, Rule, Term,
    Write, FULL_CONFIDENCE,
};
use taggart_ports::{Backend, FactPort, ProjectionPort, StoredClaim, SupportKind};

use crate::schema::{self, ClaimView};
use crate::Engine;

#[derive(Clone)]
pub(crate) struct ActiveRule {
    pub label: String,
    pub rule: Rule,
    pub confidence: Confidence,
    pub deterministic: bool,
    pub unless_open_world: bool,
    pub reads: BTreeSet<String>,
    pub negated: BTreeSet<String>,
    pub writes: BTreeSet<String>,
}

impl ActiveRule {
    pub fn graph(&self) -> RuleGraph {
        RuleGraph {
            label: self.label.clone(),
            reads: self.reads.iter().cloned().collect(),
            negated: self.negated.iter().cloned().collect(),
            writes: self.writes.iter().cloned().collect(),
        }
    }
}

/// A generic call head that fired. The core records it and runs nothing (N13).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecordedCall {
    pub rule: String,
    pub name: String,
    pub args: Vec<Term>,
    pub because: Vec<ClaimId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Val {
    Term(Term),
    Mod(Modality),
}

pub(crate) type Bindings = BTreeMap<String, Val>;

/// A permille confidence from `0.9`, `90%`, or `900`.
fn parse_confidence(text: &str) -> Option<Confidence> {
    let t = text.trim();
    let v = if let Some(p) = t.strip_suffix('%') {
        p.trim().parse::<f64>().ok()? * 10.0
    } else {
        let f = t.parse::<f64>().ok()?;
        if f <= 1.0 {
            f * 1000.0
        } else {
            f
        }
    };
    Some(v.round().clamp(0.0, FULL_CONFIDENCE as f64) as Confidence)
}

fn number(t: &Term) -> Option<f64> {
    let s = t.literal_text()?;
    let s = s.trim();
    if let Some(p) = s.strip_suffix('%') {
        return p.parse::<f64>().ok().map(|v| v / 100.0);
    }
    s.parse().ok()
}

impl<B: Backend> Engine<B> {
    pub(crate) fn compile_rule(&self, label: &str, mut rule: Rule) -> Result<ActiveRule, String> {
        let view = self.view();
        let canon = |p: &mut Premise| p.relation = schema::canonical(&view, &p.relation);
        for c in rule.body.iter_mut().chain(rule.unless.iter_mut()) {
            if let Cond::Premise(p) = c {
                canon(p);
            }
        }
        if rule.premises().next().is_none() {
            return Err("a rule needs at least one premise".into());
        }
        let decls = schema::declarations(&view, label);
        let confidence = match schema::attr_text(&decls, "confidence") {
            Some(t) => parse_confidence(&t).ok_or_else(|| format!("`{t}` is not a confidence"))?,
            None => FULL_CONFIDENCE,
        };
        let unless_open_world = rule
            .unless_premises()
            .any(|p| !schema::relation_info(&view, &p.relation).is_some_and(|i| i.closed_world));
        Ok(ActiveRule {
            label: label.to_string(),
            confidence,
            deterministic: schema::deterministic(&view, label),
            unless_open_world,
            reads: rule.premises().map(|p| p.relation.clone()).collect(),
            negated: rule.unless_premises().map(|p| p.relation.clone()).collect(),
            writes: rule
                .head_claims()
                .map(|h| schema::canonical(&view, &h.relation))
                .chain(
                    rule.heads
                        .iter()
                        .any(|h| matches!(h, Head::Call { name, .. } if self.is_fn_mode(name)))
                        .then(|| crate::generative::DERIVES_FROM.to_string()),
                )
                .collect(),
            rule,
        })
    }

    /// A live claim that rules may use: not negated, not `#suggested`.
    pub(crate) fn usable(&self, id: &ClaimId) -> Option<StoredClaim> {
        let s = self.stores.facts.claim(id)?;
        (self.stores.projection.is_live(id) && !s.claim.negated && !s.claim.has_tag("suggested")).then_some(s)
    }

    fn candidates(&self, relation: &str) -> Vec<StoredClaim> {
        self.stores.facts.with_relation(relation).iter().filter_map(|id| self.usable(id)).collect()
    }

    fn match_premise(&self, p: &Premise, s: &StoredClaim, b: &Bindings) -> Option<Bindings> {
        if p.relation != s.key.relation || p.via_has != s.claim.via_has {
            return None;
        }
        let m = s.key.modality;
        let mut b = b.clone();
        match &p.modality {
            PremiseMod::Bare if m != Modality::Observed => return None,
            PremiseMod::Fixed(f) if *f != m => return None,
            PremiseMod::Var(v) => {
                m.epistemic_rank()?;
                match b.get(v) {
                    Some(Val::Mod(bound)) if *bound != m => return None,
                    Some(Val::Term(_)) => return None,
                    Some(_) => {}
                    None => {
                        b.insert(v.clone(), Val::Mod(m));
                    }
                }
            }
            _ => {}
        }
        let key = self.keyer();
        (match_term(&p.subject, &s.claim.subject, &mut b, &key) && match_term(&p.object, &s.claim.object, &mut b, &key))
            .then_some(b)
    }

    /// Keys a claim, for claim references in rules.
    fn keyer(&self) -> impl Fn(&Claim) -> Option<ClaimId> + '_ {
        |c: &Claim| self.key(c).ok().map(|k| k.id)
    }

    /// Joins premises `idx..` against usable claims.
    fn join(&self, premises: &[&Premise], idx: usize, b: Bindings, ids: Vec<ClaimId>, out: &mut Vec<(Bindings, Vec<ClaimId>)>) {
        let Some(p) = premises.get(idx) else {
            out.push((b, ids));
            return;
        };
        for s in self.candidates(&p.relation) {
            if let Some(nb) = self.match_premise(p, &s, &b) {
                let mut nids = ids.clone();
                nids.push(s.id.clone());
                self.join(premises, idx + 1, nb, nids, out);
            }
        }
    }

    /// Complete firings of a rule, optionally with one premise fixed to a claim.
    fn firings(&self, rule: &ActiveRule, fixed: Option<(usize, &StoredClaim)>) -> Vec<(Bindings, Vec<ClaimId>)> {
        let premises: Vec<&Premise> = rule.rule.premises().collect();
        let mut raw = Vec::new();
        match fixed {
            None => self.join(&premises, 0, Bindings::new(), Vec::new(), &mut raw),
            Some((pos, s)) => {
                // Put the fixed premise first, then restore body order for the ids.
                let mut order: Vec<usize> = (0..premises.len()).collect();
                order.remove(pos);
                order.insert(0, pos);
                let reordered: Vec<&Premise> = order.iter().map(|&i| premises[i]).collect();
                if let Some(b) = self.match_premise(reordered[0], s, &Bindings::new()) {
                    let mut partial = Vec::new();
                    self.join(&reordered, 1, b, vec![s.id.clone()], &mut partial);
                    for (b, ids) in partial {
                        let mut body = vec![ClaimId(String::new()); ids.len()];
                        for (k, &i) in order.iter().enumerate() {
                            body[i] = ids[k].clone();
                        }
                        raw.push((b, body));
                    }
                }
            }
        }
        let key = self.keyer();
        raw.into_iter()
            .filter(|(b, _)| {
                let compares_hold = rule.rule.body.iter().all(|c| match c {
                    Cond::Compare { left, op, right } => compare(left, *op, right, b, &rule.label, &key),
                    Cond::Premise(_) => true,
                });
                compares_hold && !self.unless_holds(&rule.rule.unless, &rule.label, b)
            })
            .collect()
    }

    /// Any of these `UNLESS` conditions holds under the bindings.
    fn unless_holds(&self, unless: &[Cond], label: &str, b: &Bindings) -> bool {
        unless.iter().any(|c| match c {
            Cond::Premise(p) => self.candidates(&p.relation).iter().any(|s| self.match_premise(p, s, b).is_some()),
            Cond::Compare { left, op, right } => compare(left, *op, right, b, label, &self.keyer()),
        })
    }

    /// Every way a rule body matches usable claims, ignoring its heads: the
    /// bindings, and the claim each premise matched, in body order.
    pub(crate) fn solve(&self, rule: &Rule) -> Vec<(Bindings, Vec<ClaimId>)> {
        let premises: Vec<&Premise> = rule.premises().collect();
        let mut raw = Vec::new();
        self.join(&premises, 0, Bindings::new(), Vec::new(), &mut raw);
        let key = self.keyer();
        raw.into_iter()
            .filter(|(b, _)| {
                rule.body.iter().all(|c| match c {
                    Cond::Compare { left, op, right } => compare(left, *op, right, b, "", &key),
                    Cond::Premise(_) => true,
                }) && !self.unless_holds(&rule.unless, "", b)
            })
            .collect()
    }

    pub(crate) fn fire_delta(&mut self, id: &ClaimId) {
        let Some(s) = self.usable(id) else { return };
        let mut firings = Vec::new();
        for rule in self.rules.values() {
            for (pos, p) in rule.rule.premises().enumerate() {
                if p.relation == s.key.relation {
                    for f in self.firings(rule, Some((pos, &s))) {
                        firings.push((rule.label.clone(), f));
                    }
                }
            }
        }
        for (label, (b, ids)) in firings {
            if self.fired.insert((label.clone(), ids.clone())) {
                self.persist(crate::open::FIRED, crate::open::fired_key(&label, &ids));
                self.fire(&label, &b, ids);
            }
        }
    }

    pub(crate) fn full_eval(&mut self, label: &str) {
        let Some(rule) = self.rules.get(label) else { return };
        let now: BTreeMap<Vec<ClaimId>, Bindings> = self.firings(rule, None).into_iter().map(|(b, ids)| (ids, b)).collect();
        let before: Vec<Vec<ClaimId>> =
            self.fired.iter().filter(|(l, _)| l == label).map(|(_, ids)| ids.clone()).collect();
        for ids in &before {
            if !now.contains_key(ids) {
                self.fired.remove(&(label.to_string(), ids.clone()));
                self.persist(crate::open::FIRED, crate::open::fired_key(label, ids));
                self.unfire(label, ids);
            }
        }
        for (ids, b) in now {
            if self.fired.insert((label.to_string(), ids.clone())) {
                self.persist(crate::open::FIRED, crate::open::fired_key(label, &ids));
                self.fire(label, &b, ids);
            }
        }
    }

    /// Withdraws the conclusions of one firing.
    fn unfire(&mut self, label: &str, because: &[ClaimId]) {
        let Some(first) = because.first() else { return };
        let mut lost = Vec::new();
        for s in self.stores.facts.dependents(first) {
            if s.kind == SupportKind::Derivation && s.via == label && s.because == because {
                self.withdraw_support(&s);
                lost.push(s.claim);
            }
        }
        self.calls.retain(|c| !(c.rule == label && c.because == because));
        for id in lost {
            self.recheck(&id);
        }
    }

    fn premise_fact(&self, id: &ClaimId) -> PremiseFact {
        let series = self.stores.facts.series(id);
        let confidence = series.iter().filter(|a| !a.retracted).map(|a| a.confidence).max().unwrap_or(FULL_CONFIDENCE);
        let modality = self.stores.facts.claim(id).map(|s| s.key.modality).unwrap_or(Modality::Observed);
        PremiseFact { id: id.clone(), modality, confidence, lineage: self.claim_lineage(id) }
    }

    fn fire(&mut self, label: &str, b: &Bindings, ids: Vec<ClaimId>) {
        let depth = 1 + ids.iter().filter_map(|id| self.derivation_depth.get(id)).max().copied().unwrap_or(0);
        if let Some(limit) = self.depth_limit().filter(|l| depth > *l) {
            self.warnings.push(format!("{label} stopped at the store's rule depth limit ({limit})"));
            return;
        }
        let Some(rule) = self.rules.get(label) else { return };
        let key = self.keyer();
        let premises: Vec<PremiseFact> = ids.iter().map(|id| self.premise_fact(id)).collect();
        let ranked = |stated: Modality| {
            let input = FireInput {
                rule: label.to_string(),
                stated,
                premises: premises.clone(),
                rule_confidence: rule.confidence,
                rule_deterministic: rule.deterministic,
                unless_open_world: rule.unless_open_world,
            };
            let modality: Modality = self.computing::<entry::Rank>(Some("rank"), &input).unwrap_or(stated);
            let confidence: Confidence = self.computing::<entry::Confidence>(Some("confidence"), &input).unwrap_or(FULL_CONFIDENCE);
            (modality, confidence)
        };
        let derived = |mut claim: Claim, confidence: Confidence| {
            if confidence < FULL_CONFIDENCE {
                claim.confidence = Some(confidence);
            }
            Write {
                claim,
                source: label.to_string(),
                anchor: None,
                retract: false,
                derivation: Some(Derivation { via: label.to_string(), because: ids.clone() }),
                context: None,
            }
        };
        let mut writes = Vec::new();
        let mut calls = Vec::new();
        for head in &rule.rule.heads {
            match head {
                Head::Claim(h) => {
                    let stated = match &h.modality {
                        HeadMod::Bare => Modality::Observed,
                        HeadMod::Fixed(m) => *m,
                        HeadMod::Var(v) => bound_mod(b, v).unwrap_or(Modality::Observed),
                        HeadMod::Max(vs) => vs
                            .iter()
                            .filter_map(|v| bound_mod(b, v))
                            .max_by_key(|m| m.epistemic_rank().unwrap_or(0))
                            .unwrap_or(Modality::Observed),
                    };
                    let (modality, confidence) = ranked(stated);
                    let mut claim = Claim::new(
                        subst(&h.subject, b, label, &key),
                        modality,
                        h.relation.clone(),
                        subst(&h.object, b, label, &key),
                    );
                    claim.via_has = h.via_has;
                    writes.push(derived(claim, confidence));
                }
                // `mode(recipe, out, input…)`: out derives from each input by the recipe.
                Head::Call { name, args } if self.is_fn_mode(name) && args.len() >= 3 => {
                    let (modality, confidence) = ranked(Modality::Observed);
                    let recipe = subst(&args[0], b, label, &key).canonical();
                    let out = subst(&args[1], b, label, &key);
                    for input in &args[2..] {
                        let mut claim =
                            Claim::new(out.clone(), modality, crate::generative::DERIVES_FROM, subst(input, b, label, &key));
                        claim.set_context("recipe", &recipe);
                        writes.push(derived(claim, confidence));
                    }
                }
                Head::Call { name, args } => calls.push(RecordedCall {
                    rule: label.to_string(),
                    name: name.clone(),
                    args: args.iter().map(|a| subst(a, b, label, &key)).collect(),
                    because: ids.clone(),
                }),
            }
        }
        drop(key);
        self.calls.extend(calls);
        for w in writes {
            match self.propose(w) {
                crate::SubmitOutcome::Committed { id, .. } => {
                    let d = self.derivation_depth.entry(id.clone()).or_insert(depth);
                    *d = (*d).min(depth);
                    self.persist(crate::open::DEPTH, id.0);
                }
                crate::SubmitOutcome::Rejected { why, law, .. } => {
                    self.warnings.push(format!("{label} concluded a claim that {law} rejected: {}", why.join("; ")));
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------ liveness

    fn supported(&self, id: &ClaimId, alive: &dyn Fn(&ClaimId) -> bool) -> bool {
        let supports = self.stores.facts.supports(id);
        let base = supports.iter().any(|s| match s.kind {
            SupportKind::Asserted => true,
            SupportKind::Derivation | SupportKind::Pin => s.because.iter().all(alive),
            SupportKind::Existence => false,
        });
        base && supports
            .iter()
            .filter(|s| s.kind == SupportKind::Existence)
            .all(|s| s.because.iter().all(|e| self.existence_peers(e).iter().any(alive)))
    }

    /// The claims that establish the same node as an existence claim: every
    /// `IS` or `ALIAS` about its subject. A node exists while any of them is
    /// live, so replacing one existence claim with another does not hide
    /// what rests on the node. Any other support stands alone.
    fn existence_peers(&self, e: &ClaimId) -> Vec<ClaimId> {
        let is_existence = |s: &taggart_ports::StoredClaim| matches!(s.key.relation.as_str(), "IS" | "ALIAS") && !s.claim.via_has;
        let Some(node) = self.stores.facts.claim(e).filter(|s| is_existence(s)).map(|s| s.key.subject) else {
            return vec![e.clone()];
        };
        self.stores
            .facts
            .about(&node)
            .into_iter()
            .filter(|id| self.stores.facts.claim(id).is_some_and(|s| s.key.subject == node && is_existence(&s)))
            .collect()
    }

    /// Claims that may rest on this one: its dependents, and those of its
    /// existence peers.
    fn reliant(&self, id: &ClaimId) -> Vec<ClaimId> {
        let mut out: Vec<ClaimId> = Vec::new();
        for p in self.existence_peers(id) {
            for s in self.stores.facts.dependents(&p) {
                if !out.contains(&s.claim) {
                    out.push(s.claim);
                }
            }
        }
        out
    }

    /// Brings a claim's liveness in line with its supports.
    pub(crate) fn recheck(&mut self, id: &ClaimId) {
        let live = self.stores.projection.is_live(id);
        let should = self.supported(id, &|c| self.stores.projection.is_live(c));
        if !live && should {
            self.open_claim(id);
        } else if live && !should {
            self.delete(id);
        }
    }

    fn delete(&mut self, seed: &ClaimId) {
        let mut doomed = BTreeSet::new();
        let mut stack = vec![seed.clone()];
        while let Some(x) = stack.pop() {
            if doomed.insert(x.clone()) {
                for c in self.reliant(&x) {
                    if self.stores.projection.is_live(&c) && !doomed.contains(&c) {
                        stack.push(c);
                    }
                }
            }
        }
        loop {
            let rescued: Vec<ClaimId> = doomed
                .iter()
                .filter(|x| {
                    *x != seed && self.supported(x, &|c| self.stores.projection.is_live(c) && !doomed.contains(c))
                })
                .cloned()
                .collect();
            if rescued.is_empty() {
                break;
            }
            for x in rescued {
                doomed.remove(&x);
            }
        }
        for x in doomed {
            self.close(&x);
        }
    }

    pub(crate) fn on_open(&mut self, id: &ClaimId) {
        self.touch_id(id);
        self.changed.insert(id.clone());
        self.delta.push_back(id.clone());
        self.note_negated(id);
        self.note_continuity(id);
        for c in self.reliant(id) {
            if !self.stores.projection.is_live(&c) {
                self.recheck(&c);
            }
        }
    }

    pub(crate) fn on_close(&mut self, id: &ClaimId) {
        self.touch_id(id);
        self.changed.insert(id.clone());
        self.note_negated(id);
        self.note_continuity(id);
    }

    /// Queues full re-evaluation of rules that read this claim's relation under `UNLESS`.
    fn note_negated(&mut self, id: &ClaimId) {
        let Some(s) = self.stores.facts.claim(id) else { return };
        for r in self.rules.values() {
            if r.negated.contains(&s.key.relation) {
                self.reeval.insert(r.label.clone());
            }
        }
    }

    pub(crate) fn rule_graphs(&self) -> Vec<RuleGraph> {
        self.rules.values().map(ActiveRule::graph).collect()
    }

    /// Live, usable claims for schema computation.
    pub(crate) fn view(&self) -> LiveView<'_, B> {
        LiveView { engine: self }
    }
}

fn bound_mod(b: &Bindings, v: &str) -> Option<Modality> {
    match b.get(v) {
        Some(Val::Mod(m)) => Some(*m),
        _ => None,
    }
}

type KeyFn<'a> = &'a dyn Fn(&Claim) -> Option<ClaimId>;

fn match_term(rt: &RTerm, t: &Term, b: &mut Bindings, key: KeyFn<'_>) -> bool {
    match rt {
        RTerm::Var(v) => match b.get(v) {
            Some(Val::Term(bound)) => bound == t,
            Some(Val::Mod(_)) => false,
            None => {
                b.insert(v.clone(), Val::Term(t.clone()));
                true
            }
        },
        RTerm::Node(n) => t.canonical() == *n,
        RTerm::Text(s) | RTerm::Number(s) => t.literal_text().as_deref() == Some(s.as_str()),
        RTerm::Apply { .. } | RTerm::Shared { .. } | RTerm::ClaimRef(_) => {
            let mut vars = Vec::new();
            rt.vars(&mut vars);
            vars.iter().all(|v| b.contains_key(v)) && subst(rt, b, "", key).canonical() == t.canonical()
        }
    }
}

fn term_of(b: &Bindings, v: &str) -> Term {
    match b.get(v) {
        Some(Val::Term(t)) => t.clone(),
        Some(Val::Mod(m)) => Term::node(m.name()),
        None => Term::Var(v.to_string()),
    }
}

/// A head term under bindings. `Name(args)` is a node owned by the rule;
/// `Type[args]` is a node shared by every rule that names it; `$(…)` is the
/// canonical id of the claim its pattern keys to.
fn subst(rt: &RTerm, b: &Bindings, rule: &str, key: KeyFn<'_>) -> Term {
    let args = |args: &[RTerm]| args.iter().map(|a| subst(a, b, rule, key).canonical()).collect::<Vec<_>>().join(",");
    match rt {
        RTerm::Var(v) => term_of(b, v),
        RTerm::Node(n) => Term::node(n.clone()),
        RTerm::Text(s) => Term::Text(s.clone()),
        RTerm::Number(s) => Term::Number(s.clone()),
        RTerm::Apply { name, args: a } => Term::node(format!("{name}({rule}:{})", args(a))),
        RTerm::Shared { ty, args: a } => Term::node(format!("{ty}[{}]", args(a))),
        RTerm::ClaimRef(h) => {
            let modality = match &h.modality {
                HeadMod::Bare => Modality::Observed,
                HeadMod::Fixed(m) => *m,
                HeadMod::Var(v) => bound_mod(b, v).unwrap_or(Modality::Observed),
                HeadMod::Max(vs) => vs
                    .iter()
                    .filter_map(|v| bound_mod(b, v))
                    .max_by_key(|m| m.epistemic_rank().unwrap_or(0))
                    .unwrap_or(Modality::Observed),
            };
            let mut claim =
                Claim::new(subst(&h.subject, b, rule, key), modality, h.relation.clone(), subst(&h.object, b, rule, key));
            claim.via_has = h.via_has;
            match key(&claim) {
                Some(id) => Term::claim_id(id.as_str()),
                None => Term::ClaimRef(Box::new(claim.pattern())),
            }
        }
    }
}

fn compare(left: &RTerm, op: CmpOp, right: &RTerm, b: &Bindings, rule: &str, key: KeyFn<'_>) -> bool {
    let (l, r) = (subst(left, b, rule, key), subst(right, b, rule, key));
    match (number(&l), number(&r)) {
        (Some(x), Some(y)) => op.holds(x, y),
        _ => match op {
            CmpOp::Eq => l.canonical() == r.canonical(),
            CmpOp::Ne => l.canonical() != r.canonical(),
            _ => false,
        },
    }
}

/// `schema::types` and `schema::relation_info` answers, all taken at the
/// facts and projection generations in `at`.
#[derive(Default)]
pub(crate) struct SchemaMemo {
    at: (u64, u64),
    types: HashMap<String, Vec<String>>,
    relations: HashMap<String, Option<RelationInfo>>,
}

/// The live store as declarations see it: usable claims, canonical relations.
pub(crate) struct LiveView<'a, B: Backend> {
    engine: &'a Engine<B>,
}

impl<B: Backend> LiveView<'_, B> {
    fn collect(&self, ids: Vec<ClaimId>) -> Vec<(Option<ClaimId>, Claim)> {
        ids.into_iter()
            .filter_map(|id| {
                let s = self.engine.usable(&id)?;
                let mut c = s.claim;
                c.relation = s.key.relation;
                Some((Some(id), c))
            })
            .collect()
    }

    /// `compute()`, or its answer from `memo`'s map `pick` while the facts
    /// and projection generations are unchanged. Sound because `usable()`
    /// reads only claim text and keys (facts) and liveness (projection).
    fn memo<T: Clone>(&self, pick: fn(&mut SchemaMemo) -> &mut HashMap<String, T>, key: &str, compute: &dyn Fn() -> T) -> T {
        let at = (self.engine.stores.facts.generation(), self.engine.stores.projection.generation());
        {
            let mut memo = self.engine.schema_memo.borrow_mut();
            if memo.at != at {
                *memo = SchemaMemo { at, ..SchemaMemo::default() };
            }
            if let Some(v) = pick(&mut memo).get(key) {
                return v.clone();
            }
        }
        let v = compute();
        pick(&mut self.engine.schema_memo.borrow_mut()).insert(key.to_string(), v.clone());
        v
    }
}

impl<B: Backend> ClaimView for LiveView<'_, B> {
    fn about(&self, node: &str) -> Vec<(Option<ClaimId>, Claim)> {
        self.collect(self.engine.stores.facts.with_subject(node))
    }

    fn with_relation(&self, relation: &str) -> Vec<(Option<ClaimId>, Claim)> {
        self.collect(self.engine.stores.facts.with_relation(relation))
    }

    fn with_object(&self, relation: &str, object: &str) -> Vec<(Option<ClaimId>, Claim)> {
        self.engine
            .stores
            .facts
            .about(object)
            .into_iter()
            .filter_map(|id| {
                let s = self.engine.usable(&id).filter(|s| s.key.relation == relation)?;
                let mut c = s.claim;
                c.relation = s.key.relation;
                schema::has_object(&c, object).then_some((Some(id), c))
            })
            .collect()
    }

    fn asserted(&self, id: &ClaimId) -> Option<u64> {
        self.engine.stores.facts.series(id).iter().rev().find(|a| !a.retracted).map(|a| a.seq)
    }

    fn memo_types(&self, node: &str, compute: &dyn Fn() -> Vec<String>) -> Vec<String> {
        self.memo(|m| &mut m.types, node, compute)
    }

    fn memo_relation(&self, name: &str, compute: &dyn Fn() -> Option<RelationInfo>) -> Option<RelationInfo> {
        self.memo(|m| &mut m.relations, name, compute)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidences_parse() {
        assert_eq!(parse_confidence("0.9"), Some(900));
        assert_eq!(parse_confidence("90%"), Some(900));
        assert_eq!(parse_confidence("1"), Some(1000));
        assert_eq!(parse_confidence("x"), None);
    }

    #[test]
    fn node_creating_heads() {
        let mut b = Bindings::new();
        b.insert("a".into(), Val::Term(Term::node("mod:a")));
        b.insert("c".into(), Val::Term(Term::node("cap:x")));
        let apply = RTerm::Apply { name: "Finding".into(), args: vec![RTerm::Var("a".into()), RTerm::Var("c".into())] };
        assert_eq!(subst(&apply, &b, "rule/h", &|_| None), Term::node("Finding(rule/h:mod:a,cap:x)"));
        let shared = RTerm::Shared { ty: "Cluster".into(), args: vec![RTerm::Var("c".into())] };
        assert_eq!(subst(&shared, &b, "rule/h", &|_| None), Term::node("Cluster[cap:x]"));
    }

    #[test]
    fn compares_numbers_and_names() {
        let mut b = Bindings::new();
        b.insert("n".into(), Val::Term(Term::Number("3".into())));
        assert!(compare(&RTerm::Var("n".into()), CmpOp::Gt, &RTerm::Number("2".into()), &b, "r", &|_| None));
        assert!(!compare(&RTerm::Var("n".into()), CmpOp::Lt, &RTerm::Number("2".into()), &b, "r", &|_| None));
        assert!(compare(&RTerm::Node("a".into()), CmpOp::Ne, &RTerm::Node("b".into()), &b, "r", &|_| None));
    }
}
