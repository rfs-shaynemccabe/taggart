//! What declarations mean to the core: relations, types, grants, hooks, laws,
//! and confront cells, computed from claims.
//!
//! These read claims through a [`ClaimView`]: the live store at the head, or
//! the parsed kernel text during bootstrap, before anything is keyed.

use std::collections::{BTreeMap, BTreeSet};

use taggart_model::io::Cell;
use taggart_model::query::{GrantInfo, OwnerInfo, RelationInfo, SourceInfo};
use taggart_model::{Claim, ClaimId, Class, Modality, Term, STORE_SCOPE};

use crate::pin::Pin;

pub trait ClaimView {
    /// Usable claims whose subject is `node`. Relations are canonical.
    fn about(&self, node: &str) -> Vec<(Option<ClaimId>, Claim)>;
    /// [`ClaimView::about`] for one canonical relation (or attribute name),
    /// which a view may find without reading the node's other claims.
    fn about_relation(&self, node: &str, relation: &str) -> Vec<(Option<ClaimId>, Claim)> {
        self.about(node).into_iter().filter(|(_, c)| c.relation == relation).collect()
    }
    /// Usable claims with this canonical relation.
    fn with_relation(&self, relation: &str) -> Vec<(Option<ClaimId>, Claim)>;
    /// Usable claims with this canonical relation whose object is the node
    /// `object`, never `HAS` attributes. A view may find them through an index
    /// on the key's object, which differs from the claim's object only for a
    /// subtree scope (`path:x/**` keys as `path:x/`); no type, relation, `Law`
    /// or `Hook` is one.
    fn with_object(&self, relation: &str, object: &str) -> Vec<(Option<ClaimId>, Claim)> {
        self.with_relation(relation).into_iter().filter(|(_, c)| has_object(c, object)).collect()
    }
    /// The log position of a claim's latest live assertion. `None` for a
    /// claim not committed yet, which is newer than any that is.
    fn asserted(&self, _id: &ClaimId) -> Option<u64> {
        None
    }
    /// [`types`] of `node`: from a cache the view keeps, else `compute()`d.
    /// A view with claims on top of another must not answer from the other's
    /// cache. Only answers that read claim text and liveness may be cached:
    /// a belief series grows without a generation change, so nothing that
    /// reads [`ClaimView::asserted`] (such as [`latest_attr`]) can be.
    fn memo_types(&self, _node: &str, compute: &dyn Fn() -> Vec<String>) -> Vec<String> {
        compute()
    }
    /// [`relation_info`] of `name`, cached on the same terms as [`ClaimView::memo_types`].
    fn memo_relation(&self, _name: &str, compute: &dyn Fn() -> Option<RelationInfo>) -> Option<RelationInfo> {
        compute()
    }
    /// The nodes some `MUST IS Law` claim declares, cached on the same terms
    /// as [`ClaimView::memo_types`]; they are read from the claims about [`LAW`].
    fn memo_law_labels(&self, compute: &dyn Fn() -> Vec<String>) -> Vec<String> {
        compute()
    }
    /// The laws `label` declares, cached on the same terms as
    /// [`ClaimView::memo_types`]; they are read from the claims whose subject
    /// is `label`.
    fn memo_law(&self, _label: &str, compute: &dyn Fn() -> Result<Vec<LawDef>, String>) -> Result<Vec<LawDef>, String> {
        compute()
    }
}

/// Whether `c` is a relation claim (not `HAS`) whose object is the node `object`.
pub(crate) fn has_object(c: &Claim, object: &str) -> bool {
    !c.via_has && matches!(c.object, Term::Node(_)) && c.object_id() == object
}

/// The parsed kernel, during bootstrap.
pub struct BootView<'a>(pub &'a [Claim]);

impl ClaimView for BootView<'_> {
    fn about(&self, node: &str) -> Vec<(Option<ClaimId>, Claim)> {
        self.0.iter().filter(|c| c.subject_id() == node && !c.negated).map(|c| (None, c.clone())).collect()
    }

    fn with_relation(&self, relation: &str) -> Vec<(Option<ClaimId>, Claim)> {
        self.0.iter().filter(|c| c.relation == relation && !c.negated).map(|c| (None, c.clone())).collect()
    }
}

