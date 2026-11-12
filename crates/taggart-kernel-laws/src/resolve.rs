//! `resolve` hook: `law/belief` (part `belief`) and `law/projection` (part `projection`).
//!
//! Both read their parameters from `policy/default-resolution` (N10).

use std::cmp::Ordering;
use std::collections::BTreeMap;

use taggart_law_sdk::query;
use taggart_model::io::{AssertionView, Belief, Projection, ResolveInput, RevPoint, ViewFilter};
use taggart_model::{Confidence, FULL_CONFIDENCE};

/// Each source's current assertion in the read's view. `as_of` drops later
/// commits. In a branch view, an assertion with a DAG point counts only if
/// the branch's head of that node descends from it, and it is visible only if
/// every retraction the head descends from came before it (D1). Otherwise a
/// source's latest assertion counts.
fn in_view(r: &ResolveInput) -> Vec<&AssertionView> {
    let mut by_source: BTreeMap<&str, Vec<&AssertionView>> = BTreeMap::new();
    for a in r.series.iter().filter(|a| r.view.as_of.is_none_or(|t| a.rev <= t)) {
        by_source.entry(a.source.as_str()).or_default().push(a);
    }
    fn latest<'a>(v: &[&'a AssertionView]) -> Option<&'a AssertionView> {
        v.iter().max_by_key(|a| a.rev).copied()
    }
    by_source
        .into_values()
        .filter_map(|series| {
            let Some(heads) = &r.view.heads else { return latest(&series) };
            let head = |p: &RevPoint| heads.iter().find(|h| h.node == p.node).map(|h| h.rev.clone());
            let pointed: Vec<(&AssertionView, &RevPoint)> = series.iter().filter_map(|a| a.at.as_ref().map(|p| (*a, p))).collect();
            if pointed.is_empty() {
                return latest(&series);
            }
            let seen: Vec<(&AssertionView, &RevPoint)> = pointed
                .into_iter()
                .filter(|(_, p)| head(p).is_some_and(|v| query::descends(&p.node, &p.rev, &v)))
                .collect();
            let before = |b: &RevPoint, a: &RevPoint| b.node == a.node && b.rev != a.rev && query::descends(&a.node, &b.rev, &a.rev);
            let visible: Vec<&AssertionView> = seen
                .iter()
                .filter(|(a, p)| a.confidence > 0 && seen.iter().all(|(b, q)| b.confidence > 0 || before(q, p)))
                .map(|(a, _)| *a)
                .collect();
            latest(&visible)
        })
        .collect()
}

/// The view's live assertions at or above the policy's confidence floor,
/// ranked by the policy's `rank` keys, then by source for a stable order.
/// `explicit-precedence` and `calibration(..)` have no inputs in a resolve
/// series yet, so they do not reorder it.
fn ranked(r: &ResolveInput) -> Vec<&AssertionView> {
    let floor = query::policy("confidence-floor").and_then(|v| percent(&v)).unwrap_or(1);
    let keys = query::policy("rank").map(|r| split_keys(&r)).unwrap_or_else(|| vec!["confidence".into(), "recency".into()]);
    let mut live: Vec<&AssertionView> = in_view(r).into_iter().filter(|a| a.confidence > 0 && a.confidence >= floor).collect();
    live.sort_by(|a, b| {
        keys.iter()
            .map(|k| match k.as_str() {
                "confidence" => b.confidence.cmp(&a.confidence),
                "recency" => b.rev.cmp(&a.rev),
                _ => Ordering::Equal,
            })
            .find(|o| o.is_ne())
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.source.cmp(&b.source))
    });
    live
}

/// The belief is the top-ranked assertion's; every ranked source supports it
/// or disputes it. Below the confidence floor there is no belief.
pub fn belief(r: ResolveInput) -> Belief {
    let ranked = ranked(&r);
    let mut sources: Vec<String> = ranked.iter().map(|a| a.source.clone()).collect();
    sources.sort();
    sources.dedup();
    Belief {
        live: !ranked.is_empty(),
        confidence: ranked.first().map(|a| a.confidence).unwrap_or(0),
        negated: ranked.first().is_some_and(|a| a.negated),
        sources,
    }
}

/// The view's filters apply first: a view that sees no live assertion hides
/// the claim. `#contested` when a ranked assertion disputes the top one at a
/// confidence inside the review band or above it. `#suggested` claims are
/// hidden unless asked for; they are not beliefs until promoted, which a seen
/// assertion without the tag does.
pub fn projection(r: ResolveInput) -> Projection {
    let seen: Vec<&AssertionView> = in_view(&r).into_iter().filter(|a| a.confidence > 0).collect();
    let mut tags: Vec<String> = seen.iter().flat_map(|a| a.tags.clone()).collect();
    if seen.iter().any(|a| !a.tags.iter().any(|t| t == "suggested")) {
        tags.retain(|t| t != "suggested");
    }
    let filtered = r.view != ViewFilter::default();
    let ranked = ranked(&r);
    let band = query::policy("review-band").and_then(|b| band_low(&b)).unwrap_or(1);
    if let Some(top) = ranked.first() {
        if ranked.iter().any(|a| a.negated != top.negated && a.confidence >= band) {
            tags.push("contested".into());
        }
    }
    tags.sort();
    tags.dedup();
    let suggested = tags.iter().any(|t| t == "suggested");
    Projection { visible: (!filtered || !seen.is_empty()) && (!suggested || r.show_suggested), tags }
}

/// Rank keys, split at top-level commas: `calibration(source, class), confidence`.
fn split_keys(text: &str) -> Vec<String> {
    let (mut out, mut cur, mut depth) = (Vec::new(), String::new(), 0usize);
    for ch in text.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(core::mem::take(&mut cur).trim().to_string());
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    out.push(cur.trim().to_string());
    out.retain(|k| !k.is_empty());
    out
}

/// `30%` or `0.3`, in permille.
pub(crate) fn percent(text: &str) -> Option<Confidence> {
    let text = text.trim();
    let (number, scale) = match text.strip_suffix('%') {
        Some(n) => (n, 10.0),
        None => (text, FULL_CONFIDENCE as f64),
    };
    let v: f64 = number.trim().parse().ok()?;
    let permille = (v * scale).round();
    (0.0..=FULL_CONFIDENCE as f64).contains(&permille).then_some(permille as Confidence)
}

/// The low end of `30%..70%`.
fn band_low(text: &str) -> Option<Confidence> {
    percent(text.split_once("..")?.0)
}

/// The high end of `30%..70%`.
pub(crate) fn band_high(text: &str) -> Option<Confidence> {
    percent(text.split_once("..")?.1)
}
