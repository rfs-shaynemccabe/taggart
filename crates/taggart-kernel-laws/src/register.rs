//! `register` hook: declarations of rules and grants.

use std::collections::{BTreeMap, BTreeSet};

use taggart_law_sdk::query;
use taggart_model::io::{DeclKind, Declaration, NodeDecl};
use taggart_model::query::RuleGraph;
use taggart_model::rule::{HeadMod, PremiseMod};
use taggart_model::{Claim, Head, Modality, Rule, Term, Verdict, STORE_SCOPE, SYSTEM_PRINCIPAL};

/// `law/grant-kind`: a grant is normative authority over the store, so its
/// writer `MUST OWNS store` as of the write. The root owner may grant itself;
/// there is no separation of duties at the root (D4). The grant's modality
/// must be one the relation admits.
pub fn grant_kind(d: Declaration) -> Verdict {
    let DeclKind::Grant { relation, grantee, modality } = &d.kind else { return Verdict::Pass };
    let root = query::owners(STORE_SCOPE).iter().any(|o| o.scope == STORE_SCOPE && o.principal == d.writer);
    if d.writer != SYSTEM_PRINCIPAL && !root {
        return Verdict::reject(format!(
            "{} may not grant {relation} to {grantee}: only who MUST OWNS store grants",
            d.writer
        ));
    }
    let Some(info) = query::relation(relation) else { return Verdict::Pass };
    if !info.admits.is_empty() && !info.admits.contains(modality) {
        let admitted: Vec<&str> = info.admits.iter().map(|m| m.name()).collect();
        return Verdict::reject(format!(
            "{grantee} cannot be granted {relation} at {}: {relation} admits only {}",
            modality.name(),
            admitted.join(", ")
        ));
    }
    Verdict::Pass
}

/// `law/install`: a law declared outside `kernel@1` is registered only by who
/// `MUST OWNS store`, and binds only to a hook `kernel@1` declares. The core
/// vendors its artifact first; any failure there rejects the install. An
/// override names its `@scope` and never targets a frozen or core law. A
/// confront cell names a relation the law's own kernel declares, unless the
/// law overrides `law/confront` (N10).
pub fn install(d: Declaration) -> Verdict {
    let DeclKind::Law(l) = &d.kind else { return Verdict::Pass };
    let label = &l.label;
    let root = d.writer == SYSTEM_PRINCIPAL
        || query::owners(STORE_SCOPE).iter().any(|o| o.scope == STORE_SCOPE && o.principal == d.writer);
    if !root {
        return Verdict::reject(format!("{} may not install {label}: only who MUST OWNS store installs laws", d.writer));
    }
    if l.stability.as_deref() == Some("core") {
        return Verdict::reject(format!("{label} cannot be installed: core laws are the engine's own, declared only by kernel@1"));
    }
    if !l.hook_in_root {
        return Verdict::reject(format!(
            "{label} binds to `{}`, which kernel@1 does not declare: a plug-in binds only to root hooks",
            l.hook
        ));
    }
    if l.hook_kind.as_deref() == Some("effect") {
        return Verdict::reject(format!("{label} binds to `{}`, an effect hook: producers bind to it, never laws", l.hook));
    }
    if let Some(e) = &l.vendor_error {
        return Verdict::reject(format!("{label} cannot be installed: {e}"));
    }
    for o in &l.overrides {
        let target = &o.target;
        if o.scope.is_none() {
            return Verdict::reject(format!("{label} overrides {target} without an @scope"));
        }
        match o.target_stability.as_deref() {
            None => return Verdict::reject(format!("{label} overrides {target}, which is not a declared law")),
            Some(s @ ("frozen" | "core")) => {
                return Verdict::reject(format!("{label} cannot override {target}: it is {s}"));
            }
            Some(_) => {}
        }
    }
    let overrides_confront = l.overrides.iter().any(|o| o.target == "law/confront");
    for c in &l.cells {
        if c.declared_by.as_deref() != Some(d.kernel.as_str()) && !overrides_confront {
            return Verdict::reject(format!(
                "{label}'s cell on {} names a relation {} does not declare: declare it, or override law/confront for the cell's scope",
                c.relation, d.kernel
            ));
        }
    }
    Verdict::Pass
}

