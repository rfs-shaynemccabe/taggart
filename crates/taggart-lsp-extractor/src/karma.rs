//! Karma test runs: which files of the tree one run loads into a page, and
//! the RequireJS paths its AMD tests are resolved through.
//!
//! A tree runs Karma when it has a `karma.conf.js` (or `.cjs`, `.mjs`,
//! `.ts`); its directory is Karma's base, which the page serves at `/base/`.
//! The config, and each script it requires (a template's `${...}` standing
//! for any name, so `` require(`./test/unit/${folder}/settings`) `` names
//! each folder's), is one run if it lists files to load. It is read from its
//! text rather than run:
//!
//! - a run loads each local glob in a `files: [...]` array, or in an array
//!   whose name has `files` or `load` in it, pushed to it
//!   (`filesToLoad.push(...)`) or assigned (`const filesToLoad = [...]`), as
//!   a string or an object's `pattern`;
//! - it leaves out each one in an `exclude: [...]` array or pushed to one
//!   whose name has `exclude` in it.
//!
//! A `pattern` anywhere else (a form field's) names no file.
//!
//! A run's page shares one global scope, so its scripts are read together
//! ([`crate::typescript::partitions`]). A `require.config({ paths, baseUrl })`
//! in one of its scripts configures RequireJS for its AMD modules
//! ([`crate::amd`]).

use std::collections::{BTreeMap, BTreeSet};

use crate::amd::{self, closing, tokens, Tok, Token};
use crate::{glob, join, parent};

/// One Karma run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// The script that lists what it loads.
    pub settings: String,
    /// Karma's base directory, `""` for the tree's root.
    pub base: String,
    /// The files of the tree it loads.
    pub files: BTreeSet<String>,
}

const CONFIGS: [&str; 4] = ["karma.conf.js", "karma.conf.cjs", "karma.conf.mjs", "karma.conf.ts"];

/// The runs among `files`, whose texts are `texts`, by settings path.
pub fn runs(files: &[String], texts: &BTreeMap<String, String>) -> Vec<Run> {
    let mut settings: BTreeMap<&String, &str> = BTreeMap::new();
    for config in files.iter().filter(|f| CONFIGS.contains(&f.rsplit('/').next().unwrap_or(""))) {
        let base = parent(config);
        settings.insert(config, base);
        for f in required(config, texts.get(config).map_or("", String::as_str), files) {
            settings.entry(f).or_insert(base);
        }
    }
    let mut out = Vec::new();
    for (f, base) in settings {
        let Some(text) = texts.get(f) else { continue };
        let (include, exclude) = listed(text);
        if include.is_empty() {
            continue;
        }
        let under = |p: &str| if base.is_empty() { Some(p.to_string()) } else { p.strip_prefix(&format!("{base}/")).map(str::to_string) };
        let loaded = files
            .iter()
            .filter(|p| {
                under(p).is_some_and(|rel| include.iter().any(|g| glob::matches(g, &rel)) && !exclude.iter().any(|g| glob::matches(g, &rel)))
            })
            .cloned()
            .collect();
        out.push(Run { settings: f.clone(), base: base.to_string(), files: loaded });
    }
    out
}

/// The local scripts `config`'s text requires.
fn required<'a>(config: &str, text: &str, files: &'a [String]) -> Vec<&'a String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("require(") {
        rest = rest[at + "require(".len()..].trim_start();
        let Some(quote) = rest.chars().next().filter(|c| matches!(c, '\'' | '"' | '`')) else { continue };
        let Some(end) = rest[1..].find(quote) else { continue };
        let id = &rest[1..1 + end];
        if !id.starts_with('.') {
            continue;
        }
        let mut glob = String::new();
        let mut parts = id.split("${");
        glob.push_str(parts.next().unwrap_or(""));
        for part in parts {
            glob.push('*');
            glob.push_str(part.split_once('}').map_or("", |(_, after)| after));
        }
        let Some(path) = join(parent(config), &glob) else { continue };
        let script = format!("{path}.js");
        out.extend(files.iter().filter(|f| glob::matches(&path, f) || glob::matches(&script, f)));
    }
    out
}

