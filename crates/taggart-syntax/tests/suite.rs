use taggart_syntax::parse_suite;

const SUITE: &str = "; a comment
suite law/admits
  given
    Module MUST IS Type

case a bare claim without a grant is rejected
  given
    mod:a MUST IS Module
      HAS gloss: \"indented\"

    cap:x MUST IS Capability
  ; a comment between steps
  write agent:eve anchored
    mod:a PROVIDES cap:x
  expect reject `bare verb means observed`

case the owner passes
  write user:owner
    mod:a MUST PROVIDES cap:x
  expect pass
";

#[test]
fn suites_parse_into_cases_and_steps() {
    let s = parse_suite(SUITE).unwrap();
    assert_eq!(s.law, "law/admits");
    assert_eq!(s.steps[0].body, "Module MUST IS Type\n");
    assert_eq!(s.cases.len(), 2);
    let c = &s.cases[0];
    assert_eq!(c.title, "a bare claim without a grant is rejected");
    assert_eq!(c.line, 6);
    let kinds: Vec<&str> = c.steps.iter().map(|s| s.keyword.as_str()).collect();
    assert_eq!(kinds, ["given", "write", "expect"]);
    assert_eq!(c.steps[0].body, "mod:a MUST IS Module\n  HAS gloss: \"indented\"\ncap:x MUST IS Capability\n");
    assert_eq!(c.steps[1].args, ["agent:eve", "anchored"]);
    assert_eq!(c.steps[1].body, "mod:a PROVIDES cap:x\n");
    assert_eq!(c.steps[2].args, ["reject", "bare verb means observed"]);
    assert_eq!(s.cases[1].step("expect").unwrap().args, ["pass"]);
}

#[test]
fn steps_know_where_they_are_written() {
    let s = parse_suite(SUITE).unwrap();
    let at = |span: taggart_model::Span| &SUITE[span.start as usize..span.end as usize];
    assert_eq!(at(s.law_span), "law/admits");
    let c = &s.cases[0];
    assert_eq!(at(c.title_span), "a bare claim without a grant is rejected");
    let write = &c.steps[1];
    assert_eq!((at(write.keyword_span), write.keyword_span.line, write.keyword_span.col), ("write", 13, 3));
    assert_eq!(write.arg_spans.iter().map(|&a| at(a)).collect::<Vec<_>>(), ["agent:eve", "anchored"]);
    assert_eq!(at(c.steps[2].arg_spans[1]), "`bare verb means observed`");
    let given = &c.steps[0];
    let lines: Vec<&str> = given.body_lines.iter().map(|&o| SUITE[o as usize..].lines().next().unwrap()).collect();
    assert_eq!(lines, ["mod:a MUST IS Module", "  HAS gloss: \"indented\"", "cap:x MUST IS Capability"]);
    assert!(at(given.span).starts_with("given") && at(given.span).ends_with("cap:x MUST IS Capability"));
}

#[test]
fn every_step_keyword_says_what_its_body_holds() {
    use taggart_syntax::suite::{step_body, Body};
    assert_eq!(step_body("given"), Some(Body::Claims));
    assert_eq!(step_body("parse"), Some(Body::Parsed));
    assert_eq!(step_body("revision"), Some(Body::Content));
    assert_eq!(step_body("expect"), Some(Body::Claims));
    assert_eq!(step_body("frobnicate"), None);
}

#[test]
fn a_misplaced_step_is_an_error() {
    assert!(parse_suite("suite law/x\ncase c\n expect pass\n").is_err(), "steps are indented two spaces");
    assert!(parse_suite("suite law/x\nexpect pass\n").is_err());
    assert!(parse_suite("case no header\n  expect pass\n").is_err());
}