/// `law/expects`: a node an install declares must fit the `EXPECTS` shapes of
/// its types. A `MUST` shape rejects the declaration; a `SHOULD` shape demotes
/// it to `#suggested`. The verdict names the shape's claim.
///
/// A shape is clauses separated by `;`:
/// - `A required` or `A declared`: the node declares attribute or relation
///   `A`, or inherits the attribute from a type;
/// - `A = v`: its value for `A` (its own, else a type's) is `v`; an
///   undeclared value is `false` or `none`;
/// - `A in {v, w}`: the value is one of these; `modality in {..}` bounds the
///   modalities of the node's claims.
///
/// Any other clause is prose, checked by the laws it names.
pub fn expects(d: Declaration) -> Verdict {
    let DeclKind::Node(n) = &d.kind else { return Verdict::Pass };
    let mut rejects = Vec::new();
    let mut demotes = Vec::new();
    for shape in &n.shapes {
        let failures: Vec<String> = shape.text.split(';').filter_map(|c| clause_failure(n, c.trim())).collect();
        if failures.is_empty() {
            continue;
        }
        let why = format!(
            "{} does not fit `{}` ({} {} EXPECTS, $sha256:{}): {}",
            n.node,
            shape.text,
            shape.on,
            shape.modality.name(),
            shape.claim.as_str(),
            failures.join("; ")
        );
        match shape.modality {
            Modality::Must => rejects.push(why),
            _ => demotes.push(why),
        }
    }
    if !rejects.is_empty() {
        return Verdict::Reject { why: rejects };
    }
    if !demotes.is_empty() {
        return Verdict::Demote { tag: "suggested".into(), why: demotes };
    }
    Verdict::Pass
}

fn declares(c: &Claim) -> bool {
    c.modality == Modality::Must && !c.negated
}

fn value_text(t: &Term) -> String {
    t.literal_text().unwrap_or_else(|| t.canonical())
}

/// The node's value for an attribute: its own declaration, else a type's.
fn value_of(n: &NodeDecl, name: &str) -> Option<String> {
    let find = |cs: &[Claim]| cs.iter().find(|c| c.via_has && c.relation == name && declares(c)).map(|c| value_text(&c.object));
    find(&n.claims).or_else(|| find(&n.inherited))
}

fn clause_failure(n: &NodeDecl, clause: &str) -> Option<String> {
    let words: Vec<&str> = clause.split_whitespace().collect();
    match words.as_slice() {
        [name, "required" | "declared"] => {
            let present =
                n.claims.iter().any(|c| c.relation == *name && declares(c)) || value_of(n, name).is_some();
            (!present).then(|| format!("{name} is not declared"))
        }
        [name, "=", want] => {
            let got = value_of(n, name);
            let ok = match &got {
                Some(v) => v == want,
                None => matches!(*want, "false" | "none"),
            };
            (!ok).then(|| format!("{name} is {}, not {want}", got.as_deref().unwrap_or("undeclared")))
        }
        [name, "in", ..] => {
            let set = clause.split_once('{').and_then(|(_, r)| r.split_once('}')).map(|(s, _)| s)?;
            let allowed: Vec<&str> = set.split(',').map(str::trim).collect();
            if *name == "modality" {
                let bad: Vec<&str> =
                    n.claims.iter().map(|c| c.modality.name()).filter(|m| !allowed.contains(m)).collect();
                return (!bad.is_empty()).then(|| format!("claims at {} are not allowed", bad.join(", ")));
            }
            let got = value_of(n, name);
            let ok = got.as_deref().is_some_and(|v| allowed.contains(&v));
            (!ok).then(|| format!("{name} is {}, not one of {{{set}}}", got.as_deref().unwrap_or("undeclared")))
        }
        _ => None,
    }
}

