//! `@rfsmart/taggart-generative-laws`: the laws of `kernel/generative`
//! (`kernel-generative.tg`, beside this crate).
//!
//! - `grammar/signature` parses a recipe signature into claims about it.
//! - `law/recipe-contract` refuses a recipe whose contract cannot bound its
//!   refreshes, a curried recipe that widens what it curries, and a rule
//!   that calls a recipe nobody declared.
//! - `law/freshness` says whether a derived node is fresh at its basis, and
//!   whether a contract is offered.
//! - `law/refresh` admits a refresh only at the advertised basis, with an
//!   output that fits its type and passes the engine's embedding check.

use taggart_law_sdk::{query, unknown, Failure, Laws};
use taggart_model::generative::{self as g, Level, Signature, Verify};
use taggart_model::io::{
    AdmitInput, DeclKind, Declaration, FreshnessInput, FreshnessOutput, ParseFailure, ParseInput, ParseOutput,
    ParsedClaim,
};
use taggart_model::{Claim, Head, Modality, RTerm, Span, Term, Verdict};

const RECIPE: &str = "Recipe";
const FN_MODE: &str = "FnMode";
const FINDINGS: &str = "Findings";

struct GenerativeLaws;

// ---------------------------------------------------------------- grammar/signature

/// `signature MUST HAS input: A` per input, in order, then `HAS output: B`,
/// and `HAS fold: true` for an accumulator signature.
fn signature(input: ParseInput) -> ParseOutput {
    let sig = match g::parse_signature(&input.text) {
        Ok(s) => s,
        Err(message) => return ParseOutput::Error(ParseFailure { message, span: Span { line: 1, col: 1, ..Span::default() } }),
    };
    let has = |attr: &str, value: Term| {
        let mut c = Claim::new(Term::node("signature"), Modality::Must, attr, value);
        c.via_has = true;
        c
    };
    let mut claims: Vec<Claim> = sig.inputs.iter().map(|i| has("input", Term::node(i.clone()))).collect();
    claims.push(has("output", Term::node(sig.output.clone())));
    if sig.is_fold() {
        claims.push(has("fold", Term::Text("true".into())));
    }
    ParseOutput::Claims(
        claims.into_iter().enumerate().map(|(i, claim)| ParsedClaim { claim, block: i as u32, span: Span::default() }).collect(),
    )
}

// ---------------------------------------------------------------- law/recipe-contract

fn text(t: &Term) -> String {
    t.literal_text().unwrap_or_else(|| t.canonical())
}

/// The values of `HAS name:` among a node's declared claims.
fn values(claims: &[Claim], name: &str) -> Vec<String> {
    claims.iter().filter(|c| c.via_has && c.relation == name).map(|c| text(&c.object)).collect()
}

fn one(claims: &[Claim], name: &str) -> Option<String> {
    values(claims, name).into_iter().next()
}

fn is_type(ty: &str, base: &str) -> bool {
    ty == base || query::extends(ty, base)
}

fn fidelity(ty: &str) -> Option<f64> {
    query::attr(ty, "fidelity").first().and_then(|v| v.trim().parse().ok())
}

fn count(claims: &[Claim], name: &str, min: u32) -> Result<Option<u32>, String> {
    match one(claims, name) {
        None => Ok(None),
        Some(v) => match v.trim().parse::<u32>() {
            Ok(n) if n >= min => Ok(Some(n)),
            _ => Err(format!("`HAS {name}: {v}` is not a whole number of at least {min}")),
        },
    }
}

/// What a curried recipe takes from the recipe it curries, and so may not
/// declare: each would widen its scope or change its contract.
const INHERITED: [&str; 7] = ["mode", "spec", "signature", "output", "reads", "input-cap", "prompt"];

