//! `admit` hook: may this write become a claim, and at what modality?

use taggart_law_sdk::query;
use taggart_model::io::{AdmitInput, WriteView};
use taggart_model::{codec, KeyObject, Modality, Term, Verdict, FULL_CONFIDENCE, STORE_SCOPE, SYSTEM_PRINCIPAL};

fn is_genesis(w: &WriteView) -> bool {
    let c = &w.claim;
    w.key.relation == "OWNS" && c.modality == Modality::Must && !c.negated && c.object == Term::node(STORE_SCOPE)
}

/// `law/genesis`: the store's first write is `owner MUST OWNS store` by
/// `system:principal`, which writes nothing else (D4).
pub fn genesis(a: AdmitInput) -> Verdict {
    let owner = query::owner();
    let genesis = is_genesis(&a.write);
    if a.write.source == SYSTEM_PRINCIPAL {
        return match (genesis, owner) {
            (true, None) => Verdict::Pass,
            (true, Some(o)) => Verdict::reject(format!("the store already has a genesis: {o} owns it")),
            (false, _) => Verdict::reject("system:principal writes only the genesis claim"),
        };
    }
    if owner.is_none() {
        return Verdict::reject("the store has no genesis claim yet");
    }
    if genesis {
        return Verdict::reject("only system:principal writes the genesis claim");
    }
    Verdict::Pass
}

fn covers(granted: Modality, written: Modality) -> bool {
    granted == written || (granted == Modality::Observed && written == Modality::Empirical)
}

/// `law/admits`: the source needs a grant for the relation at the modality.
/// Without one, a bare (observed) claim is rejected from anyone (D2), a
/// deterministic source is rejected, and anyone else is demoted to
/// `#suggested`. A norm needs no grant: its authority is `OWNS`, which
/// `law/normative-write` checks.
pub fn admits(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract || w.source == SYSTEM_PRINCIPAL || w.claim.modality.is_normative() {
        return Verdict::Pass;
    }
    let grants = query::grants(&w.key.relation);
    let granted = grants.iter().any(|g| {
        (g.grantee == w.source || w.source_types.contains(&g.grantee)) && (g.implicit || covers(g.modality, w.claim.modality))
    });
    if granted {
        return Verdict::Pass;
    }
    let mut why = format!("{} has no grant to write {} at {}", w.source, w.key.relation, w.claim.modality.name());
    if w.claim.modality == Modality::Observed {
        return Verdict::reject(format!(
            "{why}: a bare verb means observed, so write the modality explicitly (for example LIKELY)"
        ));
    }
    if w.deterministic {
        return Verdict::reject(why);
    }
    // A grantee without a `:` is a source type, which covers only the sources declared as one.
    if let Some(g) = grants.iter().find(|g| !g.grantee.contains(':') && !g.implicit && covers(g.modality, w.claim.modality)) {
        why += &format!(
            ": the grant to {t} covers only declared members; the store's owner can declare `{s} MUST IS {t}`",
            t = g.grantee,
            s = w.source
        );
    }
    Verdict::Demote { tag: "suggested".into(), why: vec![why] }
}

