//! The dialect in scope: what each name is declared as, read from the
//! declaration claims of the kernel and of dialect files.
//!
//! The kernel's meta-relations say what a relation is: `IS Relation`, its
//! gloss, `DOMAIN`, `RANGE`, `ADMITS`, `ASSERTED-BY`, `INVERSE`, `ALIAS`,
//! `RENAMED-TO`, `DEPRECATES`, and a type's `EXTENDS`. A node's `IS` claims
//! give its types, which the domain and range checks read.

use std::collections::{BTreeMap, BTreeSet};

use lsp_types::{Range, Url};
use taggart_model::Term;
use taggart_syntax::editor::{Parsed, Role};

use crate::line_index::LineIndex;

/// Where a name is declared: the subject of the first claim that says what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    pub uri: Url,
    pub range: Range,
    /// The header line of the declaring block, for hovers.
    pub line: String,
}

#[derive(Clone, Debug, Default)]
pub struct Decl {
    pub name: String,
    /// The types it `IS`: `Relation`, `Type`, `Attribute`, `Module`, ...
    pub kinds: BTreeSet<String>,
    pub gloss: Option<String>,
    pub domain: Vec<String>,
    pub range: Vec<String>,
    pub admits: Vec<String>,
    /// Who may assert it, and at which `@modality:`.
    pub asserted_by: Vec<(String, Option<String>)>,
    pub extends: Vec<String>,
    pub inverse: Option<String>,
    pub alias_of: Option<String>,
    pub renamed_to: Option<String>,
    pub deprecated_by: Vec<String>,
    pub site: Option<Site>,
}

impl Decl {
    pub fn is_relation(&self) -> bool {
        self.kinds.contains("Relation") || self.kinds.contains("Attribute")
    }

    pub fn is_attribute(&self) -> bool {
        self.kinds.contains("Attribute")
    }

    pub fn is_type(&self) -> bool {
        self.kinds.contains("Type")
    }

    fn is_empty(&self) -> bool {
        self.kinds.is_empty()
            && self.gloss.is_none()
            && self.domain.is_empty()
            && self.range.is_empty()
            && self.admits.is_empty()
            && self.asserted_by.is_empty()
            && self.extends.is_empty()
            && self.inverse.is_none()
            && self.alias_of.is_none()
            && self.renamed_to.is_none()
            && self.deprecated_by.is_empty()
    }

    fn merge(&mut self, other: &Decl) {
        self.kinds.extend(other.kinds.iter().cloned());
        self.gloss = self.gloss.take().or_else(|| other.gloss.clone());
        for (mine, theirs) in [
            (&mut self.domain, &other.domain),
            (&mut self.range, &other.range),
            (&mut self.admits, &other.admits),
            (&mut self.extends, &other.extends),
            (&mut self.deprecated_by, &other.deprecated_by),
        ] {
            for t in theirs {
                if !mine.contains(t) {
                    mine.push(t.clone());
                }
            }
        }
        for a in &other.asserted_by {
            if !self.asserted_by.contains(a) {
                self.asserted_by.push(a.clone());
            }
        }
        self.inverse = self.inverse.take().or_else(|| other.inverse.clone());
        self.alias_of = self.alias_of.take().or_else(|| other.alias_of.clone());
        self.renamed_to = self.renamed_to.take().or_else(|| other.renamed_to.clone());
        self.site = self.site.take().or_else(|| other.site.clone());
    }
}

/// Names declared by one text, or by several merged in priority order.
#[derive(Clone, Debug, Default)]
pub struct Dialect {
    decls: BTreeMap<String, Decl>,
}

fn object_name(t: &Term) -> String {
    match t {
        Term::Node(n) => n.clone(),
        other => other.canonical(),
    }
}

impl Dialect {
    /// The declarations in claim text parsed at `offset` (0 for a whole file)
    /// into `index`'s text; `map` turns a parsed offset into a file offset.
    pub fn read(uri: &Url, index: &LineIndex, parsed: &Parsed, map: &dyn Fn(u32) -> u32) -> Dialect {
        let mut d = Dialect::default();
        let subject_site = |block: usize| -> Option<Site> {
            let t = parsed.terms.iter().find(|t| t.block == block && t.entry.is_none() && t.role == Role::Subject)?;
            let (start, end) = (map(t.start), map(t.end));
            let line = index.line_of(start);
            let text = index.text()[index.line_start(line) as usize..index.line_end(line) as usize].trim().to_string();
            Some(Site { uri: uri.clone(), range: index.range(start, end), line: text })
        };
        for pc in parsed.document.claims() {
            let c = &pc.claim;
            let Term::Node(subject) = &c.subject else { continue };
            if c.negated {
                continue;
            }
            let object = object_name(&c.object);
            let entry = d.decls.entry(subject.clone()).or_insert_with(|| Decl { name: subject.clone(), ..Decl::default() });
            match c.relation.as_str() {
                "IS" => {
                    entry.kinds.insert(object.clone());
                    if entry.site.is_none() {
                        entry.site = subject_site(pc.block as usize);
                    }
                }
                "EXTENDS" => entry.extends.push(object),
                "DOMAIN" => entry.domain.push(object),
                "RANGE" => entry.range.push(object),
                "ADMITS" => entry.admits.push(object),
                "INVERSE" => entry.inverse = Some(object),
                "ALIAS" => {
                    entry.alias_of = Some(object);
                    if entry.site.is_none() {
                        entry.site = subject_site(pc.block as usize);
                    }
                }
                "RENAMED-TO" => entry.renamed_to = Some(object),
                "ASSERTED-BY" => {
                    let modality = c.contexts.iter().find(|(k, _)| k == "modality").map(|(_, v)| v.clone());
                    entry.asserted_by.push((object, modality));
                }
                "DEPRECATES" => {
                    let target = d.decls.entry(object.clone()).or_insert_with(|| Decl { name: object, ..Decl::default() });
                    target.deprecated_by.push(subject.clone());
                }
                "gloss" if c.via_has => {
                    if let Some(text) = c.object.literal_text() {
                        entry.gloss.get_or_insert(text);
                    }
                }
                _ => {}
            }
        }
        d.decls.retain(|_, decl| !decl.is_empty());
        d
    }

