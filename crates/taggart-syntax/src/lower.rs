//! Lowers pest pairs into the surface AST and the model.

use pest::iterators::Pair;
use pest::Parser;
use taggart_model::rule::CmpOp;
use taggart_model::term::scope_node;
use taggart_model::{
    ClaimPattern, Cond, Confidence, Head, HeadClaim, HeadMod, Modality, Premise, PremiseMod, RTerm, Rule, Span,
    Term,
};

use crate::ast::{Block, Document, Header, PredBody, Predicate};
use crate::claim_grammar::{ClaimParser, Rule as C};
use crate::error::SyntaxError;
use crate::rule_grammar::{Rule as R, RuleParser};

thread_local! {
    /// Line starts of each input being lowered, by its address and length:
    /// pest's `line_col` rescans from the start, which is quadratic in a
    /// document and runs laws out of fuel.
    static LINES: std::cell::RefCell<Vec<(usize, usize, Vec<usize>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Indexes `src`'s lines while it is being lowered.
struct Lines;

impl Lines {
    fn index(src: &str) -> Lines {
        let starts = std::iter::once(0).chain(src.match_indices('\n').map(|(i, _)| i + 1)).collect();
        LINES.with(|l| l.borrow_mut().push((src.as_ptr() as usize, src.len(), starts)));
        Lines
    }
}

impl Drop for Lines {
    fn drop(&mut self) {
        LINES.with(|l| l.borrow_mut().pop());
    }
}

fn span_of<T: pest::RuleType>(pair: &Pair<'_, T>) -> Span {
    let s = pair.as_span();
    let input = s.get_input();
    let pos = s.start();
    let key = (input.as_ptr() as usize, input.len());
    let indexed = LINES.with(|l| {
        let l = l.borrow();
        let (_, _, starts) = l.iter().rev().find(|(p, n, _)| (*p, *n) == key)?;
        let line = starts.partition_point(|&start| start <= pos);
        Some((line, starts[line - 1]))
    });
    let (line, col) = match indexed {
        Some((line, start)) => (line, input[start..pos].chars().count() + 1),
        None => s.start_pos().line_col(),
    };
    Span { start: pos as u32, end: s.end() as u32, line: line as u32, col: col as u32 }
}

fn modality(text: &str, span: Span) -> Result<Modality, SyntaxError> {
    Modality::from_keyword(text).ok_or_else(|| SyntaxError::at(format!("unknown modality {text}"), span))
}

// ---------------------------------------------------------------- claims

pub(crate) fn document(src: &str) -> Result<Document, SyntaxError> {
    let mut pairs = ClaimParser::parse(C::file, src).map_err(SyntaxError::from_pest)?;
    let _lines = Lines::index(src);
    let file = pairs.next().expect("file rule always yields a pair");
    let mut blocks = Vec::new();
    for pair in file.into_inner() {
        if pair.as_rule() == C::block {
            blocks.push(block(pair)?);
        }
    }
    Ok(Document { blocks })
}

fn block(pair: Pair<'_, C>) -> Result<Block, SyntaxError> {
    let span = span_of(&pair);
    let mut inner = pair.into_inner();
    let header = header(inner.next().expect("block starts with a header"))?;
    let mut entries = Vec::new();
    for p in inner {
        if p.as_rule() == C::entry {
            let pred = p.into_inner().next().expect("entry holds a predicate");
            entries.push(predicate(pred)?);
        }
    }
    Ok(Block { header, entries, span })
}

fn header(pair: Pair<'_, C>) -> Result<Header, SyntaxError> {
    let mut label = None;
    let mut subject = None;
    let mut pred = None;
    for p in pair.into_inner() {
        match p.as_rule() {
            C::label_decl => {
                let l = p.into_inner().next().expect("label_decl holds a label");
                label = Some(l.as_str()[1..].to_string());
            }
            C::predicate => pred = Some(predicate(p)?),
            _ => subject = Some(claim_term(p)?),
        }
    }
    Ok(Header {
        label,
        subject: subject.expect("header has a subject"),
        predicate: pred.expect("header has a predicate"),
    })
}

fn predicate(pair: Pair<'_, C>) -> Result<Predicate, SyntaxError> {
    let span = span_of(&pair);
    let mut out = Predicate {
        negated: false,
        modality: None,
        body: PredBody::Verb { verb: String::new(), objects: Vec::new() },
        contexts: Vec::new(),
        confidence: None,
        tags: Vec::new(),
        span,
    };
    for p in pair.into_inner() {
        match p.as_rule() {
            C::negation => out.negated = true,
            C::modality => out.modality = Some(modality(p.as_str(), span_of(&p))?),
            C::has_pred => {
                let mut inner = p.into_inner();
                let _kw = inner.next();
                let attr = inner.next().expect("has_pred names an attribute").as_str().to_string();
                let values = inner.next().expect("has_pred has values");
                let values = values.into_inner().map(value).collect::<Result<Vec<_>, _>>()?;
                out.body = PredBody::Has { attr, values };
            }
            C::verb_pred => {
                let mut inner = p.into_inner();
                let verb = inner.next().expect("verb_pred has a verb").as_str().to_string();
                let objects = inner.next().expect("verb_pred has objects");
                let objects = objects.into_inner().map(claim_term).collect::<Result<Vec<_>, _>>()?;
                out.body = PredBody::Verb { verb, objects };
            }
            C::context => {
                let text = &p.as_str()[1..];
                let (k, v) = text.split_once(':').expect("context has a colon");
                out.contexts.push((k.to_string(), v.to_string()));
            }
            C::confidence => out.confidence = Some(confidence(p.as_str(), span_of(&p))?),
            C::tag => out.tags.push(p.as_str()[1..].to_string()),
            other => unreachable!("unexpected {other:?} in predicate"),
        }
    }
    out.contexts.sort();
    out.tags.sort();
    Ok(out)
}

fn value(pair: Pair<'_, C>) -> Result<Term, SyntaxError> {
    let mut atoms = pair.into_inner().map(claim_term).collect::<Result<Vec<_>, _>>()?;
    Ok(if atoms.len() == 1 { atoms.pop().expect("one atom") } else { Term::Words(atoms) })
}

fn claim_term(pair: Pair<'_, C>) -> Result<Term, SyntaxError> {
    let text = pair.as_str();
    Ok(match pair.as_rule() {
        C::name => Term::Node(scope_node(text).map_err(|e| SyntaxError::at(e, span_of(&pair)))?),
        C::op => Term::Node(text.to_string()),
        C::label => Term::Label(text[1..].to_string()),
        C::tag => Term::Tag(text[1..].to_string()),
        C::var => Term::Var(text[1..].to_string()),
        C::backtick | C::string => Term::Text(text[1..text.len() - 1].to_string()),
        C::number => Term::Number(text.to_string()),
        C::claim_ref => {
            let span = span_of(&pair);
            let mut subject = None;
            let mut negated = false;
            let mut modal = Modality::Observed;
            let mut relation = None;
            let mut object = None;
            for p in pair.into_inner() {
                match p.as_rule() {
                    C::negation => negated = true,
                    C::modality => modal = modality(p.as_str(), span)?,
                    C::verb => relation = Some(p.as_str().to_string()),
                    _ if subject.is_none() => subject = Some(claim_term(p)?),
                    _ => object = Some(claim_term(p)?),
                }
            }
            Term::ClaimRef(Box::new(ClaimPattern {
                subject: subject.expect("claim_ref has a subject"),
                negated,
                modality: modal,
                relation: relation.expect("claim_ref has a verb"),
                object: object.expect("claim_ref has an object"),
            }))
        }
        other => unreachable!("unexpected {other:?} as a term"),
    })
}

/// `@ 82.5%` -> 825 permille.
fn confidence(text: &str, span: Span) -> Result<Confidence, SyntaxError> {
    let digits = text.trim_start_matches('@').trim().trim_end_matches('%');
    let (whole, frac) = digits.split_once('.').unwrap_or((digits, "0"));
    let whole: u32 = whole.parse().map_err(|_| SyntaxError::at("invalid confidence", span))?;
    let tenth: u32 = frac.chars().next().and_then(|c| c.to_digit(10)).unwrap_or(0);
    let permille = whole * 10 + tenth;
    if permille > 1000 {
        return Err(SyntaxError::at("confidence above 100%", span));
    }
    Ok(permille as Confidence)
}

// ---------------------------------------------------------------- rules

pub(crate) fn rule(src: &str) -> Result<Rule, SyntaxError> {
    rule_from(src, R::rule_text)
}

pub(crate) fn pattern(src: &str) -> Result<Rule, SyntaxError> {
    rule_from(src, R::pattern_text)
}

fn rule_from(src: &str, entry: R) -> Result<Rule, SyntaxError> {
    let mut pairs = RuleParser::parse(entry, src).map_err(SyntaxError::from_pest)?;
    let _lines = Lines::index(src);
    let top = pairs.next().expect("the entry rule always yields a pair");
    let mut out = Rule { body: Vec::new(), unless: Vec::new(), heads: Vec::new() };
    for p in top.into_inner() {
        match p.as_rule() {
            R::body => out.body = p.into_inner().map(cond).collect::<Result<_, _>>()?,
            R::unless => {
                out.unless = p.into_inner().filter(|c| c.as_rule() != R::unless_kw).map(cond).collect::<Result<_, _>>()?
            }
            R::heads => out.heads = p.into_inner().map(head).collect::<Result<_, _>>()?,
            R::EOI => {}
            other => unreachable!("unexpected {other:?} in rule"),
        }
    }
    Ok(out)
}

fn cond(pair: Pair<'_, R>) -> Result<Cond, SyntaxError> {
    let span = span_of(&pair);
    match pair.as_rule() {
        R::comparison => {
            let mut inner = pair.into_inner();
            let left = rterm(inner.next().expect("left operand"))?;
            let op_text = inner.next().expect("operator").as_str();
            let op = CmpOp::from_token(op_text).ok_or_else(|| SyntaxError::at("unknown comparison", span))?;
            let right = rterm(inner.next().expect("right operand"))?;
            Ok(Cond::Compare { left, op, right })
        }
        R::premise => {
            let mut subject = None;
            let mut modal = PremiseMod::Bare;
            let mut form = None;
            for p in pair.into_inner() {
                match p.as_rule() {
                    R::modality => modal = PremiseMod::Fixed(modality(p.as_str(), span_of(&p))?),
                    R::var if subject.is_some() => modal = PremiseMod::Var(p.as_str()[1..].to_string()),
                    R::has_form | R::verb_form => form = Some(claim_form(p)?),
                    _ => subject = Some(rterm(p)?),
                }
            }
            let (relation, object, via_has) = form.expect("premise has a verb");
            Ok(Cond::Premise(Premise {
                subject: subject.expect("premise has a subject"),
                modality: modal,
                relation,
                object,
                via_has,
            }))
        }
        other => unreachable!("unexpected {other:?} as a condition"),
    }
}

type HeadParts = (RTerm, HeadMod, Option<(String, RTerm, bool)>);

/// A head or claim reference: a term, an optional modality, an optional verb form.
fn head_parts(pair: Pair<'_, R>) -> Result<HeadParts, SyntaxError> {
    let mut subject = None;
    let mut modal = HeadMod::Bare;
    let mut form = None;
    for p in pair.into_inner() {
        match p.as_rule() {
            R::max_mod => modal = HeadMod::Max(p.into_inner().map(|v| v.as_str()[1..].to_string()).collect()),
            R::modality => modal = HeadMod::Fixed(modality(p.as_str(), span_of(&p))?),
            R::var if subject.is_some() => modal = HeadMod::Var(p.as_str()[1..].to_string()),
            R::has_form | R::verb_form => form = Some(claim_form(p)?),
            _ => subject = Some(rterm(p)?),
        }
    }
    Ok((subject.expect("head has a term"), modal, form))
}

fn head(pair: Pair<'_, R>) -> Result<Head, SyntaxError> {
    let span = span_of(&pair);
    let (subject, modal, form) = head_parts(pair)?;
    match form {
        Some((relation, object, via_has)) => {
            Ok(Head::Claim(HeadClaim { subject, modality: modal, relation, object, via_has }))
        }
        None => match subject {
            RTerm::Apply { name, args } => Ok(Head::Call { name, args }),
            _ => Err(SyntaxError::at("a head needs a verb, or must be a call such as name(args)", span)),
        },
    }
}

fn claim_form(pair: Pair<'_, R>) -> Result<(String, RTerm, bool), SyntaxError> {
    let via_has = pair.as_rule() == R::has_form;
    let mut relation = None;
    let mut object = None;
    for p in pair.into_inner() {
        match p.as_rule() {
            R::has_kw => {}
            R::verb => relation = Some(p.as_str().to_string()),
            R::name if via_has && relation.is_none() => relation = Some(p.as_str().to_string()),
            _ => object = Some(rterm(p)?),
        }
    }
    Ok((relation.expect("form has a relation"), object.expect("form has an object"), via_has))
}

fn rterm(pair: Pair<'_, R>) -> Result<RTerm, SyntaxError> {
    let text = pair.as_str();
    Ok(match pair.as_rule() {
        R::var => RTerm::Var(text[1..].to_string()),
        R::name => RTerm::Node(scope_node(text).map_err(|e| SyntaxError::at(e, span_of(&pair)))?),
        R::backtick | R::string => RTerm::Text(text[1..text.len() - 1].to_string()),
        R::number => RTerm::Number(text.to_string()),
        R::applied | R::shared => {
            let is_shared = pair.as_rule() == R::shared;
            let mut inner = pair.into_inner();
            let name = inner.next().expect("applied has a name").as_str().to_string();
            let args = inner.next().expect("applied has args").into_inner().map(rterm).collect::<Result<_, _>>()?;
            if is_shared {
                RTerm::Shared { ty: name, args }
            } else {
                RTerm::Apply { name, args }
            }
        }
        R::claim_ref => {
            let (subject, modality, form) = head_parts(pair)?;
            let (relation, object, via_has) = form.expect("a claim reference has a verb");
            RTerm::ClaimRef(Box::new(HeadClaim { subject, modality, relation, object, via_has }))
        }
        other => unreachable!("unexpected {other:?} as a rule term"),
    })
}
