//! Terraform configurations: what `extractor:lsp-terraform` reads, parsed
//! with `hcl-edit` and no language server, since an HCL reference names
//! what it uses in its own syntax.
//!
//! A Terraform module is a directory of `.tf` files, and a block's address
//! (`aws_s3_bucket.logs`, `var.region`, `module.vpc`) is unique within the
//! directory, whichever file holds it. So a block is named by its directory,
//! `tfres:<tree>/<dir>#aws_s3_bucket.logs`, with `.` for the tree's root.
//!
//! The extractor reports, in dialect/terraform:
//!
//! - `mod:<file> IS Module`, `tfmod:<tree>/<dir> IS TerraformModule`, and
//!   the file `PART-OF` it;
//! - each block (`resource`, `data`, `variable`, `output`, each local of a
//!   `locals`, `module`, `provider`) as its type, which its file `PROVIDES`,
//!   `PART-OF` the module;
//! - each provider a `required_providers` names, and each module a call
//!   takes from a registry or a repository, as `pkg:terraform/<source>`,
//!   which the file `REQUIRES` (and the call `INSTANTIATES`);
//! - what each block names in its expressions, which it `REFERENCES`, and
//!   which its file `REQUIRES` when another file declares it;
//! - the directory a call takes its module from (`source = "../x"`), which
//!   the call `INSTANTIATES`, the outputs of it the module's blocks read
//!   (`module.x.out`), and the variables of it the call sets.
//!
//! The first pass needs only the files it owns; the second, every file of
//! their directories and of the directories their calls take modules from
//! ([`module_dirs`]).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;

use hcl_edit::expr::{Expression, Traversal, TraversalOperator};
use hcl_edit::structure::{Block as HclBlock, Body};
use hcl_edit::visit::{self, Visit};
use hcl_edit::Span as _;

use crate::{join, package_part, parent, Claims, Lines, Names, Span};

/// What a top-level block is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Resource,
    Data,
    Variable,
    Output,
    Local,
    Module,
    Provider,
}

impl Kind {
    /// The prefix of its nodes' names.
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Resource => "tfres",
            Kind::Data => "tfdata",
            Kind::Variable => "tfvar",
            Kind::Output => "tfout",
            Kind::Local => "tflocal",
            Kind::Module => "tfcall",
            Kind::Provider => "tfprov",
        }
    }

    /// Its type in dialect/terraform.
    pub fn type_name(self) -> &'static str {
        match self {
            Kind::Resource => "TerraformResource",
            Kind::Data => "TerraformData",
            Kind::Variable => "TerraformVariable",
            Kind::Output => "TerraformOutput",
            Kind::Local => "TerraformLocal",
            Kind::Module => "TerraformModuleCall",
            Kind::Provider => "TerraformProvider",
        }
    }
}

/// What an expression names, before it is looked up in the directory.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ref {
    /// `var.x`, `local.x`, `data.t.x`.
    Block(Kind, String),
    /// `module.x`, and `module.x.out` with the output it reads.
    Module(String, Option<String>),
    /// `t.x`: a resource, or the provider configuration `t` aliased `x`;
    /// a bare `t` (as `provider = t` writes it): a provider configuration.
    Named(String, Option<String>),
}

/// A block of a file, and what it names.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub kind: Kind,
    /// Its address within the module, without the kind's own prefix:
    /// `aws_s3_bucket.logs`, `region`, `aws.east`.
    pub name: String,
    pub lines: Lines,
    pub refs: Vec<(Ref, Lines)>,
    /// A module call's `source`, with its lines.
    pub source: Option<(String, Lines)>,
    /// The variables a module call sets, with their lines.
    pub sets: Vec<(String, Lines)>,
}

/// A `.tf` file, as parsed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct File {
    pub last: u32,
    pub blocks: Vec<Block>,
    /// The providers its `required_providers` names, by source.
    pub providers: Vec<(String, Lines)>,
}

/// A tree's Terraform files, parsed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Findings {
    pub files: BTreeMap<String, File>,
}

/// A call's arguments that set no variable of the module it calls.
const META: [&str; 6] = ["source", "version", "count", "for_each", "providers", "depends_on"];

/// Names that start a reference to no block.
const NOT_BLOCKS: [&str; 5] = ["path", "terraform", "count", "each", "self"];

