//! Law dependencies (runner plan 4c, `law/requires`).
//!
//! Pins stay exact: a hash has no order, so a range cannot be a pin. What a
//! law needs of another is a requirement, checked against the pinned set the
//! way a manifest's ranges are checked against its lockfile:
//!
//! - `law/a passes sha256:S`: the pinned `law/a` passes suite `S`, which the
//!   dependent ships. Compatibility, checked by running it.
//! - `law/a since sha256:F`: the pinned `law/a` is `F`, or supersedes it:
//!   through its declared `HAS supersedes:`, or because this store's law
//!   roots held `F` for it before. The hash-native `>=`.
//! - `law/a version RANGE`: the pin's version satisfies the semver range. A
//!   publisher's assertion, and the cheapest check.
//!
//! They are checked at bootstrap, at install, and when a law they name is
//! upgraded; an upgrade that breaks a dependent is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use taggart_ports::{Backend, BlobPort};

use crate::schema::hex_of;
use crate::{Engine, LoadedLaw};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Requirement {
    Passes { law: String, suite: String },
    Since { law: String, fingerprint: String },
    Version { law: String, range: semver::VersionReq },
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Requirement {
    pub fn parse(text: &str) -> Result<Requirement, String> {
        let text = text.trim().trim_matches('`').trim();
        let bad = || format!("`{text}` is not a requirement (`law/X passes sha256:S`, `law/X since sha256:F`, `law/X version RANGE`)");
        let mut words = text.splitn(3, char::is_whitespace);
        let (Some(law), Some(form), Some(rest)) = (words.next(), words.next(), words.next().map(str::trim)) else {
            return Err(bad());
        };
        let law = law.to_string();
        let digest = |what: &str| {
            let hex = hex_of(rest);
            if rest.starts_with("sha256:") && is_hex64(&hex) {
                Ok(hex)
            } else {
                Err(format!("`{text}` names no {what} as sha256:<hex> (was it stamped?)"))
            }
        };
        match form {
            "passes" => Ok(Requirement::Passes { law, suite: digest("suite")? }),
            "since" => Ok(Requirement::Since { law, fingerprint: digest("fingerprint")? }),
            "version" => semver::VersionReq::parse(rest)
                .map(|range| Requirement::Version { law, range })
                .map_err(|e| format!("`{rest}` is not a version range: {e}")),
            _ => Err(bad()),
        }
    }

    /// The law it names.
    pub fn law(&self) -> &str {
        match self {
            Requirement::Passes { law, .. } | Requirement::Since { law, .. } | Requirement::Version { law, .. } => law,
        }
    }
}

impl fmt::Display for Requirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Requirement::Passes { law, suite } => write!(f, "{law} passes sha256:{suite}"),
            Requirement::Since { law, fingerprint } => write!(f, "{law} since sha256:{fingerprint}"),
            Requirement::Version { law, range } => write!(f, "{law} version {range}"),
        }
    }
}

/// A requirement a law's pinned set does not meet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unmet {
    /// The law that requires it.
    pub law: String,
    /// The requirement, as written.
    pub requires: String,
    pub why: String,
}

impl fmt::Display for Unmet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} requires `{}`: {}", self.law, self.requires, self.why)
    }
}

fn short(fp: &str) -> String {
    format!("sha256:{}…", &fp[..fp.len().min(12)])
}

impl<B: Backend> Engine<B> {
    /// What a law has superseded, as this store knows: its declared
    /// `HAS supersedes:`, and every fingerprint the store's law roots held
    /// for it.
    fn ancestors(&self, law: &LoadedLaw) -> BTreeSet<String> {
        let held = self.roots.iter().filter_map(|r| r.leaf(&law.def.label)).map(|l| l.fingerprint.clone());
        law.def.supersedes.iter().cloned().chain(held).collect()
    }

    /// Whether `target` meets `req`; why not, if it does not.
    fn meets(&mut self, req: &Requirement, target: &LoadedLaw) -> Result<(), String> {
        let label = &target.def.label;
        let pin = target.def.pin.as_ref().map_err(|e| format!("{label} has no pin: {e}"))?;
        match req {
            Requirement::Version { range, .. } => {
                let version = semver::Version::parse(&pin.version)
                    .map_err(|e| format!("{label} is pinned at `{}`, which is not a version: {e}", pin.version))?;
                if range.matches(&version) {
                    Ok(())
                } else {
                    Err(format!("{label} is pinned at {version}"))
                }
            }
            Requirement::Since { fingerprint, .. } => {
                if pin.fingerprint == *fingerprint || self.ancestors(target).contains(fingerprint) {
                    Ok(())
                } else {
                    Err(format!("{label} is {}, which neither is nor supersedes {}", short(&pin.fingerprint), short(fingerprint)))
                }
            }
            Requirement::Passes { suite, .. } => {
                if target.package.is_none() {
                    return Err(format!("{label} is not loaded: {}", target.error.clone().unwrap_or_default()));
                }
                let Some(bytes) = self.stores.blobs.get(suite).or_else(|| self.source.blob(suite)) else {
                    return Err(format!("the suite sha256:{suite} is not available"));
                };
                self.check_suite(target, suite, &bytes)
                    .map_err(|e| format!("{label} at {} fails suite {}: {e}", short(&pin.fingerprint), short(suite)))
            }
        }
    }