    /// Merges `other` under `self`: what `self` says wins, and lists join.
    pub fn absorb(&mut self, other: &Dialect) {
        for (name, decl) in &other.decls {
            match self.decls.get_mut(name) {
                Some(mine) => mine.merge(decl),
                None => {
                    self.decls.insert(name.clone(), decl.clone());
                }
            }
        }
    }

    /// Whether it declares a relation, an attribute or a type, as a
    /// dialect or kernel does, rather than only saying what nodes are.
    pub fn declares_vocabulary(&self) -> bool {
        self.decls.values().any(|d| d.is_relation() || d.is_attribute() || d.is_type())
    }

    pub fn get(&self, name: &str) -> Option<&Decl> {
        self.decls.get(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.decls.keys().map(String::as_str)
    }

    /// The relation `name` reads as: itself, or what it is an alias of.
    pub fn relation(&self, name: &str) -> Option<&Decl> {
        let mut decl = self.decls.get(name)?;
        for _ in 0..8 {
            if decl.is_relation() {
                return Some(decl);
            }
            decl = self.decls.get(decl.alias_of.as_deref()?)?;
        }
        None
    }

    pub fn is_type(&self, name: &str) -> bool {
        self.decls.get(name).is_some_and(Decl::is_type)
    }

    /// Relation names in scope, aliases included.
    pub fn relations(&self) -> impl Iterator<Item = &Decl> {
        self.decls.values().filter(|d| d.is_relation() || (d.alias_of.is_some() && self.relation(&d.name).is_some()))
    }

    /// `ty` and every type it extends, and `Thing`.
    pub fn supertypes(&self, ty: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut todo = vec![ty.to_string()];
        while let Some(t) = todo.pop() {
            if let Some(d) = self.decls.get(&t) {
                todo.extend(d.extends.iter().filter(|e| !out.contains(*e) && **e != t).cloned());
            }
            out.insert(t);
        }
        out.insert("Thing".to_string());
        out
    }

    /// The types a node is known to have, with their supertypes; empty if
    /// nothing in scope says what it is.
    pub fn types_of(&self, node: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        if let Some(d) = self.decls.get(node) {
            for k in &d.kinds {
                out.extend(self.supertypes(k));
            }
        }
        out
    }

    /// Whether a node of these types fits a relation's `DOMAIN` or `RANGE`
    /// list. An empty list, or a node of no known type, fits.
    pub fn fits(&self, types: &BTreeSet<String>, wanted: &[String]) -> bool {
        wanted.is_empty() || types.is_empty() || wanted.iter().any(|w| types.contains(w))
    }

    /// The declared relation closest in spelling to `verb`, if any is close.
    pub fn nearest_relation(&self, verb: &str) -> Option<&str> {
        let limit = (verb.len() / 3).max(1);
        self.relations()
            .map(|d| (distance(verb, &d.name), d.name.as_str()))
            .filter(|(n, _)| *n <= limit)
            .min()
            .map(|(_, name)| name)
    }
}

/// Levenshtein distance over bytes; names are ASCII.
fn distance(a: &str, b: &str) -> usize {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, &x) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, &y) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = if x == y { prev } else { 1 + prev.min(row[j]).min(row[j + 1]) };
            prev = cur;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialect(text: &str) -> Dialect {
        let uri = Url::parse("file:///d.tg").unwrap();
        Dialect::read(&uri, &LineIndex::new(text), &taggart_syntax::editor::parse(text), &|o| o)
    }

    #[test]
    fn declarations_say_what_a_relation_is() {
        let d = dialect(
            "REQUIRES MUST IS Relation\n  HAS gloss: \"needs\"\n  DOMAIN Module\n  RANGE Capability\n  ADMITS observed, MUST\nNEEDS MUST ALIAS REQUIRES\nREQUIRES MUST ASSERTED-BY extractor:lsp @modality:observed\nModule MUST IS Type\nModule MUST EXTENDS Scope\nmod:a IS Module\n",
        );
        let r = d.relation("NEEDS").unwrap();
        assert_eq!(r.name, "REQUIRES");
        assert_eq!(r.gloss.as_deref(), Some("needs"));
        assert_eq!((r.domain.as_slice(), r.range.as_slice()), (&["Module".to_string()][..], &["Capability".to_string()][..]));
        assert_eq!(r.admits, ["observed", "MUST"]);
        assert_eq!(r.asserted_by, [("extractor:lsp".to_string(), Some("observed".to_string()))]);
        assert_eq!(r.site.as_ref().unwrap().range.start, lsp_types::Position { line: 0, character: 0 });
        assert!(d.types_of("mod:a").contains("Scope"));
        assert!(d.fits(&d.types_of("mod:a"), &["Module".into()]));
        assert!(!d.fits(&d.types_of("mod:a"), &["Capability".into()]));
        assert_eq!(d.nearest_relation("REQUIRE"), Some("REQUIRES"));
        assert_eq!(d.nearest_relation("ZZZZZZ"), None);
    }
}
