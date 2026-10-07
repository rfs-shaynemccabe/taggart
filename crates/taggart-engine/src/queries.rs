//! Query shapes answered for laws (`taggart:law/query`).

use taggart_host::QueryProvider;
use taggart_model::query::{Answer, GrantInfo, Query, DEFAULT_POLICY};
use taggart_model::{Claim, ClaimId, Modality};
use taggart_ports::{Backend, FactPort, LogPort, ProjectionPort};

use crate::schema::{self, BootView, ClaimView};
use crate::Engine;

/// Shapes every view can answer.
fn common(view: &dyn ClaimView, query: &Query) -> Option<Answer> {
    Some(match query {
        Query::Relation(r) => Answer::Relation(schema::relation_info(view, r)),
        Query::Types(n) => Answer::Types(schema::types(view, n)),
        Query::Extends(a, t) => Answer::Extends(schema::extends(view, a, t)),
        Query::Owner => Answer::Owner(schema::owner(view)),
        // The latest value: the owner retunes the kernel's defaults in place.
        Query::Policy(a) => {
            Answer::Policy(schema::attr(&schema::declarations(view, DEFAULT_POLICY), a).last().map(|t| schema::text(t)))
        }
        Query::Ancestors(n, along) => Answer::Ancestors(schema::ancestors(view, n, along)),
        Query::Owners(s) => Answer::Owners(schema::owners(view, s)),
        Query::Source(s) => Answer::Source(schema::source_info(view, s)),
        Query::Attr(n, name) => Answer::Attr(schema::attr_values(view, n, name)),
        _ => return None,
    })
}

pub(crate) struct Queries<'a, B: Backend> {
    pub engine: &'a Engine<B>,
}

impl<B: Backend> QueryProvider for Queries<'_, B> {
    fn answer(&mut self, query: &Query) -> Result<Answer, String> {
        if let Some(a) = common(&self.engine.view(), query) {
            return Ok(a);
        }
        Ok(match query {
            Query::Grants(r) => Answer::Grants(self.engine.grants(r)),
            Query::Existence(n) => Answer::Existence(self.engine.existence(n)),
            Query::Rules => Answer::Rules(self.engine.rule_graphs()),
            Query::DepthLimit => Answer::DepthLimit(self.engine.depth_limit()),
            Query::Descends(node, a, d) => Answer::Descends(self.engine.stores.log.is_ancestor(node, a, d)),
            Query::Lineage(node, rev) => Answer::Lineage(self.engine.lineage(node, rev)),
            Query::Assertions(c) => Answer::Assertions(self.engine.source_assertions(c)),
            Query::ReviewLoad(p, node) => Answer::ReviewLoad(self.engine.review_load(p, node)),
            Query::Pinned(node) => Answer::Pinned(self.engine.pinned(node)),
            Query::Freshness(node) => Answer::Freshness(self.engine.freshness(node)),
            Query::EmbeddingCheck(node, rev) => Answer::EmbeddingCheck(self.engine.revision_check(node, rev)),
            Query::RefreshLoad(p) => Answer::RefreshLoad(self.engine.refresh_load(p)),
            _ => unreachable!("common answers {query:?}"),
        })
    }
}

/// Queries during bootstrap, answered from the parsed kernel text.
pub(crate) struct BootQueries<'a>(pub &'a [Claim]);

impl QueryProvider for BootQueries<'_> {
    fn answer(&mut self, query: &Query) -> Result<Answer, String> {
        common(&BootView(self.0), query).ok_or_else(|| format!("{} is not available during bootstrap", query.shape()))
    }
}

impl<B: Backend> Engine<B> {
    /// Explicit grants, plus the implicit ones: a registered rule may write its
    /// head relations, a confront law its outcome relations, and
    /// `engine:continuity`, once declared, whatever it carries over.
    pub(crate) fn grants(&self, relation: &str) -> Vec<GrantInfo> {
        let view = self.view();
        let mut out = schema::explicit_grants(&view, relation);
        let implicit = |grantee: &str| GrantInfo { grantee: grantee.to_string(), modality: Modality::Observed, implicit: true };
        for r in self.rules.values() {
            if r.writes.contains(relation) {
                out.push(implicit(&r.label));
            }
        }
        for c in &self.cells {
            if c.outcomes.iter().any(|o| o == relation) && !out.iter().any(|g| g.grantee == c.law && g.implicit) {
                out.push(implicit(&c.law));
            }
        }
        if schema::types(&view, crate::continuity::CONTINUITY).iter().any(|t| t == "Rule") {
            out.push(implicit(crate::continuity::CONTINUITY));
        }
        out
    }

    /// A node's existence claim (D1): a live `IS` claim about it, preferring
    /// one anchored to an artifact. A claim reference exists while its claim
    /// is live.
    pub(crate) fn existence(&self, node: &str) -> Option<ClaimId> {
        if let Some(hex) = node.strip_prefix("$sha256:") {
            let id = ClaimId(hex.to_string());
            return self.stores.projection.is_live(&id).then_some(id);
        }
        if let Some(label) = node.strip_prefix('$') {
            return self.stores.facts.labeled(label).into_iter().find(|id| self.stores.projection.is_live(id));
        }
        let found: Vec<ClaimId> = ["IS", "ALIAS"]
            .iter()
            .flat_map(|r| self.stores.facts.with_subject_relation(node, r))
            .filter(|id| {
                self.usable(id).is_some_and(|s| {
                    s.key.subject == node && matches!(s.key.relation.as_str(), "IS" | "ALIAS") && !s.claim.via_has
                })
            })
            .collect();
        let anchored = found
            .iter()
            .find(|id| self.stores.facts.series(id).iter().any(|a| a.anchor.is_some() && !a.retracted));
        anchored.or(found.first()).cloned()
    }

    /// `store HAS rule-depth: N`.
    pub(crate) fn depth_limit(&self) -> Option<u32> {
        let view = self.view();
        schema::attr_text(&schema::declarations(&view, taggart_model::STORE_SCOPE), "rule-depth")
            .and_then(|t| t.parse().ok())
    }
}