/// Everything wrong with a curried recipe: it binds one node, of the first
/// input type of a declared, uncurried two-input recipe that is not a fold,
/// and declares nothing it takes from it.
fn curried_problems(node: &str, base: &str, claims: &[Claim]) -> Vec<String> {
    let mut why = Vec::new();
    for attr in INHERITED.iter().filter(|a| one(claims, a).is_some()) {
        why.push(format!("a curried recipe takes its `{attr}` from {base}, so it declares none"));
    }
    if !query::types(base).iter().any(|t| t == RECIPE) {
        why.push(format!("it curries {base}, which is not a declared Recipe"));
    } else if !query::attr(base, "curries").is_empty() {
        why.push(format!("it curries {base}, which is itself curried"));
    } else {
        match query::attr(base, "signature").first().map(|s| g::parse_signature(s)) {
            Some(Ok(sig)) if sig.is_fold() => why.push(format!("it curries {base}, a fold, whose accumulator is not an input to bind")),
            Some(Ok(sig)) if sig.inputs.len() < 2 => {
                why.push(format!("it curries {base}, which takes one input, so binding it leaves nothing to derive from"))
            }
            Some(Ok(sig)) => {
                for b in values(claims, "binds").iter().take(1) {
                    let first = &sig.inputs[0];
                    if !query::types(b).iter().any(|t| is_type(t, first)) {
                        why.push(format!("it binds {b}, which is not a {first}, {base}'s first input"));
                    }
                }
            }
            _ => why.push(format!("it curries {base}, which has no signature")),
        }
    }
    if values(claims, "binds").is_empty() {
        why.push(format!("it curries {base} and declares no `HAS binds:` node"));
    }
    why.into_iter().map(|w| format!("recipe {node}: {w}")).collect()
}

/// A recipe's modes and how many inputs a rule gives it, through the
/// recipe it curries if it curries one.
fn call_shape(recipe: &str) -> (Vec<String>, Option<usize>) {
    let (of, bound) = match query::attr(recipe, "curries").into_iter().next() {
        Some(base) => (base, 1),
        None => (recipe.to_string(), 0),
    };
    let arity = query::attr(&of, "signature").first().and_then(|s| g::parse_signature(s).ok()).map(|s| s.call_arity().saturating_sub(bound));
    (query::attr(&of, "mode"), arity)
}

