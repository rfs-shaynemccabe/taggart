//! The review API: what waits on the scopes a person owns, and their
//! decisions on it.
//!
//! A reviewer's scopes are the `person:X MUST OWNS ?s` claims. The list
//! merges the `#suggested` claims under them with the writes held in
//! review for them. Approving writes the claim as the reviewer, without
//! its tag, once `check` says it would commit as written; rejecting a
//! suggestion writes `person:X MUST DISMISSES $sha256:<id>`, which
//! `law/dismissal` takes only from an owner of the claim's scope.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::Json;
use taggart_mcp::Daemon;
use taggart_model::{Claim, ClaimId, Modality, FULL_CONFIDENCE, STORE_SCOPE};
use taggart_wire::{ClaimInput, ClaimRef, Class, Held, Outcome, Page, Reply, Request, Status, Suggestion};

use crate::admin::owners;
use crate::api::*;
use crate::auth::Identity;
use crate::{blocking, call, Caller, Hub, HubError, HubResult, Need};

const SUGGESTED: &str = "suggested";
const HELD_PREFIX: &str = "held:";

fn modality_name(m: Modality) -> String {
    m.keyword().map(String::from).unwrap_or_else(|| m.name().to_string())
}

fn confidence(c: Option<u16>) -> f64 {
    f64::from(c.unwrap_or(FULL_CONFIDENCE)) / f64::from(FULL_CONFIDENCE)
}

fn suggestion_item(s: Suggestion, scope: &str) -> ReviewItem {
    let r = s.resolved;
    ReviewItem {
        id: r.id.0.clone(),
        kind: ReviewKind::Suggested,
        text: taggart_syntax::print::claim(&r.claim),
        proposer: r.belief.sources.clone(),
        modality: modality_name(r.claim.modality),
        confidence: confidence(Some(r.belief.confidence)),
        scope: scope.to_string(),
        reasons: s.demoted,
        queue: None,
    }
}

fn held_item(h: Held, scope: &str) -> ReviewItem {
    ReviewItem {
        id: format!("{HELD_PREFIX}{}", h.proposal),
        kind: ReviewKind::Held,
        text: taggart_syntax::print::claim(&h.write.claim),
        proposer: vec![h.write.source.clone()],
        modality: modality_name(h.write.claim.modality),
        confidence: confidence(h.write.claim.confidence),
        scope: scope.to_string(),
        reasons: h.why,
        queue: Some(h.queue),
    }
}

/// Whether `node` is `scope` or, for a directory scope, inside it.
fn under(node: &str, scope: &str) -> bool {
    node == scope || (scope.ends_with('/') && node.starts_with(scope))
}

/// The scopes `who` owns in the store.
fn scopes(d: &mut Daemon, who: &Identity) -> HubResult<Vec<String>> {
    let mut s: Vec<String> = owners(d, Some(&who.principal))?.into_iter().map(|o| o.scope).collect();
    s.sort();
    s.dedup();
    Ok(s)
}

fn suggested(d: &mut Daemon, scope: &str) -> HubResult<Vec<Suggestion>> {
    let mut out = Vec::new();
    let mut page = Page::default();
    loop {
        match call(d, Request::Suggested { scope: Some(scope.into()), page: page.clone() })? {
            Reply::Suggestions(p) => {
                out.extend(p.items);
                match p.next_cursor {
                    Some(cursor) if !p.complete => page.cursor = Some(cursor),
                    _ => return Ok(out),
                }
            }
            r => return Err(HubError::internal(format!("suggested answered {r:?}"))),
        }
    }
}

/// The held writes waiting on `scope`: its review queue, and other holds
/// whose claim is about it.
fn held(d: &mut Daemon, scope: &str) -> HubResult<Vec<Held>> {
    let mut out: BTreeMap<u64, Held> = BTreeMap::new();
    if let Reply::Held(p) = call(d, Request::ReviewQueue { queue: scope.into(), page: Page::default() })? {
        out.extend(p.items.into_iter().map(|h| (h.proposal, h)));
    }
    if let Reply::Held(p) = call(d, Request::Held { page: Page::default() })? {
        for h in p.items {
            let c = &h.write.claim;
            if h.queue == scope || under(&c.subject.canonical(), scope) || under(&c.object.canonical(), scope) {
                out.entry(h.proposal).or_insert(h);
            }
        }
    }
    Ok(out.into_values().collect())
}

