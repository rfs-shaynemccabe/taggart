//! Canonical text. Parsing what these functions print yields the same claims.

use taggart_model::rule::CmpOp;
use taggart_model::{Claim, Cond, Confidence, Head, HeadClaim, HeadMod, Modality, PremiseMod, RTerm, Rule};

use crate::ast::{Document, PredBody, Predicate};

/// One claim on one line.
pub fn claim(c: &Claim) -> String {
    let mut out = String::new();
    if let Some(label) = &c.label {
        out.push_str(&format!("${label}: "));
    }
    out.push_str(&c.subject.canonical());
    out.push(' ');
    out.push_str(&predicate_text(c.negated, Some(c.modality), c.via_has, &c.relation, &[c.object.canonical()]));
    annotations(&mut out, &c.contexts, c.confidence, &c.tags);
    out
}

/// Claims one per line.
pub fn claims(cs: &[Claim]) -> String {
    let mut out = String::new();
    for c in cs {
        out.push_str(&claim(c));
        out.push('\n');
    }
    out
}

/// Blocks in canonical layout: the header, then entries indented two spaces.
pub fn document(doc: &Document) -> String {
    let mut out = String::new();
    for (i, block) in doc.blocks.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let h = &block.header;
        if let Some(label) = &h.label {
            out.push_str(&format!("${label}: "));
        }
        out.push_str(&h.subject.canonical());
        out.push(' ');
        out.push_str(&predicate(&h.predicate));
        out.push('\n');
        for entry in &block.entries {
            out.push_str("  ");
            out.push_str(&predicate(entry));
            out.push('\n');
        }
    }
    out
}

fn predicate(p: &Predicate) -> String {
    let (via_has, relation, objects) = match &p.body {
        PredBody::Has { attr, values } => (true, attr, values),
        PredBody::Verb { verb, objects } => (false, verb, objects),
    };
    let objects: Vec<String> = objects.iter().map(|o| o.canonical()).collect();
    let mut out = predicate_text(p.negated, p.modality, via_has, relation, &objects);
    annotations(&mut out, &p.contexts, p.confidence, &p.tags);
    out
}

fn predicate_text(negated: bool, modality: Option<Modality>, via_has: bool, relation: &str, objects: &[String]) -> String {
    let mut out = String::new();
    if negated {
        out.push_str("NOT ");
    }
    if let Some(k) = modality.and_then(Modality::keyword) {
        out.push_str(k);
        out.push(' ');
    }
    if via_has {
        out.push_str(&format!("HAS {relation}: {}", objects.join(", ")));
    } else {
        out.push_str(&format!("{relation} {}", objects.join(", ")));
    }
    out
}

fn annotations(out: &mut String, contexts: &[(String, String)], confidence: Option<Confidence>, tags: &[String]) {
    for (k, v) in contexts {
        out.push_str(&format!(" @{k}:{v}"));
    }
    if let Some(c) = confidence {
        out.push_str(&format!(" @ {}", percent(c)));
    }
    for t in tags {
        out.push_str(&format!(" #{t}"));
    }
}

/// 825 permille -> `82.5%`.
pub fn percent(c: Confidence) -> String {
    if c % 10 == 0 {
        format!("{}%", c / 10)
    } else {
        format!("{}.{}%", c / 10, c % 10)
    }
}

// ---------------------------------------------------------------- rules

pub fn rule(r: &Rule) -> String {
    let body: Vec<String> = r.body.iter().map(cond).collect();
    let mut out = body.join(", ");
    if !r.unless.is_empty() {
        let unless: Vec<String> = r.unless.iter().map(cond).collect();
        out.push_str(&format!(" UNLESS {}", unless.join(", ")));
    }
    let heads: Vec<String> = r.heads.iter().map(head).collect();
    out.push_str(&format!(" => {}", heads.join(", ")));
    out
}

fn cond(c: &Cond) -> String {
    match c {
        Cond::Compare { left, op, right } => format!("{} {} {}", rterm(left), CmpOp::token(*op), rterm(right)),
        Cond::Premise(p) => {
            let modality = match &p.modality {
                PremiseMod::Bare => String::new(),
                PremiseMod::Fixed(m) => format!("{} ", m.keyword().unwrap_or("")),
                PremiseMod::Var(v) => format!("?{v} "),
            };
            form(&rterm(&p.subject), &modality, p.via_has, &p.relation, &rterm(&p.object))
        }
    }
}

fn head(h: &Head) -> String {
    match h {
        Head::Call { name, args } => format!("{name}({})", terms(args)),
        Head::Claim(c) => head_claim(c),
    }
}

fn head_claim(c: &HeadClaim) -> String {
    let modality = match &c.modality {
        HeadMod::Bare => String::new(),
        HeadMod::Fixed(m) => format!("{} ", m.keyword().unwrap_or("")),
        HeadMod::Var(v) => format!("?{v} "),
        HeadMod::Max(vs) => {
            let vs: Vec<String> = vs.iter().map(|v| format!("?{v}")).collect();
            format!("max({}) ", vs.join(", "))
        }
    };
    form(&rterm(&c.subject), &modality, c.via_has, &c.relation, &rterm(&c.object))
}

fn form(subject: &str, modality: &str, via_has: bool, relation: &str, object: &str) -> String {
    if via_has {
        format!("{subject} {modality}HAS {relation}: {object}")
    } else {
        format!("{subject} {modality}{relation} {object}")
    }
}

fn terms(ts: &[RTerm]) -> String {
    let parts: Vec<String> = ts.iter().map(rterm).collect();
    parts.join(", ")
}

pub fn rterm(t: &RTerm) -> String {
    match t {
        RTerm::Var(v) => format!("?{v}"),
        RTerm::Node(n) | RTerm::Number(n) => n.clone(),
        RTerm::Text(s) => format!("`{s}`"),
        RTerm::Apply { name, args } => format!("{name}({})", terms(args)),
        RTerm::Shared { ty, args } => format!("{ty}[{}]", terms(args)),
        RTerm::ClaimRef(c) => format!("$({})", head_claim(c)),
    }
}
