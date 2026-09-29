//! Law conformance suites (`grammar/suite`): golden cases a law must pass
//! before it is used (README D14).
//!
//! The grammar fixes only the shape: a suite names its law, and each case is
//! a list of steps, each a keyword, arguments, and an optional claim-text
//! body. What the steps mean for each hook is up to the runner.

use pest::iterators::Pair;
use pest::Parser;

use crate::error::SyntaxError;

mod grammar {
    #[derive(pest_derive::Parser)]
    #[grammar = "grammar/suite.pest"]
    pub struct SuiteParser;
}

use grammar::{Rule as S, SuiteParser};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suite {
    /// The law the suite is for.
    pub law: String,
    /// Steps shared by every case, such as a common `given`.
    pub steps: Vec<Step>,
    pub cases: Vec<Case>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Case {
    pub title: String,
    pub line: u32,
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub keyword: String,
    /// Arguments, with backquoted ones unquoted.
    pub args: Vec<String>,
    /// The indented body with its four-space indent removed, or empty.
    pub body: String,
    pub line: u32,
}

impl Case {
    /// The steps with a keyword.
    pub fn steps<'a>(&'a self, keyword: &'a str) -> impl Iterator<Item = &'a Step> + 'a {
        self.steps.iter().filter(move |s| s.keyword == keyword)
    }

    pub fn step(&self, keyword: &str) -> Option<&Step> {
        self.steps.iter().find(|s| s.keyword == keyword)
    }
}

impl Step {
    pub fn has(&self, flag: &str) -> bool {
        self.args.iter().any(|a| a == flag)
    }

    pub fn arg(&self, i: usize) -> Option<&str> {
        self.args.get(i).map(String::as_str)
    }

    /// The arguments after the first `skip`, joined by spaces.
    pub fn rest(&self, skip: usize) -> String {
        self.args.iter().skip(skip).cloned().collect::<Vec<_>>().join(" ")
    }
}

fn line_of(pair: &Pair<'_, S>) -> u32 {
    pair.as_span().start_pos().line_col().0 as u32
}

pub fn parse(src: &str) -> Result<Suite, SyntaxError> {
    let mut pairs = SuiteParser::parse(S::suite, src).map_err(SyntaxError::from_pest)?;
    let mut law = String::new();
    let mut steps = Vec::new();
    let mut cases = Vec::new();
    for pair in pairs.next().expect("suite rule always yields a pair").into_inner() {
        match pair.as_rule() {
            S::header => {
                for p in pair.into_inner() {
                    match p.as_rule() {
                        S::word => law = p.as_str().to_string(),
                        S::step => steps.push(step(p)),
                        _ => {}
                    }
                }
            }
            S::case => cases.push(case(pair)),
            _ => {}
        }
    }
    Ok(Suite { law, steps, cases })
}

fn case(pair: Pair<'_, S>) -> Case {
    let line = line_of(&pair);
    let mut title = String::new();
    let mut steps = Vec::new();
    for p in pair.into_inner() {
        match p.as_rule() {
            S::title => title = p.as_str().trim_end().to_string(),
            S::step => steps.push(step(p)),
            _ => {}
        }
    }
    Case { title, line, steps }
}

fn step(pair: Pair<'_, S>) -> Step {
    let line = line_of(&pair);
    let mut keyword = String::new();
    let mut args = Vec::new();
    let mut body = String::new();
    for p in pair.into_inner() {
        match p.as_rule() {
            S::keyword => keyword = p.as_str().to_string(),
            S::arg => {
                let a = p.as_str();
                args.push(a.strip_prefix('`').and_then(|a| a.strip_suffix('`')).unwrap_or(a).to_string());
            }
            S::body => {
                for l in p.into_inner().filter(|l| l.as_rule() == S::body_line) {
                    body.push_str(l.into_inner().next().map_or("", |t| t.as_str()));
                    body.push('\n');
                }
            }
            _ => {}
        }
    }
    Step { keyword, args, body, line }
}
