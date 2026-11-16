//! How tsc reads a JavaScript and TypeScript tree: in programs, each one
//! compilation, so that a script's globals are seen by the scripts that run
//! beside it and by no others.
//!
//! Each file is owned by the first of these programs to read it:
//!
//! 1. each `tsconfig.json` or `jsconfig.json` project, of the files it is
//!    the nearest config of and includes ([`includes`]);
//! 2. the tree's modules (ES `import` or `export`, CommonJS `require` or
//!    `exports`), which share only what they import, read together;
//! 3. an SDF project's File Cabinet scripts, whose records say which of
//!    them load together ([`crate::sdf`]);
//! 4. each Karma run, of the files its page loads ([`crate::karma`]);
//! 5. the remaining scripts, one program for each top-level directory.
//!
//! A project is read where it is. Every other program is read from a copy of
//! its files under `.taggart/ts/<n>/`, beside a `tsconfig.json` that lists
//! them, which TypeScript's wildcards (`**/*`) skip. Nothing is opened: tsc
//! loads each program once, from its config, the first time it is asked
//! about one of its files, where opening every file of a large tree costs it
//! time quadratic in their number.
//!
//! A program reads a file it does not own where another file of it needs
//! the file's declarations: the modules program every module, a Karma run
//! the production scripts its page loads. Who uses a declaration is found
//! in every program that reads it, and what a file uses only in the
//! program that owns it, so a mock a test page loads is not used by the
//! production scripts it stands beside.
//!
//! A Karma run and the remaining scripts are pages: their scripts share the
//! browser's global scope, `window`. A global that several of a page's
//! scripts declare (each view's `var viewModel`) is the window's, which
//! each of them implements ([`crate::code`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use serde_json::{json, Value};

use crate::amd::{self, tokens, Tok};
use crate::{decode, glob, join, karma, parent, sdf, SCRATCH_DIR};

/// One compilation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// What it is, for messages: a config's path, `modules`, ...
    pub name: String,
    /// The files it reads.
    pub files: BTreeSet<String>,
    /// The ones of them it owns.
    pub owns: BTreeSet<String>,
    /// Whether it is read where it is, from the tree's own config.
    pub in_place: bool,
    /// Whether its scripts share a page's global scope.
    pub page: bool,
}

/// The programs a tree of the files `files` (whose texts are `texts`) is
/// read in, and the RequireJS config of each AMD module a Karma run owns.
/// `all` is every file of the tree.
pub fn programs(
    root: &Path,
    all: &[String],
    files: &[String],
    texts: &BTreeMap<String, String>,
    project: &sdf::Project,
) -> Result<(Vec<Program>, BTreeMap<String, amd::Config>), String> {
    let mut out: Vec<Program> = Vec::new();
    let mut owned: HashSet<String> = HashSet::new();
    fn add(out: &mut Vec<Program>, owned: &mut HashSet<String>, name: String, reads: BTreeSet<String>, in_place: bool, page: bool) {
        let owns: BTreeSet<String> = reads.iter().filter(|f| !owned.contains(*f)).cloned().collect();
        if !owns.is_empty() {
            owned.extend(owns.iter().cloned());
            out.push(Program { name, files: reads, owns, in_place, page });
        }
    }

    let configs: Vec<&String> = all.iter().filter(|f| is_config(f)).collect();
    let mut nearest: BTreeMap<&String, BTreeSet<String>> = BTreeMap::new();
    let mut included: BTreeMap<&String, BTreeSet<String>> = BTreeMap::new();
    for c in &configs {
        included.insert(c, includes(root, c, files)?);
    }
    for f in files {
        let Some(c) = nearest_config(f, &configs) else { continue };
        if included[c].contains(f) {
            nearest.entry(c).or_default().insert(f.clone());
        }
    }
    for (c, owns) in nearest {
        add(&mut out, &mut owned, c.clone(), owns, true, false);
    }

    let modules: BTreeSet<String> = files.iter().filter(|f| is_module(&texts[*f])).cloned().collect();
    add(&mut out, &mut owned, "modules".into(), modules.clone(), false, false);

    let scripts = |under: &dyn Fn(&str) -> bool| -> BTreeSet<String> {
        files.iter().filter(|f| !modules.contains(*f) && under(f)).cloned().collect()
    };
    if *project != sdf::Project::default() {
        let prefix = format!("{}/", project.cabinet);
        add(&mut out, &mut owned, format!("{}/", project.cabinet), scripts(&|f| project.cabinet.is_empty() || f.starts_with(&prefix)), false, false);
    }

    let mut pages = BTreeMap::new();
    for run in karma::runs(files, texts) {
        let config = karma::requirejs(&run, texts);
        let before = out.len();
        add(&mut out, &mut owned, run.settings.clone(), run.files.clone(), false, true);
        if let (Some(config), Some(p)) = (config, out.get(before)) {
            pages.extend(p.owns.iter().filter(|f| f.ends_with(".js")).map(|f| (f.clone(), config.clone())));
        }
    }

    let rest: Vec<String> = files.iter().filter(|f| !owned.contains(*f)).cloned().collect();
    let mut by_top: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for f in &rest {
        by_top.entry(f.split_once('/').map_or("", |(top, _)| top)).or_default().insert(f.clone());
    }
    for (top, reads) in by_top {
        add(&mut out, &mut owned, format!("{top}/"), reads, false, true);
    }
    Ok((out, pages))
}

