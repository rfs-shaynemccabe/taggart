//! Law pins through the resolver (runner plan 2b).
//!
//! A law pin keeps its meaning: the sha256 of the component bytes, not of
//! the package's canonical pack. [`LawResolver::vendor`] fetches each pinned
//! package from a registry, checks the component against the pin and each
//! suite the package ships against its key, and stores both in the cache.
//! [`ResolvedSource`] reads only that cache, so the engine never waits on
//! the network: a pin that is not vendored is simply not available, and the
//! engine blocks the writes it matches until it is.

use std::collections::BTreeMap;
use std::path::Path;

use taggart_engine::{LawPinDecl, LawSource, Pin};

use crate::manifest::{Entry, Manifest};
use crate::registry::Registry;
use crate::{Cache, ResolveError};

/// What one [`LawResolver::vendor`] call did, law by law.
#[derive(Clone, Debug, Default)]
pub struct Vendored {
    /// `(label, fingerprint)` for each law now in the cache.
    pub laws: Vec<(String, String)>,
    /// Laws whose artifact or suite could not be vendored, and why.
    pub failed: Vec<(String, ResolveError)>,
}

impl Vendored {
    pub fn ok(&self) -> bool {
        self.failed.is_empty()
    }

    /// The failures as one message.
    pub fn why(&self) -> String {
        self.failed.iter().map(|(l, e)| format!("{l}: {e}")).collect::<Vec<_>>().join("; ")
    }
}

#[derive(Clone, Debug)]
pub struct LawResolver {
    pub registry: Registry,
    pub cache: Cache,
}

impl LawResolver {
    pub fn new(registry: Registry, cache: impl Into<std::path::PathBuf>) -> LawResolver {
        LawResolver { registry, cache: Cache::new(cache) }
    }

    /// The same cache, fetching from another registry: a store's own
    /// `HAS registry:`.
    pub fn with_registry(&self, registry: Registry) -> LawResolver {
        LawResolver { registry, cache: self.cache.clone() }
    }

    /// A law source over this resolver's cache.
    pub fn source(&self) -> ResolvedSource {
        ResolvedSource { cache: self.cache.clone() }
    }

    /// Whether a law's component, and its suite if it pins one, are cached.
    pub fn vendored(&self, pin: &Pin, conformance: Option<&str>) -> bool {
        self.cache.law(&pin.fingerprint).is_file() && conformance.is_none_or(|s| self.cache.blob(s).is_file())
    }

    /// Vendors every law pin that kernel text declares. A text that does not
    /// parse, or declares a malformed law, is one failure under `text`.
    pub fn vendor(&self, text: &str) -> Vendored {
        match taggart_engine::law_pins(text) {
            Ok(decls) => self.vendor_decls(&decls),
            Err(e) => Vendored { laws: Vec::new(), failed: vec![("text".into(), ResolveError::Spec(e))] },
        }
    }

    pub fn vendor_decls(&self, decls: &[LawPinDecl]) -> Vendored {
        let mut out = Vendored::default();
        let mut packages: BTreeMap<(String, String), Result<(std::path::PathBuf, Manifest), ResolveError>> = BTreeMap::new();
        for decl in decls {
            let pin = match &decl.pin {
                Ok(p) => p,
                Err(e) => {
                    out.failed.push((decl.label.clone(), ResolveError::Spec(e.clone())));
                    continue;
                }
            };
            if self.vendored(pin, decl.conformance.as_deref()) {
                out.laws.push((decl.label.clone(), pin.fingerprint.clone()));
                continue;
            }
            let key = (pin.package.clone(), pin.version.clone());
            let fetched = packages.entry(key).or_insert_with(|| self.fetch_package(&pin.package, &pin.version));
            let result = match fetched {
                Ok((dir, manifest)) => self.admit(dir, manifest, pin, decl.conformance.as_deref()),
                Err(e) => Err(e.clone()),
            };
            match result {
                Ok(()) => out.laws.push((decl.label.clone(), pin.fingerprint.clone())),
                Err(e) => out.failed.push((decl.label.clone(), e)),
            }
        }
        for (dir, _) in packages.into_values().flatten() {
            let _ = std::fs::remove_dir_all(dir);
        }
        out
    }

    /// The exact pin for the highest version of `package` in the registry
    /// that satisfies `range`, vendored. Ranges are never stored in a pin:
    /// this is how text gets one to write.
    pub fn resolve(&self, package: &str, export: &str, range: &str) -> Result<Pin, ResolveError> {
        self.resolve_where(package, export, range, |_| Ok(()))
    }

