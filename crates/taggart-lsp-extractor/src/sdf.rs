//! A SuiteCloud Development Framework (SDF) project: where its File Cabinet
//! is, and which files its script records load together.
//!
//! A tree is an SDF project when it holds `suitecloud.config.js` or
//! `src/manifest.xml`. Its project folder is the config's
//! `defaultProjectFolder`, `src` by default, and holds the File Cabinet
//! (`<folder>/FileCabinet`) and the script records (XML files under
//! `<folder>/Objects`). A record names its script file and, for SuiteScript
//! 1.0, the libraries NetSuite loads into the script's global scope beside
//! it, each as `<scriptfile>[/a/path/from/the/File/Cabinet]</scriptfile>`.
//!
//! Each record declares one object by its `scriptid` (a custom record type,
//! a script), and the objects inside it by theirs (its custom fields, a
//! script's deployments). Code names an object by its id, in a string
//! literal (`record.create({ type: 'customrecord_event' })`,
//! `task.create({ scriptId: 'customscript_fulfil_mr' })`), so a record is a
//! document of the tree:
//!
//! - `doc:<record> IS Document`, which `PROVIDES cap:<record>#<scriptid>`;
//! - each module with a literal that is the record's id, or the id of an
//!   object inside it, `REQUIRES` that capability;
//! - a script record `REQUIRES` the factory value of each AMD module it
//!   names as a script file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::amd::{Tok, Token};
use crate::{join, Claims, Lines, Names, Span};

/// What a tree's SDF project says, or nothing for a tree that is not one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Project {
    /// The File Cabinet root, a directory of the tree (`""` for its root).
    pub cabinet: String,
    /// Each file a record names, and the files a record naming it loads
    /// beside it.
    loads: BTreeMap<String, BTreeSet<String>>,
    pub records: Vec<Record>,
    /// The script file of each RESTlet record.
    pub restlets: BTreeSet<String>,
}

/// An object record: an XML file under `<folder>/Objects`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Its file, a path of the tree.
    pub path: String,
    pub last: u32,
    /// Its `scriptid`, and the line it is on.
    pub id: (String, u32),
    /// The ids of the objects inside it, with their lines.
    pub inner: Vec<(String, u32)>,
    /// The files it names as scripts, paths of the tree, with their lines.
    pub scripts: Vec<(String, u32)>,
}

impl Project {
    /// The project of the tree at `root`.
    pub fn read(root: &Path) -> Result<Project, String> {
        let all = crate::all_files(root)?;
        let text = |f: &str| std::fs::read_to_string(root.join(f)).map_err(|e| format!("{f}: {e}"));
        let config = match all.iter().any(|f| f == "suitecloud.config.js") {
            true => Some(text("suitecloud.config.js")?),
            false => None,
        };
        let folder = project_folder(config.as_deref());
        let objects = format!("{folder}/Objects/");
        let mut records = Vec::new();
        for f in all.iter().filter(|f| f.starts_with(&objects) && f.ends_with(".xml")) {
            records.push((f.as_str(), text(f)?));
        }
        Ok(Project::new(&all, config.as_deref(), records.iter().map(|(f, t)| (*f, t.as_str()))))
    }

