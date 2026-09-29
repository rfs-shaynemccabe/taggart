//! Pattern queries: rule bodies matched against the live store, returning
//! bindings and the claims each premise matched.

use taggart_testkit::taggart_engine::Row;
use taggart_testkit::Harness;

fn modules() -> Harness {
    let mut h = Harness::code();
    h.observe("mod:a", "mod:a IS Module\nmod:a REQUIRES cap:x\nmod:a REQUIRES cap:y");
    h.observe("mod:b", "mod:b IS Module\nmod:b PROVIDES cap:x");
    h.observe("mod:c", "mod:c IS Module\nmod:c PROVIDES cap:x\nmod:c PROVIDES cap:z");
    h
}

fn get<'a>(row: &'a Row, var: &str) -> &'a str {
    row.bindings.get(var).map(String::as_str).unwrap_or_else(|| panic!("?{var} is unbound in {row:?}"))
}

fn pairs(rows: &[Row], x: &str, y: &str) -> Vec<(String, String)> {
    rows.iter().map(|r| (get(r, x).to_string(), get(r, y).to_string())).collect()
}

#[test]
fn a_join_binds_every_variable_and_names_the_matched_claims() {
    let h = modules();
    let rows = h.engine.query("?a REQUIRES ?c, ?b PROVIDES ?c").unwrap();
    assert_eq!(
        pairs(&rows, "a", "b"),
        vec![("mod:a".to_string(), "mod:b".to_string()), ("mod:a".to_string(), "mod:c".to_string())]
    );
    let first = &rows[0];
    assert_eq!(get(first, "c"), "cap:x");
    assert_eq!(first.claims, vec![h.id_of("mod:a REQUIRES cap:x"), h.id_of("mod:b PROVIDES cap:x")]);
}

#[test]
fn unless_filters_matches_the_way_rules_do() {
    let h = modules();
    let rows = h.engine.query("?a REQUIRES ?c UNLESS ?b PROVIDES ?c").unwrap();
    let unmet: Vec<&str> = rows.iter().map(|r| get(r, "c")).collect();
    assert_eq!(unmet, vec!["cap:y"]);
}

#[test]
fn comparisons_filter_bindings() {
    let h = modules();
    let rows = h.engine.query("?a PROVIDES ?c, ?b PROVIDES ?c, ?a != ?b").unwrap();
    assert_eq!(
        pairs(&rows, "a", "b"),
        vec![("mod:b".to_string(), "mod:c".to_string()), ("mod:c".to_string(), "mod:b".to_string())]
    );
}

#[test]
fn a_modality_variable_ranges_over_the_epistemic_class() {
    let mut h = modules();
    assert!(h.say_one("agent:bob", "mod:c LIKELY REQUIRES cap:y").is_committed());
    h.declare("mod:b MUST REQUIRES cap:y");
    let rows = h.engine.query("?a ?m REQUIRES cap:y").unwrap();
    assert_eq!(
        pairs(&rows, "a", "m"),
        vec![("mod:a".to_string(), "observed".to_string()), ("mod:c".to_string(), "LIKELY".to_string())]
    );
}

#[test]
fn an_alias_reads_the_canonical_relation() {
    let h = modules();
    let aliased = h.engine.query("?a NEEDS ?c").unwrap();
    let canonical = h.engine.query("?a REQUIRES ?c").unwrap();
    assert_eq!(aliased.len(), 2);
    assert_eq!(aliased, canonical);
}

#[test]
fn a_bad_pattern_is_a_parse_error() {
    let h = modules();
    assert!(h.engine.query("?a REQUIRES").is_err());
    assert!(h.engine.query("?a REQUIRES ?c => ?a DEPENDS-ON ?c").is_err());
    assert!(h.engine.query("?a != ?b").unwrap_err().contains("premise"));
}
