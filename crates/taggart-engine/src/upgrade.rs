//! Law upgrades. A new pin judges writes from the point it activates; what
//! was committed before stays as it was. A re-admission sweep re-judges
//! committed writes under one law and marks each that would now fail.

use std::collections::BTreeMap;

use taggart_host::entry;
use taggart_model::io::{AdmitInput, KeyOutput};
use taggart_model::{ClaimId, Verdict, Write};
use taggart_ports::{Assertion, Backend, Edge, Effect, FactPort, LawUse, LogPort, LogRecord, ProjectionPort, SupportKind};

use crate::{Engine, EngineError, LoadedLaw};

/// One write a sweep marked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Readmission {
    pub id: ClaimId,
    pub source: String,
    pub verdict: Verdict,
    /// Retracted for its source, rather than marked.
    pub retracted: bool,
}

impl<B: Backend> Engine<B> {
    /// Re-judges each live claim's latest assertion by each source under
    /// admit law `label`, as the source wrote it. One the law would now
    /// reject, hold, or cap is marked `#suggested`, or with `retract` is
    /// retracted for that source; a demotion adds its tag. Each mark is a
    /// logged commit naming the law. Axioms and derivations are not
    /// re-judged: rules re-derive from what stays usable.
    pub fn readmit(&mut self, label: &str, retract: bool) -> Result<Vec<Readmission>, EngineError> {
        let law = self
            .laws
            .get(label)
            .filter(|l| l.def.hook == "admit" && l.package.is_some())
            .cloned()
            .ok_or_else(|| EngineError::Law(format!("{label} is not a resolved admit law")))?;
        let mut out = Vec::new();
        for id in self.stores.projection.live() {
            let Some(stored) = self.stores.facts.claim(&id) else { continue };
            let key = KeyOutput { id: id.clone(), key: stored.key.clone() };
            let mut latest: BTreeMap<String, Assertion> = BTreeMap::new();
            for a in self.stores.facts.series(&id) {
                latest.insert(a.source.clone(), a);
            }
            let asserted: Vec<String> = self
                .stores
                .facts
                .supports(&id)
                .into_iter()
                .filter(|s| s.kind == SupportKind::Asserted)
                .map(|s| s.via)
                .collect();
            for (source, last) in latest {
                if last.retracted || source == self.kernel || !asserted.contains(&source) {
                    continue;
                }
                let mut write = Write::new(last.claim.clone(), &source);
                write.anchor = last.anchor.clone();
                if !self.matches(&law.def.matches, &write) || !self.applies(label, &key.key.subject) {
                    continue;
                }
                let input = AdmitInput { write: self.write_view(&write, &key, false) };
                let verdict = self.judge::<entry::Admit>(&law, &input, 0);
                let tag = match &verdict {
                    Verdict::Pass | Verdict::Split { .. } => continue,
                    Verdict::Demote { tag, .. } => Some(tag.clone()),
                    _ if retract => None,
                    _ => Some("suggested".to_string()),
                };
                if tag.as_ref().is_some_and(|t| last.claim.has_tag(t)) {
                    continue;
                }
                let retracted = tag.is_none();
                self.mark(&law, &key, &last, &verdict, tag).map_err(EngineError::Law)?;
                out.push(Readmission { id: id.clone(), source, verdict, retracted });
            }
        }
        self.settle();
        Ok(out)
    }

    fn mark(&mut self, law: &LoadedLaw, key: &KeyOutput, last: &Assertion, verdict: &Verdict, tag: Option<String>) -> Result<(), String> {
        let mut claim = last.claim.clone();
        if let Some(t) = &tag {
            claim.add_tag(t);
        }
        let mut write = Write::new(claim.clone(), &last.source);
        write.anchor = last.anchor.clone();
        write.retract = tag.is_none();
        let proposal = self.new_proposal();
        let log = |e: taggart_ports::PortError| e.to_string();
        self.stores.log.append(LogRecord::Proposal { id: proposal, write }).map_err(log)?;
        let label = law.def.label.clone();
        self.stores.log.append(LogRecord::Verdict { proposal, law: label.clone(), verdict: verdict.clone() }).map_err(log)?;
        let fingerprint = law.def.pin.as_ref().map(|p| p.fingerprint.clone()).unwrap_or_default();
        let laws = vec![LawUse { law: label, fingerprint }];
        let seq = self.stores.log.head() + 1;
        let effect = match tag {
            Some(_) => Effect {
                key: key.key.clone(),
                stored: Some(claim.clone()),
                assertion: Assertion { seq, tags: claim.tags.clone(), claim, ..last.clone() },
                superseded: Vec::new(),
                removed: Vec::new(),
                added: Vec::new(),
            },
            None => Effect {
                key: key.key.clone(),
                stored: None,
                assertion: Assertion { seq, confidence: 0, retracted: true, ..last.clone() },
                superseded: Vec::new(),
                removed: self
                    .stores
                    .facts
                    .supports(&key.id)
                    .iter()
                    .filter(|s| s.kind == SupportKind::Asserted && s.via == last.source)
                    .map(Edge::from)
                    .collect(),
                added: Vec::new(),
            },
        };
        let record = LogRecord::Commit { proposal, claim: key.id.clone(), laws, effect: Some(Box::new(effect.clone())) };
        self.stores.log.append(record).map_err(log)?;
        self.apply_effect(&key.id, seq, &effect).map_err(log)?;
        self.changed.insert(key.id.clone());
        if key.key.modality.is_normative() {
            self.activation_pending = true;
        }
        Ok(())
    }
}
