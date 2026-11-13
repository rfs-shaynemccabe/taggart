//! Invitations: a store admin may add `email:alice@icsfl.com` before Alice
//! has ever signed in, when the hub takes invitations for that domain
//! (`TAGGART_HUB_PENDING_DOMAINS`). The member row waits under that
//! principal, with any scopes she is to own, and nothing is written into
//! the store. The first time she calls the hub, as `person:<oid>` with that
//! email on her token, each invitation becomes her membership: the hub
//! writes `IS Human`, her email as her gloss, and her `OWNS` claims, then
//! drops the invitation.
//!
//! The email comes from the token's `userPrincipal`, which Entra lets
//! change; it is trusted once, to claim an invitation in the tenant's own
//! domain, and from then on she is her oid.

use taggart_wire::{ClaimInput, Class, Reply, Request};

use crate::api::{Member, StoreStatus};
use crate::auth::{normal_email, Identity};
use crate::config::HUB_PRINCIPAL;
use crate::{call, now, Hub, HubError, HubResult};

pub const PREFIX: &str = "email:";

/// The invitation principal for an email.
pub fn principal(email: &str) -> String {
    format!("{PREFIX}{}", normal_email(email))
}

fn domain(email: &str) -> Option<&str> {
    let (local, domain) = email.rsplit_once('@')?;
    (!local.is_empty() && !domain.is_empty()).then_some(domain)
}

/// Whether the hub takes invitations to `email`.
pub fn allowed(domains: &[String], email: &str) -> bool {
    domain(email).is_some_and(|d| domains.iter().any(|allowed| allowed.eq_ignore_ascii_case(d)))
}

/// The email an `email:` principal invites, if the hub takes invitations
/// to it; `None` for any other principal.
pub fn invited(hub: &Hub, principal: &str) -> HubResult<Option<String>> {
    let Some(email) = principal.strip_prefix(PREFIX) else { return Ok(None) };
    let email = normal_email(email);
    let ok_chars = email.chars().all(|c| c.is_ascii_alphanumeric() || "._%+-@".contains(c));
    if !ok_chars || domain(&email).is_none() {
        return Err(HubError::bad_request(format!("{email:?} is not an email address")));
    }
    if !allowed(&hub.config.pending_domains, &email) {
        return Err(HubError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "refused",
            format!("this hub takes invitations only for {}; {email} is not one of them", list(&hub.config.pending_domains)),
        ));
    }
    Ok(Some(email))
}

fn list(domains: &[String]) -> String {
    if domains.is_empty() {
        "no domain (TAGGART_HUB_PENDING_DOMAINS is unset)".into()
    } else {
        domains.join(", ")
    }
}

/// A person's gloss: their email, so a claim naming them by oid can be read.
pub fn gloss_claim(principal: &str, email: &str) -> String {
    format!("{principal} MUST HAS gloss: {}", serde_json::Value::String(email.to_string()))
}

impl Hub {
    /// Turns `who`'s invitations into memberships, once per principal this
    /// process has seen. A failure leaves the rest for the next request.
    pub fn claim_invitations(&self, who: &Identity) -> HubResult<usize> {
        let Some(email) = who.email.as_deref() else { return Ok(0) };
        if !who.principal.starts_with("person:") || self.invitations_checked(&who.principal) {
            return Ok(0);
        }
        if !allowed(&self.config.pending_domains, email) {
            self.mark_invitations_checked(&who.principal);
            return Ok(0);
        }
        let mut claimed = 0;
        for invite in self.registry.memberships(&principal(email))? {
            self.claim(who, email, &invite)?;
            claimed += 1;
        }
        self.mark_invitations_checked(&who.principal);
        Ok(claimed)
    }

    fn claim(&self, who: &Identity, email: &str, invite: &Member) -> HubResult<()> {
        let Some(store) = self.registry.store(&invite.store)? else {
            self.registry.delete_member(&invite.store, &invite.principal)?;
            return Ok(());
        };
        if store.status != StoreStatus::Active {
            return Ok(());
        }
        let person = &who.principal;
        let mut claims = vec![format!("{person} MUST IS Human"), gloss_claim(person, email)];
        claims.extend(invite.owns.iter().map(|scope| format!("{person} MUST OWNS {scope}")));
        let mut d = self.attach_hub(&store, Class::Write)?;
        let write = Request::Write {
            claims: claims.iter().cloned().map(ClaimInput::Text).collect(),
            stamp: false,
            request_key: Some(format!("resolve:{}:{person}", store.id)),
        };
        let Reply::Outcomes(outcomes) = call(&mut d, write)? else {
            return Err(HubError::internal("write answered something else"));
        };
        let refused: Vec<String> = claims
            .iter()
            .zip(&outcomes)
            .filter(|(_, o)| !o.is_committed() || o.claim.as_ref().is_some_and(|c| c.has_tag("suggested")))
            .map(|(c, o)| format!("{c}: {}", o.why.join("; ")))
            .collect();
        let existing = self.registry.member(&store.id, person)?;
        let member = Member {
            store: store.id.clone(),
            principal: person.clone(),
            tier: existing.as_ref().map_or(invite.tier, |m| m.tier.max(invite.tier)),
            store_admin: invite.store_admin || existing.as_ref().is_some_and(|m| m.store_admin),
            added_by: invite.added_by.clone(),
            added_at: now(),
            email: Some(email.to_string()),
            pending: false,
            owns: Vec::new(),
        };
        self.registry.put_member(&member)?;
        self.registry.delete_member(&store.id, &invite.principal)?;
        let outcome = if refused.is_empty() { format!("{email} is {person}") } else { format!("{email} is {person}; refused {}", refused.join(" | ")) };
        self.audit(HUB_PRINCIPAL, &store.id, "claim_invitation", person, &outcome);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitations_go_only_to_the_domains_named() {
        let domains = vec!["icsfl.com".to_string()];
        assert!(allowed(&domains, "alice@icsfl.com"));
        assert!(allowed(&domains, "alice@ICSFL.com"));
        assert!(!allowed(&domains, "alice@evil-icsfl.com"));
        assert!(!allowed(&domains, "alice@sub.icsfl.com"));
        assert!(!allowed(&domains, "@icsfl.com"));
        assert!(!allowed(&[], "alice@icsfl.com"));
    }

    #[test]
    fn principals_and_glosses() {
        assert_eq!(principal(" Alice@ICSFL.com "), "email:alice@icsfl.com");
        assert_eq!(gloss_claim("person:o-1", "alice@icsfl.com"), "person:o-1 MUST HAS gloss: \"alice@icsfl.com\"");
    }
}