/// `law/closure`: a term is in the bundle if and only if the core or a root
/// law reads it (N12). Reading starts from every law and hook, and every rule
/// the bundle declares, which are the core's own engine sources. A node read
/// reads what its declarations name: relations, node objects, contexts, and
/// declared terms inside literals other than glosses. `HAS reads: \`terms:
/// A, B, instances(T)\`` reads terms, or every instance of a type, that no
/// declaration names. Terms declared but never read belong in a dialect or
/// plug-in; terms read but never declared mean the bundle is incomplete.
pub fn closure(d: Declaration) -> Verdict {
    let DeclKind::Bundle { claims } = &d.kind else { return Verdict::Pass };
    let is = |c: &&Claim| c.relation == "IS" && !c.via_has && declares(c);
    let declared: BTreeSet<String> = claims.iter().filter(is).map(|c| c.subject_id()).collect();
    let mut about: BTreeMap<String, Vec<&Claim>> = BTreeMap::new();
    for c in claims.iter().filter(|c| declares(c)) {
        about.entry(c.subject_id()).or_default().push(c);
    }
    let instances = |t: &str| -> Vec<String> {
        claims.iter().filter(is).filter(|c| c.object_id() == t).map(|c| c.subject_id()).collect()
    };
    let objects = |n: &str, rel: &str| -> Vec<String> {
        about.get(n).into_iter().flatten().filter(|c| c.relation == rel && !c.via_has).map(|c| c.object_id()).collect()
    };
    let is_literal = |t: String| {
        let mut seen = BTreeSet::new();
        let mut todo = vec![t];
        while let Some(t) = todo.pop() {
            if t == "Literal" {
                return true;
            }
            if seen.insert(t.clone()) {
                todo.extend(objects(&t, "EXTENDS"));
            }
        }
        false
    };
    let literal_range = |attr: &str| objects(attr, "RANGE").into_iter().any(&is_literal);
    let mut stack: Vec<String> =
        claims.iter().filter(is).filter(|c| matches!(c.object_id().as_str(), "Law" | "Hook" | "Rule")).map(|c| c.subject_id()).collect();
    let mut reached = BTreeSet::new();
    let mut undeclared = BTreeSet::new();
    while let Some(n) = stack.pop() {
        if !reached.insert(n.clone()) {
            continue;
        }
        for c in about.get(&n).into_iter().flatten() {
            let mut read = vec![c.relation.clone()];
            match &c.object {
                t if c.via_has && c.relation == "reads" => {
                    let text = value_text(t);
                    let items = |list: &str| -> Vec<String> {
                        list.split(',').map(str::trim).filter(|i| !i.is_empty()).map(str::to_string).collect()
                    };
                    if let Some(list) = text.strip_prefix("terms:") {
                        for item in items(list) {
                            match item.strip_prefix("instances(").and_then(|i| i.strip_suffix(')')) {
                                Some(t) => {
                                    read.push(t.to_string());
                                    read.extend(instances(t));
                                }
                                None => read.push(item),
                            }
                        }
                    } else if let Some(list) = text.strip_prefix("policy:") {
                        read.extend(items(list));
                    }
                }
                Term::Node(o) if !(c.via_has && literal_range(&c.relation)) => read.push(o.clone()),
                t if c.relation != "gloss" => {
                    let text = value_text(t);
                    let is_term = |ch: char| ch.is_alphanumeric() || "-_:/@.".contains(ch);
                    read.extend(text.split(|ch: char| !is_term(ch)).filter(|w| declared.contains(*w)).map(str::to_string));
                }
                _ => {}
            }
            for (k, v) in &c.contexts {
                read.push(k.clone());
                if declared.contains(v) {
                    read.push(v.clone());
                }
            }
            for r in read {
                if declared.contains(&r) {
                    stack.push(r);
                } else {
                    undeclared.insert(r);
                }
            }
        }
    }
    let unread: Vec<String> = declared.difference(&reached).cloned().collect();
    let mut why = Vec::new();
    if !unread.is_empty() {
        why.push(format!("declared but never read (move to a dialect or plug-in): {}", unread.join(", ")));
    }
    if !undeclared.is_empty() {
        let list: Vec<String> = undeclared.into_iter().collect();
        why.push(format!("read but never declared (the kernel is incomplete): {}", list.join(", ")));
    }
    if why.is_empty() { Verdict::Pass } else { Verdict::Reject { why } }
}