/// Everything waiting on `who`'s scopes, suggestions first, most
/// confident first.
fn items(d: &mut Daemon, scopes: &[String]) -> HubResult<Vec<ReviewItem>> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for scope in scopes {
        for s in suggested(d, scope)? {
            if seen.insert(s.resolved.id.0.clone()) {
                out.push(suggestion_item(s, scope));
            }
        }
    }
    for scope in scopes {
        for h in held(d, scope)? {
            if seen.insert(format!("{HELD_PREFIX}{}", h.proposal)) {
                out.push(held_item(h, scope));
            }
        }
    }
    out.sort_by(|a, b| {
        (a.kind == ReviewKind::Held).cmp(&(b.kind == ReviewKind::Held)).then(b.confidence.total_cmp(&a.confidence)).then(a.id.cmp(&b.id))
    });
    Ok(out)
}

/// The emails of the members behind `items`' proposers, so a reviewer who
/// cannot list members still sees who proposed what.
fn proposer_emails(hub: &Hub, store: &str, items: &[ReviewItem]) -> HubResult<BTreeMap<String, String>> {
    let people: HashMap<String, String> =
        hub.registry.members(store)?.into_iter().filter_map(|m| Some((m.principal, m.email?))).collect();
    Ok(items
        .iter()
        .flat_map(|i| &i.proposer)
        .filter_map(|p| {
            let oid = p.strip_prefix("person:").or_else(|| p.strip_prefix("agent:"))?;
            Some((p.clone(), people.get(&format!("person:{oid}"))?.clone()))
        })
        .collect())
}

/// How many items a page of the list has.
const PAGE: usize = 50;

pub async fn list(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> HubResult<Json<ReviewPage>> {
    blocking(move || {
        let (store, _) = hub.require(&who, &id, Need::Member(Tier::Read))?;
        let mut d = hub.attach(&store, &who.principal, Class::Read)?;
        let owned = scopes(&mut d, &who)?;
        let looked: Vec<String> = match q.get("scope").filter(|s| !s.is_empty()) {
            Some(s) if owned.iter().any(|o| under(s, o)) => vec![s.clone()],
            Some(s) => return Err(HubError::forbidden(format!("{} owns no scope {s} is in", who.principal))),
            None => owned.clone(),
        };
        let all = items(&mut d, &looked)?;
        let start = match q.get("cursor") {
            Some(c) => all.iter().position(|i| &i.id == c).map(|p| p + 1).unwrap_or(all.len()),
            None => 0,
        };
        let page: Vec<ReviewItem> = all.iter().skip(start).take(PAGE).cloned().collect();
        let next_cursor = (start + page.len() < all.len()).then(|| page.last().map(|i| i.id.clone())).flatten();
        let emails = proposer_emails(&hub, &id, &page)?;
        Ok(Json(ReviewPage { items: page, scopes: owned, next_cursor, emails }))
    })
    .await
}

fn claim_id(id: &str) -> HubResult<ClaimId> {
    if id.len() == 64 && id.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(ClaimId(id.to_ascii_lowercase()))
    } else {
        Err(HubError::bad_request(format!("{id:?} is not a claim id (64 hex digits) or held:<proposal>")))
    }
}