/// Everything wrong with a recipe's contract.
fn recipe_problems(node: &str, claims: &[Claim]) -> Vec<String> {
    if let Some(base) = one(claims, "curries") {
        return curried_problems(node, &base, claims);
    }
    let mut why = Vec::new();
    let mode = one(claims, "mode");
    let mode = match mode.as_deref() {
        Some(m @ ("integrate" | "derive" | "analyze")) => m.to_string(),
        Some(m) => {
            why.push(format!("mode `{m}` is not integrate, derive or analyze"));
            return why;
        }
        None => {
            why.push("it declares no `HAS mode:`".into());
            return why;
        }
    };
    if one(claims, "spec").is_none() {
        why.push("it declares no `HAS spec:`, so a producer has nothing to follow".into());
    }
    let sig: Option<Signature> = match one(claims, "signature") {
        None => {
            why.push("it declares no `HAS signature:`".into());
            None
        }
        Some(s) => match g::parse_signature(&s) {
            Ok(sig) => Some(sig),
            Err(e) => {
                why.push(e);
                None
            }
        },
    };
    let output = one(claims, "output");
    match (&output, &sig) {
        (None, _) => why.push("it declares no `HAS output:` type".into()),
        (Some(o), Some(s)) if *o != s.output => {
            why.push(format!("its output {o} is not its signature's output {}", s.output))
        }
        _ => {}
    }
    if let Some(sig) = &sig {
        if sig.is_fold() {
            if mode != "integrate" {
                why.push(format!("a fold ({} -> {}) must integrate, not {mode}", sig.inputs.join(", "), sig.output));
            }
            match count(claims, "branching", 2) {
                Ok(None) => why.push("a fold declares its reduction tree's `HAS branching:`".into()),
                Err(e) => why.push(e),
                _ => {}
            }
            match one(claims, "accumulator-kind").as_deref() {
                Some("bounded" | "references") => {}
                Some(k) => why.push(format!("accumulator kind `{k}` is not bounded or references")),
                None => why.push("a fold declares `HAS accumulator-kind: bounded` or `references`".into()),
            }
        }
        if mode == "analyze" {
            if !is_type(&sig.output, FINDINGS) {
                why.push(format!("an analyze recipe's output {} must extend {FINDINGS}", sig.output));
            }
        } else {
            let out = fidelity(&sig.output);
            let members: Vec<&String> = if sig.is_fold() { sig.inputs[1..].iter().collect() } else { sig.inputs.iter().collect() };
            for input in members {
                let (Some(o), Some(i)) = (out, fidelity(input)) else { continue };
                if mode == "integrate" && o <= i {
                    why.push(format!("integrate must move up the fidelity order, but {} ({o}) is not above {input} ({i})", sig.output));
                }
                if mode == "derive" && o >= i {
                    why.push(format!("derive must move down the fidelity order, but {} ({o}) is not below {input} ({i})", sig.output));
                }
            }
        }
    }
    if mode == "analyze" {
        match one(claims, "prompt") {
            None => why.push("an analyze recipe names its system prompt with `HAS prompt:`".into()),
            Some(p) if query::attr(&p, "text").is_empty() => why.push(format!("prompt {p} has no `HAS text:`")),
            _ => {}
        }
    }
    for v in values(claims, "reads") {
        if let Err(e) = g::parse_reads(&v) {
            why.push(e);
        }
    }
    if let Some(v) = one(claims, "input-cap") {
        if let Err(e) = g::parse_tokens(&v) {
            why.push(e);
        }
    }
    if let Some(v) = one(claims, "level") {
        match g::parse_level(&v) {
            Ok(Level::Range { .. }) if sig.as_ref().is_some_and(Signature::is_fold) => {
                why.push("a fold's level is `1 + highest member level`: adding members never raises it".into())
            }
            Ok(_) => {}
            Err(e) => why.push(e),
        }
    }
    if let Err(e) = count(claims, "fanout", 1) {
        why.push(e);
    }
    for v in values(claims, "verify") {
        match g::parse_verify(&v) {
            Ok(vs) if mode == "analyze" && vs.iter().any(|v| matches!(v, Verify::Embedding { .. })) => {
                why.push("an analyze refresh is claims, so it has no embedding check".into())
            }
            Ok(_) => {}
            Err(e) => why.push(e),
        }
    }
    for v in values(claims, "cutoff") {
        if let Err(e) = g::parse_cutoff(&v) {
            why.push(e);
        }
    }
    why.into_iter().map(|w| format!("recipe {node}: {w}")).collect()
}

/// A rule whose head calls a mode must name a declared recipe of that mode,
/// with the inputs its signature takes.
fn rule_problems(label: &str, heads: &[Head]) -> Vec<String> {
    let mut why = Vec::new();
    for head in heads {
        let Head::Call { name, args } = head else { continue };
        if !query::types(name).iter().any(|t| t == FN_MODE) {
            continue;
        }
        let recipe = match args.first() {
            Some(RTerm::Node(r)) => r.clone(),
            _ => {
                why.push(format!("{label}: {name}(…) names its recipe first"));
                continue;
            }
        };
        if !query::types(&recipe).iter().any(|t| t == RECIPE) {
            why.push(format!("{label} calls {recipe}, which is not a declared Recipe"));
            continue;
        }
        let (mode, arity) = call_shape(&recipe);
        if !mode.iter().any(|m| m == name) {
            why.push(format!("{label} calls {name}({recipe}, …), but {recipe} is a {} recipe", mode.join(", ")));
        }
        let given = args.len().saturating_sub(2);
        if args.len() < 3 {
            why.push(format!("{label}: {name}({recipe}, OUT, INPUT…) names its output node and inputs"));
        } else if let Some(n) = arity.filter(|n| *n != given) {
            why.push(format!("{label} gives {recipe} {given} inputs, and its signature takes {n}"));
        }
    }
    why
}

