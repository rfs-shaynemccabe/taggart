//! The engine's records as wire records.

use taggart_engine::{Delivery, Held, LawStatus, RecordedCall, RefreshContract, Resolved, SearchHit};
use taggart_ports::{LawLeaf, LogRecord, Seq, SupportKind};
use taggart_runner::SourceStatus;
use taggart_wire as wire;

pub fn resolved(r: &Resolved) -> wire::Resolved {
    wire::Resolved {
        id: r.id.clone(),
        claim: r.claim.clone(),
        belief: r.belief.clone(),
        projection: r.projection.clone(),
        freshness: r.freshness.clone(),
        stamps: r.stamps.iter().cloned().collect(),
    }
}

pub fn support_kind(k: SupportKind) -> wire::SupportKind {
    match k {
        SupportKind::Derivation => wire::SupportKind::Derived,
        SupportKind::Existence => wire::SupportKind::Exists,
        SupportKind::Asserted => wire::SupportKind::Asserted,
        SupportKind::Pin => wire::SupportKind::Pinned,
    }
}

pub fn held(h: &Held) -> wire::Held {
    wire::Held { proposal: h.proposal.0, write: h.write.clone(), law: h.law.clone(), queue: h.queue.clone(), why: h.why.clone() }
}

pub fn call(c: &RecordedCall) -> wire::Call {
    wire::Call { rule: c.rule.clone(), name: c.name.clone(), args: c.args.clone(), because: c.because.clone() }
}

pub fn law_status(l: LawStatus) -> wire::LawStatus {
    wire::LawStatus { label: l.label, hook: l.hook, fingerprint: l.fingerprint, error: l.error }
}

pub fn source(s: &SourceStatus) -> wire::SourceStatus {
    wire::SourceStatus {
        name: s.name.clone(),
        kind: s.kind.name().to_string(),
        implementation: s.implementation.clone(),
        fingerprint: s.fingerprint.clone(),
        disabled: s.disabled.clone(),
        runs_as: s.runs_as.map(str::to_string),
        running: s.running,
    }
}

pub fn leaf(l: &LawLeaf) -> wire::LawLeaf {
    wire::LawLeaf {
        label: l.label.clone(),
        fingerprint: l.fingerprint.clone(),
        conformance: l.conformance.clone(),
        abi: l.abi.clone(),
        supersedes: l.supersedes.clone(),
        requires: l.requires.clone(),
    }
}

pub fn delivery(d: &Delivery) -> wire::Delivery {
    wire::Delivery {
        producer: d.producer.clone(),
        seq: d.seq,
        id: d.id.clone(),
        claim: d.claim.clone(),
        source: d.source.clone(),
        retract: d.retract,
    }
}

pub fn hit(h: SearchHit) -> wire::SearchHit {
    wire::SearchHit { node: h.node, rev: h.rev, chunk: h.chunk, score: h.score, title: h.title, heading: h.heading, text: h.text }
}

pub fn contract(c: RefreshContract) -> wire::Contract {
    wire::Contract {
        producer: c.producer,
        node: c.node,
        head: c.head,
        recipe: c.recipe,
        mode: c.mode,
        spec: c.spec,
        output: c.output,
        schema: c.schema,
        prompt: c.prompt,
        basis: c.basis,
        inputs: c
            .inputs
            .into_iter()
            .map(|i| wire::ContractInput { node: i.node, rev: i.rev, content: wire::Content::from_bytes(i.content), truncated: i.truncated })
            .collect(),
        input_cap: c.input_cap,
        vocabulary: c
            .vocabulary
            .into_iter()
            .map(|v| wire::Vocabulary { relation: v.relation, gloss: v.gloss, domain: v.domain, range: v.range, modalities: v.modalities })
            .collect(),
        known: c.known,
    }
}

/// A log record; `text_of` names the claim a record refers to by id.
pub fn log_entry(seq: Seq, r: LogRecord, text_of: &dyn Fn(&taggart_model::ClaimId) -> String) -> wire::LogEntry {
    use wire::LogEvent as E;
    let event = match r {
        LogRecord::Genesis { claim, writer } => E::Genesis { text: text_of(&claim), claim, writer },
        LogRecord::Revision(r) => E::Revision { node: r.node, rev: r.rev, content_hash: r.content_hash, author: r.author },
        LogRecord::Proposal { id, write } => E::Proposal { proposal: id.0, retract: write.retract, claim: write.claim, source: write.source },
        LogRecord::Verdict { proposal, law, verdict } => E::Verdict { proposal: proposal.0, law, verdict },
        LogRecord::Commit { proposal, claim, .. } => E::Commit { proposal: proposal.0, text: text_of(&claim), claim },
        LogRecord::Withdrawn(e) => E::Withdrawn { support: support_kind(e.kind), via: e.via, text: text_of(&e.claim), claim: e.claim },
        LogRecord::Blocked { proposal, law } => E::Blocked { proposal: proposal.0, law },
        LogRecord::Release { law, fingerprint } => E::Release { law, fingerprint },
        LogRecord::Ref { name, heads } => E::Ref { name, heads },
        LogRecord::Laws { root, leaves, .. } => E::Laws { root, leaves: leaves.len() },
    };
    wire::LogEntry { seq, event }
}
