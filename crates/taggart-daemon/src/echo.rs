//! An echoing producer, for tests: it reports each delivery, and with a
//! template it answers with claims made from the delivered write.

use std::sync::{Arc, Mutex};

use taggart_engine::{Delivery, Producer, ProducerOutput};

/// What a producer was delivered, and what it answered, for the daemon to
/// send as `echo` notes after the request that ran the delivery.
pub type EchoLog = Arc<Mutex<Vec<String>>>;

pub struct Echo {
    name: String,
    template: Option<String>,
    log: EchoLog,
}

impl Echo {
    pub fn new(name: &str, template: Option<String>, log: EchoLog) -> Echo {
        Echo { name: name.to_string(), template, log }
    }
}

/// A template with `{subject}`, `{relation}`, `{object}`, `{source}` and
/// `{seq}` filled from a delivery.
pub fn fill(template: &str, d: &Delivery) -> String {
    template
        .replace("{subject}", &d.claim.subject.canonical())
        .replace("{relation}", &d.claim.relation)
        .replace("{object}", &d.claim.object.canonical())
        .replace("{source}", &d.source)
        .replace("{seq}", &d.seq.to_string())
}

fn delivery(d: &Delivery) -> String {
    let verb = if d.retract { "retraction of" } else { "write of" };
    format!("{verb} {} by {} [{}]", taggart_syntax::print::claim(&d.claim), d.source, crate::short(&d.id))
}

impl Producer for Echo {
    fn deliver(&mut self, d: &Delivery) -> Result<ProducerOutput, String> {
        let answer = match (&self.template, d.retract) {
            (Some(t), false) => {
                let text = fill(t, d);
                taggart_syntax::parse_claims(&text)
                    .map(|cs| cs.into_iter().map(|p| p.claim).collect::<Vec<_>>())
                    .map_err(|e| format!("{} could not parse its template output `{text}`: {e}", self.name))
            }
            _ => Ok(Vec::new()),
        };
        let mut line = format!("{} got the {}", self.name, delivery(d));
        match &answer {
            Ok(cs) if cs.is_empty() => {}
            Ok(cs) => {
                let texts: Vec<String> = cs.iter().map(taggart_syntax::print::claim).collect();
                line.push_str(&format!(" and proposes {}", texts.join(", ")));
            }
            Err(e) => line.push_str(&format!(" and fails: {e}")),
        }
        self.log.lock().unwrap().push(line);
        answer.map(ProducerOutput::claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taggart_model::{Claim, ClaimId, Modality, Term};

    fn delivery() -> Delivery {
        Delivery {
            producer: "producer:echo".into(),
            seq: 42,
            id: ClaimId("ab".repeat(32)),
            claim: Claim::new(Term::node("mod:a"), Modality::Observed, "PROVIDES", Term::node("cap:x")),
            source: "extractor:lsp".into(),
            retract: false,
        }
    }

    #[test]
    fn a_template_is_filled_from_the_delivery() {
        let d = delivery();
        assert_eq!(fill("{subject} LIKELY REQUIRES {object}", &d), "mod:a LIKELY REQUIRES cap:x");
        assert_eq!(fill("{relation} {source} {seq}", &d), "PROVIDES extractor:lsp 42");
    }

    #[test]
    fn it_answers_with_the_template_claims_and_logs_the_delivery() {
        let log = EchoLog::default();
        let mut echo = Echo::new("producer:echo", Some("{subject} LIKELY REQUIRES {object}".into()), log.clone());
        let claims = echo.deliver(&delivery()).unwrap().claims;
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].modality, Modality::Empirical);
        let lines = log.lock().unwrap();
        assert!(lines[0].contains("proposes mod:a LIKELY REQUIRES cap:x"), "{lines:?}");
    }

    #[test]
    fn without_a_template_it_only_listens() {
        let mut echo = Echo::new("producer:echo", None, EchoLog::default());
        assert!(echo.deliver(&delivery()).unwrap().claims.is_empty());
    }
}