/// Reads `files` (`.tf`, tree-relative) under `root`. A file that does not
/// parse is a module with no blocks.
pub fn analyse(root: &Path, files: &[String]) -> Result<Findings, String> {
    let mut findings = Findings::default();
    for f in files {
        let bytes = std::fs::read(root.join(f)).map_err(|e| format!("{f}: {e}"))?;
        findings.files.insert(f.clone(), parse(&String::from_utf8_lossy(&bytes)));
    }
    Ok(findings)
}

/// One file's text, parsed.
pub fn parse(text: &str) -> File {
    let lines = LineIndex::new(text);
    let mut file = File { last: text.lines().count().saturating_sub(1) as u32, ..File::default() };
    let Ok(body) = hcl_edit::parser::parse_body(text) else { return file };
    for b in body.blocks() {
        let labels: Vec<&str> = b.labels.iter().map(|l| l.as_str()).collect();
        let at = lines.of(b.span());
        let block = |kind: Kind, name: String, body: &Body| Block { kind, name, lines: at, refs: refs_in(body, &lines), source: None, sets: Vec::new() };
        match (b.ident.as_str(), labels.as_slice()) {
            ("resource", [t, n]) => file.blocks.push(block(Kind::Resource, format!("{t}.{n}"), &b.body)),
            ("data", [t, n]) => file.blocks.push(block(Kind::Data, format!("{t}.{n}"), &b.body)),
            ("variable", [n]) => file.blocks.push(block(Kind::Variable, n.to_string(), &b.body)),
            ("output", [n]) => file.blocks.push(block(Kind::Output, n.to_string(), &b.body)),
            ("provider", [p]) => {
                let alias = b.body.get_attribute("alias").and_then(|a| literal(&a.value));
                let name = alias.map_or(p.to_string(), |a| format!("{p}.{a}"));
                file.blocks.push(block(Kind::Provider, name, &b.body));
            }
            ("module", [n]) => file.blocks.push(module_call(n, b, &lines)),
            ("locals", []) => {
                for a in b.body.attributes() {
                    let mut v = Refs::new(&lines);
                    v.visit_expr(&a.value);
                    file.blocks.push(Block { kind: Kind::Local, name: a.key.as_str().to_string(), lines: lines.of(a.span()), refs: v.found, source: None, sets: Vec::new() });
                }
            }
            ("terraform", []) => {
                for rp in b.body.get_blocks("required_providers") {
                    for a in rp.body.attributes() {
                        let source = match &a.value {
                            Expression::Object(o) => o.iter().find(|(k, _)| key_is(k, "source")).and_then(|(_, v)| literal(v.expr())),
                            _ => None,
                        };
                        let source = source.unwrap_or_else(|| format!("hashicorp/{}", a.key.as_str()));
                        file.providers.push((provider_source(&source), lines.of(a.span())));
                    }
                }
            }
            _ => {}
        }
    }
    file
}

fn module_call(name: &str, b: &HclBlock, lines: &LineIndex) -> Block {
    let mut call = Block { kind: Kind::Module, name: name.to_string(), lines: lines.of(b.span()), refs: refs_in(&b.body, lines), source: None, sets: Vec::new() };
    for a in b.body.attributes() {
        let key = a.key.as_str();
        if key == "source" {
            call.source = literal(&a.value).map(|s| (s, lines.of(a.span())));
        } else if !META.contains(&key) {
            call.sets.push((key.to_string(), lines.of(a.span())));
        }
    }
    call
}

fn key_is(key: &hcl_edit::expr::ObjectKey, name: &str) -> bool {
    match key {
        hcl_edit::expr::ObjectKey::Ident(i) => i.as_str() == name,
        hcl_edit::expr::ObjectKey::Expression(e) => literal(e).as_deref() == Some(name),
    }
}

/// A string with no interpolation, as written.
fn literal(e: &Expression) -> Option<String> {
    match e {
        Expression::String(s) => Some(s.as_str().to_string()),
        _ => None,
    }
}

/// Everything `body` names, with where.
fn refs_in(body: &Body, lines: &LineIndex) -> Vec<(Ref, Lines)> {
    let mut v = Refs::new(lines);
    v.visit_body(body);
    v.found
}

/// Collects the references of what it visits. In a `provider` or
/// `providers` argument, a bare name is a provider configuration.
struct Refs<'a> {
    lines: &'a LineIndex,
    providers: bool,
    found: Vec<(Ref, Lines)>,
}