pub(crate) fn is_config(path: &str) -> bool {
    matches!(path.rsplit('/').next(), Some("tsconfig.json" | "jsconfig.json"))
}

/// The config tsc reads `file` with: the nearest directory's above it,
/// `tsconfig.json` before `jsconfig.json`.
pub(crate) fn nearest_config<'a>(file: &str, configs: &[&'a String]) -> Option<&'a String> {
    let mut dir = parent(file);
    loop {
        let at = |name: &str| if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
        for name in ["tsconfig.json", "jsconfig.json"] {
            if let Some(c) = configs.iter().find(|c| ***c == at(name)) {
                return Some(c);
            }
        }
        if dir.is_empty() {
            return None;
        }
        dir = parent(dir);
    }
}

/// Whether a file is a module rather than a script: it imports or exports,
/// as ES does, or as CommonJS does at its top level (not in an AMD factory
/// that is handed `require` and `exports`).
pub fn is_module(text: &str) -> bool {
    let toks = tokens(text);
    let tok = |i: usize| toks.get(i).map(|t| &t.tok);
    let mut depth = 0i32;
    (0..toks.len()).any(|i| {
        let after_dot = i > 0 && tok(i - 1) == Some(&Tok::Punct('.'));
        match tok(i) {
            Some(Tok::Punct('(' | '[' | '{')) => {
                depth += 1;
                false
            }
            Some(Tok::Punct(')' | ']' | '}')) => {
                depth -= 1;
                false
            }
            Some(Tok::Ident(w)) if (w == "import" || w == "export") && !after_dot => {
                !matches!(tok(i + 1), Some(Tok::Punct('(' | '.')))
            }
            _ if depth > 0 || after_dot => false,
            Some(Tok::Ident(w)) if w == "module" => {
                tok(i + 1) == Some(&Tok::Punct('.')) && matches!(tok(i + 2), Some(Tok::Ident(e)) if e == "exports")
            }
            Some(Tok::Ident(w)) if w == "exports" => tok(i + 1) == Some(&Tok::Punct('.')),
            Some(Tok::Ident(w)) if w == "require" => {
                tok(i + 1) == Some(&Tok::Punct('(')) && matches!(tok(i + 2), Some(Tok::Str(_))) && tok(i + 3) == Some(&Tok::Punct(')'))
            }
            _ => false,
        }
    })
}

