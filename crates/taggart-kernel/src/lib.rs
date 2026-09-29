//! The shipped root kernel, `kernel@1`, and its laws' conformance suites.
//!
//! The bundle's law pins name their package with a `{{package}}` placeholder
//! (`{{kernel-laws}}`); [`stamped`] replaces each one with the built
//! component's sha256, as `cargo xtask build-laws` does on disk. The suite
//! pins (`{{suite:law-admits}}`) are filled in from [`suites`] here, since
//! the suites ship with the bundle.

use std::sync::OnceLock;

/// The kernel's label, and the `@kernel` context of its claims.
pub const LABEL: &str = "kernel@1";

const TEXT: &str = include_str!("../kernel@1.tg");

macro_rules! suites {
    ($($name:literal),* $(,)?) => {
        const SUITES: &[(&str, &str)] = &[$(($name, include_str!(concat!("../conformance/", $name, ".suite")))),*];
    };
}

suites!(
    "grammar-claim",
    "grammar-rule",
    "law-claim-key",
    "law-install",
    "law-expects",
    "law-closure",
    "law-grant-kind",
    "law-grant-admissibility",
    "law-rule-authority",
    "law-type-check-declare",
    "law-chain",
    "law-rank",
    "law-confidence",
    "law-confront",
    "law-independence",
    "law-genesis",
    "law-admits",
    "law-type-check",
    "law-exists",
    "law-acyclic",
    "law-normative-write",
    "law-delegation",
    "law-lineage",
    "law-continuity-norms",
    "law-review",
    "law-valid-time",
    "law-existence",
    "law-replay",
    "law-belief",
    "law-projection",
);

/// The conformance suites, as `(name, text)`. A law's suite is pinned by the
/// sha256 of its text, so a host provides each one as a blob.
pub fn suites() -> &'static [(&'static str, &'static str)] {
    SUITES
}

/// The bundle text, with suite pins filled and package pins unstamped.
pub fn kernel_text() -> &'static str {
    static FILLED: OnceLock<String> = OnceLock::new();
    FILLED.get_or_init(|| {
        let mut text = TEXT.to_string();
        for (name, suite) in SUITES {
            text = text.replace(&format!("{{{{suite:{name}}}}}"), &taggart_model::sha256_hex(suite.as_bytes()));
        }
        text
    })
}

/// The bundle text with `{{package}}` placeholders replaced by fingerprints,
/// given as `(package short name, hex sha256)` pairs.
pub fn stamped(pins: &[(&str, &str)]) -> String {
    stamp(kernel_text(), pins)
}

/// Replaces `{{package}}` placeholders in any kernel text.
pub fn stamp(text: &str, pins: &[(&str, &str)]) -> String {
    let mut out = text.to_string();
    for (name, fingerprint) in pins {
        out = out.replace(&format!("{{{{{name}}}}}"), fingerprint);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamping_fills_every_pin() {
        let fp = "ab".repeat(32);
        let text = stamped(&[("kernel-laws", &fp)]);
        assert!(!text.contains("{{"), "an unstamped pin is left");
        assert!(text.contains(&format!("@sha256:{fp}`")));
    }

    #[test]
    fn every_suite_is_pinned_by_the_law_it_names() {
        for (name, suite) in SUITES {
            let law = suite.lines().find_map(|l| l.strip_prefix("suite ")).unwrap_or_else(|| panic!("{name} names no law"));
            assert_eq!(law.replace('/', "-"), *name, "the file is named for its law");
            let pin = format!("`sha256:{}`", taggart_model::sha256_hex(suite.as_bytes()));
            let header = format!("{law} MUST IS Law");
            let mut lines = kernel_text().lines().skip_while(|l| *l != header);
            assert!(lines.next().is_some(), "the bundle does not declare {law}");
            let pinned = lines.take_while(|l| l.starts_with("  ")).any(|l| l.trim() == format!("HAS conformance: {pin}"));
            assert!(pinned, "{law} does not pin its suite");
        }
    }
}
