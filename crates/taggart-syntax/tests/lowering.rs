use std::fs;
use std::path::Path;

use taggart_model::{Cond, Head, HeadMod, Modality, PremiseMod, RTerm, Term};
use taggart_syntax::{parse_claims, parse_document, parse_rule, print};

fn corpus_file(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus").join(name)).unwrap()
}

fn claims(src: &str) -> Vec<taggart_model::Claim> {
    parse_claims(src).unwrap().into_iter().map(|p| p.claim).collect()
}

#[test]
fn indented_lines_inherit_subject_and_modality() {
    let cs = claims(&corpus_file("claim/blocks.tg"));
    let domains: Vec<_> = cs.iter().filter(|c| c.relation == "DOMAIN").collect();
    assert_eq!(domains.len(), 2, "comma sugar gives one claim per object");
    for d in &domains {
        assert_eq!(d.subject, Term::node("IMPLEMENTS"));
        assert_eq!(d.modality, Modality::Must);
    }
    let gloss = cs.iter().find(|c| c.relation == "gloss").unwrap();
    assert!(gloss.via_has);
    assert_eq!(gloss.object, Term::Text("X fulfils the contract defined by interface Y".into()));
    let grant = cs.iter().find(|c| c.relation == "ASSERTED-BY").unwrap();
    assert_eq!(grant.context("modality"), Some("observed"));
}

#[test]
fn keywords_can_be_subjects() {
    let cs = claims("MUST MUST IS modality\nIS MUST IS relation\n");
    assert_eq!(cs[0].subject, Term::node("MUST"));
    assert_eq!(cs[0].modality, Modality::Must);
    assert_eq!(cs[1].subject, Term::node("IS"));
}

#[test]
fn annotations_and_references() {
    let cs = claims(&corpus_file("claim/annotations.tg"));
    assert_eq!(cs[0].modality, Modality::Empirical);
    assert_eq!(cs[0].confidence, Some(800));
    assert_eq!(cs[0].tags, vec!["suggested".to_string()]);
    assert_eq!(cs[2].confidence, Some(825));
    assert_eq!(cs[3].subject, Term::Tag("suggested".into()));
    assert_eq!(cs[4].label.as_deref(), Some("flaky"));
    assert!(matches!(cs[5].object, Term::ClaimRef(_)));
    assert_eq!(cs[6].object, Term::Label("sha256:0f3a9c".into()));
    assert!(cs[7].negated);
}

#[test]
fn multiword_values() {
    let cs = claims(&corpus_file("claim/values.tg"));
    let cap = cs.iter().find(|c| c.relation == "input-cap").unwrap();
    assert_eq!(cap.object.canonical(), "2k tokens");
    let verdicts: Vec<_> = cs.iter().filter(|c| c.relation == "verdicts").collect();
    assert_eq!(verdicts.len(), 3);
    let extends: Vec<_> = cs.iter().filter(|c| c.relation == "EXTENDS").collect();
    assert_eq!(extends.len(), 2);
}

#[test]
fn claims_round_trip_through_the_printer() {
    for name in ["claim/basics.tg", "claim/blocks.tg", "claim/values.tg", "claim/annotations.tg"] {
        let original = claims(&corpus_file(name));
        let printed = print::claims(&original);
        let reparsed = claims(&printed);
        assert_eq!(original, reparsed, "{name} did not round-trip:\n{printed}");
    }
}

#[test]
fn documents_round_trip_through_the_printer() {
    for name in ["claim/blocks.tg", "claim/values.tg"] {
        let doc = parse_document(&corpus_file(name)).unwrap();
        let printed = print::document(&doc);
        let again = parse_document(&printed).unwrap();
        assert_eq!(doc.claims().into_iter().map(|c| c.claim).collect::<Vec<_>>(),
                   again.claims().into_iter().map(|c| c.claim).collect::<Vec<_>>(),
                   "{name}:\n{printed}");
    }
}

#[test]
fn satisfaction_rule() {
    let rule = parse_rule(&corpus_file("rule/satisfaction.rule")).unwrap();
    assert_eq!(rule.body.len(), 2);
    let Cond::Premise(p) = &rule.body[0] else { panic!() };
    assert_eq!(p.subject, RTerm::Var("a".into()));
    assert_eq!(p.modality, PremiseMod::Var("m".into()));
    assert_eq!(p.relation, "REQUIRES");
    let Head::Claim(h) = &rule.heads[0] else { panic!() };
    assert_eq!(h.modality, HeadMod::Max(vec!["m".into(), "n".into()]));
    assert_eq!(h.relation, "DEPENDS-ON");
}

#[test]
fn unless_and_node_heads() {
    let rule = parse_rule(&corpus_file("rule/unless-finding.rule")).unwrap();
    assert_eq!(rule.unless.len(), 1);
    let Head::Claim(h) = &rule.heads[0] else { panic!() };
    assert!(matches!(&h.subject, RTerm::Apply { name, args } if name == "Finding" && args.len() == 2));
    assert_eq!(h.modality, HeadMod::Fixed(Modality::Empirical));
}

#[test]
fn comparisons_and_calls() {
    let rule = parse_rule(&corpus_file("rule/compare-call.rule")).unwrap();
    assert!(matches!(rule.body[3], Cond::Compare { .. }));
    let Cond::Premise(p) = &rule.body[2] else { panic!() };
    assert!(p.via_has);
    assert_eq!(p.relation, "cohesion");
    assert!(matches!(&rule.heads[0], Head::Call { name, args } if name == "integrate" && args.len() == 3));
    let Head::Call { args, .. } = &rule.heads[0] else { panic!() };
    assert!(matches!(&args[1], RTerm::Shared { ty, .. } if ty == "Domain"));
}

#[test]
fn claim_references_in_heads() {
    let rule = parse_rule(&corpus_file("rule/claim-ref.rule")).unwrap();
    let Head::Claim(h) = &rule.heads[1] else { panic!() };
    let RTerm::ClaimRef(r) = &h.object else { panic!("expected a claim reference, got {:?}", h.object) };
    assert_eq!(r.relation, "REQUIRES");
    assert_eq!(r.modality, HeadMod::Fixed(Modality::Empirical));
    assert_eq!(r.subject, RTerm::Var("a".into()));
}

#[test]
fn rules_round_trip_through_the_printer() {
    for name in [
        "rule/satisfaction.rule",
        "rule/unless-finding.rule",
        "rule/compare-call.rule",
        "rule/norm-selects.rule",
        "rule/claim-ref.rule",
    ] {
        let rule = parse_rule(&corpus_file(name)).unwrap();
        let printed = print::rule(&rule);
        assert_eq!(parse_rule(&printed).unwrap(), rule, "{name}: {printed}");
    }
}

#[test]
fn a_head_needs_a_verb_or_a_call() {
    let err = parse_rule("?a REQUIRES ?c => ?a").unwrap_err();
    assert!(err.message.contains("head needs a verb"), "{err}");
}

#[test]
fn errors_carry_positions() {
    let err = parse_claims("mod:a MUST IS Module\nmod:b MUST cap:x\n").unwrap_err();
    assert_eq!(err.span.line, 2);
    let report = err.report("inline.tg", "mod:a MUST IS Module\nmod:b MUST cap:x\n");
    let rendered = format!("{:?}", miette::Report::new(report));
    assert!(rendered.contains("inline.tg"), "{rendered}");
}
