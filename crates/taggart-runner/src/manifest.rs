//! `taggart.json`: how to run what an artifact holds.
//!
//! ```json
//! { "entries": { "default": { "kind": "process", "command": ["bin/x"] } },
//!   "suites": { "<hex sha256>": "suites/x.suite" } }
//! ```
//!
//! An entry is a `process` (a command, relative to the artifact), a `wasi`
//! component, or a `law` component. `suites` lists the conformance suites a
//! law package ships, by the sha256 that pins them.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const FILE: &str = "taggart.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Entry {
    Process { command: Vec<String> },
    Wasi { component: String },
    Law { component: String },
}

impl Entry {
    pub fn kind(&self) -> &'static str {
        match self {
            Entry::Process { .. } => "process",
            Entry::Wasi { .. } => "wasi",
            Entry::Law { .. } => "law",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub entries: BTreeMap<String, Entry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub suites: BTreeMap<String, String>,
}

impl Manifest {
    pub fn read(dir: &Path) -> Result<Manifest, String> {
        let path = dir.join(FILE);
        let text = std::fs::read_to_string(&path).map_err(|e| format!("the artifact has no {FILE}: {e}"))?;
        serde_json::from_str(&text).map_err(|e| format!("{FILE} is not a manifest: {e}"))
    }

    pub fn write(&self, dir: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(dir.join(FILE), format!("{text}\n"))
    }

    /// The entry `#name` selects; otherwise the sole entry, or `default`.
    pub fn entry(&self, name: Option<&str>) -> Result<(&str, &Entry), String> {
        if let Some(n) = name {
            return self.entries.get_key_value(n).map(|(k, e)| (k.as_str(), e)).ok_or_else(|| {
                format!("{FILE} has no entry `{n}` (it has {})", self.entries.keys().cloned().collect::<Vec<_>>().join(", "))
            });
        }
        if self.entries.len() == 1 {
            let (k, e) = self.entries.iter().next().unwrap();
            return Ok((k, e));
        }
        self.entries
            .get_key_value("default")
            .map(|(k, e)| (k.as_str(), e))
            .ok_or_else(|| format!("{FILE} has {} entries and no `default`: name one with `#entry`", self.entries.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(json: &str) -> Manifest {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn an_entry_is_chosen_by_name_then_alone_then_default() {
        let one = manifest(r#"{"entries":{"lsp":{"kind":"process","command":["bin/lsp","--stdio"]}}}"#);
        assert_eq!(one.entry(None).unwrap().0, "lsp");
        assert!(one.entry(Some("other")).unwrap_err().contains("no entry `other`"));

        let two = manifest(
            r#"{"entries":{"default":{"kind":"wasi","component":"x.wasm"},"law":{"kind":"law","component":"l.wasm"}}}"#,
        );
        assert_eq!(two.entry(None).unwrap(), ("default", &Entry::Wasi { component: "x.wasm".into() }));
        assert_eq!(two.entry(Some("law")).unwrap().1.kind(), "law");

        let ambiguous = manifest(r#"{"entries":{"a":{"kind":"wasi","component":"a.wasm"},"b":{"kind":"wasi","component":"b.wasm"}}}"#);
        assert!(ambiguous.entry(None).unwrap_err().contains("#entry"));
    }
}