    /// The project of a tree of the files `all`, with its config's text and
    /// its records' paths and texts.
    pub fn new<'a>(all: &[String], config: Option<&str>, records: impl IntoIterator<Item = (&'a str, &'a str)>) -> Project {
        if config.is_none() && !all.iter().any(|f| f == "src/manifest.xml") {
            return Project::default();
        }
        let root = format!("{}/FileCabinet", project_folder(config));
        let cabinet = if all.iter().any(|f| f.starts_with(&format!("{root}/"))) { root } else { String::new() };
        let mut loads: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut out = Vec::new();
        let mut restlets = BTreeSet::new();
        for (path, xml) in records {
            let scripts: Vec<(String, u32)> = scriptfiles(xml).into_iter().filter_map(|(p, l)| Some((join(&cabinet, p.trim_start_matches('/'))?, l))).collect();
            let files: BTreeSet<&String> = scripts.iter().map(|(f, _)| f).collect();
            for f in &files {
                loads.entry((*f).clone()).or_default().extend(files.iter().filter(|g| *g != f).map(|g| (*g).clone()));
            }
            if xml.trim_start().starts_with("<restlet") {
                restlets.extend(scripts.first().map(|(f, _)| f.clone()));
            }
            let mut ids = scriptids(xml).into_iter();
            if let Some(id) = ids.next() {
                out.push(Record { path: path.to_string(), last: xml.lines().count().saturating_sub(1) as u32, id, inner: ids.collect(), scripts });
            }
        }
        Project { cabinet, loads, records: out, restlets }
    }

    /// Which record each object id names, lower-cased: a record's own id, or
    /// an id inside it that no other record holds too.
    fn ids(&self) -> BTreeMap<String, usize> {
        let mut holders: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for (i, r) in self.records.iter().enumerate() {
            for (id, _) in r.inner.iter().chain([&r.id]) {
                holders.entry(id.to_lowercase()).or_default().insert(i);
            }
        }
        let own: BTreeMap<String, usize> = self.records.iter().enumerate().map(|(i, r)| (r.id.0.to_lowercase(), i)).collect();
        holders.into_iter().filter_map(|(id, rs)| own.get(&id).copied().or_else(|| rs.first().copied().filter(|_| rs.len() == 1)).map(|i| (id, i))).collect()
    }

    /// The records each file names, by the path of each, at the first
    /// literal that names it. `tokens` are each file's ([`crate::amd::tokens`]).
    pub(crate) fn named<'a>(&self, tokens: impl IntoIterator<Item = (&'a String, Vec<Token>)>) -> BTreeMap<(String, String), Span> {
        let ids = self.ids();
        let mut out: BTreeMap<(String, String), Span> = BTreeMap::new();
        if ids.is_empty() {
            return out;
        }
        for (file, toks) in tokens {
            for t in &toks {
                let Tok::Str(s) = &t.tok else { continue };
                let Some(&i) = ids.get(&s.to_lowercase()) else { continue };
                out.entry((file.clone(), self.records[i].path.clone())).or_insert_with(|| Span::new(file, Lines::one(t.line)));
            }
        }
        out
    }

    /// Whether NetSuite may give `user` the globals of `file`: a record loads
    /// them together, or no record names `user`, so the records do not say.
    pub fn loads_beside(&self, user: &str, file: &str) -> bool {
        self.loads.get(user).is_none_or(|beside| beside.contains(file))
    }

    /// The files the records naming `file` as a script load beside it, if
    /// any names it.
    pub fn beside(&self, file: &str) -> Option<&BTreeSet<String>> {
        self.loads.get(file)
    }
}

/// Where a tree's SDF project is configured: the files [`Project::read`]
/// reads besides the records.
pub fn is_config(path: &str) -> bool {
    matches!(path, "suitecloud.config.js" | "src/manifest.xml" | "src/deploy.xml")
}

/// The records as documents, the objects they declare, and who names them.
/// `defines` are the AMD modules of the tree ([`crate::amd::Found`]).
pub fn claims(records: &[Record], named: &BTreeMap<(String, String), Span>, defines: &BTreeMap<String, Lines>, names: &Names, c: &mut Claims) {
    let by_path: BTreeMap<&str, &Record> = records.iter().map(|r| (r.path.as_str(), r)).collect();
    let cap = |r: &Record| names.decl("cap", &r.path, &r.id.0);
    for r in records {
        let doc = names.document(&r.path);
        c.add(format!("{doc} IS Document"), Some(Span::new(&r.path, Lines::new(0, r.last))));
        let at = Some(Span::new(&r.path, Lines::one(r.id.1)));
        c.add(format!("{} IS Capability", cap(r)), at.clone());
        c.add(format!("{doc} PROVIDES {}", cap(r)), at);
        for (script, line) in r.scripts.iter().filter(|(s, _)| defines.contains_key(s)) {
            c.add(format!("{doc} REQUIRES {}", names.decl("cap", script, "default")), Some(Span::new(&r.path, Lines::one(*line))));
        }
    }
    for ((user, record), span) in named {
        if let Some(r) = by_path.get(record.as_str()) {
            c.add(format!("{} REQUIRES {}", names.module(user), cap(r)), Some(span.clone()));
        }
    }
}

/// The config's `defaultProjectFolder`, or `src`.
fn project_folder(config: Option<&str>) -> String {
    let value = |config: &str| -> Option<String> {
        let rest = &config[config.find("defaultProjectFolder")? + "defaultProjectFolder".len()..];
        let rest = rest.trim_start_matches(['"', '\'']).trim_start().strip_prefix(':')?.trim_start();
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\'' | '`'))?;
        let rest = &rest[1..];
        Some(rest[..rest.find(quote)?].trim_matches('/').to_string()).filter(|f| !f.is_empty())
    };
    config.and_then(value).unwrap_or_else(|| "src".to_string())
}

/// The File Cabinet paths a record's `<scriptfile>`s name, with their lines.
fn scriptfiles(xml: &str) -> Vec<(String, u32)> {
    tagged(xml, "<scriptfile>", "</scriptfile>")
        .into_iter()
        .filter_map(|(path, l)| Some((path.trim().strip_prefix('[')?.strip_suffix(']')?.to_string(), l)))
        .filter(|(p, _)| p.starts_with('/'))
        .collect()
}

/// The `scriptid` attributes of a record, in order, with their lines: its
/// own first.
fn scriptids(xml: &str) -> Vec<(String, u32)> {
    tagged(xml, "scriptid=\"", "\"").into_iter().filter(|(id, _)| !id.is_empty() && !id.contains(['[', '<'])).collect()
}