/// The globs a script lists to load and to leave out.
fn listed(text: &str) -> (Vec<String>, Vec<String>) {
    let toks = tokens(text);
    let (mut include, mut exclude) = (Vec::new(), Vec::new());
    let local = |s: &str| !s.contains("://");
    let ident = |i: usize| match toks.get(i).map(|t| &t.tok) {
        Some(Tok::Ident(w)) => Some(w.as_str()),
        _ => None,
    };
    let punct = |i: usize, c: char| matches!(toks.get(i).map(|t| &t.tok), Some(Tok::Punct(p)) if *p == c);
    for i in 0..toks.len() {
        let Some(word) = ident(i) else { continue };
        let lower = word.to_ascii_lowercase();
        let (open, excluding) = if matches!(word, "files" | "exclude") && punct(i + 1, ':') && punct(i + 2, '[') {
            (i + 2, word == "exclude")
        } else if punct(i + 1, '=') && punct(i + 2, '[') && (lower.contains("files") || lower.contains("load") || lower.contains("exclude")) {
            (i + 2, lower.contains("exclude"))
        } else if punct(i + 1, '.') && ident(i + 2) == Some("push") && punct(i + 3, '(') {
            match (lower.contains("exclude"), lower.contains("files") || lower.contains("load")) {
                (true, _) => (i + 3, true),
                (false, true) => (i + 3, false),
                _ => continue,
            }
        } else {
            continue;
        };
        let into = if excluding { &mut exclude } else { &mut include };
        into.extend(entries(&toks, open).into_iter().filter(|s| local(s)));
    }
    (include, exclude)
}

/// The files a list at the bracket at `open` names: its strings, and the
/// `pattern` of each of its objects (directly or in an array spread in).
fn entries(toks: &[Token], open: usize) -> Vec<String> {
    let close = closing(toks, open);
    let mut depth = 0;
    let mut out = Vec::new();
    for (j, t) in toks.iter().enumerate().take(close).skip(open + 1) {
        match &t.tok {
            Tok::Punct('(' | '[' | '{') => depth += 1,
            Tok::Punct(')' | ']' | '}') => depth -= 1,
            Tok::Str(s) if depth == 0 => out.push(s.clone()),
            Tok::Ident(w) if w == "pattern" && depth <= 2 && matches!(toks.get(j + 1).map(|t| &t.tok), Some(Tok::Punct(':'))) => {
                if let Some(Tok::Str(s)) = toks.get(j + 2).map(|t| &t.tok) {
                    out.push(s.clone());
                }
            }
            _ => {}
        }
    }
    out
}