/// The ones of `files` the config at `config` includes, as tsc reads
/// `files`, `include`, `exclude` and `extends` (a relative path), and
/// `allowJs` (on for a `jsconfig.json`).
pub fn includes(root: &Path, config: &str, files: &[String]) -> Result<BTreeSet<String>, String> {
    #[derive(Default)]
    struct Read {
        files: Option<Vec<String>>,
        include: Option<Vec<String>>,
        exclude: Option<Vec<String>>,
        allow_js: Option<bool>,
    }
    fn read(root: &Path, config: &str, depth: u32, out: &mut Read) -> Result<(), String> {
        let text = std::fs::read_to_string(root.join(config)).map_err(|e| format!("{config}: {e}"))?;
        let value = crate::json::parse(&text).map_err(|e| format!("{config}: {e}"))?.to_value();
        let dir = parent(config);
        let list = |key: &str| -> Option<Vec<String>> {
            Some(value.get(key)?.as_array()?.iter().filter_map(Value::as_str).filter_map(|p| join(dir, p)).collect())
        };
        out.files = out.files.take().or_else(|| list("files"));
        out.include = out.include.take().or_else(|| list("include"));
        out.exclude = out.exclude.take().or_else(|| list("exclude"));
        out.allow_js = out.allow_js.or_else(|| value.pointer("/compilerOptions/allowJs").and_then(Value::as_bool));
        let extends: Vec<&str> = match value.get("extends") {
            Some(Value::String(s)) => vec![s],
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).rev().collect(),
            _ => Vec::new(),
        };
        for e in extends.into_iter().filter(|e| e.starts_with('.')) {
            let Some(mut base) = join(dir, e) else { continue };
            if !base.ends_with(".json") {
                base.push_str(".json");
            }
            if depth < 8 && root.join(&base).is_file() {
                read(root, &base, depth + 1, out)?;
            }
        }
        Ok(())
    }
    let mut r = Read::default();
    read(root, config, 0, &mut r)?;
    let dir = parent(config);
    let allow_js = r.allow_js.unwrap_or(config.ends_with("jsconfig.json"));
    let listed: BTreeSet<String> = r.files.clone().unwrap_or_default().into_iter().collect();
    let include = r.include.unwrap_or_else(|| if r.files.is_some() { Vec::new() } else { vec![join(dir, "**/*").unwrap_or_default()] });
    let exclude = r.exclude.unwrap_or_else(|| ["node_modules", "bower_components", "jspm_packages"].iter().filter_map(|d| join(dir, d)).collect());
    let script = |f: &str| [".js", ".jsx", ".mjs", ".cjs"].iter().any(|e| f.ends_with(e));
    // A pattern without a wildcard or an extension names a directory.
    let within = |pattern: &str, f: &str| {
        glob::matches(pattern, f) || glob::matches(&format!("{}/**/*", pattern.trim_end_matches('/')), f)
    };
    Ok(files
        .iter()
        .filter(|f| listed.contains(*f) || (include.iter().any(|p| within(p, f)) && !exclude.iter().any(|p| within(p, f))))
        .filter(|f| allow_js || !script(f) || listed.contains(*f))
        .cloned()
        .collect())
}

/// The files a server reads, each a path under the tree's root: a file of
/// the tree read where it is, or a copy of one. A file's copy in the
/// program that owns it is its own.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    keys: Vec<String>,
    tree: HashMap<String, String>,
    owned: HashSet<String>,
    lower: HashMap<String, String>,
    pages: HashMap<String, usize>,
}

impl Layout {
    /// Each of `files`, read where it is.
    pub fn in_place(files: &[String]) -> Layout {
        let mut l = Layout::default();
        for f in files {
            l.add(f.clone(), f.clone(), true);
        }
        l
    }

    fn add(&mut self, key: String, tree: String, owned: bool) {
        if self.tree.contains_key(&key) {
            return;
        }
        self.lower.entry(key.to_lowercase()).or_insert_with(|| key.clone());
        if owned {
            self.owned.insert(key.clone());
        }
        self.tree.insert(key.clone(), tree);
        self.keys.push(key);
    }