/// `law/type-check`: the relation is declared, not deprecated, used in the
/// right form, and its subject and object have the declared types when their
/// types are known. A norm carries no confidence (M12): it holds at 100% or is
/// retracted at 0%, except a `#suggested` proposal, whose confidence ranks the
/// review queue.
pub fn type_check(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract || (w.source == SYSTEM_PRINCIPAL && is_genesis(w)) {
        return Verdict::Pass;
    }
    let c = &w.claim;
    let Some(info) = query::relation(&c.relation).filter(|i| i.declared) else {
        return Verdict::reject(format!("{} is not a declared relation", c.relation));
    };
    if info.deprecated {
        let instead = if info.canonical != c.relation { format!(": write {}", info.canonical) } else { String::new() };
        return Verdict::reject(format!("{} is deprecated; existing claims stay readable, new writes are refused{instead}", c.relation));
    }
    if let Some(of) = &info.inverse {
        return Verdict::reject(format!(
            "{} is the read-only inverse of {of}: write `{} {of} {}`",
            c.relation,
            c.object.canonical(),
            w.key.subject
        ));
    }
    if info.attribute != c.via_has {
        return Verdict::reject(if info.attribute {
            format!("{} is an attribute: write `HAS {}: value`", c.relation, c.relation)
        } else {
            format!("{} is a relation, not an attribute", c.relation)
        });
    }
    if !info.admits.is_empty() && !info.admits.contains(&c.modality) {
        return Verdict::reject(format!("{} does not admit {} claims", info.canonical, c.modality.name()));
    }
    let partial = c.confidence.is_some_and(|x| x > 0 && x < FULL_CONFIDENCE);
    if c.modality.is_normative() && partial && !c.tags.iter().any(|t| t == "suggested") {
        return Verdict::reject(format!(
            "a norm carries no confidence: write {} at 100% or retract it at 0%; doubt about a norm is a challenge",
            info.canonical
        ));
    }
    let norm = c.modality.is_normative();
    if !(norm && reaches_down(&w.key.subject, &info.domain)) {
        if let Some(v) = check_types(&w.key.subject, &info.domain, "subject", &info.canonical) {
            return v;
        }
    }
    if !info.attribute && !c.object.is_literal() {
        let object = c.object.canonical();
        if !(norm && c.modality.is_negative() && reaches_down(&object, &info.range)) {
            if let Some(v) = check_types(&object, &info.range, "object", &info.canonical) {
                return v;
            }
        }
    }
    Verdict::Pass
}

/// A norm's end may be a scope, which the norm reaches the parts of, or a
/// type whose instances fit the position (D6). A negative norm inherits on
/// both ends; a positive one on the subject only.
fn reaches_down(node: &str, wanted: &[String]) -> bool {
    let types = query::types(node);
    types.iter().any(|t| t == "Scope") || (types.iter().any(|t| t == "Type") && wanted.iter().any(|w| query::extends(node, w)))
}

fn check_types(node: &str, wanted: &[String], role: &str, relation: &str) -> Option<Verdict> {
    if wanted.is_empty() {
        return None;
    }
    let types = query::types(node);
    if types.is_empty() || types.iter().any(|t| wanted.contains(t)) {
        return None;
    }
    Some(Verdict::reject(format!(
        "{relation} needs a {role} of type {}; {node} is a {}",
        wanted.join(" or "),
        types.join(", ")
    )))
}

/// The nodes a claim is about that need an existence claim: the subject,
/// unless this claim is an `IS` or `ALIAS` that introduces it, and a node or
/// claim reference object. Attribute values and literals are not nodes.
pub(crate) fn nodes(w: &WriteView) -> Vec<String> {
    let c = &w.claim;
    let mut out = Vec::new();
    let introduces = matches!(w.key.relation.as_str(), "IS" | "ALIAS") && !c.negated;
    if !introduces && matches!(c.subject, Term::Node(_) | Term::Label(_)) {
        out.push(w.key.subject.clone());
    }
    if !c.via_has && matches!(c.object, Term::Node(_) | Term::Label(_)) {
        out.push(c.object.canonical());
    }
    out
}

/// `law/exists`: every claim about a node is supported by the node's existence
/// claim (D1), so a claim about a node that does not exist cannot be admitted.
/// A node exists once an extractor observes `X IS T` or an authority declares
/// `X MUST IS T`; a claim reference exists while its claim is live.
pub fn exists(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract || w.source == SYSTEM_PRINCIPAL {
        return Verdict::Pass;
    }
    let missing: Vec<String> = nodes(w).into_iter().filter(|n| query::existence(n).is_none()).collect();
    if missing.is_empty() {
        return Verdict::Pass;
    }
    let (named, verb, it) = match missing.as_slice() {
        [one] => (one.clone(), "does", "it"),
        [init @ .., last] => (format!("{} and {last}", init.join(", ")), "do", "them"),
        [] => unreachable!("checked above"),
    };
    Verdict::reject(format!(
        "{named} {verb} not exist: declare {it} (`X MUST IS Type`) or observe {it} before claiming about {it}"
    ))
}