/// A view with more claims on top: the store during an install, with the
/// batch's claims that are not committed yet.
pub struct Layered<'a>(pub &'a dyn ClaimView, pub &'a [Claim]);

impl ClaimView for Layered<'_> {
    fn about(&self, node: &str) -> Vec<(Option<ClaimId>, Claim)> {
        let mut out = self.0.about(node);
        out.extend(BootView(self.1).about(node));
        out
    }

    fn about_relation(&self, node: &str, relation: &str) -> Vec<(Option<ClaimId>, Claim)> {
        let mut out = self.0.about_relation(node, relation);
        out.extend(BootView(self.1).about_relation(node, relation));
        out
    }

    fn with_relation(&self, relation: &str) -> Vec<(Option<ClaimId>, Claim)> {
        let mut out = self.0.with_relation(relation);
        out.extend(BootView(self.1).with_relation(relation));
        out
    }

    fn with_object(&self, relation: &str, object: &str) -> Vec<(Option<ClaimId>, Claim)> {
        let mut out = self.0.with_object(relation, object);
        out.extend(BootView(self.1).with_object(relation, object));
        out
    }

    fn asserted(&self, id: &ClaimId) -> Option<u64> {
        self.0.asserted(id)
    }
}

/// `MUST` claims about a node: declarations.
pub fn declarations(view: &dyn ClaimView, node: &str) -> Vec<Claim> {
    view.about(node).into_iter().map(|(_, c)| c).filter(|c| c.modality == Modality::Must && !c.negated).collect()
}

/// The values of `HAS name:` among claims.
pub fn attr<'a>(claims: &'a [Claim], name: &str) -> Vec<&'a Term> {
    claims.iter().filter(|c| c.via_has && c.relation == name).map(|c| &c.object).collect()
}

/// A term as plain text: a literal's content or a node's name.
pub fn text(term: &Term) -> String {
    term.literal_text().unwrap_or_else(|| term.canonical())
}

pub fn attr_text(claims: &[Claim], name: &str) -> Option<String> {
    attr(claims, name).first().map(|t| text(t))
}

/// `attr_text(&declarations(view, node), name)`, reading only that attribute.
pub fn declared_attr(view: &dyn ClaimView, node: &str, name: &str) -> Option<String> {
    let decls: Vec<Claim> =
        view.about_relation(node, name).into_iter().map(|(_, c)| c).filter(|c| c.modality == Modality::Must && !c.negated).collect();
    attr_text(&decls, name)
}

/// The most recently asserted `node MUST HAS name:` value. A re-pin appends
/// a new value rather than replacing the old one, from another install as
/// easily as the same one, so the newest is current (ARCHITECTURE 4.9: the claim
/// history is the lockfile).
pub fn latest_attr(view: &dyn ClaimView, node: &str, name: &str) -> Option<String> {
    view.about_relation(node, name)
        .into_iter()
        .enumerate()
        .filter(|(_, (_, c))| c.modality == Modality::Must && !c.negated && c.via_has && c.relation == name)
        .max_by_key(|(i, (id, _))| (id.as_ref().and_then(|id| view.asserted(id)).unwrap_or(u64::MAX), *i))
        .map(|(_, (_, c))| text(&c.object))
}

/// Every usable `node HAS name: v`, at any modality, as text.
pub fn attr_values(view: &dyn ClaimView, node: &str, name: &str) -> Vec<String> {
    view.about_relation(node, name).into_iter().filter(|(_, c)| c.via_has && c.relation == name).map(|(_, c)| text(&c.object)).collect()
}

fn attr_true(claims: &[Claim], name: &str) -> bool {
    attr_text(claims, name).is_some_and(|v| v == "true")
}

/// The relation properties among declarations (`HAS property: functional`).
pub fn properties(claims: &[Claim]) -> Vec<String> {
    attr(claims, "property").into_iter().map(text).collect()
}

/// Objects of `verb` claims among `claims`.
fn objects(claims: &[Claim], verb: &str) -> Vec<String> {
    claims.iter().filter(|c| !c.via_has && c.relation == verb).map(|c| c.object_id()).collect()
}

pub fn relation_info(view: &dyn ClaimView, name: &str) -> Option<RelationInfo> {
    view.memo_relation(name, &|| relation_info_at(view, name, 0))
}

