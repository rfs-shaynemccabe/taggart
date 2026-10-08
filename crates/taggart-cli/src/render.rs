//! Text for what the daemon answers.

use std::collections::BTreeMap;

use taggart_model::io::RevPoint;
use taggart_model::query::FreshnessInfo;
use taggart_model::{Claim, ClaimId, Confidence, Verdict};
use taggart_wire::{Call, Contract, Delivery, Held, LawLeaf, LogEntry, LogEvent, OpInfo, Outcome, Reply, Resolved, SearchHit, SourceStatus, Status, Why};

/// How much of an id or fingerprint to show.
pub const SHORT: usize = 8;
pub const FINGERPRINT: usize = 12;

pub fn short(id: &ClaimId) -> &str {
    let s = id.as_str();
    &s[..s.len().min(SHORT)]
}

pub fn fingerprint(fp: &str) -> &str {
    &fp[..fp.len().min(FINGERPRINT)]
}

/// A tool stamp with its fingerprint shortened: `1.2.0@sha256:9f2c…`.
fn stamp(tool: &str) -> String {
    match tool.rsplit_once("sha256:") {
        Some((at, fp)) => format!("{at}sha256:{}", fingerprint(fp)),
        None => tool.to_string(),
    }
}

pub fn claim(c: &Claim) -> String {
    taggart_syntax::print::claim(c)
}

/// A declared source: what it pins, then what it runs or why it does not.
pub fn source(s: &SourceStatus) -> String {
    let pin = s.implementation.as_deref().unwrap_or("(no implementation)");
    let state = match (&s.fingerprint, &s.disabled) {
        (Some(fp), _) => {
            let running = if s.running { "running" } else { "idle" };
            format!("verified {} as {}, {running}", fingerprint(fp), s.runs_as.as_deref().unwrap_or("?"))
        }
        (None, Some(why)) => format!("disabled: {why}"),
        (None, None) => "not resolved".into(),
    };
    format!("{} ({}) {pin}\n   {state}", s.name, s.kind)
}

/// One leaf of the law root.
pub fn leaf(l: &LawLeaf) -> String {
    let mut line = format!("{} @ {}", l.label, fingerprint(&l.fingerprint));
    if let Some(s) = &l.conformance {
        line.push_str(&format!(" suite {}", fingerprint(s)));
    }
    for s in &l.supersedes {
        line.push_str(&format!(" supersedes {}", fingerprint(s)));
    }
    for r in &l.requires {
        line.push_str(&format!(" requires `{r}`"));
    }
    line
}

pub fn confidence(c: Confidence) -> String {
    if c.is_multiple_of(10) {
        format!("{}%", c / 10)
    } else {
        format!("{}.{}%", c / 10, c % 10)
    }
}

fn why_suffix(why: &[String]) -> String {
    if why.is_empty() {
        String::new()
    } else {
        format!(": {}", why.join("; "))
    }
}

/// One write's outcome, with the claim as written when the request named
/// one, and the caps and demotions its proposal got.
pub fn outcome(o: &Outcome) -> String {
    let what = o.submitted.as_ref().map(|c| format!(" {}", claim(c))).unwrap_or_default();
    let law = o.law.as_deref().unwrap_or("?");
    match o.status {
        Status::Committed | Status::CommittedWithChanges => {
            let id = o.id.as_ref().map(short).unwrap_or_default();
            let mut line = format!("committed {} [{id}]", o.claim.as_ref().map(claim).unwrap_or_default());
            for j in &o.judged {
                match &j.verdict {
                    Verdict::Cap { modality, why } => {
                        line.push_str(&format!(" (capped to {} by {}{})", modality.name(), j.law, why_suffix(why)))
                    }
                    Verdict::Demote { tag, why } => line.push_str(&format!(" (demoted #{tag} by {}{})", j.law, why_suffix(why))),
                    _ => {}
                }
            }
            line
        }
        Status::Refused => format!("rejected{what} by {law}{}", why_suffix(&o.why)),
        Status::Held => format!("held{what} in {} by {law}{}", o.queue.as_deref().unwrap_or("?"), why_suffix(&o.why)),
        Status::Blocked => format!("blocked{what} on {law}"),
    }
}

pub fn resolved(r: &Resolved) -> String {
    let mut line = format!("{} [{}] {}", claim(&r.claim), short(&r.id), confidence(r.belief.confidence));
    if !r.belief.sources.is_empty() {
        let from: Vec<String> = (r.belief.sources.iter())
            .map(|s| match r.stamps.get(s) {
                Some(tool) => format!("{s} ({})", stamp(tool)),
                None => s.clone(),
            })
            .collect();
        line.push_str(&format!(" from {}", from.join(", ")));
    }
    for t in &r.projection.tags {
        line.push_str(&format!(" #{t}"));
    }
    if r.belief.negated {
        line.push_str(" (negated)");
    }
    if !r.belief.live {
        line.push_str(" (not live)");
    }
    if !r.projection.visible {
        line.push_str(" (hidden)");
    }
    line
}