/// `law/grant-admissibility`: an observed grant goes only to a deterministic
/// source anchored on artifacts, or on observed premises (`derived`) (D2).
/// Runtime evidence, generative output and human reports are at most
/// empirical; grant those sources `@modality:empirical`.
pub fn grant_admissibility(d: Declaration) -> Verdict {
    let DeclKind::Grant { relation, grantee, modality } = &d.kind else { return Verdict::Pass };
    if *modality != Modality::Observed {
        return Verdict::Pass;
    }
    let s = query::source(grantee);
    let anchored = matches!(s.anchor.as_deref(), Some("artifact" | "derived"));
    if s.deterministic && anchored {
        return Verdict::Pass;
    }
    let (what, anchor) = (if s.deterministic { "deterministic" } else { "not deterministic" }, s.anchor.as_deref().unwrap_or("none"));
    Verdict::reject(format!(
        "{grantee} cannot observe {relation}: it is {what}, anchored on {anchor}; only a deterministic source anchored on artifact or derived evidence observes, so grant it @modality:empirical"
    ))
}

/// `law/rule-authority`: only the store owner (or a kernel's own principal)
/// registers rules. Registration grants the rule its head relations.
pub fn rule_authority(d: Declaration) -> Verdict {
    let DeclKind::Rule { label, .. } = &d.kind else { return Verdict::Pass };
    if d.writer == SYSTEM_PRINCIPAL || query::owner().as_deref() == Some(d.writer.as_str()) {
        return Verdict::Pass;
    }
    Verdict::reject(format!("{} may not register {label}: only the store owner registers rules", d.writer))
}

/// `law/type-check-declare`: declarations name declared relations only.
pub fn type_check_declare(d: Declaration) -> Verdict {
    let mut names = Vec::new();
    match &d.kind {
        DeclKind::Grant { relation, .. } => names.push(relation.clone()),
        DeclKind::Rule { rule, .. } => {
            names.extend(rule.premises().map(|p| p.relation.clone()));
            names.extend(rule.unless_premises().map(|p| p.relation.clone()));
            names.extend(rule.head_claims().map(|h| h.relation.clone()));
        }
        DeclKind::Law(_) | DeclKind::Node(_) | DeclKind::Bundle { .. } => {}
    }
    let mut undeclared = BTreeSet::new();
    for name in names {
        if !query::relation(&name).is_some_and(|i| i.declared) {
            undeclared.insert(name);
        }
    }
    if undeclared.is_empty() {
        return Verdict::Pass;
    }
    let list: Vec<String> = undeclared.into_iter().collect();
    Verdict::reject(format!("undeclared relations: {}", list.join(", ")))
}

/// `law/chain`: a rule's conclusions stay in their class, and rules stay
/// stratified. Adding a rule must not put an `UNLESS` on a cycle, or a
/// conclusion could retract its own premise. Other cycles (a rule that feeds
/// itself, directly or through others) need the store to declare a depth
/// limit (README 5.1), which the evaluator then enforces.
pub fn chain(d: Declaration) -> Verdict {
    let DeclKind::Rule { label, rule, .. } = &d.kind else { return Verdict::Pass };
    if let Some(why) = classes(label, rule) {
        return Verdict::reject(why);
    }
    let mut graphs: Vec<RuleGraph> = query::rules();
    graphs.retain(|g| &g.label != label);
    graphs.push(graph(label, rule));

    // Edges read -> write, marked negative when read under UNLESS.
    let mut edges: BTreeMap<String, Vec<(String, bool)>> = BTreeMap::new();
    for g in &graphs {
        for w in &g.writes {
            for r in &g.reads {
                edges.entry(r.clone()).or_default().push((w.clone(), false));
            }
            for n in &g.negated {
                edges.entry(n.clone()).or_default().push((w.clone(), true));
            }
        }
    }
    for (from, outs) in &edges {
        for (to, negative) in outs {
            if *negative && reaches(&edges, to, from) {
                return Verdict::reject(format!(
                    "{label} is not stratified: {to} is concluded from UNLESS {from}, and {from} depends on {to}"
                ));
            }
        }
    }
    if query::depth_limit().is_none() {
        let mine = graphs.last().expect("this rule's graph");
        for w in &mine.writes {
            for r in mine.reads.iter() {
                if reaches(&edges, w, r) {
                    return Verdict::reject(format!(
                        "{label} is recursive: {w} feeds back into {r}. Declare a depth limit \
                         (`store MUST HAS rule-depth: N`) to allow recursive rules"
                    ));
                }
            }
        }
    }
    Verdict::Pass
}