fn relation_info_at(view: &dyn ClaimView, name: &str, depth: usize) -> Option<RelationInfo> {
    let decls = declarations(view, name);
    if decls.is_empty() {
        return None;
    }
    let renamed = objects(&decls, "RENAMED-TO");
    if let Some(target) = objects(&decls, "ALIAS").first().or(renamed.first()) {
        if depth < 8 {
            let mut info = relation_info_at(view, target, depth + 1)?;
            info.name = name.to_string();
            info.deprecated |= !renamed.is_empty() || deprecated(view, name);
            return Some(info);
        }
    }
    let is = objects(&decls, "IS");
    let attribute = is.iter().any(|t| t == "Attribute");
    let declared = attribute || is.iter().any(|t| t == "Relation");
    if !declared {
        return None;
    }
    let mut key_contexts: Vec<String> = attr(&decls, "key-context").into_iter().map(text).collect();
    key_contexts.push("kernel".into());
    key_contexts.sort();
    key_contexts.dedup();
    let props = properties(&decls);
    Some(RelationInfo {
        name: name.to_string(),
        canonical: name.to_string(),
        declared,
        attribute,
        functional: props.iter().any(|p| p == "functional"),
        domain: objects(&decls, "DOMAIN"),
        range: objects(&decls, "RANGE"),
        admits: objects(&decls, "ADMITS").iter().filter_map(|m| Modality::from_name(m)).collect(),
        key_contexts,
        closed_world: props.iter().any(|p| p == "closed-world"),
        verdict: attr_true(&decls, "verdict"),
        deprecated: deprecated(view, name),
        transitive: props.iter().any(|p| p == "transitive"),
        acyclic: props.iter().any(|p| p == "acyclic"),
        inherits_down: props.iter().any(|p| p == "inherits_down"),
        along: attr_text(&decls, "along"),
        inverse: view_of(view, name, &decls),
    })
}

/// The relation this one is a read-only view of: its `INVERSE` partner, when
/// the partner admits modalities and this one admits none.
fn view_of(view: &dyn ClaimView, name: &str, decls: &[Claim]) -> Option<String> {
    if !objects(decls, "ADMITS").is_empty() {
        return None;
    }
    let declared_by_partner = view
        .with_object("INVERSE", name)
        .into_iter()
        .filter(|(_, c)| c.modality == Modality::Must)
        .map(|(_, c)| c.subject_id());
    objects(decls, "INVERSE")
        .into_iter()
        .chain(declared_by_partner)
        .find(|p| p != name && !objects(&declarations(view, p), "ADMITS").is_empty())
}

/// What `node` reaches along `relation`, nearest first: the whole chain when
/// the relation is transitive, one step otherwise. Only observed and `MUST`
/// claims count, so a hypothesis never moves a node in a hierarchy.
pub fn ancestors(view: &dyn ClaimView, node: &str, relation: &str) -> Vec<String> {
    let relation = canonical(view, relation);
    let transitive = relation_info(view, &relation).is_some_and(|i| i.transitive);
    let mut out: Vec<String> = Vec::new();
    let mut frontier = std::collections::VecDeque::from([node.to_string()]);
    while let Some(n) = frontier.pop_front() {
        for (_, c) in view.about_relation(&n, &relation) {
            let established = matches!(c.modality, Modality::Observed | Modality::Must);
            if c.via_has || c.relation != relation || !established || !matches!(c.object, Term::Node(_)) {
                continue;
            }
            let o = c.object_id();
            if o != node && !out.contains(&o) {
                out.push(o.clone());
                if transitive {
                    frontier.push_back(o);
                }
            }
        }
    }
    out
}

