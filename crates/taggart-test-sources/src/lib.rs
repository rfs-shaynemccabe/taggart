//! Sources for tests and examples, each both a process binary and a WASI
//! component.
//!
//! - `claim-text`: an extractor whose output is the revision's content, read
//!   as claim text. A revision states exactly what the extractor finds in it.
//! - `echo`: a producer whose config is a template. It answers each delivery
//!   with the template filled from the delivered claim: `{subject}`,
//!   `{relation}`, `{object}`, `{source}` and `{seq}`. Without a config, or
//!   for a retraction, it proposes nothing.
//! - `batch-text`: `claim-text` in batches, one per line of claim text, each
//!   checkpointed by how many lines it has sent. Its config, if any, is how
//!   many milliseconds to wait before each batch.

use taggart_source_sdk::{Delivery, Emitter, Extractor, Input, Output, Producer, Revision};

pub struct ClaimText;

impl Extractor for ClaimText {
    fn extract(input: Revision, _: Option<&[u8]>) -> Result<Output, String> {
        let text = String::from_utf8(input.content).map_err(|_| format!("{}@{} is not text", input.node, input.rev))?;
        Ok(Output::claims(text))
    }
}

pub struct BatchText;

impl Extractor for BatchText {
    fn extract_batched(input: Input, config: Option<&[u8]>, emit: &mut Emitter<'_>) -> Result<Output, String> {
        let r = &input.revision;
        let text = std::str::from_utf8(&r.content).map_err(|_| format!("{}@{} is not text", r.node, r.rev))?;
        let delay = config.and_then(|c| std::str::from_utf8(c).ok()?.trim().parse::<u64>().ok()).unwrap_or(0);
        let skip = input.resume().map_or(Ok(0), |c| c.parse::<usize>().map_err(|_| format!("`{c}` is not a checkpoint of mine")))?;
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        for (i, line) in lines.iter().enumerate().skip(skip) {
            if delay > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
            emit.batch(Output::claims(*line), (i + 1).to_string())?;
        }
        Ok(Output::default())
    }
}

pub struct Echo;

/// The parts of a simple claim's canonical text, `S [MODALITY] R O [@c:v]`.
fn parts(claim: &str) -> Option<(&str, &str, &str)> {
    let words: Vec<&str> = claim.split_whitespace().take_while(|w| !w.starts_with('@')).collect();
    match words.as_slice() {
        [s, .., r, o] => Some((s, r, o)),
        _ => None,
    }
}

pub fn fill(template: &str, d: &Delivery) -> Result<String, String> {
    let (subject, relation, object) = parts(&d.claim).ok_or_else(|| format!("`{}` is not a simple claim", d.claim))?;
    Ok(template
        .replace("{subject}", subject)
        .replace("{relation}", relation)
        .replace("{object}", object)
        .replace("{source}", &d.source)
        .replace("{seq}", &d.seq.to_string()))
}

impl Producer for Echo {
    fn deliver(d: Delivery, config: Option<&[u8]>) -> Result<Output, String> {
        let Some(template) = config.filter(|_| !d.retract) else { return Ok(Output::default()) };
        let template = std::str::from_utf8(template).map_err(|_| "the template is not text".to_string())?;
        Ok(Output::claims(fill(template.trim(), &d)?))
    }
}

#[cfg(feature = "wasi-claim-text")]
taggart_source_sdk::export_source!(extractor: ClaimText);

#[cfg(feature = "wasi-batch-text")]
taggart_source_sdk::export_source!(batched_extractor: BatchText);

#[cfg(feature = "wasi-echo")]
taggart_source_sdk::export_source!(producer: Echo);

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery(claim: &str) -> Delivery {
        Delivery {
            producer: "producer:echo".into(),
            seq: 7,
            id: "ab".repeat(32),
            claim: claim.into(),
            source: "extractor:text".into(),
            retract: false,
        }
    }

    #[test]
    fn echo_fills_its_template() {
        let out = Echo::deliver(delivery("mod:a PROVIDES cap:x"), Some(b"{subject} LIKELY REQUIRES {object}")).unwrap();
        assert_eq!(out.claims, "mod:a LIKELY REQUIRES cap:x");
        let out = Echo::deliver(delivery("mod:a LIKELY REQUIRES cap:x @src:f"), Some(b"{relation} {source} {seq}")).unwrap();
        assert_eq!(out.claims, "REQUIRES extractor:text 7");
        assert!(Echo::deliver(delivery("mod:a PROVIDES cap:x"), None).unwrap().claims.is_empty());
    }

    #[test]
    fn claim_text_reports_the_content() {
        let rev = Revision { node: "n".into(), rev: "r1".into(), content: b"n IS Module".to_vec(), ..Revision::default() };
        assert_eq!(ClaimText::extract(rev, None).unwrap().claims, "n IS Module");
    }
}