    /// [`LawResolver::resolve`], skipping each version `accept` refuses,
    /// such as one that would break a dependent
    /// ([`taggart_engine::Engine::check_upgrade`]).
    pub fn resolve_where(
        &self,
        package: &str,
        export: &str,
        range: &str,
        mut accept: impl FnMut(&Pin) -> Result<(), String>,
    ) -> Result<Pin, ResolveError> {
        let req = semver::VersionReq::parse(range).map_err(|e| ResolveError::Spec(format!("`{range}` is not a version range: {e}")))?;
        let mut versions: Vec<semver::Version> = self
            .registry
            .versions(package)
            .map_err(ResolveError::Fetch)?
            .iter()
            .filter_map(|v| semver::Version::parse(v).ok())
            .filter(|v| req.matches(v))
            .collect();
        versions.sort();
        let mut refused = Vec::new();
        for version in versions.into_iter().rev() {
            let version = version.to_string();
            let (dir, manifest) = self.fetch_package(package, &version)?;
            let pinned = law_component(&manifest, export)
                .map_err(|e| ResolveError::Manifest(format!("{package}@{version}: {e}")))
                .and_then(|c| read(&dir.join(c)))
                .and_then(|bytes| {
                    let pin = Pin {
                        package: package.to_string(),
                        version: version.clone(),
                        export: export.to_string(),
                        fingerprint: taggart_model::sha256_hex(&bytes),
                    };
                    self.admit(&dir, &manifest, &pin, None).map(|_| pin)
                });
            let _ = std::fs::remove_dir_all(&dir);
            let pin = pinned?;
            match accept(&pin) {
                Ok(()) => return Ok(pin),
                Err(why) => refused.push(format!("{version}: {why}")),
            }
        }
        let why = if refused.is_empty() { String::new() } else { format!(" that is accepted ({})", refused.join("; ")) };
        Err(ResolveError::Spec(format!("no version of {package} satisfies `{range}`{why}")))
    }

    fn fetch_package(&self, name: &str, version: &str) -> Result<(std::path::PathBuf, Manifest), ResolveError> {
        let staged = self.cache.staging()?;
        if let Err(e) = self.registry.fetch(name, version, &staged) {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(ResolveError::Fetch(e));
        }
        match Manifest::read(&staged) {
            Ok(m) => Ok((staged, m)),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&staged);
                Err(ResolveError::Manifest(format!("{name}@{version}: {e}")))
            }
        }
    }

    /// Checks and caches a package's component for `pin`, and every suite the
    /// package ships.
    fn admit(&self, dir: &Path, manifest: &Manifest, pin: &Pin, conformance: Option<&str>) -> Result<(), ResolveError> {
        let component = law_component(manifest, &pin.export)
            .map_err(|e| ResolveError::Manifest(format!("{}@{}: {e}", pin.package, pin.version)))?;
        let bytes = read(&dir.join(component))?;
        self.cache.put_verified(self.cache.law(&pin.fingerprint), &pin.fingerprint, &bytes)?;
        for (hex, path) in &manifest.suites {
            let bytes = read(&dir.join(path))?;
            self.cache.put_verified(self.cache.blob(hex), hex, &bytes).map_err(|e| match e {
                ResolveError::Mismatch { pinned, got } => {
                    ResolveError::Manifest(format!("the suite {path} is sha256:{got}, not the sha256:{pinned} it is listed as"))
                }
                e => e,
            })?;
        }
        match conformance {
            Some(s) if !self.cache.blob(s).is_file() => Err(ResolveError::Manifest(format!(
                "{}@{} ships no suite sha256:{s}",
                pin.package, pin.version
            ))),
            _ => Ok(()),
        }
    }
}

/// The component a law pin runs: the entry named for its export, else the
/// package's only `law` entry, else `default`.
fn law_component<'a>(manifest: &'a Manifest, export: &str) -> Result<&'a str, String> {
    let laws: Vec<(&String, &String)> = manifest
        .entries
        .iter()
        .filter_map(|(n, e)| match e {
            Entry::Law { component } => Some((n, component)),
            _ => None,
        })
        .collect();
    laws.iter()
        .find(|(n, _)| n.as_str() == export)
        .or_else(|| (laws.len() == 1).then(|| &laws[0]))
        .or_else(|| laws.iter().find(|(n, _)| n.as_str() == "default"))
        .map(|(_, c)| c.as_str())
        .ok_or_else(|| format!("no `law` entry serves {export}"))
}

fn read(path: &Path) -> Result<Vec<u8>, ResolveError> {
    std::fs::read(path).map_err(|e| ResolveError::Io(format!("{}: {e}", path.display())))
}

/// A law source over the fingerprint cache. It never fetches, and it
/// re-checks each file's hash as it reads it.
#[derive(Clone, Debug)]
pub struct ResolvedSource {
    pub cache: Cache,
}

impl ResolvedSource {
    fn verified(path: &Path, hex: &str) -> Option<Vec<u8>> {
        std::fs::read(path).ok().filter(|b| taggart_model::sha256_hex(b) == hex)
    }
}

impl LawSource for ResolvedSource {
    fn fetch(&mut self, pin: &Pin) -> Option<Vec<u8>> {
        Self::verified(&self.cache.law(&pin.fingerprint), &pin.fingerprint)
    }

    fn blob(&mut self, fingerprint: &str) -> Option<Vec<u8>> {
        Self::verified(&self.cache.blob(fingerprint), fingerprint)
    }
}