/// Who `MUST OWNS` the scope, nearest first: the scope itself, the scopes it
/// inherits from along `OWNS`'s `HAS along:` (when `OWNS` is `inherits_down`),
/// then `store`, which is above every scope.
pub fn owners(view: &dyn ClaimView, scope: &str) -> Vec<OwnerInfo> {
    let mut scopes = vec![scope.to_string()];
    if let Some(along) = relation_info(view, "OWNS").filter(|i| i.inherits_down).and_then(|i| i.along) {
        scopes.extend(ancestors(view, scope, &along));
    }
    if !scopes.iter().any(|s| s == STORE_SCOPE) {
        scopes.push(STORE_SCOPE.to_string());
    }
    let owns: Vec<(Option<ClaimId>, Claim)> = view
        .with_relation("OWNS")
        .into_iter()
        .filter(|(_, c)| c.modality == Modality::Must && !c.negated && !c.via_has)
        .collect();
    scopes
        .iter()
        .flat_map(|s| {
            owns.iter().filter(move |(_, c)| &c.object_id() == s).map(move |(id, c)| OwnerInfo {
                principal: c.subject_id(),
                scope: s.clone(),
                claim: id.clone(),
            })
        })
        .collect()
}

/// What a source declares: the source's own declaration wins over a type's.
pub fn source_info(view: &dyn ClaimView, source: &str) -> SourceInfo {
    let chain: Vec<String> = std::iter::once(source.to_string()).chain(types(view, source)).collect();
    let first = |name: &str| chain.iter().find_map(|n| declared_attr(view, n, name));
    let acts_for = declared_attr(view, source, "acts-for");
    let principal = if chain.iter().any(|t| t == "Principal") {
        Some(source.to_string())
    } else {
        declared_attr(view, source, "principal").or_else(|| acts_for.clone())
    };
    SourceInfo {
        deterministic: deterministic(view, source),
        anchor: first("anchor"),
        acts_for,
        implementation: chain.iter().find_map(|n| latest_attr(view, n, "implementation")),
        principal,
    }
}

/// Some kernel `MUST DEPRECATES name`.
fn deprecated(view: &dyn ClaimView, name: &str) -> bool {
    view.with_object("DEPRECATES", name).into_iter().any(|(_, c)| c.modality == Modality::Must && !c.negated)
}

pub fn canonical(view: &dyn ClaimView, relation: &str) -> String {
    relation_info(view, relation).map(|i| i.canonical).unwrap_or_else(|| relation.to_string())
}

/// The top type: every node with a type is a `Thing`.
pub const THING: &str = "Thing";

/// Every type a node is an instance of, with supertypes and `Thing`, sorted.
pub fn types(view: &dyn ClaimView, node: &str) -> Vec<String> {
    view.memo_types(node, &|| types_uncached(view, node))
}

fn types_uncached(view: &dyn ClaimView, node: &str) -> Vec<String> {
    let mut direct: Vec<String> = view
        .about_relation(node, "IS")
        .into_iter()
        .filter(|(_, c)| !c.via_has && c.relation == "IS" && matches!(c.object, Term::Node(_)))
        .map(|(_, c)| c.object_id())
        .collect();
    if node.starts_with("$sha256:") {
        direct.push("Claim".into());
    }
    let mut out = BTreeSet::new();
    while let Some(t) = direct.pop() {
        if out.insert(t.clone()) {
            direct.extend(objects(&declarations(view, &t), "EXTENDS"));
        }
    }
    if !out.is_empty() {
        out.insert(THING.to_string());
    }
    out.into_iter().collect()
}

/// `ty` and every type that reaches it through `MUST EXTENDS`.
pub fn subtypes(view: &dyn ClaimView, ty: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::from([ty.to_string()]);
    let mut frontier = vec![ty.to_string()];
    while let Some(t) = frontier.pop() {
        for (_, c) in view.with_object("EXTENDS", &t) {
            let sub = c.subject_id();
            if c.modality == Modality::Must && !c.negated && out.insert(sub.clone()) {
                frontier.push(sub);
            }
        }
    }
    out
}

/// The subjects of `IS` claims that [`types`] makes instances of `ty`,
/// without walking each one's hierarchy.
pub fn instances(view: &dyn ClaimView, ty: &str) -> BTreeSet<String> {
    let of = subtypes(view, ty);
    let claim = of.contains("Claim");
    if ty != THING && !claim {
        return of.iter().flat_map(|t| view.with_object("IS", t)).map(|(_, c)| c.subject_id()).collect();
    }
    // Every typed node is a `Thing`, and every `$sha256:` node a `Claim`.
    view.with_relation("IS")
        .into_iter()
        .filter(|(_, c)| {
            let typed = matches!(c.object, Term::Node(_));
            let sha = c.subject_id().starts_with("$sha256:");
            !c.via_has && ((typed && (ty == THING || of.contains(&c.object_id()))) || (sha && (claim || ty == THING)))
        })
        .map(|(_, c)| c.subject_id())
        .collect()
}

