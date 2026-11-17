//! Pins brought up to date after an upgrade.
//!
//! A kernel's or dialect's pins (`HAS implementation:` an artifact or a law
//! package at a sha256, `HAS conformance:` a suite, a prompt's `HAS text:`)
//! are stamped with the fingerprints of the image that installed them. An
//! image that rebuilds an artifact leaves every store pinned to the old one,
//! and the source or law it pins disabled. So when the hub starts it installs
//! again, as itself, the pins of each text a store has installed, stamped for
//! this image, where the store does not hold them already:
//!
//! - each optional kernel the hub has a file of (its default kernels and its
//!   kernels directory), stamped when the image was built: every claim that
//!   names a sha256;
//! - the latest text of each dialect the registry has: every claim whose
//!   sha256 is a `{{...}}` placeholder. A text stamped before it was
//!   installed names the image it came from, so its pins are left alone.
//!
//! A text applies to a store that holds its header (`<label> MUST IS ...`).
//! Nothing but pins is installed, so a claim of the text the owner retracted
//! stays retracted. The base kernel is the store's law root, and is not
//! re-pinned here.

use std::collections::BTreeMap;
use std::path::Path;

use taggart_model::Term;
use taggart_wire::{ClaimRef, Class, ErrorCode, Reply, Request, Transport, View};

use crate::api::{Store, StoreStatus};
use crate::config::HUB_PRINCIPAL;
use crate::{call, Hub, HubResult};

/// What counts as a pin in a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pins {
    /// Stamped when the image was built: any claim naming a sha256.
    Built,
    /// Kept as it was installed: a claim whose sha256 is a placeholder.
    Placeholders,
}

/// A text's header and pins, each a claim on its own line, unstamped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub label: String,
    pub header: Option<String>,
    pub pins: Vec<String>,
}

impl Pinned {
    pub fn of(label: &str, text: &str, pins: Pins) -> Result<Pinned, String> {
        let needle = match pins {
            Pins::Built => "sha256:",
            Pins::Placeholders => "sha256:{{",
        };
        let parsed = taggart_syntax::parse_claims(text).map_err(|e| format!("{label}: {e}"))?;
        let line = |claim: &taggart_model::Claim| {
            let mut claim = claim.clone();
            claim.set_context("kernel", label);
            taggart_syntax::print::claim(&claim)
        };
        let header = parsed.iter().find(|p| p.claim.relation == "IS" && p.claim.subject == Term::Node(label.into())).map(|p| line(&p.claim));
        let pins = parsed
            .iter()
            .filter(|p| text.get(p.span.start as usize..p.span.end as usize).is_some_and(|s| s.contains(needle)))
            .map(|p| line(&p.claim))
            .collect();
        Ok(Pinned { label: label.into(), header, pins })
    }
}

/// The pins of one text written to one store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repinned {
    pub store: String,
    pub label: String,
    pub written: Vec<String>,
    pub refused: Vec<String>,
}

/// A kernel file's label: its name without `.tg`, with its first `-` as `/`
/// (`kernel-cluster.tg` is `kernel/cluster`).
pub(crate) fn label_of(p: &Path) -> String {
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    stem.replacen('-', "/", 1)
}

impl Hub {
    /// Brings every active store's pins up to date, as the module says.
    pub fn repin(&self) -> Vec<Repinned> {
        let kernels = self.kernel_pins();
        let stores = match self.registry.stores() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("taggart-hub: repin: listing the stores: {e}");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for store in stores.iter().filter(|s| s.status == StoreStatus::Active) {
            let texts = self.dialect_pins(&store.id, &kernels);
            match self.repin_store(store, kernels.iter().chain(&texts)) {
                Ok(r) => out.extend(r),
                Err(e) => eprintln!("taggart-hub: repin {}: {}", store.id, e.message),
            }
        }
        out
    }