/// The class checks, one head at a time:
/// - rules never conclude norms: a norm over many subjects is declared once
///   and inherited, not derived;
/// - a head claims no more certainty than its epistemic premises allow. A
///   bare head needs bare premises; a premise read at `?m` or `LIKELY` needs a
///   head that carries it (`?m`, `max(?m, ..)`) or says `LIKELY`;
/// - a normative premise selects who a conclusion is about and never ranks it;
/// - a verdict head (`HAS verdict: true`) consumes exactly one normative premise.
fn classes(label: &str, rule: &Rule) -> Option<String> {
    let norms = rule.premises().filter(|p| matches!(p.modality, PremiseMod::Fixed(m) if m.is_normative())).count();
    for h in rule.head_claims() {
        if let HeadMod::Fixed(m) = h.modality {
            if m.is_normative() {
                return Some(format!(
                    "{label} concludes a norm ({} {}): rules never conclude norms; declare the norm once and let it inherit",
                    m.name(),
                    h.relation
                ));
            }
        }
        for p in rule.premises() {
            let carried = match (&p.modality, &h.modality) {
                (PremiseMod::Bare | PremiseMod::Fixed(Modality::Observed), _) => true,
                (PremiseMod::Fixed(m), _) if m.is_normative() => true,
                (_, HeadMod::Fixed(Modality::Empirical)) => true,
                (PremiseMod::Var(v), HeadMod::Var(w)) => v == w,
                (PremiseMod::Var(v), HeadMod::Max(ws)) => ws.contains(v),
                _ => false,
            };
            if !carried {
                return Some(format!(
                    "{label} concludes {} {} more certainly than its premise {} {} allows: \
                     carry the premise's modality (`?m`, `max(?m, ?n)`) or conclude LIKELY",
                    head_mod(&h.modality),
                    h.relation,
                    premise_mod(&p.modality),
                    p.relation
                ));
            }
        }
        if norms != 1 && query::relation(&h.relation).is_some_and(|i| i.verdict) {
            return Some(format!(
                "{label} concludes the verdict {} from {norms} normative premises: a verdict consumes exactly one norm",
                h.relation
            ));
        }
    }
    None
}

fn premise_mod(m: &PremiseMod) -> String {
    match m {
        PremiseMod::Bare => "bare".into(),
        PremiseMod::Fixed(m) => m.keyword().unwrap_or("bare").into(),
        PremiseMod::Var(v) => format!("?{v}"),
    }
}

fn head_mod(m: &HeadMod) -> String {
    match m {
        HeadMod::Bare => "bare".into(),
        HeadMod::Fixed(m) => m.keyword().unwrap_or("bare").into(),
        HeadMod::Var(v) => format!("?{v}"),
        HeadMod::Max(vs) => format!("max({})", vs.iter().map(|v| format!("?{v}")).collect::<Vec<_>>().join(", ")),
    }
}

fn graph(label: &str, rule: &Rule) -> RuleGraph {
    let canon = |name: &str| -> String { query::relation(name).map(|i| i.canonical).unwrap_or_else(|| name.to_string()) };
    let mut g = RuleGraph { label: label.to_string(), reads: vec![], negated: vec![], writes: vec![] };
    for p in rule.premises() {
        g.reads.push(canon(&p.relation));
    }
    for p in rule.unless_premises() {
        g.negated.push(canon(&p.relation));
    }
    for h in &rule.heads {
        if let Head::Claim(h) = h {
            g.writes.push(canon(&h.relation));
        }
    }
    g
}

fn reaches(edges: &BTreeMap<String, Vec<(String, bool)>>, from: &str, to: &str) -> bool {
    let mut stack = vec![from.to_string()];
    let mut seen = BTreeSet::new();
    while let Some(n) = stack.pop() {
        if n == to {
            return true;
        }
        if seen.insert(n.clone()) {
            if let Some(outs) = edges.get(&n) {
                stack.extend(outs.iter().map(|(t, _)| t.clone()));
            }
        }
    }
    false
}