/// The item `item_id` names, among those waiting on `who`, or as the store
/// has it.
fn find(d: &mut Daemon, who: &Identity, item_id: &str) -> HubResult<(ReviewItem, Option<Claim>)> {
    let owned = scopes(d, who)?;
    if let Some(proposal) = item_id.strip_prefix(HELD_PREFIX) {
        let proposal: u64 = proposal.parse().map_err(|_| HubError::bad_request(format!("{item_id:?} names no held write")))?;
        let Reply::Held(p) = call(d, Request::Held { page: Page::default() })? else {
            return Err(HubError::internal("held answered something else"));
        };
        let h = p.items.into_iter().find(|h| h.proposal == proposal).ok_or_else(|| HubError::not_found(format!("no held write {proposal}")))?;
        let scope = owned.iter().find(|s| h.queue == **s || under(&h.write.claim.subject.canonical(), s)).cloned().unwrap_or_default();
        let claim = h.write.claim.clone();
        return Ok((held_item(h, &scope), Some(claim)));
    }
    let id = claim_id(item_id)?;
    for scope in &owned {
        if let Some(s) = suggested(d, scope)?.into_iter().find(|s| s.resolved.id == id) {
            let claim = s.resolved.claim.clone();
            return Ok((suggestion_item(s, scope), Some(claim)));
        }
    }
    let s = suggested(d, STORE_SCOPE)?
        .into_iter()
        .find(|s| s.resolved.id == id)
        .ok_or_else(|| HubError::not_found(format!("claim {id} is not waiting on review")))?;
    let claim = s.resolved.claim.clone();
    Ok((suggestion_item(s, ""), Some(claim)))
}

pub async fn detail(State(hub): State<Arc<Hub>>, Caller(who): Caller, Path((id, item)): Path<(String, String)>) -> HubResult<Json<ReviewDetail>> {
    blocking(move || {
        let (store, _) = hub.require(&who, &id, Need::Member(Tier::Read))?;
        let mut d = hub.attach(&store, &who.principal, Class::Read)?;
        let (item, _) = find(&mut d, &who, &item)?;
        let why = match item.kind {
            ReviewKind::Suggested => match call(&mut d, Request::Why { claim: ClaimRef::Id(ClaimId(item.id.clone())), stamp: false })? {
                Reply::Why(w) => Some(w),
                _ => None,
            },
            ReviewKind::Held => None,
        };
        Ok(Json(ReviewDetail { item, why }))
    })
    .await
}

fn outcomes(reply: Reply) -> HubResult<Vec<Outcome>> {
    match reply {
        Reply::Outcomes(o) => Ok(o),
        Reply::Checked(c) => Ok(c.into_iter().map(|c| c.outcome).collect()),
        r => Err(HubError::internal(format!("a write answered {r:?}"))),
    }
}

/// Whether an outcome stored its claim as written: committed, and not
/// demoted to a suggestion.
fn as_written(o: &Outcome) -> bool {
    o.status == Status::Committed || (o.is_committed() && !o.claim.as_ref().is_some_and(|c| c.has_tag(SUGGESTED)))
}

fn decision(outcomes: Vec<Outcome>) -> Decision {
    let committed = !outcomes.is_empty() && outcomes.iter().all(as_written);
    let demoted = outcomes.iter().any(|o| o.claim.as_ref().is_some_and(|c| c.has_tag(SUGGESTED)));
    Decision { outcomes, committed, demoted }
}

/// A claim as an owner would write it: without tags.
fn untagged(c: &Claim) -> String {
    let mut c = c.clone();
    c.tags.clear();
    taggart_syntax::print::claim(&c)
}

pub async fn approve(
    State(hub): State<Arc<Hub>>,
    Caller(who): Caller,
    Path((id, item)): Path<(String, String)>,
    body: Option<Json<Approve>>,
) -> HubResult<Json<Decision>> {
    blocking(move || {
        let note = body.and_then(|b| b.0.note);
        let (store, access) = hub.require(&who, &id, Need::Member(Tier::Write))?;
        let mut d = hub.attach(&store, &who.principal, access.tier.min(Tier::Write).class())?;
        let (item, claim) = find(&mut d, &who, &item)?;
        let claim = claim.ok_or_else(|| HubError::not_found(format!("no claim {}", item.id)))?;
        let text = untagged(&claim);
        let checked = decision(outcomes(call(&mut d, Request::Check { text: text.clone(), principal: None, stamp: false })?)?);
        if !checked.committed {
            hub.audit(&who.principal, &id, "approve", &item.id, "not written: it would not commit as written");
            return Ok(Json(Decision { demoted: true, ..checked }));
        }
        let write = Request::Write { claims: vec![ClaimInput::Text(text)], stamp: false, request_key: None };
        let done = decision(outcomes(call(&mut d, write)?)?);
        let outcome = if done.committed { "approved" } else { "written, not as written" };
        hub.audit(&who.principal, &id, "approve", &item.id, &note.map_or(outcome.to_string(), |n| format!("{outcome}: {n}")));
        Ok(Json(done))
    })
    .await
}