/// The write's object, when it is a node.
fn object_node(w: &WriteView) -> Option<String> {
    match (&w.key.object, &w.claim.object) {
        (KeyObject::Node(o), Term::Node(_)) if !w.claim.via_has => Some(o.clone()),
        _ => None,
    }
}

fn agent_or_pair(w: &WriteView) -> bool {
    w.source_types.iter().any(|t| t == "Agent" || t == "Pair")
}

/// `law/acyclic`: a write that would close a cycle on an acyclic relation is
/// rejected from a deterministic source and demoted from anyone else.
pub fn acyclic(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract || w.claim.negated {
        return Verdict::Pass;
    }
    let (Some(to), Some(info)) = (object_node(w), query::relation(&w.claim.relation).filter(|i| i.acyclic)) else {
        return Verdict::Pass;
    };
    let from = &w.key.subject;
    let mut seen: Vec<String> = Vec::new();
    let mut frontier = vec![to.clone()];
    let mut closes = &to == from;
    while let (false, Some(n)) = (closes, frontier.pop()) {
        for next in query::ancestors(&n, &info.canonical) {
            closes |= &next == from;
            if !seen.contains(&next) {
                seen.push(next.clone());
                frontier.push(next);
            }
        }
    }
    if !closes {
        return Verdict::Pass;
    }
    let why = format!("{from} {} {to} would close a cycle, and {} is acyclic", info.canonical, info.canonical);
    if w.deterministic {
        Verdict::reject(why)
    } else {
        Verdict::Demote { tag: "suggested".into(), why: vec![why] }
    }
}

/// The scopes a norm is about: the owned or accepted node for `OWNS` and
/// `ACCEPTS`, both ends for a negative norm (it constrains both, D6), and the
/// subject otherwise. A dismissal is about none: the core's `law/dismissal`
/// judges it.
pub(crate) fn norm_scopes(w: &WriteView) -> Vec<String> {
    if w.key.relation == "DISMISSES" {
        return Vec::new();
    }
    let object = object_node(w);
    if matches!(w.key.relation.as_str(), "OWNS" | "ACCEPTS") {
        return object.into_iter().collect();
    }
    let mut out = vec![w.key.subject.clone()];
    if w.claim.modality.is_negative() {
        out.extend(object.filter(|o| o != &w.key.subject));
    }
    out
}

/// The write narrowed to one of its scopes: that scope as the subject, and no
/// object, so it is about nothing else.
fn narrowed(a: &AdmitInput, scope: &str) -> Vec<u8> {
    let mut part = a.clone();
    let w = &mut part.write;
    if w.key.subject != scope {
        w.claim.subject = Term::node(scope);
        w.key.subject = scope.to_string();
    }
    w.claim.object = Term::Text(String::new());
    w.key.object = KeyObject::Value(String::new());
    codec::encode(&part)
}

/// `law/normative-write`: a norm's author `MUST OWNS` a scope containing the
/// norm's scope, as of the write (D4). `OWNS` inherits down its `HAS along:`
/// relation, `store` is above every scope, and a principal acts for the
/// groups it is `PART-OF`. A norm about several scopes splits into one part
/// per scope. A connector acts for the principal it declares (`law/delegation`
/// bounds what it may write). Without authority, an agent or pair is demoted
/// to `#suggested` and anyone else is rejected.
pub fn normative_write(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract || w.derived || w.source == SYSTEM_PRINCIPAL || !w.claim.modality.is_normative() {
        return Verdict::Pass;
    }
    let scopes = norm_scopes(w);
    if scopes.len() > 1 {
        return Verdict::Split {
            parts: scopes.iter().map(|s| narrowed(&a, s)).collect(),
            why: vec![format!("a negative norm constrains both ends: {} needs authority over each", scopes.join(" and "))],
        };
    }
    let Some(scope) = scopes.first() else { return Verdict::Pass };
    let acting_as = acting_as(&w.source);
    if query::owners(scope).iter().any(|o| acting_as.contains(&o.principal)) {
        return Verdict::Pass;
    }
    let why = format!("{} does not own {scope} or a scope containing it, so it cannot write norms about it", w.source);
    if agent_or_pair(w) {
        Verdict::Demote { tag: "suggested".into(), why: vec![why] }
    } else {
        Verdict::reject(why)
    }
}

