//! Query shapes a law may name in `HAS reads:`, one function each in the
//! `taggart:law/query` interface.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use serde::{Deserialize, Serialize};

use crate::claim::Confidence;
use crate::key::ClaimId;
use crate::modality::Modality;
use crate::write::WriteContext;

pub mod shape {
    /// `relation(name)` -> `Option<RelationInfo>`
    pub const RELATION: &str = "relation";
    /// `types(node)` -> every type the node is an instance of, with supertypes.
    pub const TYPES: &str = "types";
    /// `extends(a, b)`: type `a` extends type `b` (reflexive, transitive).
    pub const EXTENDS: &str = "extends";
    /// `grants(relation)` -> `Vec<GrantInfo>`
    pub const GRANTS: &str = "grants";
    /// `owner()`: the principal that `MUST OWNS store`.
    pub const OWNER: &str = "owner";
    /// `existence(node)`: the node's existence claim (D1): a live `IS` claim
    /// about it, observed from an artifact or declared by an authority. For a
    /// claim reference, the claim itself while it is live.
    pub const EXISTENCE: &str = "existence";
    /// `rules()`: registered rules and the relations they read and write.
    pub const RULES: &str = "rules";
    /// `depth-limit()`: the store's rule depth limit (`store HAS rule-depth: N`).
    /// Without one, rules must not feed themselves (README 5.1).
    pub const DEPTH_LIMIT: &str = "depth-limit";
    /// `policy(attribute)`: the value of `policy/default-resolution HAS attribute: v`.
    /// A law may name the attributes it reads (`HAS reads: \`policy: rank, review-band\``).
    pub const POLICY: &str = "policy";
    /// `descends(node, ancestor, descendant)`: revision `descendant` of the
    /// node is `ancestor` or descends from it.
    pub const DESCENDS: &str = "descends";
    /// `ancestors(node, along)`: what the node reaches along a relation,
    /// nearest first, through observed and `MUST` claims.
    pub const ANCESTORS: &str = "ancestors";
    /// `owners(scope)`: who `MUST OWNS` the scope or a scope it is part of,
    /// nearest first, ending with the owners of `store`.
    pub const OWNERS: &str = "owners";
    /// `lineage(node, rev)`: whether a revision chains back to genesis (D5),
    /// and the trusted ref it is merged into. Memoized per revision.
    pub const LINEAGE: &str = "lineage";
    /// `source(node)`: what a source declares, directly or through its types.
    pub const SOURCE: &str = "source";
    /// `assertions(claim)`: each source's live assertion of a claim, with the
    /// accountable principal and the context it wrote under.
    pub const ASSERTIONS: &str = "assertions";
    /// `review-load(principal, scope)`: review items the principal's sources
    /// raised in the scope today.
    pub const REVIEW_LOAD: &str = "review-load";
    /// `pinned(node)`: the live, unnegated `PINS` claims on a node that are
    /// not `#suggested` (README D14).
    pub const PINNED: &str = "pinned";
    /// `attr(node, name)`: each live `node HAS name: v`, as text. A `HAS
    /// reads` entry may restrict the attribute names (`attributes: fidelity`).
    pub const ATTR: &str = "attributes";
    /// `freshness(node)`: a derived node's freshness (kernel/generative).
    pub const FRESHNESS: &str = "freshness";
    /// `embedding-check(node, rev)`: a refreshed revision measured against
    /// its basis.
    pub const EMBEDDING_CHECK: &str = "embedding-check";
    /// `refresh-load(principal)`: refreshes the principal's sources proposed
    /// today, admitted or not.
    pub const REFRESH_LOAD: &str = "refresh-load";
}

/// The policy the resolve laws read.
pub const DEFAULT_POLICY: &str = "policy/default-resolution";

/// One query a law makes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Query {
    Relation(String),
    Types(String),
    Extends(String, String),
    Grants(String),
    Owner,
    Existence(String),
    Rules,
    DepthLimit,
    Policy(String),
    Descends(String, String, String),
    Ancestors(String, String),
    Owners(String),
    Lineage(String, String),
    Source(String),
    Assertions(String),
    ReviewLoad(String, String),
    Pinned(String),
    /// `(node, attribute name)`.
    Attr(String, String),
    Freshness(String),
    EmbeddingCheck(String, String),
    RefreshLoad(String),
}

