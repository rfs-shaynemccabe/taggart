//! Conversions between the model types and the typed records of
//! `wit/law.wit`.
//!
//! The host (wasmtime) and the guest (wit-bindgen) each generate their own
//! Rust types for the `types` interface, with the same names and fields.
//! [`wit_conversions!`](crate::wit_conversions) writes the conversions once
//! against either set: `to_*` goes from the model to WIT, `from_*` back.
//! Recursive model types (terms, rule terms) are flattened into arenas whose
//! children come before their parents, so a decoded arena cannot loop.

extern crate alloc;

#[doc(hidden)]
pub mod prelude {
    extern crate alloc;

    pub use alloc::boxed::Box;
    pub use alloc::format;
    pub use alloc::string::{String, ToString};
    pub use alloc::vec::Vec;

    pub use crate::io::*;
    pub use crate::query::{
        FreshnessInfo, GrantInfo, LineageInfo, OwnerInfo, RelationInfo, RevisionCheck, RuleGraph, SourceAssertion, SourceInfo,
    };
    pub use crate::rule::CmpOp;
    pub use crate::{
        codec, Claim, ClaimId, ClaimKey, ClaimPattern, Class, Cond, Head, HeadClaim, HeadMod, KeyObject, Modality,
        Premise, PremiseMod, RTerm, Rule, Span, Term, Verdict, WriteContext,
    };
}

/// The ABI version: the `taggart:law` WIT package this model matches.
pub const ABI: &str = "taggart:law@1.0.0";