pub fn verdict(v: &Verdict) -> String {
    match v {
        Verdict::Pass => "pass".into(),
        Verdict::Cap { modality, why } => format!("cap to {}{}", modality.name(), why_suffix(why)),
        Verdict::Demote { tag, why } => format!("demote #{tag}{}", why_suffix(why)),
        Verdict::Hold { queue, why } => format!("hold in {queue}{}", why_suffix(why)),
        Verdict::Reject { why } => format!("reject{}", why_suffix(why)),
        Verdict::Split { parts, why } => format!("split into {}{}", parts.len(), why_suffix(why)),
    }
}

pub fn why(w: &Why) -> String {
    let text_of = |id: &ClaimId| w.texts.get(id).cloned().unwrap_or_else(|| format!("[{}]", short(id)));
    let mut out = Vec::new();
    out.push("supports:".to_string());
    if w.supports.is_empty() {
        out.push("  (none)".into());
    }
    for s in &w.supports {
        out.push(format!("  {} via {}", s.kind.name(), s.via));
        for b in &s.because {
            out.push(format!("    because {}", text_of(b)));
        }
    }
    let (passed, judged): (Vec<_>, Vec<_>) = w.verdicts.iter().partition(|j| j.verdict == Verdict::Pass);
    if !w.verdicts.is_empty() {
        out.push("verdicts:".into());
        for j in judged {
            out.push(format!("  {}: {}", j.law, verdict(&j.verdict)));
        }
        if !passed.is_empty() {
            let mut laws: Vec<&str> = Vec::new();
            for j in &passed {
                if !laws.contains(&j.law.as_str()) {
                    laws.push(&j.law);
                }
            }
            out.push(format!("  passed: {}", laws.join(", ")));
        }
    }
    if !w.explanation.is_empty() {
        out.push("explanation:".into());
        out.extend(w.explanation.iter().map(|e| format!("  {e}")));
    }
    if !w.stamps.is_empty() {
        out.push("written as:".into());
        out.extend(w.stamps.iter().map(|(source, tool)| format!("  {source}: {}", stamp(tool))));
    }
    if !w.laws.is_empty() {
        out.push("admitted by:".into());
        let mut by: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for l in &w.laws {
            by.entry(l.fingerprint.as_str()).or_default().push(&l.law);
        }
        for (fp, laws) in by {
            out.push(format!("  @ {}: {}", fingerprint(fp), laws.join(", ")));
        }
    }
    out.join("\n")
}

pub fn held(h: &Held) -> String {
    format!("{} by {} in {} by {}{}", claim(&h.write.claim), h.write.source, h.queue, h.law, why_suffix(&h.why))
}

pub fn call(c: &Call) -> String {
    let args: Vec<String> = c.args.iter().map(|a| a.canonical()).collect();
    format!("{}({}) from {}", c.name, args.join(", "), c.rule)
}

/// An operation: its id, kind, status and progress, and who started it.
pub fn op(o: &OpInfo) -> String {
    let total = o.progress.total.map(|t| format!(" of {t}")).unwrap_or_default();
    let at = if o.progress.text.is_empty() { String::new() } else { format!(": {}", o.progress.text) };
    format!("operation {} {} {} ({}{total}){at}, started by {}", o.id, o.kind, o.status.name(), o.progress.done, o.starter)
}

/// What a finished operation answered, in a line.
pub fn answer(r: &Reply) -> String {
    match r {
        Reply::Report(r) => format!("{} on {}@{}: {} proposals, {} retracted", r.extractor, r.node, r.rev, r.outcomes.len(), r.retracted.len()),
        Reply::Outcomes(os) => format!("{} proposals from jobs", os.len()),
        Reply::Swept(s) => format!("kept {}, evicted {}", s.kept.len(), s.evicted.len()),
        Reply::Replayed(r) => format!("{} mismatches, {} unreplayable", r.mismatches.len(), r.unreplayable.len()),
        Reply::Indexed(i) => format!("indexed {} nodes in {} chunks, {} not indexed", i.nodes, i.chunks, i.failed.len()),
        _ => "answered".to_string(),
    }
}

