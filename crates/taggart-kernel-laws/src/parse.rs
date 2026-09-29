//! `grammar/claim` (part `claim`) and `grammar/rule` (part `rule-text`).

use taggart_model::io::{ParseFailure, ParseInput, ParseOutput};

fn failure(e: taggart_syntax::SyntaxError) -> ParseOutput {
    ParseOutput::Error(ParseFailure { message: e.message, span: e.span })
}

pub fn claim(input: ParseInput) -> ParseOutput {
    match taggart_syntax::parse_claims(&input.text) {
        Ok(claims) => ParseOutput::Claims(claims),
        Err(e) => failure(e),
    }
}

pub fn rule(input: ParseInput) -> ParseOutput {
    match taggart_syntax::parse_rule(&input.text) {
        Ok(rule) => ParseOutput::Rule(rule),
        Err(e) => failure(e),
    }
}