impl<'a> Refs<'a> {
    fn new(lines: &'a LineIndex) -> Refs<'a> {
        Refs { lines, providers: false, found: Vec::new() }
    }
}

impl Visit for Refs<'_> {
    fn visit_attr(&mut self, node: &hcl_edit::structure::Attribute) {
        let was = self.providers;
        self.providers = matches!(node.key.as_str(), "provider" | "providers");
        visit::visit_attr(self, node);
        self.providers = was;
    }

    fn visit_expr(&mut self, node: &Expression) {
        if let (true, Expression::Variable(v)) = (self.providers, node) {
            self.found.push((Ref::Named(v.as_str().to_string(), None), self.lines.of(v.span())));
        }
        visit::visit_expr(self, node);
    }

    fn visit_traversal(&mut self, node: &Traversal) {
        if let Some(r) = reference(node) {
            self.found.push((r, self.lines.of(node.span())));
        }
        for op in &node.operators {
            visit::visit_traversal_operator(self, op);
        }
    }
}

/// What a traversal names: its root variable and the attributes read
/// before the first index or splat.
pub fn reference(t: &Traversal) -> Option<Ref> {
    let Expression::Variable(root) = &t.expr else { return None };
    let attrs: Vec<&str> = t
        .operators
        .iter()
        .map_while(|o| match o.value() {
            TraversalOperator::GetAttr(i) => Some(i.as_str()),
            _ => None,
        })
        .collect();
    let first = attrs.first().map(|a| a.to_string());
    match root.as_str() {
        "var" => Some(Ref::Block(Kind::Variable, first?)),
        "local" => Some(Ref::Block(Kind::Local, first?)),
        "module" => Some(Ref::Module(first?, attrs.get(1).map(|a| a.to_string()))),
        "data" => Some(Ref::Block(Kind::Data, format!("{}.{}", attrs.first()?, attrs.get(1)?))),
        r if NOT_BLOCKS.contains(&r) => None,
        r => Some(Ref::Named(r.to_string(), Some(first?))),
    }
}

/// A provider's source as one name: `hashicorp/aws`, with the public
/// registry's host left off and in lower case, as Terraform compares them.
pub fn provider_source(source: &str) -> String {
    let s = source.trim().to_ascii_lowercase();
    s.strip_prefix("registry.terraform.io/").map(str::to_string).unwrap_or(s)
}

/// Whether a call's `source` is a directory of the tree.
pub fn is_local(source: &str) -> bool {
    source.starts_with("./") || source.starts_with("../")
}

/// A module source outside the tree as one name: a registry address
/// (`terraform-aws-modules/vpc/aws`), or a repository's without its scheme,
/// `.git` and query (`github.com/acme/modules//vpc`).
pub fn module_source(source: &str) -> String {
    let mut s = source.trim();
    s = s.split('?').next().unwrap_or(s);
    for scheme in ["git::", "hg::", "s3::", "gcs::"] {
        s = s.strip_prefix(scheme).unwrap_or(s);
    }
    for scheme in ["https://", "http://", "ssh://", "git@"] {
        s = s.strip_prefix(scheme).unwrap_or(s);
    }
    let s = s.replacen(':', "/", 1);
    let (repo, sub) = s.split_once("//").map_or((s.as_str(), None), |(r, d)| (r, Some(d)));
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    match sub {
        Some(d) => format!("{repo}//{d}"),
        None => repo.to_string(),
    }
}

/// The directory a call in `dir` takes its module from, when it is one of
/// the tree.
pub fn called_dir(dir: &str, source: &str) -> Option<String> {
    is_local(source).then(|| join(dir, source.split("//").next().unwrap_or(source))).flatten()
}

/// The directories the calls in `files` (tree-relative, with their texts)
/// take modules from, each with the directory it is called from.
pub fn module_dirs<'a>(files: impl IntoIterator<Item = (&'a String, &'a str)>) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for (f, text) in files {
        for b in parse(text).blocks.iter().filter(|b| b.kind == Kind::Module) {
            if let Some(d) = b.source.as_ref().and_then(|(s, _)| called_dir(parent(f), s)) {
                out.insert((parent(f).to_string(), d));
            }
        }
    }
    out
}

