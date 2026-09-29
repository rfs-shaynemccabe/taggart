//! The contract grammars of kernel/generative: recipe signatures, `reads`
//! projections, level ranges, input caps, and `verify` and `cutoff` values.
//! `grammar/signature` and `law/recipe-contract` judge recipes with them, and
//! the engine builds refresh contracts with them.

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// `A -> B` or `A, B -> C`: at most two inputs, none set-valued.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub inputs: Vec<String>,
    pub output: String,
}

impl Signature {
    /// `Acc, Member -> Acc`: a fold into an accumulator.
    pub fn is_fold(&self) -> bool {
        self.inputs.len() == 2 && self.inputs[0] == self.output
    }

    /// The inputs a rule's call names: the member alone for a fold.
    pub fn call_arity(&self) -> usize {
        if self.is_fold() {
            1
        } else {
            self.inputs.len()
        }
    }
}

fn type_name(text: &str) -> Result<String, String> {
    let t = text.trim();
    if t.contains('<') || t.contains('>') || t.contains('[') || t.contains('{') {
        return Err(format!("`{t}` is set-valued; a signature takes single inputs only"));
    }
    let mut chars = t.chars();
    let starts = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    if !starts || !t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '/' || c == ':') {
        return Err(format!("`{t}` is not a type name"));
    }
    Ok(t.to_string())
}

pub fn parse_signature(text: &str) -> Result<Signature, String> {
    let text = text.trim();
    if text.to_ascii_lowercase().contains("set<") {
        return Err(format!("`{text}` has a set-valued input; a refresh reads a fixed number of inputs"));
    }
    let Some((inputs, output)) = text.split_once("->") else {
        return Err(format!("`{text}` is not a signature: write `A -> B` or `A, B -> C`"));
    };
    if output.contains("->") {
        return Err(format!("`{text}` has more than one `->`"));
    }
    let inputs: Vec<String> = inputs.split(',').map(type_name).collect::<Result<_, _>>()?;
    if inputs.len() > 2 {
        return Err(format!("`{text}` has arity {}; a signature takes one or two inputs", inputs.len()));
    }
    Ok(Signature { inputs, output: type_name(output)? })
}

/// One part of an input a recipe reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read {
    /// The revision's content.
    Content,
    /// The live claims about the input in these relations.
    Claims(Vec<String>),
    /// The input's values of this attribute.
    Attr(String),
}

/// Splits at commas outside parentheses.
fn top_level(text: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0i32, 0);
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

fn is_word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `content, claims(USES, REQUIRES), summary`. An item may name the input
/// role it reads, as `symbol.claims(USES)`; the role is documentation.
pub fn parse_reads(text: &str) -> Result<Vec<Read>, String> {
    let mut out = Vec::new();
    for item in top_level(text) {
        let mut item = item.trim();
        if let Some((role, rest)) = item.split_once('.') {
            if is_word(role) && !rest.is_empty() && !role.contains('(') {
                item = rest.trim();
            }
        }
        if item == "content" {
            out.push(Read::Content);
        } else if let Some(inner) = item.strip_prefix("claims(").and_then(|r| r.strip_suffix(')')) {
            let relations: Vec<String> =
                inner.split(|c: char| c == ',' || c.is_whitespace()).filter(|r| !r.is_empty()).map(str::to_string).collect();
            if relations.is_empty() || !relations.iter().all(|r| is_word(r) && r.chars().any(|c| c.is_ascii_uppercase())) {
                return Err(format!("`{item}` names no relations: write `claims(USES, REQUIRES)`"));
            }
            out.push(Read::Claims(relations));
        } else if is_word(item) && item.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
            out.push(Read::Attr(item.to_string()));
        } else {
            return Err(format!("`{item}` is not a read: write `content`, `claims(R, ...)` or an attribute name"));
        }
    }
    Ok(out)
}

/// The levels a recipe accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// `0 -> 1`: inputs at level `from`, the output one above.
    Range { from: u32, to: u32 },
    /// `1 + highest member level`: one above whatever it reads.
    Above,
}

pub fn parse_level(text: &str) -> Result<Level, String> {
    let t = text.trim();
    let words: Vec<&str> = t.split_whitespace().collect();
    if words.first() == Some(&"1") && words.get(1) == Some(&"+") && words.get(2) == Some(&"highest") {
        return Ok(Level::Above);
    }
    let bad = || format!("`{t}` is not a level: write `0 -> 1` or `1 + highest member level`");
    let (from, to) = t.split_once("->").ok_or_else(bad)?;
    let from: u32 = from.trim().parse().map_err(|_| bad())?;
    let to: u32 = to.trim().parse().map_err(|_| bad())?;
    if to != from + 1 {
        return Err(format!("`{t}` does not move up one level: a recipe's output is one above its inputs"));
    }
    Ok(Level::Range { from, to })
}