    /// `law`'s own requirements, against the laws in `laws`.
    pub(crate) fn own_requirements(&mut self, law: &LoadedLaw, laws: &BTreeMap<String, LoadedLaw>) -> Result<(), Unmet> {
        for text in &law.def.requires {
            let unmet = |why: String| Unmet { law: law.def.label.clone(), requires: text.clone(), why };
            let req = Requirement::parse(text).map_err(unmet)?;
            let target = if req.law() == law.def.label { Some(law) } else { laws.get(req.law()) };
            let Some(target) = target else {
                return Err(unmet(format!("{} is not declared", req.law())));
            };
            self.meets(&req, target).map_err(unmet)?;
        }
        Ok(())
    }

    /// Every other law in `laws` that requires something of `changed`,
    /// against `changed`: what an upgrade would break.
    pub(crate) fn dependents(&mut self, changed: &LoadedLaw, laws: &BTreeMap<String, LoadedLaw>) -> Result<(), Unmet> {
        for dependent in laws.values().filter(|l| l.def.label != changed.def.label) {
            for text in &dependent.def.requires {
                let Ok(req) = Requirement::parse(text) else { continue };
                if req.law() == changed.def.label {
                    self.meets(&req, changed)
                        .map_err(|why| Unmet { law: dependent.def.label.clone(), requires: text.clone(), why })?;
                }
            }
        }
        Ok(())
    }

    /// Both, for a law about to replace what `laws` holds under its label.
    /// The message names the dependent when the change would break one.
    pub(crate) fn requirement_error(&mut self, changed: &LoadedLaw, laws: &BTreeMap<String, LoadedLaw>) -> Option<String> {
        if !self.conformance {
            return None;
        }
        if let Err(u) = self.own_requirements(changed, laws) {
            return Some(u.to_string());
        }
        self.dependents(changed, laws).err().map(|u| {
            format!("this would break {}, which requires `{}`: {}", u.law, u.requires, u.why)
        })
    }

    /// Whether `label` could be re-pinned to `pin`: its artifact loads and
    /// passes its conformance suite, and every law that requires something
    /// of it still gets it. Why not, if not.
    pub fn check_upgrade(&mut self, label: &str, pin: &crate::Pin) -> Result<(), String> {
        let mut def = self.laws.get(label).map(|l| l.def.clone()).ok_or_else(|| format!("{label} is not declared"))?;
        def.pin = Ok(pin.clone());
        let law = self.load_law(def);
        if let Some(e) = &law.error {
            return Err(e.clone());
        }
        let laws = self.laws.clone();
        match self.requirement_error(&law, &laws) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirements_parse_in_three_forms() {
        let s = "a".repeat(64);
        assert_eq!(
            Requirement::parse(&format!("`law/base passes sha256:{s}`")).unwrap(),
            Requirement::Passes { law: "law/base".into(), suite: s.clone() }
        );
        assert_eq!(
            Requirement::parse(&format!("law/base since sha256:{}", s.to_uppercase())).unwrap(),
            Requirement::Since { law: "law/base".into(), fingerprint: s.clone() }
        );
        let v = Requirement::parse("law/base version >=1.0.0, <2").unwrap();
        assert_eq!(v.law(), "law/base");
        let Requirement::Version { range, .. } = &v else { panic!() };
        assert!(range.matches(&semver::Version::new(1, 1, 0)));
        assert!(!range.matches(&semver::Version::new(2, 0, 0)));
        assert_eq!(v.to_string(), "law/base version >=1.0.0, <2");

        assert!(Requirement::parse("law/base passes sha256:{{suite:x}}").unwrap_err().contains("stamped"));
        assert!(Requirement::parse("law/base since abc").is_err());
        assert!(Requirement::parse("law/base version banana").unwrap_err().contains("not a version range"));
        assert!(Requirement::parse("law/base likes law/other").is_err());
        assert!(Requirement::parse("law/base").is_err());
    }
}
