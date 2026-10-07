//! Implementation specifiers (ARCHITECTURE 4.9): what `HAS implementation:` names.

use taggart_engine::pin::specifier_fingerprint;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// `@scope/pkg@1.2.0`: an exact version from the registry.
    Package { name: String, version: String },
    /// `git+https://…#<commit>`, `git+ssh://…`, `git+file://…`.
    Git { url: String, commit: String },
    /// `file://./dir`, relative to the store root, or `file:///abs/dir`.
    File { path: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Specifier {
    pub form: Form,
    /// The `taggart.json` entry to run, when the artifact has several.
    pub entry: Option<String>,
    /// Hex sha256 of the canonical pack.
    pub fingerprint: String,
    /// The specifier as written.
    pub text: String,
}

/// `body#entry`, as `(body, entry)`.
fn entry(body: &str) -> (&str, Option<String>) {
    match body.split_once('#') {
        Some((b, e)) if !e.is_empty() => (b, Some(e.to_string())),
        Some((b, _)) => (b, None),
        None => (body, None),
    }
}

impl Specifier {
    pub fn parse(text: &str) -> Result<Specifier, String> {
        let text = text.trim().trim_matches('`');
        let (body, _) = text
            .rsplit_once("@sha256:")
            .ok_or_else(|| format!("`{text}` has no @sha256: digest: a source that writes pins the artifact it runs"))?;
        let fingerprint = specifier_fingerprint(text).ok_or_else(|| format!("`{text}` has no 64-digit sha256 digest"))?;
        let form_and_entry = if let Some(rest) = body.strip_prefix("git+") {
            let (url, fragment) =
                rest.split_once('#').ok_or_else(|| format!("`{text}` names no commit: `git+URL#COMMIT`"))?;
            let (commit, e) = entry(fragment);
            if !(7..=40).contains(&commit.len()) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("`{commit}` is not a commit: a git specifier pins an exact commit, never a branch or tag"));
            }
            (Form::Git { url: url.to_string(), commit: commit.to_ascii_lowercase() }, e)
        } else if let Some(path) = body.strip_prefix("file://") {
            let (path, e) = entry(path);
            if path.is_empty() {
                return Err(format!("`{text}` names no directory"));
            }
            (Form::File { path: path.to_string() }, e)
        } else if body.contains("://") {
            return Err(format!("`{text}` uses a scheme the runner does not resolve (package, git+…, file://)"));
        } else {
            let (left, e) = entry(body);
            let (name, version) = left
                .rsplit_once('@')
                .filter(|(n, v)| !n.is_empty() && !v.is_empty())
                .ok_or_else(|| format!("`{text}` names no version: `@scope/pkg@1.2.0`"))?;
            if semver::Version::parse(version).is_err() {
                return Err(format!("`{version}` is not an exact version: a range alongside a fingerprint contradicts itself"));
            }
            (Form::Package { name: name.to_string(), version: version.to_string() }, e)
        };
        let (form, entry) = form_and_entry;
        Ok(Specifier { form, entry, fingerprint, text: text.to_string() })
    }

    /// The version or commit the specifier pins, for provenance.
    pub fn version(&self) -> Option<&str> {
        match &self.form {
            Form::Package { version, .. } => Some(version),
            Form::Git { commit, .. } => Some(commit),
            Form::File { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp() -> String {
        "ab".repeat(32)
    }

    #[test]
    fn every_form_parses() {
        let p = Specifier::parse(&format!("@scope/pkg@1.2.0#lsp@sha256:{}", fp())).unwrap();
        assert_eq!(p.form, Form::Package { name: "@scope/pkg".into(), version: "1.2.0".into() });
        assert_eq!((p.entry.as_deref(), p.fingerprint.as_str()), (Some("lsp"), fp().as_str()));
        let p = Specifier::parse(&format!("pkg@0.1.0@sha256:{}", fp())).unwrap();
        assert_eq!(p.form, Form::Package { name: "pkg".into(), version: "0.1.0".into() });

        let p = Specifier::parse(&format!("git+https://example.com/x.git#0123abc@sha256:{}", fp())).unwrap();
        assert_eq!(p.form, Form::Git { url: "https://example.com/x.git".into(), commit: "0123abc".into() });
        let p = Specifier::parse(&format!("git+file:///tmp/repo#0123abcd#echo@sha256:{}", fp())).unwrap();
        assert_eq!(p.form, Form::Git { url: "file:///tmp/repo".into(), commit: "0123abcd".into() });
        assert_eq!(p.entry.as_deref(), Some("echo"));

        let p = Specifier::parse(&format!("`file://./sources/text@sha256:{}`", fp().to_uppercase())).unwrap();
        assert_eq!(p.form, Form::File { path: "./sources/text".into() });
        assert_eq!(p.fingerprint, fp(), "digests are lowercased");
    }

    #[test]
    fn ranges_and_missing_digests_are_rejected() {
        for range in ["^1.2.0", ">=1", "1.x", "latest"] {
            let e = Specifier::parse(&format!("@scope/pkg@{range}@sha256:{}", fp())).unwrap_err();
            assert!(e.contains("not an exact version"), "{range}: {e}");
        }
        assert!(Specifier::parse("file://./x").unwrap_err().contains("no @sha256"));
        assert!(Specifier::parse("file://./x@sha256:abc").unwrap_err().contains("64-digit"));
        assert!(Specifier::parse(&format!("git+https://x#main@sha256:{}", fp())).unwrap_err().contains("not a commit"));
        assert!(Specifier::parse(&format!("oci://x/y@sha256:{}", fp())).unwrap_err().contains("scheme"));
        assert!(Specifier::parse(&format!("@scope/pkg@sha256:{}", fp())).unwrap_err().contains("no version"));
    }
}