impl Query {
    /// The shape name a law declares in `HAS reads` to make this query.
    pub fn shape(&self) -> &'static str {
        match self {
            Query::Relation(_) => shape::RELATION,
            Query::Types(_) => shape::TYPES,
            Query::Extends(..) => shape::EXTENDS,
            Query::Grants(_) => shape::GRANTS,
            Query::Owner => shape::OWNER,
            Query::Existence(_) => shape::EXISTENCE,
            Query::Rules => shape::RULES,
            Query::DepthLimit => shape::DEPTH_LIMIT,
            Query::Policy(_) => shape::POLICY,
            Query::Descends(..) => shape::DESCENDS,
            Query::Ancestors(..) => shape::ANCESTORS,
            Query::Owners(_) => shape::OWNERS,
            Query::Lineage(..) => shape::LINEAGE,
            Query::Source(_) => shape::SOURCE,
            Query::Assertions(_) => shape::ASSERTIONS,
            Query::ReviewLoad(..) => shape::REVIEW_LOAD,
            Query::Pinned(_) => shape::PINNED,
            Query::Attr(..) => shape::ATTR,
            Query::Freshness(_) => shape::FRESHNESS,
            Query::EmbeddingCheck(..) => shape::EMBEDDING_CHECK,
            Query::RefreshLoad(_) => shape::REFRESH_LOAD,
        }
    }

    /// The query's arguments, for the recorded read set.
    pub fn bindings(&self) -> Vec<String> {
        match self {
            Query::Relation(a)
            | Query::Types(a)
            | Query::Grants(a)
            | Query::Existence(a)
            | Query::Policy(a)
            | Query::Owners(a)
            | Query::Source(a)
            | Query::Assertions(a)
            | Query::Pinned(a)
            | Query::Freshness(a)
            | Query::RefreshLoad(a) => alloc::vec![a.clone()],
            Query::Extends(a, b)
            | Query::Ancestors(a, b)
            | Query::Lineage(a, b)
            | Query::ReviewLoad(a, b)
            | Query::EmbeddingCheck(a, b) => {
                alloc::vec![a.clone(), b.clone()]
            }
            // The attribute name first, so a `HAS reads` entry can restrict it.
            Query::Attr(node, name) => alloc::vec![name.clone(), node.clone()],
            Query::Descends(n, a, d) => alloc::vec![n.clone(), a.clone(), d.clone()],
            Query::Owner | Query::Rules | Query::DepthLimit => Vec::new(),
        }
    }

    /// A `HAS reads` entry allows this query: `shape` allows every call of
    /// the shape, and `shape: a, b` only calls whose first argument is listed.
    pub fn allowed_by(&self, entry: &str) -> bool {
        let (shape, args) = match entry.split_once(':') {
            Some((shape, args)) => (shape.trim(), Some(args)),
            None => (entry.trim(), None),
        };
        if shape != self.shape() {
            return false;
        }
        match (args, self.bindings().first()) {
            (Some(args), Some(first)) => args.split(',').any(|a| a.trim() == first),
            _ => true,
        }
    }
}

/// The answer to a [`Query`], of the matching variant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Relation(Option<RelationInfo>),
    Types(Vec<String>),
    Extends(bool),
    Grants(Vec<GrantInfo>),
    Owner(Option<String>),
    Existence(Option<ClaimId>),
    Rules(Vec<RuleGraph>),
    DepthLimit(Option<u32>),
    Policy(Option<String>),
    Descends(bool),
    Ancestors(Vec<String>),
    Owners(Vec<OwnerInfo>),
    Lineage(LineageInfo),
    Source(SourceInfo),
    Assertions(Vec<SourceAssertion>),
    ReviewLoad(u32),
    Pinned(Vec<ClaimId>),
    Attr(Vec<String>),
    Freshness(Option<FreshnessInfo>),
    EmbeddingCheck(Option<RevisionCheck>),
    RefreshLoad(u32),
}