fn recipe_contract(d: Declaration) -> Verdict {
    let why = match &d.kind {
        DeclKind::Node(n) if n.claims.iter().any(|c| !c.via_has && c.relation == "IS" && c.object_id() == RECIPE) => {
            recipe_problems(&n.node, &n.claims)
        }
        DeclKind::Rule { label, rule, .. } => rule_problems(label, &rule.heads),
        _ => Vec::new(),
    };
    if why.is_empty() {
        Verdict::Pass
    } else {
        Verdict::Reject { why }
    }
}

// ---------------------------------------------------------------- law/freshness

fn freshness(f: FreshnessInput) -> FreshnessOutput {
    let latest = f.refreshes.iter().max_by_key(|r| r.seq);
    let state = match latest {
        None => "missing",
        Some(r) if r.basis == f.basis => "fresh",
        Some(_) => "stale",
    };
    let mut why = Vec::new();
    match latest {
        Some(r) if state == "stale" => why.push(format!("refreshed by {} at another basis", r.source)),
        _ => {}
    }
    why.extend(f.blocked.iter().cloned());
    if !f.waiting.is_empty() {
        why.push(format!("waiting for {} to be refreshed first", f.waiting.join(", ")));
    }
    if let Some(cap) = f.input_cap.filter(|cap| f.input_tokens > *cap) {
        why.push(format!("inputs are cut to {cap} tokens"));
    }
    let offered = state != "fresh" && f.blocked.is_empty() && f.waiting.is_empty();
    FreshnessOutput {
        state: state.into(),
        offered,
        verification_due: f.mode == "integrate" && f.pinned && !f.reconstructed && latest.is_some(),
        why,
    }
}

// ---------------------------------------------------------------- law/refresh

/// A JSON value against a JSON Schema subset: `type`, `required`,
/// `properties` and `items`.
fn check_schema(value: &serde_json::Value, schema: &serde_json::Value, at: &str, why: &mut Vec<String>) {
    use serde_json::Value;
    let kind = |v: &Value| match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    if let Some(want) = schema.get("type").and_then(Value::as_str) {
        let got = kind(value);
        if got != want && !(want == "number" && got == "integer") {
            why.push(format!("{at} is {got}, not {want}"));
            return;
        }
    }
    if let (Some(obj), Some(required)) = (value.as_object(), schema.get("required").and_then(Value::as_array)) {
        for key in required.iter().filter_map(Value::as_str) {
            if !obj.contains_key(key) {
                why.push(format!("{at} lacks required `{key}`"));
            }
        }
    }
    if let (Some(obj), Some(props)) = (value.as_object(), schema.get("properties").and_then(Value::as_object)) {
        for (key, sub) in props {
            if let Some(v) = obj.get(key) {
                check_schema(v, sub, &format!("{at}.{key}"), why);
            }
        }
    }
    if let (Some(items), Some(sub)) = (value.as_array(), schema.get("items")) {
        for (i, v) in items.iter().enumerate() {
            check_schema(v, sub, &format!("{at}[{i}]"), why);
        }
    }
}