    /// The optional kernels' pins, from the files this image holds.
    fn kernel_pins(&self) -> Vec<Pinned> {
        let mut files = self.config.default_kernels.clone();
        if let Some(dir) = &self.config.kernels_dir {
            let mut listed: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "tg")).collect();
            listed.sort();
            files.extend(listed);
        }
        let mut out: Vec<Pinned> = Vec::new();
        for path in files {
            let label = label_of(&path);
            if !label.contains('/') || out.iter().any(|p| p.label == label) {
                continue;
            }
            match std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display())).and_then(|t| Pinned::of(&label, &t, Pins::Built)) {
                Ok(p) if !p.pins.is_empty() => out.push(p),
                Ok(_) => {}
                Err(e) => eprintln!("taggart-hub: repin: {e}"),
            }
        }
        out
    }

    /// The pins of each dialect the registry has for `store`, by its latest
    /// install, but for a label `kernels` has already.
    fn dialect_pins(&self, store: &str, kernels: &[Pinned]) -> Vec<Pinned> {
        let records = match self.registry.dialects(store) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("taggart-hub: repin {store}: listing its dialects: {e}");
                return Vec::new();
            }
        };
        let mut latest = BTreeMap::new();
        for d in records {
            if latest.get(&d.label).is_none_or(|l: &crate::api::Dialect| l.at <= d.at) {
                latest.insert(d.label.clone(), d);
            }
        }
        let mut out = Vec::new();
        for (label, d) in latest {
            if kernels.iter().any(|k| k.label == label) {
                continue;
            }
            let text = match self.archive.get(store, &d.sha) {
                Ok(Some(t)) => t,
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("taggart-hub: repin {store}: the text of {label}: {e}");
                    continue;
                }
            };
            match Pinned::of(&label, &text, Pins::Placeholders) {
                Ok(p) if !p.pins.is_empty() => out.push(p),
                Ok(_) => {}
                Err(e) => eprintln!("taggart-hub: repin {store}: {e}"),
            }
        }
        out
    }

    fn repin_store<'a>(&self, store: &Store, texts: impl Iterator<Item = &'a Pinned>) -> HubResult<Vec<Repinned>> {
        let mut d = self.attach_hub(store, Class::Operator)?;
        let mut out = Vec::new();
        for p in texts {
            let Some(header) = &p.header else { continue };
            if !held(&mut d, header)? {
                continue;
            }
            let mut stale = Vec::new();
            for pin in &p.pins {
                if !held(&mut d, pin)? {
                    stale.push(pin.clone());
                }
            }
            if stale.is_empty() {
                continue;
            }
            let Reply::Installed(i) = call(&mut d, Request::Install { label: p.label.clone(), text: stale.join("\n"), stamp: true })? else {
                continue;
            };
            let (mut written, mut refused) = (Vec::new(), Vec::new());
            for (pin, o) in stale.iter().zip(&i.outcomes) {
                if o.is_committed() {
                    written.push(pin.clone());
                } else {
                    refused.push(format!("{pin}: {o:?}"));
                }
            }
            let mut outcome = format!("{} of {} pins written", written.len(), stale.len());
            if !i.not_vendored.is_empty() {
                outcome.push_str(&format!("; {} laws not vendored", i.not_vendored.len()));
            }
            self.audit(HUB_PRINCIPAL, &store.id, "repin", &p.label, &outcome);
            out.push(Repinned { store: store.id.clone(), label: p.label.clone(), written, refused });
        }
        Ok(out)
    }
}

/// Whether the store holds `claim` live, stamped for this image.
fn held(d: &mut taggart_mcp::Daemon, claim: &str) -> HubResult<bool> {
    let request = Request::Lookup { view: View::default(), claim: ClaimRef::Text(claim.into()), stamp: true };
    match d.call_finished(request) {
        Ok(response) => match response.into_result() {
            Ok(_) => Ok(true),
            Err(e) if e.code == ErrorCode::NotFound => Ok(false),
            Err(e) if e.code == ErrorCode::Ambiguous => Ok(true),
            Err(e) => Err(e.into()),
        },
        Err(e) => Err(crate::HubError::unavailable(format!("the store's daemon did not answer: {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIALECT: &str = "dialect/x MUST IS Dialect\n  HAS gloss: \"{{x-process}} in a gloss is no pin\"\n\nextractor:x MUST IS Extractor\n  HAS implementation: `file://target/sources/x-process@sha256:{{x-process}}`\n  HAS anchor: artifact\n  HAS input: `Tree`\n";

    #[test]
    fn a_dialect_s_pins_are_its_claims_with_placeholder_sha256s() {
        let p = Pinned::of("dialect/x", DIALECT, Pins::Placeholders).unwrap();
        assert_eq!(p.header.as_deref(), Some("dialect/x MUST IS Dialect @kernel:dialect/x"));
        assert_eq!(p.pins, ["extractor:x MUST HAS implementation: `file://target/sources/x-process@sha256:{{x-process}}` @kernel:dialect/x"]);
        let stamped = DIALECT.replace("sha256:{{x-process}}", &format!("sha256:{}", "a".repeat(64)));
        assert!(Pinned::of("dialect/x", &stamped, Pins::Placeholders).unwrap().pins.is_empty(), "a text stamped by hand names its own image");
    }

    #[test]
    fn a_built_kernel_s_pins_are_its_claims_naming_a_sha256() {
        let text = "kernel/k MUST IS Kernel\n  HAS version: 1\nlaw/k MUST IS Law\n  HAS implementation: `@rfsmart/k-laws@1.0.0#law/k@sha256:abc`\n  HAS conformance: `sha256:def`\n  HAS hook: admit\n";
        let p = Pinned::of("kernel/k", text, Pins::Built).unwrap();
        assert_eq!(p.header.as_deref(), Some("kernel/k MUST IS Kernel @kernel:kernel/k"));
        assert_eq!(
            p.pins,
            ["law/k MUST HAS implementation: `@rfsmart/k-laws@1.0.0#law/k@sha256:abc` @kernel:kernel/k", "law/k MUST HAS conformance: `sha256:def` @kernel:kernel/k"]
        );
        assert_eq!(label_of(Path::new("/opt/taggart/target/laws/kernel-cluster.tg")), "kernel/cluster");
        assert_eq!(label_of(Path::new("kernel@1.tg")), "kernel@1", "the base kernel, which has no `/` and is skipped");
    }
}