    /// `programs`, laid out under `root`: each one not read in place copied
    /// (as hard links where it can) beside a config listing its files.
    pub fn new(root: &Path, programs: &[Program]) -> Result<Layout, String> {
        let mut l = Layout::default();
        for (n, p) in programs.iter().enumerate() {
            if p.in_place {
                for f in &p.files {
                    l.add(f.clone(), f.clone(), p.owns.contains(f));
                }
                continue;
            }
            let dir = format!("{SCRATCH_DIR}/ts/{n}");
            for f in &p.files {
                let to = root.join(&dir).join(f);
                std::fs::create_dir_all(to.parent().unwrap_or(root)).map_err(|e| format!("{}: {e}", to.display()))?;
                if std::fs::hard_link(root.join(f), &to).is_err() {
                    std::fs::copy(root.join(f), &to).map_err(|e| format!("{f}: {e}"))?;
                }
                let key = format!("{dir}/{f}");
                if p.page {
                    l.pages.insert(key.clone(), n);
                }
                l.add(key, f.clone(), p.owns.contains(f));
            }
            let config = json!({
                "compilerOptions": { "allowJs": true, "checkJs": false, "noEmit": true, "skipLibCheck": true, "jsx": "preserve", "types": [] },
                "files": p.files,
            });
            let path = root.join(&dir).join("tsconfig.json");
            std::fs::write(&path, config.to_string()).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(l)
    }

    /// What the server reads, a program's files together.
    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    /// The file of the tree `key` is.
    pub fn tree<'a>(&'a self, key: &'a str) -> &'a str {
        self.tree.get(key).map_or(key, String::as_str)
    }

    /// The page `key` is read in, if its program is one.
    pub fn page(&self, key: &str) -> Option<usize> {
        self.pages.get(key).copied()
    }

    /// Whether `key` is its file's own copy, whose uses count.
    pub fn owns(&self, key: &str) -> bool {
        self.owned.contains(key)
    }

    /// The key of a URI the server gave. Servers on case-insensitive file
    /// systems may change a path's case.
    pub fn key(&self, uri: &str, root: &Path) -> Option<String> {
        let path = decode(uri.strip_prefix("file://")?);
        let root = format!("{}/", root.to_string_lossy());
        let rel = match path.strip_prefix(&root) {
            Some(r) => r,
            None if path.len() > root.len() && path.is_char_boundary(root.len()) && path[..root.len()].eq_ignore_ascii_case(&root) => &path[root.len()..],
            None => return None,
        };
        if self.tree.contains_key(rel) {
            return Some(rel.to_string());
        }
        self.lower.get(&rel.to_lowercase()).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_and_exports_make_a_module() {
        assert!(is_module("import { a } from './a';"));
        assert!(is_module("export const a = 1;"));
        assert!(is_module("const a = require('./a');\nmodule.exports = { a };"));
        assert!(is_module("exports.a = 1;"));
        assert!(!is_module("function a() {}\nvar b = 'import x from y';"), "text in a string");
        assert!(!is_module("define(['N/record'], function (record) { return {}; });"), "AMD is a script to tsc");
        assert!(!is_module("define(function (require, exports) { var f = require('./f'); exports.round = f; });"), "nor is its CommonJS wrapper");
        assert!(!is_module("const m = await import('./m');\nthis.module.exports = 1;"));
    }

    #[test]
    fn a_config_includes_as_tsc_reads_it() {
        let dir = crate::Scratch::new().unwrap();
        let write = |p: &str, t: &str| {
            std::fs::create_dir_all(dir.0.join(p).parent().unwrap()).unwrap();
            std::fs::write(dir.0.join(p), t).unwrap();
        };
        write("base.json", "{ // shared\n \"compilerOptions\": { \"allowJs\": true }, \"exclude\": [\"web/old\"], }");
        write("tsconfig.json", "{ \"extends\": \"./base\", \"include\": [\"web\", \"test/**/*.ts\"] }");
        write("lib/jsconfig.json", "{}");
        let files: Vec<String> =
            ["web/a.js", "web/old/b.js", "test/c.ts", "test/d.js", "lib/e.js", "other/f.ts"].iter().map(|s| s.to_string()).collect();
        let got = |c: &str| includes(&dir.0, c, &files).unwrap().into_iter().collect::<Vec<_>>();
        assert_eq!(got("tsconfig.json"), ["test/c.ts", "web/a.js"]);
        assert_eq!(got("lib/jsconfig.json"), ["lib/e.js"]);
    }

    #[test]
    fn each_file_is_owned_once_and_read_where_it_is_needed() {
        let dir = crate::Scratch::new().unwrap();
        let tree: &[(&str, &str)] = &[
            ("tsconfig.json", "{ \"include\": [\"it/**/*.ts\"] }"),
            ("it/flow.ts", "export const flow = 1;"),
            ("karma.conf.js", "module.exports = (config) => require(`./test/unit/${config.folder}/settings.js`)(config);"),
            ("test/unit/web/settings.js", "s.filesToLoad.push({ pattern: './web/*.js' }, { pattern: './test/unit/web/**/*.spec.js' });"),
            ("test/unit/web/view.spec.js", "describe('view', function () { view(); });"),
            ("test/unit/web/helper.js", "function help() {}"),
            ("web/view.js", "function view() {}"),
            ("web/util.js", "const x = require('./x');"),
            ("web/x.js", "module.exports = 1;"),
        ];
        let mut texts = BTreeMap::new();
        for (f, t) in tree {
            std::fs::create_dir_all(dir.0.join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.0.join(f), t).unwrap();
            texts.insert(f.to_string(), t.to_string());
        }
        let all: Vec<String> = texts.keys().cloned().collect();
        let files: Vec<String> = all.iter().filter(|f| !f.ends_with(".json")).cloned().collect();
        let (programs, _) = programs(&dir.0, &all, &files, &texts, &sdf::Project::default()).unwrap();
        assert_eq!(programs.iter().map(|p| p.page).collect::<Vec<_>>(), [false, false, true, true], "a Karma run and the remaining scripts are pages");
    let shown: Vec<(String, Vec<&str>, Vec<&str>)> = programs
            .iter()
            .map(|p| (p.name.clone(), p.files.iter().map(String::as_str).collect(), p.owns.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(
            shown,
            [
                ("tsconfig.json".to_string(), vec!["it/flow.ts"], vec!["it/flow.ts"]),
                ("modules".into(), vec!["it/flow.ts", "karma.conf.js", "web/util.js", "web/x.js"], vec!["karma.conf.js", "web/util.js", "web/x.js"]),
                (
                    "test/unit/web/settings.js".into(),
                    vec!["test/unit/web/view.spec.js", "web/util.js", "web/view.js", "web/x.js"],
                    vec!["test/unit/web/view.spec.js", "web/view.js"]
                ),
                ("test/".into(), vec!["test/unit/web/helper.js", "test/unit/web/settings.js"], vec!["test/unit/web/helper.js", "test/unit/web/settings.js"]),
            ]
        );

        let layout = Layout::new(&dir.0, &programs).unwrap();
        assert!(layout.owns("it/flow.ts") && !layout.owns(".taggart/ts/1/it/flow.ts"));
        assert!(layout.owns(".taggart/ts/2/web/view.js") && !layout.owns(".taggart/ts/2/web/x.js"));
        assert_eq!(layout.tree(".taggart/ts/2/web/view.js"), "web/view.js");
        assert_eq!((layout.page(".taggart/ts/2/web/view.js"), layout.page(".taggart/ts/1/web/x.js")), (Some(2), None));
        assert_eq!(std::fs::read_to_string(dir.0.join(".taggart/ts/2/web/view.js")).unwrap(), "function view() {}");
        let config: Value = serde_json::from_str(&std::fs::read_to_string(dir.0.join(".taggart/ts/3/tsconfig.json")).unwrap()).unwrap();
        assert_eq!(config["files"], json!(["test/unit/web/helper.js", "test/unit/web/settings.js"]));
        let uri = crate::uri(&dir.0.join(".taggart/ts/2/WEB/view.js"));
        assert_eq!(layout.key(&uri, &dir.0).as_deref(), Some(".taggart/ts/2/web/view.js"));
    }
}