/// The text between each `open` and the `close` after it, with the line
/// it starts on.
fn tagged(xml: &str, open: &str, close: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut rest = xml;
    let mut line = 0u32;
    while let Some(at) = rest.find(open) {
        line += rest[..at].matches('\n').count() as u32;
        rest = &rest[at + open.len()..];
        if let Some(end) = rest.find(close) {
            out.push((rest[..end].to_string(), line));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_project_folder_comes_from_the_config() {
        assert_eq!(project_folder(Some("module.exports = {\n\tdefaultProjectFolder: \"netsuite\",\n};")), "netsuite");
        assert_eq!(project_folder(Some("module.exports = { 'defaultProjectFolder' : 'apps/ns/' };")), "apps/ns");
        assert_eq!(project_folder(Some("module.exports = { commands: {} };")), "src");
        assert_eq!(project_folder(None), "src");
    }

    #[test]
    fn records_say_which_files_load_together() {
        let all: Vec<String> = ["suitecloud.config.js", "netsuite/FileCabinet/SuiteApps/a/main.js", "netsuite/FileCabinet/SuiteApps/a/lib.js"].map(String::from).into();
        let record = "<suitelet scriptid=\"customscript_main\">\n  <scriptfile>[/SuiteApps/a/main.js]</scriptfile>\n  <libraries>\n    <library>\n      <scriptfile>[/SuiteApps/a/lib.js]</scriptfile>\n    </library>\n  </libraries>\n</suitelet>";
        let other = "<restlet scriptid=\"customscript_other\"><scriptfile>[/SuiteApps/a/other.js]</scriptfile></restlet>";
        let p = Project::new(&all, Some("module.exports = { defaultProjectFolder: \"netsuite\" };"), [("main.xml", record), ("other.xml", other)]);
        assert_eq!(p.cabinet, "netsuite/FileCabinet");
        let f = |n: &str| format!("netsuite/FileCabinet/SuiteApps/a/{n}");
        assert!(p.loads_beside(&f("main.js"), &f("lib.js")) && p.loads_beside(&f("lib.js"), &f("main.js")));
        assert!(!p.loads_beside(&f("other.js"), &f("lib.js")), "a record loads other.js without lib.js");
        assert!(p.loads_beside(&f("unlisted.js"), &f("lib.js")), "no record names unlisted.js");
        assert_eq!(p.restlets, [f("other.js")].into(), "a RESTlet record's script file");
        assert_eq!(p.records[0].scripts, [(f("main.js"), 1), (f("lib.js"), 4)]);
    }

    #[test]
    fn code_names_a_record_by_its_id_or_an_id_inside_it() {
        let all = ["src/manifest.xml".to_string()];
        let event = "<customrecordtype scriptid=\"customrecord_event\">\n  <customrecordcustomfields>\n    <customrecordcustomfield scriptid=\"custrecord_event_data\">\n";
        let order = "<customrecordtype scriptid=\"customrecord_order\">\n  <customrecordcustomfield scriptid=\"custrecord_shared\">\n";
        let line = "<customrecordtype scriptid=\"customrecord_line\">\n  <customrecordcustomfield scriptid=\"custrecord_shared\">\n";
        let p = Project::new(&all, None, [("src/Objects/event.xml", event), ("src/Objects/order.xml", order), ("src/Objects/line.xml", line)]);
        assert_eq!(p.records[0].id, ("customrecord_event".to_string(), 0));
        assert_eq!(p.records[0].inner, [("custrecord_event_data".to_string(), 2)]);
        let file = "src/FileCabinet/repo.js".to_string();
        let toks = crate::amd::tokens("const t = 'CUSTOMRECORD_EVENT';\nrecord.load({ type: 'customrecord_order' });\nf('custrecord_event_data', 'custrecord_shared');\n// 'customrecord_line'\n");
        let named = p.named([(&file, toks)]);
        let got: Vec<(&str, u32)> = named.iter().map(|((_, r), s)| (r.as_str(), s.lines.first)).collect();
        assert_eq!(got, [("src/Objects/event.xml", 0), ("src/Objects/order.xml", 1)], "case-blind, at the first literal; an id two records hold names neither, a comment none");
    }

    #[test]
    fn a_tree_that_is_no_sdf_project_says_nothing() {
        let p = Project::new(&["a.js".to_string()], None, [("a.xml", "<x><scriptfile>[/a.js]</scriptfile></x>")]);
        assert_eq!(p, Project::default());
        assert!(p.loads_beside("a.js", "b.js"));
        let src = Project::new(&["src/manifest.xml".to_string(), "src/FileCabinet/x.js".to_string()], None, []);
        assert_eq!(src.cabinet, "src/FileCabinet", "src/manifest.xml alone makes a project");
    }
}