/// The RequireJS config a script of `run` sets with `require.config(...)`,
/// as paths of the tree. `/base/` is Karma's base; `baseUrl` is `/base` by
/// default. A path Karma does not serve is left out.
pub fn requirejs(run: &Run, texts: &BTreeMap<String, String>) -> Option<amd::Config> {
    let served = |url: &str, base_url: &str| -> Option<String> {
        match url.strip_prefix("/base/").or_else(|| (url == "/base").then_some("")) {
            Some(rest) => join(&run.base, rest),
            None if url.starts_with('/') || url.contains("://") => None,
            None => join(base_url, url),
        }
    };
    for f in &run.files {
        let Some(text) = texts.get(f) else { continue };
        let toks = tokens(text);
        for i in 0..toks.len() {
            let is_config = matches!(&toks[i].tok, Tok::Ident(w) if w == "require" || w == "requirejs")
                && matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Punct('.')))
                && matches!(toks.get(i + 2).map(|t| &t.tok), Some(Tok::Ident(w)) if w == "config")
                && matches!(toks.get(i + 3).map(|t| &t.tok), Some(Tok::Punct('(')))
                && matches!(toks.get(i + 4).map(|t| &t.tok), Some(Tok::Punct('{')));
            if !is_config {
                continue;
            }
            let object = &toks[i + 4..=closing(&toks, i + 4)];
            let value = |key: &str| object.windows(3).find_map(|w| match (&w[0].tok, &w[1].tok, &w[2].tok) {
                (Tok::Ident(k) | Tok::Str(k), Tok::Punct(':'), Tok::Str(v)) if k == key => Some(v.clone()),
                _ => None,
            });
            let base = served(&value("baseUrl").unwrap_or_else(|| "/base".into()), &run.base)?;
            let mut paths = BTreeMap::new();
            if let Some(at) = object.windows(3).position(|w| {
                matches!((&w[0].tok, &w[1].tok, &w[2].tok), (Tok::Ident(k) | Tok::Str(k), Tok::Punct(':'), Tok::Punct('{')) if k == "paths")
            }) {
                let inner = &object[at + 2..=closing(object, at + 2)];
                for w in inner.windows(3) {
                    if let (Tok::Ident(k) | Tok::Str(k), Tok::Punct(':'), Tok::Str(v)) = (&w[0].tok, &w[1].tok, &w[2].tok) {
                        if let Some(p) = served(v, &base) {
                            paths.insert(k.clone(), p);
                        }
                    }
                }
            }
            return Some(amd::Config { base, paths, browser: true });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> (Vec<String>, BTreeMap<String, String>) {
        (files.iter().map(|(f, _)| f.to_string()).collect(), files.iter().map(|(f, t)| (f.to_string(), t.to_string())).collect())
    }

    #[test]
    fn a_run_loads_what_its_settings_list() {
        let settings = "function update({ settings }) {\n\
            settings.filesToLoad.push({ pattern: 'https://cdn.example/jquery.js', included: true });\n\
            const filesToLoad = [{ pattern: './test/unit/web/spec/**/*spec.js', included: true }];\n\
            settings.filesToLoad.push({ pattern: './web/Scripts/!(*shim).js' });\n\
            settings.filesToExclude.push('./web/Scripts/old.js');\n\
            settings.codeCoveragePaths.push('./web/**/*.js');\n\
        }\n";
        let (files, texts) = tree(&[
            ("karma.conf.js", "module.exports = function (config) {\n  require(`./test/unit/${config.folder}/settings`)(config);\n};"),
            ("test/unit/web/settings.js", settings),
            ("test/unit/web/spec/a.spec.js", ""),
            ("test/unit/web/spec/deep/b.spec.js", ""),
            ("test/unit/web/helper.js", ""),
            ("web/Scripts/app.js", ""),
            ("web/Scripts/barcode.shim.js", ""),
            ("web/Scripts/old.js", ""),
            ("web/Scripts/form.js", "field.extend({ pattern: '**', message: 'any' });\nrules.push({ pattern: '*' });"),
            ("eslint.config.mjs", "export default [{ files: ['**/*.js'] }];"),
        ]);
        let runs = runs(&files, &texts);
        assert_eq!(runs.len(), 1, "only scripts the config requires list what a run loads: {runs:?}");
        assert_eq!(runs[0].settings, "test/unit/web/settings.js");
        let loaded: Vec<&str> = runs[0].files.iter().map(String::as_str).collect();
        assert_eq!(loaded, ["test/unit/web/spec/a.spec.js", "test/unit/web/spec/deep/b.spec.js", "web/Scripts/app.js", "web/Scripts/form.js"]);
    }

    #[test]
    fn without_a_karma_config_there_are_no_runs() {
        let (files, texts) = tree(&[("a.js", "x.filesToLoad.push({ pattern: './b.js' });"), ("b.js", "")]);
        assert!(runs(&files, &texts).is_empty());
    }

    #[test]
    fn a_runs_requirejs_paths_are_paths_of_the_tree() {
        let main = "require.config({\n  paths: {\n    mock: '/base/test/unit/ns/mock',\n    N: '/base/test/unit/ns/mock/N',\n    'netsuite': '/base/netsuite/FileCabinet/SuiteScripts',\n    cdn: 'https://cdn.example/x',\n  },\n});\n";
        let (_, texts) = tree(&[("test/unit/ns/test-main.karma.js", main)]);
        let run = Run { settings: "s.js".into(), base: String::new(), files: ["test/unit/ns/test-main.karma.js".to_string()].into() };
        let config = requirejs(&run, &texts).unwrap();
        assert_eq!(config.paths["N"], "test/unit/ns/mock/N");
        assert_eq!(config.paths["netsuite"], "netsuite/FileCabinet/SuiteScripts");
        assert!(!config.paths.contains_key("cdn"), "a path Karma does not serve");
        assert!(config.browser);
    }
}
