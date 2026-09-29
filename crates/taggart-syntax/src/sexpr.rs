//! Parse trees as S-expressions of named rules, the same shape tree-sitter
//! prints for the generated grammar. The golden corpus stores these.

use pest::iterators::Pair;
use pest::{Parser, RuleType};

use crate::claim_grammar::{ClaimParser, Rule as C};
use crate::error::SyntaxError;
use crate::rule_grammar::{Rule as R, RuleParser};

pub fn claim_tree(src: &str) -> Result<String, SyntaxError> {
    let pairs = ClaimParser::parse(C::file, src).map_err(SyntaxError::from_pest)?;
    let mut out = String::new();
    for p in pairs {
        write(&mut out, p, 0, |r| r == C::EOI);
    }
    Ok(out)
}

pub fn rule_tree(src: &str) -> Result<String, SyntaxError> {
    let pairs = RuleParser::parse(R::rule_text, src).map_err(SyntaxError::from_pest)?;
    let mut out = String::new();
    for p in pairs {
        write(&mut out, p, 0, |r| r == R::EOI);
    }
    Ok(out)
}

fn write<T: RuleType>(out: &mut String, pair: Pair<'_, T>, depth: usize, skip: fn(T) -> bool) {
    if skip(pair.as_rule()) {
        return;
    }
    if depth > 0 {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    }
    out.push('(');
    out.push_str(&format!("{:?}", pair.as_rule()));
    for child in pair.into_inner() {
        write(out, child, depth + 1, skip);
    }
    out.push(')');
}