/// Writes a `wit_conv` module of conversions against the generated `types`
/// module at the given absolute path (`crate::bindings::taggart::law::types`).
#[macro_export]
macro_rules! wit_conversions {
    ($($w:ident)::+) => {
        #[doc(hidden)]
        #[allow(dead_code, clippy::all)]
        pub mod wit_conv {
            use $($w)::+ as w;
            use $crate::wit::prelude::*;

            type R<T> = Result<T, String>;

            fn idx(i: usize) -> u32 {
                i as u32
            }

            // ---------------------------------------------------- modality, class

            pub fn to_modality(m: Modality) -> w::Modality {
                match m {
                    Modality::Observed => w::Modality::Observed,
                    Modality::Empirical => w::Modality::Empirical,
                    Modality::Must => w::Modality::Must,
                    Modality::Should => w::Modality::Should,
                    Modality::May => w::Modality::May,
                    Modality::ShouldNot => w::Modality::ShouldNot,
                    Modality::MustNot => w::Modality::MustNot,
                }
            }

            pub fn from_modality(m: w::Modality) -> Modality {
                match m {
                    w::Modality::Observed => Modality::Observed,
                    w::Modality::Empirical => Modality::Empirical,
                    w::Modality::Must => Modality::Must,
                    w::Modality::Should => Modality::Should,
                    w::Modality::May => Modality::May,
                    w::Modality::ShouldNot => Modality::ShouldNot,
                    w::Modality::MustNot => Modality::MustNot,
                }
            }

            pub fn to_class(c: Class) -> w::ClaimClass {
                match c {
                    Class::Observed => w::ClaimClass::Observed,
                    Class::Empirical => w::ClaimClass::Empirical,
                    Class::Normative => w::ClaimClass::Normative,
                }
            }

            pub fn from_class(c: w::ClaimClass) -> Class {
                match c {
                    w::ClaimClass::Observed => Class::Observed,
                    w::ClaimClass::Empirical => Class::Empirical,
                    w::ClaimClass::Normative => Class::Normative,
                }
            }

            // ---------------------------------------------------- terms

            fn push_term(t: &Term, nodes: &mut Vec<w::TermNode>) -> u32 {
                let node = match t {
                    Term::Node(s) => w::TermNode::Node(s.clone()),
                    Term::Text(s) => w::TermNode::Text(s.clone()),
                    Term::Number(s) => w::TermNode::Number(s.clone()),
                    Term::Var(s) => w::TermNode::Var(s.clone()),
                    Term::Label(s) => w::TermNode::Label(s.clone()),
                    Term::Tag(s) => w::TermNode::Tag(s.clone()),
                    Term::Words(ws) => {
                        let ids = ws.iter().map(|x| push_term(x, nodes)).collect();
                        w::TermNode::Words(ids)
                    }
                    Term::ClaimRef(p) => {
                        let subject = push_term(&p.subject, nodes);
                        let object = push_term(&p.object, nodes);
                        w::TermNode::ClaimRef(w::Pattern {
                            subject,
                            negated: p.negated,
                            modality: to_modality(p.modality),
                            relation: p.relation.clone(),
                            object,
                        })
                    }
                };
                nodes.push(node);
                idx(nodes.len() - 1)
            }

            pub fn to_term(t: &Term) -> w::Term {
                let mut nodes = Vec::new();
                push_term(t, &mut nodes);
                w::Term { nodes }
            }

            fn child(i: u32, parent: usize) -> R<usize> {
                let i = i as usize;
                if i < parent {
                    Ok(i)
                } else {
                    Err(format!("term node {parent} names {i}, which does not come before it"))
                }
            }

            fn build_term(nodes: &[w::TermNode], i: usize) -> R<Term> {
                Ok(match &nodes[i] {
                    w::TermNode::Node(s) => Term::Node(s.clone()),
                    w::TermNode::Text(s) => Term::Text(s.clone()),
                    w::TermNode::Number(s) => Term::Number(s.clone()),
                    w::TermNode::Var(s) => Term::Var(s.clone()),
                    w::TermNode::Label(s) => Term::Label(s.clone()),
                    w::TermNode::Tag(s) => Term::Tag(s.clone()),
                    w::TermNode::Words(ids) => {
                        Term::Words(ids.iter().map(|&c| build_term(nodes, child(c, i)?)).collect::<R<_>>()?)
                    }
                    w::TermNode::ClaimRef(p) => Term::ClaimRef(Box::new(ClaimPattern {
                        subject: build_term(nodes, child(p.subject, i)?)?,
                        negated: p.negated,
                        modality: from_modality(p.modality),
                        relation: p.relation.clone(),
                        object: build_term(nodes, child(p.object, i)?)?,
                    })),
                })
            }

            pub fn from_term(t: w::Term) -> R<Term> {
                let root = t.nodes.len().checked_sub(1).ok_or_else(|| "an empty term".to_string())?;
                build_term(&t.nodes, root)
            }

            // ---------------------------------------------------- claims and keys

            fn to_contexts(cs: &[(String, String)]) -> Vec<w::Context> {
                cs.iter().map(|(k, v)| w::Context { key: k.clone(), value: v.clone() }).collect()
            }

            fn from_contexts(cs: Vec<w::Context>) -> Vec<(String, String)> {
                cs.into_iter().map(|c| (c.key, c.value)).collect()
            }

            pub fn to_claim(c: &Claim) -> w::Claim {
                w::Claim {
                    label: c.label.clone(),
                    subject: to_term(&c.subject),
                    negated: c.negated,
                    modality: to_modality(c.modality),
                    relation: c.relation.clone(),
                    object: to_term(&c.object),
                    via_has: c.via_has,
                    contexts: to_contexts(&c.contexts),
                    confidence: c.confidence,
                    tags: c.tags.clone(),
                }
            }

            pub fn from_claim(c: w::Claim) -> R<Claim> {
                Ok(Claim {
                    label: c.label,
                    subject: from_term(c.subject)?,
                    negated: c.negated,
                    modality: from_modality(c.modality),
                    relation: c.relation,
                    object: from_term(c.object)?,
                    via_has: c.via_has,
                    contexts: from_contexts(c.contexts),
                    confidence: c.confidence,
                    tags: c.tags,
                })
            }

            fn to_span(s: Span) -> w::Span {
                w::Span { start: s.start, end: s.end, line: s.line, col: s.col }
            }

            fn from_span(s: w::Span) -> Span {
                Span { start: s.start, end: s.end, line: s.line, col: s.col }
            }

            pub fn to_key(k: &ClaimKey) -> w::ClaimKey {
                w::ClaimKey {
                    subject: k.subject.clone(),
                    relation: k.relation.clone(),
                    modality: to_modality(k.modality),
                    object: match &k.object {
                        KeyObject::Node(n) => w::KeyObject::Node(n.clone()),
                        KeyObject::Attr => w::KeyObject::Attr,
                        KeyObject::Value(v) => w::KeyObject::Value(v.clone()),
                    },
                    contexts: to_contexts(&k.contexts),
                }
            }

            pub fn from_key(k: w::ClaimKey) -> ClaimKey {
                ClaimKey {
                    subject: k.subject,
                    relation: k.relation,
                    modality: from_modality(k.modality),
                    object: match k.object {
                        w::KeyObject::Node(n) => KeyObject::Node(n),
                        w::KeyObject::Attr => KeyObject::Attr,
                        w::KeyObject::Value(v) => KeyObject::Value(v),
                    },
                    contexts: from_contexts(k.contexts),
                }
            }

            // ---------------------------------------------------- rules

            fn to_cmp(op: CmpOp) -> w::CmpOp {
                match op {
                    CmpOp::Gt => w::CmpOp::Gt,
                    CmpOp::Ge => w::CmpOp::Ge,
                    CmpOp::Lt => w::CmpOp::Lt,
                    CmpOp::Le => w::CmpOp::Le,
                    CmpOp::Eq => w::CmpOp::Eq,
                    CmpOp::Ne => w::CmpOp::Ne,
                }
            }

            fn from_cmp(op: w::CmpOp) -> CmpOp {
                match op {
                    w::CmpOp::Gt => CmpOp::Gt,
                    w::CmpOp::Ge => CmpOp::Ge,
                    w::CmpOp::Lt => CmpOp::Lt,
                    w::CmpOp::Le => CmpOp::Le,
                    w::CmpOp::Eq => CmpOp::Eq,
                    w::CmpOp::Ne => CmpOp::Ne,
                }
            }

            fn to_head_mod(m: &HeadMod) -> w::HeadMod {
                match m {
                    HeadMod::Bare => w::HeadMod::Bare,
                    HeadMod::Fixed(m) => w::HeadMod::Fixed(to_modality(*m)),
                    HeadMod::Var(v) => w::HeadMod::Var(v.clone()),
                    HeadMod::Max(vs) => w::HeadMod::Max(vs.clone()),
                }
            }

            fn from_head_mod(m: w::HeadMod) -> HeadMod {
                match m {
                    w::HeadMod::Bare => HeadMod::Bare,
                    w::HeadMod::Fixed(m) => HeadMod::Fixed(from_modality(m)),
                    w::HeadMod::Var(v) => HeadMod::Var(v),
                    w::HeadMod::Max(vs) => HeadMod::Max(vs),
                }
            }

            fn push_rterm(t: &RTerm, terms: &mut Vec<w::RuleTerm>) -> u32 {
                let node = match t {
                    RTerm::Var(s) => w::RuleTerm::Var(s.clone()),
                    RTerm::Node(s) => w::RuleTerm::Node(s.clone()),
                    RTerm::Text(s) => w::RuleTerm::Text(s.clone()),
                    RTerm::Number(s) => w::RuleTerm::Number(s.clone()),
                    RTerm::Apply { name, args } => {
                        let args = args.iter().map(|a| push_rterm(a, terms)).collect();
                        w::RuleTerm::Apply(w::Applied { name: name.clone(), args })
                    }
                    RTerm::Shared { ty, args } => {
                        let args = args.iter().map(|a| push_rterm(a, terms)).collect();
                        w::RuleTerm::Shared(w::Applied { name: ty.clone(), args })
                    }
                    RTerm::ClaimRef(h) => w::RuleTerm::ClaimRef(push_head_claim(h, terms)),
                };
                terms.push(node);
                idx(terms.len() - 1)
            }

            fn push_head_claim(h: &HeadClaim, terms: &mut Vec<w::RuleTerm>) -> w::TermRef {
                let subject = push_rterm(&h.subject, terms);
                let object = push_rterm(&h.object, terms);
                w::TermRef {
                    pattern: w::RulePattern { subject, relation: h.relation.clone(), object, via_has: h.via_has },
                    modality: to_head_mod(&h.modality),
                }
            }

            fn push_cond(c: &Cond, terms: &mut Vec<w::RuleTerm>) -> w::Condition {
                match c {
                    Cond::Premise(p) => {
                        let subject = push_rterm(&p.subject, terms);
                        let object = push_rterm(&p.object, terms);
                        w::Condition::Premise(w::Premise {
                            pattern: w::RulePattern { subject, relation: p.relation.clone(), object, via_has: p.via_has },
                            modality: match &p.modality {
                                PremiseMod::Bare => w::PremiseMod::Bare,
                                PremiseMod::Fixed(m) => w::PremiseMod::Fixed(to_modality(*m)),
                                PremiseMod::Var(v) => w::PremiseMod::Var(v.clone()),
                            },
                        })
                    }
                    Cond::Compare { left, op, right } => {
                        let left = push_rterm(left, terms);
                        let right = push_rterm(right, terms);
                        w::Condition::Compare(w::Comparison { left, op: to_cmp(*op), right })
                    }
                }
            }

            pub fn to_rule(r: &Rule) -> w::Rule {
                let mut terms = Vec::new();
                let body = r.body.iter().map(|c| push_cond(c, &mut terms)).collect();
                let unless = r.unless.iter().map(|c| push_cond(c, &mut terms)).collect();
                let heads = r
                    .heads
                    .iter()
                    .map(|h| match h {
                        Head::Claim(h) => w::Head::Claim(push_head_claim(h, &mut terms)),
                        Head::Call { name, args } => {
                            let args = args.iter().map(|a| push_rterm(a, &mut terms)).collect();
                            w::Head::Call(w::Applied { name: name.clone(), args })
                        }
                    })
                    .collect();
                w::Rule { terms, body, unless, heads }
            }

            fn rterm_at(terms: &[w::RuleTerm], i: u32, below: usize) -> R<RTerm> {
                let i = i as usize;
                if i >= below {
                    return Err(format!("rule term {i} is out of order"));
                }
                Ok(match &terms[i] {
                    w::RuleTerm::Var(s) => RTerm::Var(s.clone()),
                    w::RuleTerm::Node(s) => RTerm::Node(s.clone()),
                    w::RuleTerm::Text(s) => RTerm::Text(s.clone()),
                    w::RuleTerm::Number(s) => RTerm::Number(s.clone()),
                    w::RuleTerm::Apply(a) => RTerm::Apply {
                        name: a.name.clone(),
                        args: a.args.iter().map(|&c| rterm_at(terms, c, i)).collect::<R<_>>()?,
                    },
                    w::RuleTerm::Shared(a) => RTerm::Shared {
                        ty: a.name.clone(),
                        args: a.args.iter().map(|&c| rterm_at(terms, c, i)).collect::<R<_>>()?,
                    },
                    w::RuleTerm::ClaimRef(h) => RTerm::ClaimRef(Box::new(head_claim_at(terms, h, i)?)),
                })
            }

            fn head_claim_at(terms: &[w::RuleTerm], h: &w::TermRef, below: usize) -> R<HeadClaim> {
                Ok(HeadClaim {
                    subject: rterm_at(terms, h.pattern.subject, below)?,
                    modality: from_head_mod(h.modality.clone()),
                    relation: h.pattern.relation.clone(),
                    object: rterm_at(terms, h.pattern.object, below)?,
                    via_has: h.pattern.via_has,
                })
            }

            fn cond_at(terms: &[w::RuleTerm], c: &w::Condition) -> R<Cond> {
                let all = terms.len();
                Ok(match c {
                    w::Condition::Premise(p) => Cond::Premise(Premise {
                        subject: rterm_at(terms, p.pattern.subject, all)?,
                        modality: match &p.modality {
                            w::PremiseMod::Bare => PremiseMod::Bare,
                            w::PremiseMod::Fixed(m) => PremiseMod::Fixed(from_modality(*m)),
                            w::PremiseMod::Var(v) => PremiseMod::Var(v.clone()),
                        },
                        relation: p.pattern.relation.clone(),
                        object: rterm_at(terms, p.pattern.object, all)?,
                        via_has: p.pattern.via_has,
                    }),
                    w::Condition::Compare(c) => Cond::Compare {
                        left: rterm_at(terms, c.left, all)?,
                        op: from_cmp(c.op),
                        right: rterm_at(terms, c.right, all)?,
                    },
                })
            }

            pub fn from_rule(r: w::Rule) -> R<Rule> {
                let all = r.terms.len();
                Ok(Rule {
                    body: r.body.iter().map(|c| cond_at(&r.terms, c)).collect::<R<_>>()?,
                    unless: r.unless.iter().map(|c| cond_at(&r.terms, c)).collect::<R<_>>()?,
                    heads: r
                        .heads
                        .iter()
                        .map(|h| {
                            Ok(match h {
                                w::Head::Claim(h) => Head::Claim(head_claim_at(&r.terms, h, all)?),
                                w::Head::Call(a) => Head::Call {
                                    name: a.name.clone(),
                                    args: a.args.iter().map(|&c| rterm_at(&r.terms, c, all)).collect::<R<_>>()?,
                                },
                            })
                        })
                        .collect::<R<_>>()?,
                })
            }

            // ---------------------------------------------------- failures

            pub fn to_failure(f: $crate::wit::Failure) -> w::Failure {
                match f {
                    $crate::wit::Failure::InvalidInput(m) => w::Failure::InvalidInput(m),
                    $crate::wit::Failure::UnknownLaw(m) => w::Failure::UnknownLaw(m),
                    $crate::wit::Failure::LawError(m) => w::Failure::LawError(m),
                }
            }

            pub fn from_failure(f: w::Failure) -> $crate::wit::Failure {
                match f {
                    w::Failure::InvalidInput(m) => $crate::wit::Failure::InvalidInput(m),
                    w::Failure::UnknownLaw(m) => $crate::wit::Failure::UnknownLaw(m),
                    w::Failure::LawError(m) => $crate::wit::Failure::LawError(m),
                }
            }

            // ---------------------------------------------------- parse

            pub fn to_parse_input(p: &ParseInput) -> w::ParseInput {
                w::ParseInput { part: p.part.clone(), text: p.text.clone() }
            }

            pub fn from_parse_input(p: w::ParseInput) -> ParseInput {
                ParseInput { part: p.part, text: p.text }
            }

            pub fn to_parse_output(p: &ParseOutput) -> w::ParseOutput {
                match p {
                    ParseOutput::Claims(cs) => w::ParseOutput::Claims(
                        cs.iter()
                            .map(|c| w::ParsedClaim { claim: to_claim(&c.claim), block: c.block, span: to_span(c.span) })
                            .collect(),
                    ),
                    ParseOutput::Rule(r) => w::ParseOutput::Rule(to_rule(r)),
                    ParseOutput::Error(f) => {
                        w::ParseOutput::Error(w::ParseFailure { message: f.message.clone(), span: to_span(f.span) })
                    }
                }
            }

            pub fn from_parse_output(p: w::ParseOutput) -> R<ParseOutput> {
                Ok(match p {
                    w::ParseOutput::Claims(cs) => ParseOutput::Claims(
                        cs.into_iter()
                            .map(|c| Ok(ParsedClaim { claim: from_claim(c.claim)?, block: c.block, span: from_span(c.span) }))
                            .collect::<R<_>>()?,
                    ),
                    w::ParseOutput::Rule(r) => ParseOutput::Rule(from_rule(r)?),
                    w::ParseOutput::Error(f) => ParseOutput::Error(ParseFailure { message: f.message, span: from_span(f.span) }),
                })
            }

            // ---------------------------------------------------- key

            pub fn to_key_input(k: &KeyInput) -> w::KeyInput {
                w::KeyInput { claim: to_claim(&k.claim) }
            }

            pub fn from_key_input(k: w::KeyInput) -> R<KeyInput> {
                Ok(KeyInput { claim: from_claim(k.claim)? })
            }

            pub fn to_key_output(k: &KeyOutput) -> w::KeyOutput {
                w::KeyOutput { key: to_key(&k.key), id: k.id.0.clone() }
            }

            pub fn from_key_output(k: w::KeyOutput) -> KeyOutput {
                KeyOutput { key: from_key(k.key), id: ClaimId(k.id) }
            }

            // ---------------------------------------------------- register

            pub fn to_declaration(d: &Declaration) -> w::Declaration {
                w::Declaration {
                    writer: d.writer.clone(),
                    kernel: d.kernel.clone(),
                    kind: match &d.kind {
                        DeclKind::Rule { label, text, rule } => {
                            w::DeclKind::Rule(w::RuleDecl { label: label.clone(), text: text.clone(), rule: to_rule(rule) })
                        }
                        DeclKind::Grant { relation, grantee, modality } => w::DeclKind::Grant(w::GrantDecl {
                            relation: relation.clone(),
                            grantee: grantee.clone(),
                            modality: to_modality(*modality),
                        }),
                        DeclKind::Law(l) => w::DeclKind::Law(w::LawDecl {
                            label: l.label.clone(),
                            hook: l.hook.clone(),
                            hook_in_root: l.hook_in_root,
                            hook_kind: l.hook_kind.clone(),
                            stability: l.stability.clone(),
                            vendor_error: l.vendor_error.clone(),
                            overrides: l
                                .overrides
                                .iter()
                                .map(|o| w::OverrideDecl {
                                    target: o.target.clone(),
                                    scope: o.scope.clone(),
                                    target_stability: o.target_stability.clone(),
                                })
                                .collect(),
                            cells: l
                                .cells
                                .iter()
                                .map(|c| w::CellDecl { relation: c.relation.clone(), declared_by: c.declared_by.clone() })
                                .collect(),
                        }),
                        DeclKind::Node(n) => w::DeclKind::Node(w::NodeDecl {
                            node: n.node.clone(),
                            claims: n.claims.iter().map(to_claim).collect(),
                            inherited: n.inherited.iter().map(to_claim).collect(),
                            shapes: n
                                .shapes
                                .iter()
                                .map(|s| w::Shape {
                                    on: s.on.clone(),
                                    text: s.text.clone(),
                                    modality: to_modality(s.modality),
                                    claim: s.claim.0.clone(),
                                })
                                .collect(),
                        }),
                        DeclKind::Bundle { claims } => {
                            w::DeclKind::Bundle(w::BundleDecl { claims: claims.iter().map(to_claim).collect() })
                        }
                    },
                }
            }

            pub fn from_declaration(d: w::Declaration) -> R<Declaration> {
                Ok(Declaration {
                    writer: d.writer,
                    kernel: d.kernel,
                    kind: match d.kind {
                        w::DeclKind::Rule(r) => DeclKind::Rule { label: r.label, text: r.text, rule: from_rule(r.rule)? },
                        w::DeclKind::Grant(g) => DeclKind::Grant {
                            relation: g.relation,
                            grantee: g.grantee,
                            modality: from_modality(g.modality),
                        },
                        w::DeclKind::Law(l) => DeclKind::Law(LawDecl {
                            label: l.label,
                            hook: l.hook,
                            hook_in_root: l.hook_in_root,
                            hook_kind: l.hook_kind,
                            stability: l.stability,
                            vendor_error: l.vendor_error,
                            overrides: l
                                .overrides
                                .into_iter()
                                .map(|o| OverrideDecl { target: o.target, scope: o.scope, target_stability: o.target_stability })
                                .collect(),
                            cells: l.cells.into_iter().map(|c| CellDecl { relation: c.relation, declared_by: c.declared_by }).collect(),
                        }),
                        w::DeclKind::Node(n) => DeclKind::Node(NodeDecl {
                            node: n.node,
                            claims: n.claims.into_iter().map(from_claim).collect::<R<_>>()?,
                            inherited: n.inherited.into_iter().map(from_claim).collect::<R<_>>()?,
                            shapes: n
                                .shapes
                                .into_iter()
                                .map(|s| Shape { on: s.on, text: s.text, modality: from_modality(s.modality), claim: ClaimId(s.claim) })
                                .collect(),
                        }),
                        w::DeclKind::Bundle(b) => {
                            DeclKind::Bundle { claims: b.claims.into_iter().map(from_claim).collect::<R<_>>()? }
                        }
                    },
                })
            }

            // ---------------------------------------------------- verdicts
            //
            // In the model a split's parts are canonical bytes of the hook's
            // input; across the boundary they are typed inputs.

            pub fn to_register_verdict(v: Verdict) -> R<w::RegisterVerdict> {
                Ok(match v {
                    Verdict::Pass => w::RegisterVerdict::Pass,
                    Verdict::Cap { modality, why } => w::RegisterVerdict::Cap(w::CapArgs { modality: to_modality(modality), why }),
                    Verdict::Demote { tag, why } => w::RegisterVerdict::Demote(w::DemoteArgs { tag, why }),
                    Verdict::Hold { queue, why } => w::RegisterVerdict::Hold(w::HoldArgs { queue, why }),
                    Verdict::Reject { why } => w::RegisterVerdict::Reject(why),
                    Verdict::Split { parts, why } => w::RegisterVerdict::Split(w::RegisterSplit {
                        parts: parts
                            .iter()
                            .map(|p| codec::decode::<Declaration>(p).map(|d| to_declaration(&d)))
                            .collect::<R<_>>()?,
                        why,
                    }),
                })
            }

            pub fn from_register_verdict(v: w::RegisterVerdict) -> R<Verdict> {
                Ok(match v {
                    w::RegisterVerdict::Pass => Verdict::Pass,
                    w::RegisterVerdict::Cap(a) => Verdict::Cap { modality: from_modality(a.modality), why: a.why },
                    w::RegisterVerdict::Demote(a) => Verdict::Demote { tag: a.tag, why: a.why },
                    w::RegisterVerdict::Hold(a) => Verdict::Hold { queue: a.queue, why: a.why },
                    w::RegisterVerdict::Reject(why) => Verdict::Reject { why },
                    w::RegisterVerdict::Split(s) => Verdict::Split {
                        parts: s
                            .parts
                            .into_iter()
                            .map(|d| from_declaration(d).map(|d| codec::encode(&d)))
                            .collect::<R<_>>()?,
                        why: s.why,
                    },
                })
            }

            pub fn to_admit_verdict(v: Verdict) -> R<w::AdmitVerdict> {
                Ok(match v {
                    Verdict::Pass => w::AdmitVerdict::Pass,
                    Verdict::Cap { modality, why } => w::AdmitVerdict::Cap(w::CapArgs { modality: to_modality(modality), why }),
                    Verdict::Demote { tag, why } => w::AdmitVerdict::Demote(w::DemoteArgs { tag, why }),
                    Verdict::Hold { queue, why } => w::AdmitVerdict::Hold(w::HoldArgs { queue, why }),
                    Verdict::Reject { why } => w::AdmitVerdict::Reject(why),
                    Verdict::Split { parts, why } => w::AdmitVerdict::Split(w::AdmitSplit {
                        parts: parts
                            .iter()
                            .map(|p| codec::decode::<AdmitInput>(p).map(|a| to_admit_input(&a)))
                            .collect::<R<_>>()?,
                        why,
                    }),
                })
            }

            pub fn from_admit_verdict(v: w::AdmitVerdict) -> R<Verdict> {
                Ok(match v {
                    w::AdmitVerdict::Pass => Verdict::Pass,
                    w::AdmitVerdict::Cap(a) => Verdict::Cap { modality: from_modality(a.modality), why: a.why },
                    w::AdmitVerdict::Demote(a) => Verdict::Demote { tag: a.tag, why: a.why },
                    w::AdmitVerdict::Hold(a) => Verdict::Hold { queue: a.queue, why: a.why },
                    w::AdmitVerdict::Reject(why) => Verdict::Reject { why },
                    w::AdmitVerdict::Split(s) => Verdict::Split {
                        parts: s
                            .parts
                            .into_iter()
                            .map(|a| from_admit_input(a).map(|a| codec::encode(&a)))
                            .collect::<R<_>>()?,
                        why: s.why,
                    },
                })
            }

            // ---------------------------------------------------- admit and commit

            pub fn to_write_view(v: &WriteView) -> w::WriteView {
                w::WriteView {
                    claim: to_claim(&v.claim),
                    key: to_key(&v.key),
                    id: v.id.0.clone(),
                    source: v.source.clone(),
                    source_types: v.source_types.clone(),
                    deterministic: v.deterministic,
                    lineage: v.lineage,
                    anchor: v.anchor.as_ref().map(to_rev_point),
                    derived: v.derived,
                    because: v.because.iter().map(|c| c.0.clone()).collect(),
                    capped: v.capped,
                    retract: v.retract,
                }
            }

            pub fn to_rev_point(p: &RevPoint) -> w::RevPoint {
                w::RevPoint { node: p.node.clone(), rev: p.rev.clone() }
            }

            pub fn from_rev_point(p: w::RevPoint) -> RevPoint {
                RevPoint { node: p.node, rev: p.rev }
            }

            pub fn from_write_view(v: w::WriteView) -> R<WriteView> {
                Ok(WriteView {
                    claim: from_claim(v.claim)?,
                    key: from_key(v.key),
                    id: ClaimId(v.id),
                    source: v.source,
                    source_types: v.source_types,
                    deterministic: v.deterministic,
                    lineage: v.lineage,
                    anchor: v.anchor.map(from_rev_point),
                    derived: v.derived,
                    because: v.because.into_iter().map(ClaimId).collect(),
                    capped: v.capped,
                    retract: v.retract,
                })
            }

            pub fn to_admit_input(a: &AdmitInput) -> w::AdmitInput {
                w::AdmitInput { write: to_write_view(&a.write) }
            }

            pub fn from_admit_input(a: w::AdmitInput) -> R<AdmitInput> {
                Ok(AdmitInput { write: from_write_view(a.write)? })
            }

            pub fn to_commit_input(c: &CommitInput) -> w::CommitInput {
                w::CommitInput { write: to_write_view(&c.write), rev: c.rev }
            }

            pub fn from_commit_input(c: w::CommitInput) -> R<CommitInput> {
                Ok(CommitInput { write: from_write_view(c.write)?, rev: c.rev })
            }

            pub fn to_existence(e: &Existence) -> w::Existence {
                let ids = |v: &[ClaimId]| v.iter().map(|s| s.0.clone()).collect();
                w::Existence { supports: ids(&e.supports), pinned_by: ids(&e.pinned_by), pins: ids(&e.pins) }
            }

            pub fn from_existence(e: w::Existence) -> Existence {
                let ids = |v: Vec<String>| v.into_iter().map(ClaimId).collect();
                Existence { supports: ids(e.supports), pinned_by: ids(e.pinned_by), pins: ids(e.pins) }
            }

            pub fn to_replay_input(r: &ReplayInput) -> w::ReplayInput {
                w::ReplayInput {
                    node: r.node.clone(),
                    rev: r.rev.clone(),
                    author: r.author.clone(),
                    fingerprint: r.fingerprint.clone(),
                    inputs: r.inputs.as_ref().map(|i| i.iter().map(to_rev_point).collect()),
                }
            }

            pub fn from_replay_input(r: w::ReplayInput) -> ReplayInput {
                ReplayInput {
                    node: r.node,
                    rev: r.rev,
                    author: r.author,
                    fingerprint: r.fingerprint,
                    inputs: r.inputs.map(|i| i.into_iter().map(from_rev_point).collect()),
                }
            }

            pub fn to_replay_check(c: &ReplayCheck) -> w::ReplayCheck {
                w::ReplayCheck { refused: c.refused.clone() }
            }

            pub fn from_replay_check(c: w::ReplayCheck) -> ReplayCheck {
                ReplayCheck { refused: c.refused }
            }

            pub fn to_valid_time(v: &ValidTime) -> w::ValidTime {
                w::ValidTime { from: v.from, at: v.at.as_ref().map(to_rev_point), supersede: v.supersede }
            }

            pub fn from_valid_time(v: w::ValidTime) -> ValidTime {
                ValidTime { from: v.from, at: v.at.map(from_rev_point), supersede: v.supersede }
            }

            // ---------------------------------------------------- fire

            pub fn to_fire_input(f: &FireInput) -> w::FireInput {
                w::FireInput {
                    rule: f.rule.clone(),
                    stated: to_modality(f.stated),
                    premises: f
                        .premises
                        .iter()
                        .map(|p| w::PremiseFact {
                            id: p.id.0.clone(),
                            modality: to_modality(p.modality),
                            confidence: p.confidence,
                            lineage: p.lineage,
                        })
                        .collect(),
                    rule_confidence: f.rule_confidence,
                    rule_deterministic: f.rule_deterministic,
                    unless_open_world: f.unless_open_world,
                }
            }

            pub fn from_fire_input(f: w::FireInput) -> FireInput {
                FireInput {
                    rule: f.rule,
                    stated: from_modality(f.stated),
                    premises: f
                        .premises
                        .into_iter()
                        .map(|p| PremiseFact {
                            id: ClaimId(p.id),
                            modality: from_modality(p.modality),
                            confidence: p.confidence,
                            lineage: p.lineage,
                        })
                        .collect(),
                    rule_confidence: f.rule_confidence,
                    rule_deterministic: f.rule_deterministic,
                    unless_open_world: f.unless_open_world,
                }
            }

            // ---------------------------------------------------- confront

            pub fn to_cell(c: &Cell) -> w::Cell {
                w::Cell {
                    law: c.law.clone(),
                    relation: c.relation.clone(),
                    left: to_class(c.left),
                    right: to_class(c.right),
                    outcomes: c.outcomes.clone(),
                    class: to_class(c.class),
                }
            }

            pub fn from_cell(c: w::Cell) -> Cell {
                Cell {
                    law: c.law,
                    relation: c.relation,
                    left: from_class(c.left),
                    right: from_class(c.right),
                    outcomes: c.outcomes,
                    class: from_class(c.class),
                }
            }

            fn to_side(s: &Side) -> w::Side {
                w::Side {
                    id: s.id.0.clone(),
                    claim: to_claim(&s.claim),
                    absence: s.absence,
                    lineage: s.lineage,
                    anchor: s.anchor.clone(),
                }
            }

            fn from_side(s: w::Side) -> R<Side> {
                Ok(Side {
                    id: ClaimId(s.id),
                    claim: from_claim(s.claim)?,
                    absence: s.absence,
                    lineage: s.lineage,
                    anchor: s.anchor,
                })
            }

            pub fn to_confront_input(c: &ConfrontInput) -> w::ConfrontInput {
                w::ConfrontInput { cell: to_cell(&c.cell), left: to_side(&c.left), right: to_side(&c.right) }
            }

            pub fn from_confront_input(c: w::ConfrontInput) -> R<ConfrontInput> {
                Ok(ConfrontInput { cell: from_cell(c.cell), left: from_side(c.left)?, right: from_side(c.right)? })
            }

            pub fn to_confront_output(c: &ConfrontOutput) -> w::ConfrontOutput {
                w::ConfrontOutput {
                    outcomes: c
                        .outcomes
                        .iter()
                        .map(|o| w::Outcome {
                            subject: to_term(&o.subject),
                            modality: to_modality(o.modality),
                            relation: o.relation.clone(),
                            object: to_term(&o.object),
                            why: o.why.clone(),
                        })
                        .collect(),
                }
            }

            pub fn from_confront_output(c: w::ConfrontOutput) -> R<ConfrontOutput> {
                Ok(ConfrontOutput {
                    outcomes: c
                        .outcomes
                        .into_iter()
                        .map(|o| {
                            Ok(Outcome {
                                subject: from_term(o.subject)?,
                                modality: from_modality(o.modality),
                                relation: o.relation,
                                object: from_term(o.object)?,
                                why: o.why,
                            })
                        })
                        .collect::<R<_>>()?,
                })
            }

            // ---------------------------------------------------- resolve

            pub fn to_resolve_input(r: &ResolveInput) -> w::ResolveInput {
                w::ResolveInput {
                    id: r.id.0.clone(),
                    key: to_key(&r.key),
                    series: r
                        .series
                        .iter()
                        .map(|a| w::AssertionView {
                            source: a.source.clone(),
                            confidence: a.confidence,
                            negated: a.negated,
                            tags: a.tags.clone(),
                            rev: a.rev,
                            lineage: a.lineage,
                            at: a.at.as_ref().map(to_rev_point),
                        })
                        .collect(),
                    show_suggested: r.show_suggested,
                    view: w::ViewFilter {
                        as_of: r.view.as_of,
                        heads: r.view.heads.as_ref().map(|h| h.iter().map(to_rev_point).collect()),
                    },
                }
            }

            pub fn from_resolve_input(r: w::ResolveInput) -> ResolveInput {
                ResolveInput {
                    id: ClaimId(r.id),
                    key: from_key(r.key),
                    series: r
                        .series
                        .into_iter()
                        .map(|a| AssertionView {
                            source: a.source,
                            confidence: a.confidence,
                            negated: a.negated,
                            tags: a.tags,
                            rev: a.rev,
                            lineage: a.lineage,
                            at: a.at.map(from_rev_point),
                        })
                        .collect(),
                    show_suggested: r.show_suggested,
                    view: ViewFilter {
                        as_of: r.view.as_of,
                        heads: r.view.heads.map(|h| h.into_iter().map(from_rev_point).collect()),
                    },
                }
            }

            pub fn to_belief(b: &Belief) -> w::Belief {
                w::Belief {
                    live: b.live,
                    confidence: b.confidence,
                    negated: b.negated,
                    sources: b.sources.clone(),
                }
            }

            pub fn from_belief(b: w::Belief) -> Belief {
                Belief { live: b.live, confidence: b.confidence, negated: b.negated, sources: b.sources }
            }

            pub fn to_projection(p: &Projection) -> w::Projection {
                w::Projection { visible: p.visible, tags: p.tags.clone() }
            }

            pub fn from_projection(p: w::Projection) -> Projection {
                Projection { visible: p.visible, tags: p.tags }
            }

            // ---------------------------------------------------- query results

            pub fn to_relation_info(i: &RelationInfo) -> w::RelationInfo {
                w::RelationInfo {
                    name: i.name.clone(),
                    canonical: i.canonical.clone(),
                    declared: i.declared,
                    attribute: i.attribute,
                    functional: i.functional,
                    domain: i.domain.clone(),
                    range: i.range.clone(),
                    admits: i.admits.iter().map(|m| to_modality(*m)).collect(),
                    key_contexts: i.key_contexts.clone(),
                    closed_world: i.closed_world,
                    verdict: i.verdict,
                    deprecated: i.deprecated,
                    transitive: i.transitive,
                    acyclic: i.acyclic,
                    inherits_down: i.inherits_down,
                    along: i.along.clone(),
                    inverse: i.inverse.clone(),
                }
            }

            pub fn from_relation_info(i: w::RelationInfo) -> RelationInfo {
                RelationInfo {
                    name: i.name,
                    canonical: i.canonical,
                    declared: i.declared,
                    attribute: i.attribute,
                    functional: i.functional,
                    domain: i.domain,
                    range: i.range,
                    admits: i.admits.into_iter().map(from_modality).collect(),
                    key_contexts: i.key_contexts,
                    closed_world: i.closed_world,
                    verdict: i.verdict,
                    deprecated: i.deprecated,
                    transitive: i.transitive,
                    acyclic: i.acyclic,
                    inherits_down: i.inherits_down,
                    along: i.along,
                    inverse: i.inverse,
                }
            }

            pub fn to_owner_info(o: &OwnerInfo) -> w::OwnerInfo {
                w::OwnerInfo {
                    principal: o.principal.clone(),
                    scope: o.scope.clone(),
                    claim: o.claim.as_ref().map(|c| c.0.clone()),
                }
            }

            pub fn from_owner_info(o: w::OwnerInfo) -> OwnerInfo {
                OwnerInfo { principal: o.principal, scope: o.scope, claim: o.claim.map(ClaimId) }
            }

            pub fn to_lineage_info(l: &LineageInfo) -> w::LineageInfo {
                w::LineageInfo { merged_into: l.merged_into.clone(), broken: l.broken.clone() }
            }

            pub fn from_lineage_info(l: w::LineageInfo) -> LineageInfo {
                LineageInfo { merged_into: l.merged_into, broken: l.broken }
            }

            pub fn to_source_info(s: &SourceInfo) -> w::SourceInfo {
                w::SourceInfo {
                    deterministic: s.deterministic,
                    anchor: s.anchor.clone(),
                    acts_for: s.acts_for.clone(),
                    implementation: s.implementation.clone(),
                    principal: s.principal.clone(),
                }
            }

            pub fn from_source_info(s: w::SourceInfo) -> SourceInfo {
                SourceInfo {
                    deterministic: s.deterministic,
                    anchor: s.anchor,
                    acts_for: s.acts_for,
                    implementation: s.implementation,
                    principal: s.principal,
                }
            }

            pub fn to_write_context(c: &WriteContext) -> w::WriteContext {
                w::WriteContext {
                    rules: c.rules.clone(),
                    instructions: c.instructions.clone(),
                    model: c.model.clone(),
                    tool: c.tool.clone(),
                    as_of: c.as_of,
                }
            }

            pub fn from_write_context(c: w::WriteContext) -> WriteContext {
                WriteContext { rules: c.rules, instructions: c.instructions, model: c.model, tool: c.tool, as_of: c.as_of }
            }

            pub fn to_source_assertion(a: &SourceAssertion) -> w::SourceAssertion {
                w::SourceAssertion {
                    source: a.source.clone(),
                    principal: a.principal.clone(),
                    negated: a.negated,
                    confidence: a.confidence,
                    context: a.context.as_ref().map(to_write_context),
                }
            }

            pub fn from_source_assertion(a: w::SourceAssertion) -> SourceAssertion {
                SourceAssertion {
                    source: a.source,
                    principal: a.principal,
                    negated: a.negated,
                    confidence: a.confidence,
                    context: a.context.map(from_write_context),
                }
            }

            pub fn to_grant_info(g: &GrantInfo) -> w::GrantInfo {
                w::GrantInfo { grantee: g.grantee.clone(), modality: to_modality(g.modality), implicit: g.implicit }
            }

            pub fn from_grant_info(g: w::GrantInfo) -> GrantInfo {
                GrantInfo { grantee: g.grantee, modality: from_modality(g.modality), implicit: g.implicit }
            }

            pub fn to_rule_graph(g: &RuleGraph) -> w::RuleGraph {
                w::RuleGraph {
                    label: g.label.clone(),
                    reads: g.reads.clone(),
                    negated: g.negated.clone(),
                    writes: g.writes.clone(),
                }
            }

            pub fn from_rule_graph(g: w::RuleGraph) -> RuleGraph {
                RuleGraph { label: g.label, reads: g.reads, negated: g.negated, writes: g.writes }
            }

            // ---------------------------------------------------- freshness

            pub fn to_refresh_view(r: &RefreshView) -> w::RefreshView {
                w::RefreshView { source: r.source.clone(), basis: r.basis.clone(), rev: r.rev.clone(), seq: r.seq }
            }

            pub fn from_refresh_view(r: w::RefreshView) -> RefreshView {
                RefreshView { source: r.source, basis: r.basis, rev: r.rev, seq: r.seq }
            }

            pub fn to_freshness_input(f: &FreshnessInput) -> w::FreshnessInput {
                w::FreshnessInput {
                    node: f.node.clone(),
                    recipe: f.recipe.clone(),
                    mode: f.mode.clone(),
                    basis: f.basis.clone(),
                    inputs: f.inputs.iter().map(to_rev_point).collect(),
                    waiting: f.waiting.clone(),
                    refreshes: f.refreshes.iter().map(to_refresh_view).collect(),
                    input_cap: f.input_cap,
                    input_tokens: f.input_tokens,
                    pinned: f.pinned,
                    reconstructed: f.reconstructed,
                    blocked: f.blocked.clone(),
                }
            }

            pub fn from_freshness_input(f: w::FreshnessInput) -> FreshnessInput {
                FreshnessInput {
                    node: f.node,
                    recipe: f.recipe,
                    mode: f.mode,
                    basis: f.basis,
                    inputs: f.inputs.into_iter().map(from_rev_point).collect(),
                    waiting: f.waiting,
                    refreshes: f.refreshes.into_iter().map(from_refresh_view).collect(),
                    input_cap: f.input_cap,
                    input_tokens: f.input_tokens,
                    pinned: f.pinned,
                    reconstructed: f.reconstructed,
                    blocked: f.blocked,
                }
            }

            pub fn to_freshness_output(f: &FreshnessOutput) -> w::FreshnessOutput {
                w::FreshnessOutput {
                    state: f.state.clone(),
                    offered: f.offered,
                    verification_due: f.verification_due,
                    why: f.why.clone(),
                }
            }

            pub fn from_freshness_output(f: w::FreshnessOutput) -> FreshnessOutput {
                FreshnessOutput { state: f.state, offered: f.offered, verification_due: f.verification_due, why: f.why }
            }

            pub fn to_freshness_info(f: &FreshnessInfo) -> w::FreshnessInfo {
                w::FreshnessInfo {
                    node: f.node.clone(),
                    recipe: f.recipe.clone(),
                    mode: f.mode.clone(),
                    output: f.output.clone(),
                    state: f.state.clone(),
                    basis: f.basis.clone(),
                    inputs: f.inputs.iter().map(to_rev_point).collect(),
                    offered: f.offered,
                    verification_due: f.verification_due,
                    refreshed: f.refreshed.as_ref().map(to_refresh_view),
                    why: f.why.clone(),
                }
            }

            pub fn from_freshness_info(f: w::FreshnessInfo) -> FreshnessInfo {
                FreshnessInfo {
                    node: f.node,
                    recipe: f.recipe,
                    mode: f.mode,
                    output: f.output,
                    state: f.state,
                    basis: f.basis,
                    inputs: f.inputs.into_iter().map(from_rev_point).collect(),
                    offered: f.offered,
                    verification_due: f.verification_due,
                    refreshed: f.refreshed.map(from_refresh_view),
                    why: f.why,
                }
            }

            pub fn to_revision_check(c: &RevisionCheck) -> w::RevisionCheck {
                w::RevisionCheck {
                    content: c.content.clone(),
                    to_inputs: c.to_inputs.clone(),
                    between_inputs: c.between_inputs,
                    to_previous: c.to_previous,
                }
            }

            pub fn from_revision_check(c: w::RevisionCheck) -> RevisionCheck {
                RevisionCheck { content: c.content, to_inputs: c.to_inputs, between_inputs: c.between_inputs, to_previous: c.to_previous }
            }
        }
    };
}

/// Why a law could not produce an output, as the law reports it. The host
/// treats any failure as a rejection of the one write being evaluated (N12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    InvalidInput(alloc::string::String),
    UnknownLaw(alloc::string::String),
    LawError(alloc::string::String),
}

impl core::fmt::Display for Failure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Failure::InvalidInput(m) => write!(f, "invalid input: {m}"),
            Failure::UnknownLaw(m) => write!(f, "unknown law `{m}`"),
            Failure::LawError(m) => write!(f, "{m}"),
        }
    }
}
