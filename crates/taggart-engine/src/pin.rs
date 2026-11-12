//! Law pins and where their artifacts come from.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// `@scope/package@version#export@sha256:fingerprint`
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Pin {
    pub package: String,
    pub version: String,
    /// The law name the package dispatches on.
    pub export: String,
    /// Hex sha256 of the component bytes.
    pub fingerprint: String,
}

impl Pin {
    pub fn parse(text: &str) -> Result<Pin, String> {
        let bad = || format!("`{text}` is not a law pin (`@scope/pkg@version#export@sha256:hex`)");
        let (left, right) = text.split_once('#').ok_or_else(bad)?;
        let (package, version) = left.rsplit_once('@').filter(|(p, _)| !p.is_empty()).ok_or_else(bad)?;
        let (export, fingerprint) = right.rsplit_once("@sha256:").ok_or_else(bad)?;
        if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("`{text}` has no sha256 fingerprint (was it stamped?)"));
        }
        Ok(Pin {
            package: package.to_string(),
            version: version.to_string(),
            export: export.to_string(),
            fingerprint: fingerprint.to_ascii_lowercase(),
        })
    }

    /// The package name without its scope, or the `taggart-` prefix the
    /// workspace's packages carry under it: `kernel-laws`.
    pub fn short_name(&self) -> &str {
        let name = self.package.rsplit('/').next().unwrap_or(&self.package);
        name.strip_prefix("taggart-").unwrap_or(name)
    }
}

impl std::fmt::Display for Pin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}#{}@sha256:{}", self.package, self.version, self.export, self.fingerprint)
    }
}

/// The hex sha256 an implementation specifier pins: the digest after its last
/// `@sha256:`, whatever the scheme (`file://`, `oci://`, a package).
pub fn specifier_fingerprint(text: &str) -> Option<String> {
    let (_, hex) = text.rsplit_once("@sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
}

/// A law some kernel text declares, as far as fetching it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LawPinDecl {
    pub label: String,
    pub pin: Result<Pin, String>,
    /// The hex sha256 of its conformance suite.
    pub conformance: Option<String>,
}

/// The laws kernel text declares and what they pin, read the way the core
/// reads them, so a host fetching artifacts never reimplements the schema.
pub fn law_pins(text: &str) -> Result<Vec<LawPinDecl>, String> {
    let claims: Vec<taggart_model::Claim> =
        taggart_syntax::parse_claims(text).map_err(|e| e.to_string())?.into_iter().map(|p| p.claim).collect();
    Ok(crate::schema::laws(&crate::schema::BootView(&claims))?
        .into_iter()
        .map(|d| LawPinDecl { label: d.label, pin: d.pin, conformance: d.conformance })
        .collect())
}

/// Resolves pinned law artifacts. Only the fingerprint matters, so a source
/// need not be trusted: the host checks the bytes (D11).
pub trait LawSource {
    fn fetch(&mut self, pin: &Pin) -> Option<Vec<u8>>;

    /// Any other blob a kernel pins by hex sha256, such as a conformance suite.
    fn blob(&mut self, _fingerprint: &str) -> Option<Vec<u8>> {
        None
    }
}

/// Reads `<dir>/<short-name>.wasm` and `<dir>/blobs/<sha256>`, the layout
/// `cargo xtask build-laws` writes.
pub struct DirSource {
    pub dir: PathBuf,
}

impl LawSource for DirSource {
    fn fetch(&mut self, pin: &Pin) -> Option<Vec<u8>> {
        std::fs::read(self.dir.join(format!("{}.wasm", pin.short_name()))).ok()
    }

    fn blob(&mut self, fingerprint: &str) -> Option<Vec<u8>> {
        std::fs::read(self.dir.join("blobs").join(fingerprint)).ok()
    }
}

/// Artifacts and other blobs by fingerprint, shared between clones so a test can remove and
/// restore one while the engine holds the source.
#[derive(Clone, Default)]
pub struct MemorySource {
    artifacts: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl MemorySource {
    pub fn insert(&self, bytes: Vec<u8>) -> String {
        let fp = taggart_model::sha256_hex(&bytes);
        self.artifacts.lock().unwrap().insert(fp.clone(), bytes);
        fp
    }

    pub fn remove(&self, fingerprint: &str) -> Option<Vec<u8>> {
        self.artifacts.lock().unwrap().remove(fingerprint)
    }
}

impl LawSource for MemorySource {
    fn fetch(&mut self, pin: &Pin) -> Option<Vec<u8>> {
        self.blob(&pin.fingerprint)
    }

    fn blob(&mut self, fingerprint: &str) -> Option<Vec<u8>> {
        self.artifacts.lock().unwrap().get(fingerprint).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_parse() {
        let fp = "ab".repeat(32);
        let p = Pin::parse(&format!("@rfsmart/taggart-kernel-laws@1.0.0#law/claim-key@sha256:{fp}")).unwrap();
        assert_eq!(p.package, "@rfsmart/taggart-kernel-laws");
        assert_eq!(p.version, "1.0.0");
        assert_eq!(p.export, "law/claim-key");
        assert_eq!(p.short_name(), "kernel-laws");
        assert!(Pin::parse("@rfsmart/taggart-kernel-laws@1.0.0#law/x@sha256:{{kernel-laws}}").is_err());
        assert!(Pin::parse("law/x").is_err());
    }
}
