//! Phased extraction against the single pass, with the real language
//! servers: on each fixture, at segment caps of one file, three files and
//! the default, the union of every segment's first and second passes is
//! what `extract()` reports of the whole tree, claim for claim and
//! revision for revision, and each pass only names nodes that a first pass
//! or the pass itself says exist.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use taggart_lsp_extractor::segment::{self, Manifest};
use taggart_lsp_extractor::{declare, extract, link, Language};
use taggart_source_sdk::{Output, Revision};
use taggart_testkit::{built_source, fixtures_dir};

const TREE: &str = "repo:fixture";

fn server(language: Language) -> Vec<String> {
    let dir = |name: &str| built_source(name).dir.clone();
    let exe = std::env::consts::EXE_SUFFIX;
    let at = |p: std::path::PathBuf| p.to_string_lossy().into_owned();
    match language {
        Language::TypeScript => vec![at(dir("lsp-process").join(format!("tsc/tsc{exe}"))), "--lsp".into(), "--stdio".into()],
        Language::Rust => vec![at(dir("lsp-rust-process").join(format!("rust-analyzer/rust-analyzer{exe}")))],
        Language::Json => vec![at(dir("lsp-json-process").join(format!("bin/taggart-json-ls{exe}")))],
        Language::Terraform => Vec::new(),
        Language::CSharp => unreachable!("C# is read in one pass"),
    }
}

fn tree(dir: &Path) -> Revision {
    let content = taggart_testkit::taggart_runner::pack::pack(dir).unwrap();
    Revision { node: TREE.into(), rev: "c0ffee".into(), content, ..Revision::default() }
}

/// A claim line without its `@src:` span.
fn bare(line: &str) -> String {
    line.split(" @src:").next().unwrap_or(line).to_string()
}

fn lines(o: &Output) -> Vec<String> {
    o.claims.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()
}

fn revisions(o: &Output) -> BTreeSet<(String, String)> {
    o.revisions.iter().map(|p| (p.node.clone(), p.rev.clone())).collect()
}

/// `subject RELATION object`'s nodes.
fn nodes(claim: &str) -> (String, String, String) {
    let mut words = claim.split_whitespace();
    let s = words.next().unwrap_or("").to_string();
    let r = words.next().unwrap_or("").to_string();
    let o = words.next().unwrap_or("").to_string();
    (s, r, o)
}

fn is_node(s: &str) -> bool {
    s.contains(':')
}

struct Phased {
    claims: Vec<String>,
    revisions: BTreeSet<(String, String)>,
}

fn phased(t: &Revision, language: Language, cap: usize) -> Phased {
    let cut = segment::segment(t, cap).unwrap();
    let flag = language.flag();
    let mut decls = Vec::new();
    let mut links = Vec::new();
    for p in &cut.revisions {
        assert_eq!(p.inputs.len(), 1, "{} reads the tree", p.node);
        let rev = Revision { node: p.node.clone(), rev: p.rev.clone(), content: p.content.clone(), context: vec![t.clone()], ..Revision::default() };
        if p.node.starts_with("seg:") {
            let m: Manifest = {
                let scratch = tempfile::tempdir().unwrap();
                taggart_lsp_extractor::unpack(&p.content, scratch.path()).unwrap();
                serde_json::from_slice(&std::fs::read(scratch.path().join(segment::MANIFEST)).unwrap()).unwrap()
            };
            assert!(m.owns.len() <= cap, "{} owns {} files, more than {cap}", p.node, m.owns.len());
            if m.language == flag {
                decls.push(declare(&rev, &server(language)).unwrap_or_else(|e| panic!("{}: {e}", p.node)));
            }
        } else {
            let m: Manifest = serde_json::from_slice(&p.content).unwrap();
            if m.language == flag {
                links.push((p.node.clone(), link(&rev, &server(language)).unwrap_or_else(|e| panic!("{}: {e}", p.node))));
            }
        }
    }
    let mut exists: BTreeSet<String> = BTreeSet::new();
    let mut claims = Vec::new();
    let mut revs = BTreeSet::new();
    for d in &decls {
        let mut introduced = BTreeSet::new();
        for l in lines(d) {
            let (s, r, o) = nodes(&bare(&l));
            if r == "IS" {
                introduced.insert(s.clone());
            } else {
                for n in [&s, &o].into_iter().filter(|n| is_node(n)) {
                    assert!(introduced.contains(n), "a first pass names {n} before it says it exists: {l}");
                }
            }
            claims.push(l);
        }
        exists.extend(introduced);
        assert!(revs.is_disjoint(&revisions(d)), "two first passes write the same revision");
        revs.extend(revisions(d));
    }
    for (node, l) in &links {
        assert!(l.revisions.is_empty(), "{node} writes revisions");
        let mut introduced = exists.clone();
        for line in lines(l) {
            let (s, r, o) = nodes(&bare(&line));
            if r == "IS" {
                introduced.insert(s.clone());
            } else {
                for n in [&s, &o].into_iter().filter(|n| is_node(n)) {
                    assert!(introduced.contains(n), "{node} names {n}, which no first pass nor itself says exists: {line}");
                }
            }
            claims.push(line);
        }
    }
    Phased { claims, revisions: revs }
}