pub fn extends(view: &dyn ClaimView, a: &str, b: &str) -> bool {
    if b == THING {
        return true;
    }
    let mut stack = vec![a.to_string()];
    let mut seen = BTreeSet::new();
    while let Some(t) = stack.pop() {
        if t == b {
            return true;
        }
        if seen.insert(t.clone()) {
            stack.extend(objects(&declarations(view, &t), "EXTENDS"));
        }
    }
    false
}

/// The principal that `MUST OWNS store`.
pub fn owner(view: &dyn ClaimView) -> Option<String> {
    view.with_relation("OWNS")
        .into_iter()
        .find(|(_, c)| c.modality == Modality::Must && c.object == Term::node(STORE_SCOPE))
        .map(|(_, c)| c.subject_id())
}

/// A source is deterministic if it, or a type it is an instance of, says so.
pub fn deterministic(view: &dyn ClaimView, source: &str) -> bool {
    std::iter::once(source.to_string())
        .chain(types(view, source))
        .any(|n| declared_attr(view, &n, "deterministic").is_some_and(|v| v == "true"))
}

/// The relations an extractor reports closed-world.
pub fn emits(view: &dyn ClaimView, extractor: &str) -> Vec<String> {
    view.about_relation(extractor, "EMITS")
        .into_iter()
        .filter(|(_, c)| c.modality == Modality::Must && !c.negated && !c.via_has)
        .map(|(_, c)| canonical(view, &c.object_id()))
        .collect()
}