/// `4k tokens`, `2000 tokens` or `2000`.
pub fn parse_tokens(text: &str) -> Result<u32, String> {
    let t = text.trim();
    let bad = || format!("`{t}` is not a token count: write `4k tokens` or `2000 tokens`");
    let n = t.strip_suffix("tokens").unwrap_or(t).trim();
    let (digits, scale) = match n.strip_suffix(['k', 'K']) {
        Some(d) => (d, 1000.0),
        None => (n, 1.0),
    };
    let v: f64 = digits.trim().parse().map_err(|_| bad())?;
    if !(v > 0.0) {
        return Err(bad());
    }
    Ok((v * scale) as u32)
}

/// A `verify` value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verify {
    /// The engine's embedding check, with a floor on the output's cosine
    /// to each input, in permille.
    Embedding { floor: Option<i32> },
    /// A consumer reconstructs the inputs from a pinned output.
    ReconstructionOnPin,
}

fn permille(text: &str) -> Option<i32> {
    let t = text.trim();
    let v: f64 = match t.strip_suffix('%') {
        Some(p) => p.trim().parse::<f64>().ok()? / 100.0,
        None => t.parse().ok()?,
    };
    (-1.0..=1.0).contains(&v).then(|| (v * 1000.0).round() as i32)
}

/// `embedding`, `embedding >= 0.5`, `reconstruction-on-pin`, comma separated.
pub fn parse_verify(text: &str) -> Result<Vec<Verify>, String> {
    let mut out = Vec::new();
    for item in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if item == "reconstruction-on-pin" {
            out.push(Verify::ReconstructionOnPin);
        } else if item == "embedding" {
            out.push(Verify::Embedding { floor: None });
        } else if let Some(rest) = item.strip_prefix("embedding").map(str::trim).and_then(|r| r.strip_prefix(">=")) {
            let floor = permille(rest).ok_or_else(|| format!("`{rest}` is not a cosine between -1 and 1"))?;
            out.push(Verify::Embedding { floor: Some(floor) });
        } else {
            return Err(format!("`{item}` is not a verification: write `embedding`, `embedding >= 0.5` or `reconstruction-on-pin`"));
        }
    }
    Ok(out)
}

/// When staleness stops propagating: an unchanged output hash, and an
/// embedding that moved less than epsilon (in permille of cosine distance).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cutoff {
    pub output_hash: bool,
    pub epsilon: Option<i32>,
}

pub fn parse_cutoff(text: &str) -> Result<Cutoff, String> {
    let mut out = Cutoff::default();
    for item in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if item == "output-hash" {
            out.output_hash = true;
        } else if let Some(rest) = item.strip_prefix("embedding-epsilon") {
            out.epsilon = Some(permille(rest).ok_or_else(|| format!("`{rest}` is not an epsilon between 0 and 1"))?);
        } else {
            return Err(format!("`{item}` is not a cutoff: write `output-hash` or `embedding-epsilon 0.02`"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures() {
        let s = parse_signature("Module -> FileSummary").unwrap();
        assert_eq!(s.inputs, ["Module"]);
        assert!(!s.is_fold());
        let f = parse_signature("Domain, FileSummary -> Domain").unwrap();
        assert!(f.is_fold());
        assert_eq!(f.call_arity(), 1);
        assert!(parse_signature("set<Symbol> -> Group").unwrap_err().contains("set-valued"));
        assert!(parse_signature("A, B, C -> D").unwrap_err().contains("arity 3"));
        assert!(parse_signature("A").is_err());
    }

    #[test]
    fn reads() {
        let r = parse_reads("content, symbol.claims(USES, REQUIRES), group.summary").unwrap();
        assert_eq!(r, [Read::Content, Read::Claims(vec!["USES".into(), "REQUIRES".into()]), Read::Attr("summary".into())]);
        assert!(parse_reads("claims()").is_err());
        assert!(parse_reads("Content!").is_err());
    }

    #[test]
    fn levels_tokens_verify_cutoff() {
        assert_eq!(parse_level("0 -> 1").unwrap(), Level::Range { from: 0, to: 1 });
        assert_eq!(parse_level("1 + highest member level").unwrap(), Level::Above);
        assert!(parse_level("0 -> 2").is_err());
        assert_eq!(parse_tokens("4k tokens").unwrap(), 4000);
        assert_eq!(parse_tokens("2000").unwrap(), 2000);
        assert_eq!(parse_verify("embedding >= 0.5").unwrap(), [Verify::Embedding { floor: Some(500) }]);
        assert_eq!(parse_cutoff("output-hash, embedding-epsilon 0.02").unwrap(), Cutoff { output_hash: true, epsilon: Some(20) });
    }
}
