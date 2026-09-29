//! The surface AST: blocks as written, before sugar is expanded.

use taggart_model::io::ParsedClaim;
use taggart_model::{Claim, Confidence, Modality, Span, Term};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    pub blocks: Vec<Block>,
}

/// A header line and the indented lines under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub header: Header,
    pub entries: Vec<Predicate>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub label: Option<String>,
    pub subject: Term,
    pub predicate: Predicate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Predicate {
    pub negated: bool,
    /// `None` on an indented line means "inherit the header's".
    pub modality: Option<Modality>,
    pub body: PredBody,
    pub contexts: Vec<(String, String)>,
    pub confidence: Option<Confidence>,
    pub tags: Vec<String>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PredBody {
    /// `HAS attr: v1, v2`
    Has { attr: String, values: Vec<Term> },
    /// `VERB o1, o2`
    Verb { verb: String, objects: Vec<Term> },
}

impl Document {
    /// Expands sugar: each object in a comma list is its own claim, and each
    /// indented line inherits the header's subject and modality (D2).
    pub fn claims(&self) -> Vec<ParsedClaim> {
        let mut out = Vec::new();
        for (index, block) in self.blocks.iter().enumerate() {
            let header = &block.header;
            let inherited = header.predicate.modality.unwrap_or(Modality::Observed);
            let mut label = header.label.clone();
            expand(&mut out, index as u32, &header.subject, inherited, &header.predicate, &mut label);
            for entry in &block.entries {
                let modality = entry.modality.unwrap_or(inherited);
                expand(&mut out, index as u32, &header.subject, modality, entry, &mut None);
            }
        }
        out
    }
}

fn expand(
    out: &mut Vec<ParsedClaim>,
    block: u32,
    subject: &Term,
    modality: Modality,
    predicate: &Predicate,
    label: &mut Option<String>,
) {
    let (relation, objects, via_has) = match &predicate.body {
        PredBody::Has { attr, values } => (attr, values, true),
        PredBody::Verb { verb, objects } => (verb, objects, false),
    };
    for object in objects {
        let mut contexts = predicate.contexts.clone();
        contexts.sort();
        let claim = Claim {
            label: label.take(),
            subject: subject.clone(),
            negated: predicate.negated,
            modality,
            relation: relation.clone(),
            object: object.clone(),
            via_has,
            contexts,
            confidence: predicate.confidence,
            tags: predicate.tags.clone(),
        };
        out.push(ParsedClaim { claim, block, span: predicate.span });
    }
}