/// `R MUST ASSERTED-BY grantee @modality:m` claims for a canonical relation.
pub fn explicit_grants(view: &dyn ClaimView, relation: &str) -> Vec<GrantInfo> {
    view.with_relation("ASSERTED-BY")
        .into_iter()
        .filter(|(_, c)| c.modality == Modality::Must && canonical(view, &c.subject_id()) == relation)
        .map(|(_, c)| GrantInfo {
            grantee: c.object_id(),
            modality: c.context("modality").and_then(Modality::from_name).unwrap_or(Modality::Observed),
            implicit: false,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookKind {
    Computing,
    Verdict,
    Table,
    /// Fires after commit; producers bind to it, never laws (N14).
    Effect,
}

impl HookKind {
    pub fn name(self) -> &'static str {
        match self {
            HookKind::Computing => "computing",
            HookKind::Verdict => "verdict",
            HookKind::Table => "table",
            HookKind::Effect => "effect",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookDef {
    pub name: String,
    pub kind: HookKind,
    pub before: Vec<String>,
}

/// The hooks the root kernel declares. A plug-in cannot add one (N10).
pub fn hooks(view: &dyn ClaimView, root: &str) -> Result<BTreeMap<String, HookDef>, String> {
    let mut out = BTreeMap::new();
    for (_, c) in view.with_object("IS", "Hook") {
        if c.modality != Modality::Must || c.context("kernel") != Some(root) {
            continue;
        }
        let name = c.subject_id();
        let decls = declarations(view, &name);
        let kind = match attr_text(&decls, "kind").as_deref() {
            Some("computing") => HookKind::Computing,
            Some("verdict") => HookKind::Verdict,
            Some("table") => HookKind::Table,
            Some("effect") => HookKind::Effect,
            other => return Err(format!("hook {name} has no known kind ({other:?})")),
        };
        let before = attr(&decls, "before").into_iter().map(text).collect();
        out.insert(name.clone(), HookDef { name, kind, before });
    }
    Ok(out)
}

/// Which writes a law applies to (`HAS matches:`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Matcher {
    All,
    /// `writes using R`: writes of canonical relation R.
    Using(String),
    /// `writes by S`: writes by source S, or by a source of type S.
    By(String),
    /// `became stale: R, ...`: `became stale` events for derived nodes of
    /// these recipes (kernel/generative). It selects no write.
    Stale(Vec<String>),
}

impl Matcher {
    pub fn parse(text: &str) -> Result<Matcher, String> {
        if let Some(recipes) = text.trim().strip_prefix("became stale:") {
            let recipes: Vec<String> = recipes.split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
            if recipes.is_empty() {
                return Err(format!("`{text}` names no recipe"));
            }
            return Ok(Matcher::Stale(recipes));
        }
        let words: Vec<&str> = text.split_whitespace().collect();
        match words.as_slice() {
            ["all"] => Ok(Matcher::All),
            ["writes", "using", r] => Ok(Matcher::Using(r.to_string())),
            ["writes", "by", s] => Ok(Matcher::By(s.to_string())),
            _ => Err(format!("`{text}` is not a matcher (`all`, `writes using R`, `writes by S`, `became stale: R, ...`)")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct LawDef {
    pub label: String,
    pub hook: String,
    pub part: Option<String>,
    pub stratum: i64,
    pub pin: Result<Pin, String>,
    pub reads: Vec<String>,
    pub matches: Vec<Matcher>,
    pub fuel: u64,
    pub cells: Vec<Cell>,
    /// The `taggart:law` version the package was built against (`HAS abi:`).
    pub abi: Option<String>,
    /// The hex sha256 of the law's conformance suite (`HAS conformance:`).
    pub conformance: Option<String>,
    /// The kernel that declared the law (its `@kernel` context).
    pub kernel: Option<String>,
    /// `HAS stability:` (`stable` when undeclared).
    pub stability: String,
    /// `HAS overrides: law/X @scope:S`, as `(law/X, S)`.
    pub overrides: Vec<(String, Option<String>)>,
    /// `HAS requires:`, as written, sorted.
    pub requires: Vec<String>,
    /// `HAS supersedes:` fingerprints, as hex, sorted.
    pub supersedes: Vec<String>,
}

impl LawDef {
    /// Whether this law overrides `target` for writes about `subject`, whose
    /// scope chain (itself, then its `PART-OF` ancestors) is `chain`.
    pub fn overrides_for(&self, target: &str, chain: &[String]) -> bool {
        self.overrides.iter().any(|(t, s)| {
            t == target && s.as_deref().is_some_and(|s| s == taggart_model::STORE_SCOPE || chain.iter().any(|c| c == s))
        })
    }
}

/// A declared law's stability (`stable` when undeclared); `None` if `label`
/// is not a law.
pub fn law_stability(view: &dyn ClaimView, label: &str) -> Option<String> {
    let decls = declarations(view, label);
    let is_law = decls.iter().any(|c| !c.via_has && c.relation == "IS" && c.object == Term::node("Law"));
    is_law.then(|| attr_text(&decls, "stability").unwrap_or_else(|| "stable".into()))
}

/// The kernel whose `R MUST IS Relation` (or `Attribute`) declares `relation`.
pub fn declared_by(view: &dyn ClaimView, relation: &str) -> Option<String> {
    let relation = canonical(view, relation);
    declarations(view, &relation)
        .into_iter()
        .find(|c| !c.via_has && c.relation == "IS" && matches!(c.object_id().as_str(), "Relation" | "Attribute"))
        .and_then(|c| c.context("kernel").map(str::to_string))
}

/// `HAS overrides:` among a law's declarations.
pub fn overrides(claims: &[Claim]) -> Vec<(String, Option<String>)> {
    claims
        .iter()
        .filter(|c| c.via_has && c.relation == "overrides")
        .map(|c| (text(&c.object), c.context("scope").map(str::to_string)))
        .collect()
}

/// The type every law is declared an instance of.
pub const LAW: &str = "Law";

pub fn laws(view: &dyn ClaimView) -> Result<Vec<LawDef>, String> {
    let mut out = Vec::new();
    for label in view.memo_law_labels(&|| law_labels(view)) {
        out.extend(view.memo_law(&label, &|| law_defs(view, &label))?);
    }
    out.sort_by(|a, b| (a.stratum, &a.label).cmp(&(b.stratum, &b.label)));
    Ok(out)
}

fn law_labels(view: &dyn ClaimView) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, c) in view.with_object("IS", LAW) {
        let label = c.subject_id();
        if c.modality == Modality::Must && !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

/// A law for each `label MUST IS Law` claim, unless `label` is a core law.
fn law_defs(view: &dyn ClaimView, label: &str) -> Result<Vec<LawDef>, String> {
    let decls = declarations(view, label);
    let mut out = Vec::new();
    for c in decls.iter().filter(|c| c.relation == "IS" && has_object(c, LAW)) {
        let label = label.to_string();
        if attr_text(&decls, "stability").as_deref() == Some("core") {
            continue;
        }
        let hook = attr_text(&decls, "hook").ok_or_else(|| format!("{label} names no hook"))?;
        let pin = attr_text(&decls, "implementation")
            .ok_or_else(|| format!("{label} has no implementation"))
            .and_then(|t| Pin::parse(&t));
        let matches = attr(&decls, "matches").into_iter().map(|t| Matcher::parse(&text(t))).collect::<Result<Vec<_>, _>>()?;
        let cells = attr(&decls, "cell")
            .into_iter()
            .map(|t| parse_cell(&label, &text(t)))
            .collect::<Result<Vec<_>, _>>()?;
        out.push(LawDef {
            hook,
            part: attr_text(&decls, "part"),
            stratum: attr_text(&decls, "stratum").and_then(|s| s.parse().ok()).unwrap_or(0),
            pin,
            reads: attr(&decls, "reads").into_iter().map(text).collect(),
            matches: if matches.is_empty() { vec![Matcher::All] } else { matches },
            fuel: attr_text(&decls, "fuel").and_then(|s| s.parse().ok()).unwrap_or(taggart_host::DEFAULT_FUEL),
            cells,
            abi: attr_text(&decls, "abi"),
            conformance: attr_text(&decls, "conformance").map(|t| hex_of(&t)),
            kernel: c.context("kernel").map(str::to_string),
            stability: attr_text(&decls, "stability").unwrap_or_else(|| "stable".into()),
            overrides: overrides(&decls),
            requires: sorted(attr(&decls, "requires").into_iter().map(|t| text(t).trim().to_string())),
            supersedes: sorted(attr(&decls, "supersedes").into_iter().map(|t| hex_of(&text(t)))),
            label,
        });
    }
    Ok(out)
}

fn sorted(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = items.collect();
    v.sort();
    v.dedup();
    v
}

/// The hex digest of `sha256:<hex>` (or bare hex), lowercased.
pub fn hex_of(text: &str) -> String {
    text.trim().rsplit_once("sha256:").map_or(text.trim(), |(_, hex)| hex).to_ascii_lowercase()
}

/// `REL LEFT x RIGHT -> OUT, OUT as CLASS`, where REL may be `*`.
pub fn parse_cell(law: &str, text: &str) -> Result<Cell, String> {
    let bad = || format!("{law}: `{text}` is not a cell (`REL class x class -> OUTCOME, ... as class`)");
    let (lhs, rhs) = text.split_once("->").ok_or_else(bad)?;
    let lhs: Vec<&str> = lhs.split_whitespace().collect();
    let [relation, left, "x", right] = lhs.as_slice() else { return Err(bad()) };
    let (outs, out_class) = rhs.rsplit_once(" as ").ok_or_else(bad)?;
    let class = |s: &str| Class::from_name(s.trim()).ok_or_else(bad);
    Ok(Cell {
        law: law.to_string(),
        relation: relation.to_string(),
        left: class(left)?,
        right: class(right)?,
        outcomes: outs.split(',').map(|o| o.trim().to_string()).filter(|o| !o.is_empty()).collect(),
        class: class(out_class)?,
    })
}

/// The core's fixed pipeline. Declared `before` edges must agree with it.
pub fn check_hook_order(hooks: &BTreeMap<String, HookDef>) -> Result<(), String> {
    let stage = |h: &str| match h {
        "parse" => Some(0),
        "key" => Some(1),
        "register" | "fire" | "confront" => Some(2),
        "admit" => Some(3),
        "commit" => Some(4),
        "react" | "replay" | "resolve" => Some(5),
        _ => None,
    };
    let expected = [
        ("parse", HookKind::Computing),
        ("key", HookKind::Computing),
        ("register", HookKind::Verdict),
        ("fire", HookKind::Computing),
        ("confront", HookKind::Table),
        ("admit", HookKind::Verdict),
        ("commit", HookKind::Computing),
        ("react", HookKind::Effect),
        ("replay", HookKind::Computing),
        ("resolve", HookKind::Computing),
    ];
    for (name, kind) in expected {
        match hooks.get(name) {
            Some(h) if h.kind == kind => {}
            Some(h) => return Err(format!("hook {name} is declared {:?}; the core runs it as {kind:?}", h.kind)),
            None => return Err(format!("the kernel declares no {name} hook")),
        }
    }
    for h in hooks.values() {
        for b in &h.before {
            match (stage(&h.name), stage(b)) {
                (Some(x), Some(y)) if x < y => {}
                (Some(_), Some(_)) => return Err(format!("hook {} cannot run before {b}", h.name)),
                _ => return Err(format!("unknown hook in `{} before {b}`", h.name)),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_parse() {
        let c = parse_cell("law/confront", "* observed x normative -> SATISFIES, VIOLATES as observed").unwrap();
        assert_eq!(c.relation, "*");
        assert_eq!((c.left, c.right, c.class), (Class::Observed, Class::Normative, Class::Observed));
        assert_eq!(c.outcomes, vec!["SATISFIES", "VIOLATES"]);
        assert!(parse_cell("l", "observed x normative").is_err());
    }

    #[test]
    fn matchers_parse() {
        assert_eq!(Matcher::parse("all"), Ok(Matcher::All));
        assert_eq!(Matcher::parse("writes using IMPLEMENTS"), Ok(Matcher::Using("IMPLEMENTS".into())));
        assert_eq!(Matcher::parse("writes by Agent"), Ok(Matcher::By("Agent".into())));
        assert_eq!(
            Matcher::parse("became stale: recipe/a, recipe/b"),
            Ok(Matcher::Stale(vec!["recipe/a".into(), "recipe/b".into()]))
        );
        assert!(Matcher::parse("became stale:").is_err());
        assert!(Matcher::parse("sometimes").is_err());
    }

    #[test]
    fn instances_agree_with_types() {
        let claim = |s: &str, m: Modality, r: &str, o: &str| Claim::new(Term::node(s), m, r, Term::node(o));
        let mut negated = claim("Gone", Modality::Must, "EXTENDS", "Producer");
        negated.negated = true;
        let mut has = claim("Attr", Modality::Must, "EXTENDS", "Producer");
        has.via_has = true;
        let mut has_is = claim("v", Modality::Observed, "IS", "Producer");
        has_is.via_has = true;
        let claims = vec![
            claim("Lsp", Modality::Must, "EXTENDS", "Producer"),
            claim("Special", Modality::Must, "EXTENDS", "Lsp"),
            claim("A", Modality::Must, "EXTENDS", "B"),
            claim("B", Modality::Must, "EXTENDS", "A"),
            claim("B", Modality::Must, "EXTENDS", "Extractor"),
            claim("Maybe", Modality::Observed, "EXTENDS", "Producer"),
            claim("Claim", Modality::Must, "EXTENDS", "Evidence"),
            negated,
            has,
            claim("x", Modality::Observed, "IS", "Special"),
            claim("y", Modality::Must, "IS", "A"),
            claim("z", Modality::Observed, "IS", "Module"),
            claim("w", Modality::Observed, "IS", "Gone"),
            claim("u", Modality::Observed, "IS", "Attr"),
            claim("t", Modality::Observed, "IS", "Maybe"),
            has_is,
            claim("x", Modality::Observed, "IS", "Module"),
            claim("$sha256:ab", Modality::Observed, "IS", "Module"),
            Claim::new(Term::node("lit"), Modality::Observed, "IS", Term::Text("Producer".into())),
        ];
        let view = BootView(&claims);
        let subjects: Vec<String> = claims.iter().filter(|c| c.relation == "IS" && !c.via_has).map(|c| c.subject_id()).collect();
        let tys = ["Producer", "Lsp", "Special", "Extractor", "A", "B", "Module", "Gone", "Attr", "Maybe", "Claim", "Evidence", THING];
        for ty in tys {
            let found = instances(&view, ty);
            for n in &subjects {
                assert_eq!(found.contains(n), types(&view, n).iter().any(|t| t == ty), "{n} as {ty}: {:?}", types(&view, n));
            }
        }
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<BTreeSet<String>>();
        assert_eq!(instances(&view, "Producer"), set(&["x"]));
        assert_eq!(instances(&view, "Module"), set(&["$sha256:ab", "x", "z"]));
    }
}
