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
fn a_misplaced_step_is_an_error() {
    assert!(parse_suite("suite law/x\ncase c\n expect pass\n").is_err(), "steps are indented two spaces");
    assert!(parse_suite("suite law/x\nexpect pass\n").is_err());
    assert!(parse_suite("case no header\n  expect pass\n").is_err());
}
