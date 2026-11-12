//! `@rfsmart/taggart-test-laws`: laws that exercise the host and the engine's failure paths.

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};

use taggart_law_sdk::{query, unknown, Failure, Laws};
use taggart_model::io::{AdmitInput, KeyInput, KeyOutput, ParseInput, ParseOutput};
use taggart_model::{codec, ClaimKey, KeyObject, Verdict};

struct TestLaws;

/// The package version this build publishes as. lawbuild builds the fixture
/// versions (`1.0.0`, `1.1.0`, `2.0.0`) with it set, so each is a different
/// component; `law/test-base` changes behavior at `2.0.0`.
const VERSION: &str = match option_env!("TAGGART_TEST_LAWS_VERSION") {
    Some(v) => v,
    None => "0.1.0",
};

fn major() -> u64 {
    let v = black_box(VERSION);
    v.split('.').next().and_then(|m| m.parse().ok()).unwrap_or(0)
}

fn key_of(subject: String, relation: String) -> KeyOutput {
    let key = ClaimKey {
        subject,
        relation,
        modality: taggart_model::Modality::Observed,
        object: KeyObject::Attr,
        contexts: vec![],
    };
    KeyOutput { id: key.id(), key }
}

impl Laws for TestLaws {
    fn parse(law: &str, _: ParseInput) -> Result<ParseOutput, Failure> {
        match law {
            "law/test-trap" => panic!("law/test-trap always traps"),
            _ => Err(unknown(law)),
        }
    }

    fn key(law: &str, input: KeyInput) -> Result<KeyOutput, Failure> {
        let c = input.claim;
        match law {
            // Keys the claim under the canonical name `relation` returns.
            "law/test-query" => {
                let canonical = query::relation(&c.relation).map(|i| i.canonical).unwrap_or_default();
                Ok(key_of(c.subject_id(), canonical))
            }
            // Queries a shape it should not have declared.
            "law/test-sneaky" => Ok(key_of(query::owner().unwrap_or_default(), c.relation)),
            // Divides the subject by the object, both numbers: 0/0 gives a NaN
            // whose bits differ by CPU unless the host canonicalizes them.
            "law/test-nan" => {
                let num = |t: &taggart_model::Term| t.literal_text().and_then(|s| s.parse::<f64>().ok()).unwrap_or(1.0);
                let nan = black_box(num(&c.subject)) / black_box(num(&c.object));
                Ok(key_of(format!("{:016x}", nan.to_bits()), c.relation))
            }
            _ => Err(unknown(law)),
        }
    }

    fn admit(law: &str, a: AdmitInput) -> Result<Verdict, Failure> {
        match law {
            "law/test-pass" | "law/test-gate" | "law/test-dependent" => Ok(Verdict::Pass),
            // Passes writes before 2.0.0; from 2.0.0 it rejects `IMPLEMENTS`,
            // which the dependent's suite requires it to pass. A `#probe` tag
            // reports the version.
            "law/test-base" => {
                if a.write.claim.tags.iter().any(|t| t == "probe") {
                    return Ok(Verdict::reject(format!("law/test-base {VERSION}")));
                }
                if major() >= 2 && a.write.claim.relation == "IMPLEMENTS" {
                    return Ok(Verdict::reject(format!("law/test-base {VERSION} rejects IMPLEMENTS")));
                }
                Ok(Verdict::Pass)
            }
            "law/test-reject" => Ok(Verdict::reject("law/test-reject rejects everything")),
            // Counts its calls in a global and reports the count: every call
            // must see a fresh instance, so it always reports 1.
            "law/test-stateful" => {
                static CALLS: AtomicU64 = AtomicU64::new(0);
                Ok(Verdict::reject(format!("call {}", CALLS.fetch_add(1, Ordering::Relaxed) + 1)))
            }
            "law/test-spin" => {
                let mut n: u64 = black_box(1);
                loop {
                    n = black_box(n.wrapping_mul(6364136223846793005).wrapping_add(1));
                    if n == 0 {
                        return Ok(Verdict::Pass);
                    }
                }
            }
            // Splits a write's tags in half until each part has one; rejects `#13`.
            "law/test-split" => {
                let tags = &a.write.claim.tags;
                if tags.len() > 1 {
                    let (l, r) = tags.split_at(tags.len() / 2);
                    let part = |tags: &[String]| {
                        let mut p = a.clone();
                        p.write.claim.tags = tags.to_vec();
                        codec::encode(&p)
                    };
                    return Ok(Verdict::Split { parts: vec![part(l), part(r)], why: vec!["law/test-split halves tags".into()] });
                }
                if tags.iter().any(|t| t == "13") {
                    return Ok(Verdict::reject("13 is unlucky"));
                }
                Ok(Verdict::Pass)
            }
            // Splits into a part as large as the input: the host must refuse it.
            "law/test-split-forever" => Ok(Verdict::Split { parts: vec![codec::encode(&a)], why: vec![] }),
            _ => Err(unknown(law)),
        }
    }
}

taggart_law_sdk::laws!(TestLaws);