/// A directory as part of a node name: `.` for the tree's root.
fn dir_label(dir: &str) -> &str {
    if dir.is_empty() { "." } else { dir }
}

impl Findings {
    pub fn claims(&self, names: &Names) -> Claims {
        self.claims_of(names, &|_| true, true, true)
    }

    /// A segment's first pass: what the files it owns are and declare.
    pub fn declared(&self, names: &Names, owned: &BTreeSet<String>) -> Claims {
        self.claims_of(names, &|p| owned.contains(p), true, false)
    }

    /// A segment's second pass: what the blocks of the files it owns name.
    pub fn linked(&self, names: &Names, owned: &BTreeSet<String>) -> Claims {
        self.claims_of(names, &|p| owned.contains(p), false, true)
    }

    fn node(names: &Names, dir: &str, kind: Kind, name: &str) -> String {
        names.decl(kind.prefix(), dir_label(dir), name)
    }

    fn module(names: &Names, dir: &str) -> String {
        names.scope("tfmod", dir_label(dir))
    }

    /// Each directory's blocks: by kind and name, the file that declares it.
    fn declarations(&self) -> BTreeMap<&str, BTreeMap<(Kind, &str), &str>> {
        let mut out: BTreeMap<&str, BTreeMap<(Kind, &str), &str>> = BTreeMap::new();
        for (path, file) in &self.files {
            let decls = out.entry(parent(path)).or_default();
            for b in &file.blocks {
                decls.entry((b.kind, b.name.as_str())).or_insert(path.as_str());
            }
        }
        out
    }

    fn claims_of(&self, names: &Names, keep: &dyn Fn(&str) -> bool, declare: bool, link: bool) -> Claims {
        let mut c = Claims::default();
        let files = || self.files.iter().filter(|(p, _)| keep(p));
        if declare {
            for (path, file) in files() {
                let (dir, m) = (parent(path), names.module(path));
                let whole = Some(Span::new(path, Lines::new(0, file.last)));
                let module = Self::module(names, dir);
                c.add(format!("{m} IS Module"), whole.clone());
                c.add(format!("{module} IS TerraformModule"), whole.clone());
                c.add(format!("{m} PART-OF {module}"), whole);
                for b in &file.blocks {
                    let n = Self::node(names, dir, b.kind, &b.name);
                    let at = Some(Span::new(path, b.lines));
                    c.add(format!("{n} IS {}", b.kind.type_name()), at.clone());
                    c.add(format!("{m} PROVIDES {n}"), at.clone());
                    c.add(format!("{n} PART-OF {module}"), at);
                }
                for (source, lines) in &file.providers {
                    let pkg = format!("pkg:terraform/{}", package_part(source));
                    c.add(format!("{pkg} IS Package"), Some(Span::new(path, *lines)));
                    c.add(format!("{m} REQUIRES {pkg}"), Some(Span::new(path, *lines)));
                }
                for b in file.blocks.iter().filter(|b| b.kind == Kind::Module) {
                    let Some((source, lines)) = b.source.as_ref().filter(|(s, _)| !is_local(s)) else { continue };
                    let pkg = format!("pkg:terraform/{}", package_part(&module_source(source)));
                    let at = Some(Span::new(path, *lines));
                    c.add(format!("{pkg} IS Package"), at.clone());
                    c.add(format!("{m} REQUIRES {pkg}"), at.clone());
                    c.add(format!("{} INSTANTIATES {pkg}", Self::node(names, dir, Kind::Module, &b.name)), at);
                }
            }
        }
        if !link {
            return c;
        }
        let decls = self.declarations();
        let none = BTreeMap::new();
        for (path, file) in files() {
            let dir = parent(path);
            let m = names.module(path);
            let here = decls.get(dir).unwrap_or(&none);
            let callee = |call: &str| -> Option<String> {
                let calls = self.files.iter().filter(|(p, _)| parent(p) == dir).flat_map(|(_, f)| &f.blocks);
                let source = calls.filter(|b| b.kind == Kind::Module).find(|b| b.name == call)?.source.as_ref()?;
                called_dir(dir, &source.0).filter(|d| decls.contains_key(d.as_str()))
            };
            for b in &file.blocks {
                let from = Self::node(names, dir, b.kind, &b.name);
                let name_it = |c: &mut Claims, target: String, declared_in: &str, lines: Lines| {
                    if target != from {
                        c.add(format!("{from} REFERENCES {target}"), Some(Span::new(path, lines)));
                    }
                    if declared_in != path {
                        c.add(format!("{m} REQUIRES {target}"), Some(Span::new(path, lines)));
                    }
                };
                for (r, lines) in &b.refs {
                    let found: Option<(String, &str)> = match r {
                        Ref::Block(kind, name) => here.get(&(*kind, name.as_str())).map(|f| (Self::node(names, dir, *kind, name), *f)),
                        Ref::Named(root, Some(attr)) => {
                            let address = format!("{root}.{attr}");
                            [Kind::Resource, Kind::Provider].into_iter().find_map(|k| here.get(&(k, address.as_str())).map(|f| (Self::node(names, dir, k, &address), *f)))
                        }
                        Ref::Named(root, None) => here.get(&(Kind::Provider, root.as_str())).map(|f| (Self::node(names, dir, Kind::Provider, root), *f)),
                        Ref::Module(call, out) => {
                            if let Some(f) = here.get(&(Kind::Module, call.as_str())) {
                                name_it(&mut c, Self::node(names, dir, Kind::Module, call), f, *lines);
                            }
                            let Some(out) = out else { continue };
                            let Some(d) = callee(call) else { continue };
                            decls[d.as_str()].get(&(Kind::Output, out.as_str())).map(|f| (Self::node(names, &d, Kind::Output, out), *f))
                        }
                    };
                    if let Some((target, declared_in)) = found {
                        name_it(&mut c, target, declared_in, *lines);
                    }
                }
                if b.kind != Kind::Module {
                    continue;
                }
                let Some(d) = b.source.as_ref().and_then(|(s, _)| called_dir(dir, s)).filter(|d| decls.contains_key(d.as_str())) else { continue };
                c.add(format!("{from} INSTANTIATES {}", Self::module(names, &d)), b.source.as_ref().map(|(_, l)| Span::new(path, *l)));
                for (var, lines) in &b.sets {
                    if let Some(f) = decls[d.as_str()].get(&(Kind::Variable, var.as_str())) {
                        name_it(&mut c, Self::node(names, &d, Kind::Variable, var), f, *lines);
                    }
                }
            }
        }
        c
    }
}