/// A search hit: the node at the revision indexed, its score, title and
/// heading, then the start of its chunk.
pub fn hit(h: &SearchHit) -> String {
    const WORDS: usize = 24;
    let mut s = format!("{}@{} {:.3}", h.node, h.rev, h.score);
    if let Some(t) = &h.title {
        s.push_str(&format!(" {t:?}"));
    }
    if !h.heading.is_empty() && h.title.as_deref() != Some(h.heading.as_str()) {
        s.push_str(&format!(" > {}", h.heading));
    }
    let words: Vec<&str> = h.text.split_whitespace().collect();
    let more = if words.len() > WORDS { " ..." } else { "" };
    s.push_str(&format!("\n   {}{more}", words[..words.len().min(WORDS)].join(" ")));
    s
}

pub fn delivery(d: &Delivery) -> String {
    let verb = if d.retract { "retraction of" } else { "write of" };
    format!("{verb} {} by {} [{}]", claim(&d.claim), d.source, short(&d.id))
}

/// A derived node's freshness: its state and recipe, the basis and the
/// inputs it covers, and why no refresh is offered.
pub fn freshness(f: &FreshnessInfo) -> String {
    let mut s = format!("{} is {} ({} by {}) at basis {}", f.node, f.state, f.mode, f.recipe, fingerprint(&f.basis));
    let inputs: Vec<String> = f.inputs.iter().map(RevPoint::to_string).collect();
    s.push_str(&format!("\n   inputs: {}", if inputs.is_empty() { "(none)".into() } else { inputs.join(", ") }));
    if let Some(r) = &f.refreshed {
        let rev = r.rev.as_ref().map(|r| format!("@{r}")).unwrap_or_default();
        s.push_str(&format!("\n   refreshed{rev} by {} at basis {} (seq {})", r.source, fingerprint(&r.basis), r.seq));
    }
    s.push_str(if f.offered { "\n   a refresh is offered" } else { "\n   no refresh is offered" });
    for w in &f.why {
        s.push_str(&format!("\n   - {w}"));
    }
    if f.verification_due {
        s.push_str("\n   verification is due: nobody has reconstructed its inputs from it");
    }
    s
}

/// What refreshing a node takes, as its contract says.
pub fn contract(c: &Contract) -> String {
    let mut s = format!("contract for {}: {}", c.producer, c.spec);
    if let Some(o) = &c.output {
        s.push_str(&format!("\n   output {o}{}", if c.schema.is_some() { ", with a schema" } else { "" }));
    }
    for i in &c.inputs {
        let cut = if i.truncated { ", cut to the input cap" } else { "" };
        s.push_str(&format!("\n   reads {}@{}: {} bytes{cut}", i.node, i.rev, i.content.len()));
    }
    if let Some(p) = &c.prompt {
        s.push_str(&format!("\n   system prompt: {} bytes", p.len()));
    }
    if !c.vocabulary.is_empty() {
        let v: Vec<&str> = c.vocabulary.iter().map(|v| v.relation.as_str()).collect();
        s.push_str(&format!("\n   may find: {}", v.join(", ")));
    }
    s
}

/// A stale or missing node, one line.
pub fn stale(f: &FreshnessInfo) -> String {
    let offer = if f.offered { "offered".to_string() } else { format!("not offered{}", why_suffix(&f.why)) };
    format!("{} {} ({}), {offer}", f.node, f.state, f.recipe)
}

pub fn record(e: &LogEntry) -> String {
    let body = match &e.event {
        LogEvent::Genesis { text, writer, .. } => format!("genesis {text} by {writer}"),
        LogEvent::Revision { node, rev, content_hash, author } => {
            let by = author.as_ref().map(|a| format!(" by {a}")).unwrap_or_default();
            format!("revision {node}@{rev} {}{by}", fingerprint(content_hash))
        }
        LogEvent::Proposal { proposal, retract, claim: c, source } => {
            let verb = if *retract { "retract" } else { "write" };
            format!("proposal #{proposal} {verb} {} by {source}", claim(c))
        }
        LogEvent::Verdict { proposal, law, verdict: v } => format!("verdict #{proposal} {law}: {}", verdict(v)),
        LogEvent::Commit { proposal, text, .. } => format!("commit #{proposal} {text}"),
        LogEvent::Withdrawn { support, via, text, .. } => format!("withdrawn {} support via {via} of {text}", support.name()),
        LogEvent::Blocked { proposal, law } => format!("blocked #{proposal} on {law}"),
        LogEvent::Release { law, fingerprint: fp } => format!("release {law} @ {}", fingerprint(fp)),
        LogEvent::Ref { name, heads } => {
            let heads: Vec<String> = heads.iter().map(|h| h.to_string()).collect();
            format!("ref {name} {}", heads.join(" "))
        }
        LogEvent::Laws { root, leaves } => format!("laws {} over {leaves} laws", fingerprint(root)),
    };
    format!("{:>5} {body}", e.seq)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidence_is_a_percentage() {
        assert_eq!(confidence(1000), "100%");
        assert_eq!(confidence(855), "85.5%");
        assert_eq!(confidence(0), "0%");
    }
}