fn refresh(a: AdmitInput) -> Verdict {
    let w = &a.write;
    if w.retract {
        return Verdict::Pass;
    }
    let node = w.claim.object_id();
    let Some(info) = query::freshness(&node) else {
        return Verdict::reject(format!("{node} is not derived by any recipe, so it has nothing to refresh"));
    };
    let Some(basis) = w.claim.context("basis") else {
        return Verdict::reject(format!("a refresh of {node} names the basis it read with `@basis:`"));
    };
    if info.state == "fresh" && info.basis == basis {
        return Verdict::reject(format!("{node} is already fresh at basis {}", short(basis)));
    }
    if info.basis != basis {
        return Verdict::reject(format!(
            "{node} is advertised at basis {}, not {}: refresh against the current contract",
            short(&info.basis),
            short(basis)
        ));
    }
    if !info.offered {
        return Verdict::reject(format!("no refresh contract is offered for {node}: {}", info.why.join("; ")));
    }
    if let Some(cap) = query::attr("store", "refresh-rate").first().and_then(|v| v.trim().parse::<u32>().ok()) {
        let load = query::refresh_load(&w.source);
        if load > cap {
            return Verdict::reject(format!("{} is over the store's refresh rate ({load} of {cap} today)", w.source));
        }
    }
    let Some(rev) = w.claim.context("rev") else {
        return Verdict::reject(format!("a refresh of {node} names the revision it wrote with `@rev:`"));
    };
    let Some(check) = query::embedding_check(&node, rev) else {
        return Verdict::reject(format!("{node}@{rev} is not a recorded revision"));
    };
    let content = check.content.clone().unwrap_or_default();
    if info.mode == "analyze" {
        return match taggart_syntax::parse_claims(&content) {
            Ok(_) => Verdict::Pass,
            Err(e) => Verdict::reject(format!("{node}@{rev} is not claim text: {e}")),
        };
    }
    if let Some(schema) = info.output.as_deref().and_then(|t| query::attr(t, "schema").into_iter().next()) {
        let Ok(schema) = serde_json::from_str::<serde_json::Value>(&schema) else {
            return Verdict::reject(format!("the schema of {} is not JSON", info.output.unwrap_or_default()));
        };
        let value = match serde_json::from_str::<serde_json::Value>(&content) {
            Ok(v) => v,
            Err(e) => return Verdict::reject(format!("{node}@{rev} is not JSON: {e}")),
        };
        let mut why = Vec::new();
        check_schema(&value, &schema, "the output", &mut why);
        if !why.is_empty() {
            return Verdict::Reject { why: why.into_iter().map(|w| format!("{node}@{rev} does not match its schema: {w}")).collect() };
        }
    }
    let verify: Vec<Verify> = query::attr(&info.recipe, "verify").iter().filter_map(|v| g::parse_verify(v).ok()).flatten().collect();
    if check.to_inputs.is_empty() {
        return Verdict::Pass;
    }
    for v in verify {
        let Verify::Embedding { floor } = v else { continue };
        if let Some(floor) = floor {
            if let Some(low) = check.to_inputs.iter().copied().filter(|c| *c < floor).min() {
                return Verdict::reject(format!(
                    "{node}@{rev} fails its embedding check: cosine {} to an input is below {}",
                    permille(low),
                    permille(floor)
                ));
            }
        }
        if info.mode == "derive" {
            if let (Some(between), Some(low)) = (check.between_inputs, check.to_inputs.iter().copied().min()) {
                if low <= between {
                    return Verdict::reject(format!(
                        "{node}@{rev} does not pay for itself: it is no closer to its inputs ({}) than they are to each other ({})",
                        permille(low),
                        permille(between)
                    ));
                }
            }
        }
    }
    Verdict::Pass
}

fn permille(p: i32) -> String {
    format!("{:.3}", p as f64 / 1000.0)
}

fn short(hex: &str) -> &str {
    &hex[..hex.len().min(12)]
}

impl Laws for GenerativeLaws {
    fn parse(law: &str, input: ParseInput) -> Result<ParseOutput, Failure> {
        match law {
            "grammar/signature" => Ok(signature(input)),
            _ => Err(unknown(law)),
        }
    }

    fn register(law: &str, d: Declaration) -> Result<Verdict, Failure> {
        match law {
            "law/recipe-contract" => Ok(recipe_contract(d)),
            _ => Err(unknown(law)),
        }
    }

    fn admit(law: &str, a: AdmitInput) -> Result<Verdict, Failure> {
        match law {
            "law/refresh" => Ok(refresh(a)),
            _ => Err(unknown(law)),
        }
    }

    fn freshness(law: &str, f: FreshnessInput) -> Result<FreshnessOutput, Failure> {
        match law {
            "law/freshness" => Ok(freshness(f)),
            _ => Err(unknown(law)),
        }
    }
}

taggart_law_sdk::laws!(GenerativeLaws);