/// A derived node's freshness, as a law or a read sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshnessInfo {
    pub node: String,
    pub recipe: String,
    pub mode: String,
    /// The output type, whose `HAS schema:` a refresh must match.
    pub output: Option<String>,
    /// `fresh`, `stale` or `missing`.
    pub state: String,
    pub basis: String,
    pub inputs: Vec<crate::io::RevPoint>,
    pub offered: bool,
    pub verification_due: bool,
    /// The latest refresh.
    pub refreshed: Option<crate::io::RefreshView>,
    pub why: Vec<String>,
}

/// A recorded revision of a derived node, measured against its basis.
/// Cosines are in permille.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionCheck {
    /// The revision's content, if it is UTF-8 (at most 64 KiB).
    pub content: Option<String>,
    /// Against each basis input's effective revision.
    pub to_inputs: Vec<i32>,
    /// Between the two inputs of a pairwise recipe.
    pub between_inputs: Option<i32>,
    /// Against the node's previous effective revision.
    pub to_previous: Option<i32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationInfo {
    pub name: String,
    /// After `ALIAS` and `RENAMED-TO`.
    pub canonical: String,
    pub declared: bool,
    pub attribute: bool,
    pub functional: bool,
    pub domain: Vec<String>,
    pub range: Vec<String>,
    /// Empty means the relation does not restrict modalities.
    pub admits: Vec<Modality>,
    /// Key-forming contexts for this relation (always includes `kernel`).
    pub key_contexts: Vec<String>,
    pub closed_world: bool,
    /// A compliance verdict (`HAS verdict: true`): its object is a norm.
    pub verdict: bool,
    /// This name is `DEPRECATES`d or `RENAMED-TO` another: no new writes use it.
    pub deprecated: bool,
    pub transitive: bool,
    pub acyclic: bool,
    /// Holds of every part of its object, along [`RelationInfo::along`].
    pub inherits_down: bool,
    pub along: Option<String>,
    /// On a read-only `INVERSE` view: the relation it reads, with subject
    /// and object swapped.
    pub inverse: Option<String>,
}

/// A principal that `MUST OWNS` a scope, the scope it owns, and the `OWNS`
/// claim (absent during bootstrap, before anything is keyed).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerInfo {
    pub principal: String,
    pub scope: String,
    pub claim: Option<ClaimId>,
}

/// A revision's lineage to genesis (D5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageInfo {
    /// The trusted ref whose head for the node descends from the revision.
    pub merged_into: Option<String>,
    /// Why the revision has no lineage; `None` when it has.
    pub broken: Option<String>,
}

/// What a source declares, directly or through a type it is an instance of.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceInfo {
    pub deterministic: bool,
    /// Its anchor kind: `artifact`, `runtime`, `derived`, or `none`.
    pub anchor: Option<String>,
    /// The principal a connector acts for (`HAS acts-for:`).
    pub acts_for: Option<String>,
    /// Its pinned `HAS implementation:` specifier.
    pub implementation: Option<String>,
    /// Who answers for it: itself for a principal, else its `HAS principal:`
    /// (an agent's or pair's human), else the principal it acts for.
    pub principal: Option<String>,
}

/// One source's live assertion of a claim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAssertion {
    pub source: String,
    /// Who answers for the source: a human source itself, or the source's
    /// `HAS principal:` (an agent's or pair's human, a connector's `acts-for`).
    pub principal: Option<String>,
    pub negated: bool,
    pub confidence: Confidence,
    pub context: Option<WriteContext>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantInfo {
    /// A source label, or a source type (`Agent`, `Extractor`).
    pub grantee: String,
    pub modality: Modality,
    /// Granted by registering a rule or a confront cell, not by an `ASSERTED-BY` claim.
    pub implicit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleGraph {
    pub label: String,
    pub reads: Vec<String>,
    /// Relations read under `UNLESS`.
    pub negated: Vec<String>,
    pub writes: Vec<String>,
}

/// Convenience alias for the existence query's result.
pub type ExistenceClaim = Option<ClaimId>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reads_entry_may_restrict_the_first_argument() {
        let floor = Query::Policy("confidence-floor".into());
        assert!(floor.allowed_by("policy"));
        assert!(floor.allowed_by("policy: rank, confidence-floor"));
        assert!(!floor.allowed_by("policy: rank"));
        assert!(!floor.allowed_by("relation"));
        assert!(Query::Owner.allowed_by("owner"));
    }
}