fn equivalent(fixture: &str, language: Language) {
    let t = tree(&fixtures_dir().join(fixture));
    let single = extract(&t, language, &server(language)).unwrap();
    let want: BTreeMap<String, String> = lines(&single).into_iter().map(|l| (bare(&l), l)).collect();
    for cap in [1, 3, segment::CAP] {
        let got = phased(&t, language, cap);
        let mut spans: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for l in &got.claims {
            spans.entry(bare(l)).or_default().insert(l.clone());
        }
        let missing: Vec<&String> = want.keys().filter(|c| !spans.contains_key(*c)).collect();
        let extra: Vec<&String> = spans.keys().filter(|c| !want.contains_key(*c)).collect();
        assert!(missing.is_empty() && extra.is_empty(), "{fixture} at a cap of {cap}:\nmissing {missing:#?}\nextra {extra:#?}");
        for (claim, line) in &want {
            assert!(spans[claim].contains(line), "{fixture} at a cap of {cap}: {claim} is cited as {:?}, not {line}", spans[claim]);
        }
        assert_eq!(got.revisions, revisions(&single), "{fixture} at a cap of {cap}: the file revisions");
    }
}

#[test]
fn a_typescript_tree_in_segments_is_the_tree_in_one_pass() {
    equivalent("ts-shop", Language::TypeScript);
    equivalent("ts-domains", Language::TypeScript);
}

#[test]
fn a_package_and_its_user_in_segments_are_each_the_tree_in_one_pass() {
    equivalent("ts-logger", Language::TypeScript);
    equivalent("ts-app", Language::TypeScript);
}

#[test]
fn a_javascript_tree_in_segments_is_the_tree_in_one_pass() {
    equivalent("js-shop", Language::TypeScript);
}

#[test]
fn an_sdf_project_in_segments_is_the_project_in_one_pass() {
    equivalent("ns-suitescript", Language::TypeScript);
}

#[test]
fn a_rust_tree_in_segments_is_the_tree_in_one_pass() {
    equivalent("rs-shop", Language::Rust);
}

#[test]
fn a_json_monorepo_in_segments_is_the_monorepo_in_one_pass() {
    equivalent("json-mono", Language::Json);
}

#[test]
fn a_terraform_tree_in_segments_is_the_tree_in_one_pass() {
    equivalent("tf-infra", Language::Terraform);
}

#[test]
fn an_unchanged_tree_cuts_into_the_same_revisions() {
    let t = tree(&fixtures_dir().join("ts-shop"));
    let a = segment::segment(&t, 3).unwrap();
    let b = segment::segment(&Revision { rev: "d00d".into(), ..t.clone() }, 3).unwrap();
    assert_eq!(revisions(&a), revisions(&b), "a segment's revisions are named by their content, not the commit");
    assert_eq!(a.claims, b.claims);
    assert!(a.claims.lines().all(|l| l.ends_with(" IS Segment")), "{}", a.claims);
}