/// `law/lineage`: an observed claim needs lineage to genesis (D5); without it,
/// the write is capped to empirical. An anchored write has the lineage of its
/// revision: recorded, merged into a trusted ref when its scopes declare any,
/// and with every agent- or pair-authored revision in its history accepted by
/// an owner. Any other write has lineage through its premises or its author.
pub fn lineage(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract || w.capped || w.claim.modality != Modality::Observed {
        return Verdict::Pass;
    }
    let broken = match &w.anchor {
        Some(p) => query::lineage(&p.node, &p.rev).broken,
        None if w.lineage => None,
        None => Some(format!("{} has no lineage to genesis", w.source)),
    };
    match broken {
        None => Verdict::Pass,
        Some(why) => Verdict::Cap {
            modality: Modality::Empirical,
            why: vec![format!("{why}, so the claim is empirical, not observed")],
        },
    }
}

/// Who a source acts as: itself, the groups it is `PART-OF`, and, for a
/// connector, the principal it acts for and that principal's groups.
pub(crate) fn acting_as(source: &str) -> Vec<String> {
    let mut out = vec![source.to_string()];
    out.extend(query::ancestors(source, "PART-OF"));
    if let Some(p) = query::source(source).acts_for {
        out.extend(query::ancestors(&p, "PART-OF"));
        out.insert(1, p);
    }
    out
}

/// `law/delegation`: a connector with `HAS acts-for: P` carries P's authority
/// acts, within limits (D4). Its norms come from a trusted ref: the write is
/// anchored on a revision merged into one. It never writes grants, `acts-for`
/// or policy, which stay with P itself. It writes `OWNS` only strictly below a
/// scope P owns, and never on `store` or a kernel.
pub fn delegation(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract || w.derived || w.source == SYSTEM_PRINCIPAL || !w.claim.modality.is_normative() {
        return Verdict::Pass;
    }
    let Some(principal) = query::source(&w.source).acts_for else { return Verdict::Pass };
    let relation = w.key.relation.as_str();
    if matches!(relation, "ASSERTED-BY" | "acts-for") || w.key.subject.starts_with("policy/") {
        return Verdict::reject(format!(
            "{} acts for {principal} but may not write {relation} about {}: grants, delegation and policy stay with {principal}",
            w.source, w.key.subject
        ));
    }
    let trusted = w.anchor.as_ref().and_then(|p| query::lineage(&p.node, &p.rev).merged_into);
    if trusted.is_none() {
        return Verdict::reject(format!(
            "{} acts for {principal} only from a trusted ref: anchor the write on a revision merged into one",
            w.source
        ));
    }
    if relation == "OWNS" {
        let Some(scope) = object_node(w) else { return Verdict::Pass };
        if scope == STORE_SCOPE || query::types(&scope).iter().any(|t| t == "Kernel") {
            return Verdict::reject(format!("{} acts for {principal} and may not write OWNS on {scope}", w.source));
        }
        let mut principals = vec![principal.clone()];
        principals.extend(query::ancestors(&principal, "PART-OF"));
        let below = query::owners(&scope).iter().any(|o| o.scope != scope && principals.contains(&o.principal));
        if !below {
            return Verdict::reject(format!(
                "{} acts for {principal}, which owns no scope strictly above {scope}, so it cannot hand out ownership of it",
                w.source
            ));
        }
    }
    Verdict::Pass
}