/// Where each line of a text starts, to turn byte offsets into lines.
struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> LineIndex {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        LineIndex { starts }
    }

    fn line(&self, offset: usize) -> u32 {
        (self.starts.partition_point(|s| *s <= offset).saturating_sub(1)) as u32
    }

    /// The lines a span covers; the first line when it has none.
    fn of(&self, span: Option<Range<usize>>) -> Lines {
        match span {
            Some(r) => Lines::new(self.line(r.start), self.line(r.end.saturating_sub(1).max(r.start))),
            None => Lines::one(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &str = r#"terraform {
  required_providers {
    aws = { source = "hashicorp/aws", version = "~> 5.0" }
    random = "~> 3.0"
  }
}

provider "aws" {
  alias  = "east"
  region = var.region
}

locals {
  name = "${var.prefix}-logs"
  tags = { Name = local.name }
}

resource "aws_s3_bucket" "logs" {
  provider = aws.east
  bucket   = local.name
  tags     = local.tags
}

module "store" {
  source = "./modules/bucket"
  name   = aws_s3_bucket.logs.id
  count  = 1
}

module "vpc" {
  source  = "terraform-aws-modules/vpc/aws"
  version = "5.0.0"
}
"#;

    const OUTPUTS: &str = r#"output "arn" {
  value = module.store[0].arn
}

output "store_arn" {
  value = module.store.arn
}

output "bucket" {
  value = [for b in aws_s3_bucket.logs[*] : b.id]
}
"#;

    const VARIABLES: &str = "variable \"region\" {}\nvariable \"prefix\" {\n  default = \"acme\"\n}\n";

    const BUCKET: &str = "variable \"name\" {}\n\nresource \"aws_s3_bucket\" \"this\" {\n  bucket = var.name\n}\n\noutput \"arn\" {\n  value = aws_s3_bucket.this.arn\n}\n";

    fn findings() -> Findings {
        let files = [("main.tf", MAIN), ("outputs.tf", OUTPUTS), ("variables.tf", VARIABLES), ("modules/bucket/main.tf", BUCKET)];
        Findings { files: files.into_iter().map(|(p, t)| (p.to_string(), parse(t))).collect() }
    }

    #[test]
    fn blocks_are_named_by_their_address() {
        let f = parse(MAIN);
        let got: Vec<(Kind, &str, Lines)> = f.blocks.iter().map(|b| (b.kind, b.name.as_str(), b.lines)).collect();
        assert_eq!(
            got,
            [
                (Kind::Provider, "aws.east", Lines::new(7, 10)),
                (Kind::Local, "name", Lines::one(13)),
                (Kind::Local, "tags", Lines::one(14)),
                (Kind::Resource, "aws_s3_bucket.logs", Lines::new(17, 21)),
                (Kind::Module, "store", Lines::new(23, 27)),
                (Kind::Module, "vpc", Lines::new(29, 32)),
            ]
        );
        assert_eq!(f.providers, [("hashicorp/aws".to_string(), Lines::one(2)), ("hashicorp/random".to_string(), Lines::one(3))]);
        let bucket = &f.blocks[3];
        assert_eq!(
            bucket.refs,
            [
                (Ref::Named("aws".into(), Some("east".into())), Lines::one(18)),
                (Ref::Block(Kind::Local, "name".into()), Lines::one(19)),
                (Ref::Block(Kind::Local, "tags".into()), Lines::one(20)),
            ]
        );
        let store = &f.blocks[4];
        assert_eq!(store.source, Some(("./modules/bucket".to_string(), Lines::one(24))));
        assert_eq!(store.sets, [("name".to_string(), Lines::one(25))], "count sets no variable");
        assert_eq!(f.blocks[1].refs, [(Ref::Block(Kind::Variable, "prefix".into()), Lines::one(13))], "a template's interpolation is read");
    }

    #[test]
    fn indexes_splats_and_for_variables_end_a_reference() {
        let f = parse(OUTPUTS);
        assert_eq!(f.blocks[0].refs, [(Ref::Module("store".into(), None), Lines::one(1))], "an index ends the address");
        assert_eq!(f.blocks[1].refs, [(Ref::Module("store".into(), Some("arn".into())), Lines::one(5))]);
        assert_eq!(f.blocks[2].refs, [(Ref::Named("aws_s3_bucket".into(), Some("logs".into())), Lines::one(9)), (Ref::Named("b".into(), Some("id".into())), Lines::one(9))]);
        let meta = parse("resource \"x\" \"y\" {\n  a = path.module\n  b = count.index\n  c = each.key\n  d = terraform.workspace\n}\n");
        assert!(meta.blocks[0].refs.is_empty(), "{:?}", meta.blocks[0].refs);
    }

    #[test]
    fn a_file_that_does_not_parse_has_no_blocks() {
        let f = parse("resource \"x\" {\n  oops = \n");
        assert!(f.blocks.is_empty());
        assert_eq!(f.last, 1);
    }

    #[test]
    fn sources_are_one_name_each() {
        assert_eq!(provider_source("registry.terraform.io/HashiCorp/AWS"), "hashicorp/aws");
        assert_eq!(module_source("git::https://github.com/acme/modules.git//vpc?ref=v1.2.0"), "github.com/acme/modules//vpc");
        assert_eq!(module_source("git@github.com:acme/modules.git"), "github.com/acme/modules");
        assert_eq!(module_source("terraform-aws-modules/vpc/aws"), "terraform-aws-modules/vpc/aws");
        assert_eq!(called_dir("infra/app", "../modules/x").as_deref(), Some("infra/modules/x"));
        assert_eq!(called_dir("", "./m//sub").as_deref(), Some("m"));
        assert_eq!(called_dir("", "../outside"), None);
        assert_eq!(called_dir("", "hashicorp/consul/aws"), None);
    }

    #[test]
    fn module_dirs_are_what_calls_take_modules_from() {
        let texts = [("infra/main.tf".to_string(), MAIN.to_string())];
        let got = module_dirs(texts.iter().map(|(f, t)| (f, t.as_str())));
        assert_eq!(got, [("infra".to_string(), "infra/modules/bucket".to_string())].into());
    }

    #[test]
    fn a_tree_declares_its_blocks_and_links_what_they_name() {
        let f = findings();
        let revs: crate::Revs = f.files.keys().map(|p| (p.clone(), (format!("mod:t/{p}"), "f1".to_string()))).collect();
        let names = Names::new("t", crate::Language::Terraform);
        let all: BTreeSet<String> = f.files.keys().cloned().collect();
        let declared = f.declared(&names, &all).render(&revs);
        let linked = f.linked(&names, &all).render(&revs);
        for want in [
            "mod:t/main.tf IS Module @src:mod:t/main.tf@f1#L1-L33",
            "tfmod:t/. IS TerraformModule @src:mod:t/main.tf@f1#L1-L33",
            "mod:t/main.tf PART-OF tfmod:t/. @src:mod:t/main.tf@f1#L1-L33",
            "tfres:t/.#aws_s3_bucket.logs IS TerraformResource @src:mod:t/main.tf@f1#L18-L22",
            "mod:t/main.tf PROVIDES tfres:t/.#aws_s3_bucket.logs @src:mod:t/main.tf@f1#L18-L22",
            "tfres:t/.#aws_s3_bucket.logs PART-OF tfmod:t/. @src:mod:t/main.tf@f1#L18-L22",
            "tfprov:t/.#aws.east IS TerraformProvider @src:mod:t/main.tf@f1#L8-L11",
            "pkg:terraform/hashicorp/aws IS Package @src:mod:t/main.tf@f1#L3-L3",
            "mod:t/main.tf REQUIRES pkg:terraform/hashicorp/aws @src:mod:t/main.tf@f1#L3-L3",
            "tfcall:t/.#vpc INSTANTIATES pkg:terraform/terraform-aws-modules/vpc/aws @src:mod:t/main.tf@f1#L31-L31",
            "tfmod:t/modules/bucket IS TerraformModule @src:mod:t/modules/bucket/main.tf@f1#L1-L9",
        ] {
            assert!(declared.lines().any(|l| l == want), "missing {want} in\n{declared}");
        }
        for want in [
            "tfres:t/.#aws_s3_bucket.logs REFERENCES tfprov:t/.#aws.east @src:mod:t/main.tf@f1#L19-L19",
            "tfres:t/.#aws_s3_bucket.logs REFERENCES tflocal:t/.#name @src:mod:t/main.tf@f1#L20-L20",
            "tfprov:t/.#aws.east REFERENCES tfvar:t/.#region @src:mod:t/main.tf@f1#L10-L10",
            "mod:t/main.tf REQUIRES tfvar:t/.#region @src:mod:t/main.tf@f1#L10-L10",
            "tfcall:t/.#store INSTANTIATES tfmod:t/modules/bucket @src:mod:t/main.tf@f1#L25-L25",
            "tfcall:t/.#store REFERENCES tfvar:t/modules/bucket#name @src:mod:t/main.tf@f1#L26-L26",
            "mod:t/main.tf REQUIRES tfvar:t/modules/bucket#name @src:mod:t/main.tf@f1#L26-L26",
            "tfout:t/.#store_arn REFERENCES tfcall:t/.#store @src:mod:t/outputs.tf@f1#L6-L6",
            "tfout:t/.#store_arn REFERENCES tfout:t/modules/bucket#arn @src:mod:t/outputs.tf@f1#L6-L6",
            "mod:t/outputs.tf REQUIRES tfres:t/.#aws_s3_bucket.logs @src:mod:t/outputs.tf@f1#L10-L10",
            "tfout:t/modules/bucket#arn REFERENCES tfres:t/modules/bucket#aws_s3_bucket.this @src:mod:t/modules/bucket/main.tf@f1#L8-L8",
        ] {
            assert!(linked.lines().any(|l| l == want), "missing {want} in\n{linked}");
        }
        assert!(!linked.contains("REQUIRES tflocal:t/.#name"), "a block of the same file is no requirement of it:\n{linked}");
        assert!(!linked.contains("#b.id"), "a for expression's variable names no block:\n{linked}");
        assert!(!linked.contains("REFERENCES tfvar:t/.#prefix @src:mod:t/variables.tf"), "{linked}");
        let one: BTreeSet<String> = ["outputs.tf".to_string()].into();
        assert!(f.linked(&names, &one).render(&revs).lines().all(|l| l.contains("@src:mod:t/outputs.tf")), "a pass reports only its own files' claims");
        assert_eq!(f.claims(&names).render(&revs).lines().count(), declared.lines().count() + linked.lines().count());
    }
}
