//! Law conformance suites (`grammar/suite`): golden cases a law must pass
//! before it is used (README D14).
//!
//! The grammar fixes only the shape: a suite names its law, and each case is
//! a list of steps, each a keyword, arguments, and an optional claim-text
//! body. What the steps mean for each hook is up to the runner.

use pest::iterators::Pair;
use pest::Parser;
use taggart_model::Span;

use crate::error::SyntaxError;

mod grammar {
    #[derive(pest_derive::Parser)]
    #[grammar = "grammar/suite.pest"]
    pub struct SuiteParser;
}

use grammar::{Rule as S, SuiteParser};

/// What a step's indented body holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Body {
    /// No body.
    None,
    /// Claim text.
    Claims,
    /// Text a `parse` hook reads: claim text by default, or the part its
    /// first argument names (`rule`, `signature`); it may be meant not to parse.
    Parsed,
    /// Opaque content, such as a revision's bytes.
    Content,
}

/// The step keywords the conformance runner reads (taggart-engine's
/// `conformance` module), and what each one's body holds.
pub const STEP_KEYWORDS: &[(&str, Body)] = &[
    ("given", Body::Claims),
    ("parse", Body::Parsed),
    ("claim", Body::Claims),
    ("write", Body::Claims),
    ("law", Body::Claims),
    ("node", Body::Claims),
    ("bundle", Body::Claims),
    ("expect", Body::Claims),
    ("produced", Body::None),
    ("rule", Body::None),
    ("stated", Body::None),
    ("premise", Body::None),
    ("left", Body::Claims),
    ("right", Body::Claims),
    ("assertion", Body::None),
    ("show-suggested", Body::None),
    ("view", Body::None),
    ("derived", Body::None),
    ("refreshed", Body::None),
    ("revision", Body::Content),
    ("ref", Body::None),
    ("install", Body::Claims),
    ("said", Body::Claims),
    ("reviewed", Body::None),
    ("fresh", Body::None),
    ("checked", Body::Content),
    ("refreshes", Body::None),
];

/// What the body of a step with `keyword` holds, or `None` for a keyword
/// the runner does not read.
pub fn step_body(keyword: &str) -> Option<Body> {
    STEP_KEYWORDS.iter().find(|(k, _)| *k == keyword).map(|(_, b)| *b)
}

/// The `key:value` arguments the conformance runner reads from steps. Any
/// other word with a colon is a name, such as `mod:a`.
pub const FLAGS: &[&str] = &[
    "anchor", "as-of", "at", "basis", "because", "between", "blocked", "by", "cap", "cell", "confidence", "fingerprint",
    "head", "hook", "inputs", "instructions", "kernel", "mode", "model", "output", "override", "recipe", "rev", "rules",
    "seq", "stability", "state", "tag", "to-inputs", "to-previous", "tokens", "tool", "waiting", "why", "writer",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suite {
    /// The law the suite is for.
    pub law: String,
    pub law_span: Span,
    /// Steps shared by every case, such as a common `given`.
    pub steps: Vec<Step>,
    pub cases: Vec<Case>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Case {
    pub title: String,
    pub line: u32,
    /// The `case` line through its last step.
    pub span: Span,
    pub title_span: Span,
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
    /// The step line through its body.
    pub span: Span,
    pub keyword_span: Span,
    /// Each argument as written, quotes included.
    pub arg_spans: Vec<Span>,
    /// The byte offset in the suite of each body line's text, after its
    /// indent, in the order `body` joins them.
    pub body_lines: Vec<u32>,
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

/// Line starts, so spans cost a binary search rather than pest's rescan.
struct Lines(Vec<usize>);

impl Lines {
    fn new(src: &str) -> Lines {
        Lines(std::iter::once(0).chain(src.match_indices('\n').map(|(i, _)| i + 1)).collect())
    }

    fn span(&self, src: &str, start: usize, end: usize) -> Span {
        let line = self.0.partition_point(|&s| s <= start);
        let col = src[self.0[line - 1]..start].chars().count() + 1;
        Span { start: start as u32, end: end as u32, line: line as u32, col: col as u32 }
    }

    fn of(&self, src: &str, pair: &Pair<'_, S>) -> Span {
        let s = pair.as_span();
        let end = s.as_str().trim_end_matches(['\n', '\r']).len() + s.start();
        self.span(src, s.start(), end)
    }
}

pub fn parse(src: &str) -> Result<Suite, SyntaxError> {
    let mut pairs = SuiteParser::parse(S::suite, src).map_err(SyntaxError::from_pest)?;
    let lines = Lines::new(src);
    let mut law = String::new();
    let mut law_span = Span::default();
    let mut steps = Vec::new();
    let mut cases = Vec::new();
    for pair in pairs.next().expect("suite rule always yields a pair").into_inner() {
        match pair.as_rule() {
            S::header => {
                for p in pair.into_inner() {
                    match p.as_rule() {
                        S::word => {
                            law = p.as_str().to_string();
                            law_span = lines.of(src, &p);
                        }
                        S::step => steps.push(step(src, &lines, p)),
                        _ => {}
                    }
                }
            }
            S::case => cases.push(case(src, &lines, pair)),
            _ => {}
        }
    }
    Ok(Suite { law, law_span, steps, cases })
}

fn case(src: &str, lines: &Lines, pair: Pair<'_, S>) -> Case {
    let span = lines.of(src, &pair);
    let mut title = String::new();
    let mut title_span = span;
    let mut steps = Vec::new();
    for p in pair.into_inner() {
        match p.as_rule() {
            S::title => {
                title = p.as_str().trim_end().to_string();
                let start = p.as_span().start();
                title_span = lines.span(src, start, start + title.len());
            }
            S::step => steps.push(step(src, lines, p)),
            _ => {}
        }
    }
    Case { title, line: span.line, span, title_span, steps }
}

fn step(src: &str, lines: &Lines, pair: Pair<'_, S>) -> Step {
    let span = lines.of(src, &pair);
    let mut keyword = String::new();
    let mut keyword_span = span;
    let mut args = Vec::new();
    let mut arg_spans = Vec::new();
    let mut body = String::new();
    let mut body_lines = Vec::new();
    for p in pair.into_inner() {
        match p.as_rule() {
            S::keyword => {
                keyword = p.as_str().to_string();
                keyword_span = lines.of(src, &p);
            }
            S::arg => {
                let a = p.as_str();
                arg_spans.push(lines.of(src, &p));
                args.push(a.strip_prefix('`').and_then(|a| a.strip_suffix('`')).unwrap_or(a).to_string());
            }
            S::body => {
                for l in p.into_inner().filter(|l| l.as_rule() == S::body_line) {
                    let text = l.into_inner().next();
                    body_lines.push(text.as_ref().map_or(0, |t| t.as_span().start() as u32));
                    body.push_str(text.as_ref().map_or("", |t| t.as_str()));
                    body.push('\n');
                }
            }
            _ => {}
        }
    }
    let span = Span { start: keyword_span.start, col: keyword_span.col, ..span };
    Step { keyword, args, body, line: span.line, span, keyword_span, arg_spans, body_lines }
}