/// The norm that forbids what `c` requires, or requires what it forbids.
fn contrary(c: &Claim) -> Option<String> {
    let m = match c.modality {
        Modality::Must | Modality::May => Modality::MustNot,
        Modality::Should => Modality::ShouldNot,
        Modality::MustNot => Modality::Must,
        Modality::ShouldNot => Modality::Should,
        Modality::Observed | Modality::Empirical => return None,
    };
    let mut c = c.clone();
    c.modality = m;
    c.tags.clear();
    c.confidence = None;
    Some(taggart_syntax::print::claim(&c))
}

pub async fn reject(
    State(hub): State<Arc<Hub>>,
    Caller(who): Caller,
    Path((id, item)): Path<(String, String)>,
    body: Option<Json<Reject>>,
) -> HubResult<Json<Decision>> {
    blocking(move || {
        let body = body.map(|b| b.0).unwrap_or_default();
        let (store, access) = hub.require(&who, &id, Need::Member(Tier::Write))?;
        let mut d = hub.attach(&store, &who.principal, access.tier.min(Tier::Write).class())?;
        let (item, claim) = find(&mut d, &who, &item)?;
        if item.kind == ReviewKind::Held {
            return Err(HubError::conflict("a held write is not stored yet, so there is nothing to dismiss; it is released or dropped as its queue is worked"));
        }
        let mut claims = vec![ClaimInput::Text(format!("{} MUST DISMISSES $sha256:{}", who.principal, item.id))];
        if body.contrary {
            let claim = claim.ok_or_else(|| HubError::not_found(format!("no claim {}", item.id)))?;
            let c = contrary(&claim).ok_or_else(|| HubError::bad_request("only a norm has a contrary; this claim is not normative"))?;
            claims.push(ClaimInput::Text(c));
        }
        let write = Request::Write { claims, stamp: false, request_key: None };
        let done = decision(outcomes(call(&mut d, write)?)?);
        let outcome = if done.committed { "rejected" } else { "refused" };
        hub.audit(&who.principal, &id, "reject", &item.id, &body.note.map_or(outcome.to_string(), |n| format!("{outcome}: {n}")));
        if !done.committed {
            let why: Vec<String> = (done.outcomes.iter().filter(|o| !as_written(o)))
                .map(|o| format!("{}: {}", o.law.as_deref().unwrap_or("demoted"), o.why.join("; ")))
                .collect();
            return Err(HubError::new(axum::http::StatusCode::UNPROCESSABLE_ENTITY, "refused", format!("the store did not take the rejection: {}", why.join("; "))));
        }
        Ok(Json(done))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use taggart_model::Term;

    #[test]
    fn a_norms_contrary_flips_it() {
        let c = Claim::new(Term::node("mod:a"), Modality::Must, "REQUIRES", Term::node("cap:x"));
        assert_eq!(contrary(&c).unwrap(), "mod:a MUST-NOT REQUIRES cap:x");
        let c = Claim::new(Term::node("mod:a"), Modality::Empirical, "REQUIRES", Term::node("cap:x"));
        assert_eq!(contrary(&c), None);
    }

    #[test]
    fn directory_scopes_hold_their_insides() {
        assert!(under("path:web/a.ts", "path:web/"));
        assert!(under("path:web/", "path:web/"));
        assert!(!under("path:webx", "path:web"));
        assert!(!under("path:api/a.ts", "path:web/"));
    }
}
