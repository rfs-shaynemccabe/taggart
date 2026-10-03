//! Rust, through rust-analyzer.
//!
//! rust-analyzer is not given the tree's Cargo workspace: loading it runs
//! `cargo metadata`, which reaches the network, and build scripts and proc
//! macros, which run the tree's code. The extractor writes a
//! `rust-project.json` instead ([`project`]), from the tree's `Cargo.toml`
//! files: one crate per library and binary root, with the path dependencies
//! between them, and no sysroot. rust-analyzer then reads the tree's own
//! crates and nothing else.
//!
//! Structs and enums are classes, traits interfaces; a declaration is
//! exported when it is `pub` in any form, or used from another file. An
//! `impl Trait for Type` block implements the trait for `Type`, followed to
//! its declaration ([`impl_target`]).

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use crate::code::{listed, text, words, Decl, Kind, Setup, Symbol, ENUM, INTERFACE, STRUCT};
use crate::{join, parent, Lines, SCRATCH_DIR};

/// One crate root of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Root {
    /// The package's directory in the tree.
    dir: String,
    name: String,
    edition: String,
    /// The root module, a path of the tree.
    module: String,
    lib: bool,
    /// Path dependencies: the name the crate uses, and the dependency's
    /// directory in the tree.
    deps: Vec<(String, String)>,
}

/// The crate roots the tree's `Cargo.toml` files declare.
fn roots(root: &Path, all: &[String]) -> Result<Vec<Root>, String> {
    let exists = |p: &str| all.iter().any(|f| f == p);
    let mut out = Vec::new();
    for manifest in all.iter().filter(|f| (*f == "Cargo.toml" || f.ends_with("/Cargo.toml")) && !f.split('/').any(|p| p == "target")) {
        let text = std::fs::read_to_string(root.join(manifest)).map_err(|e| format!("{manifest}: {e}"))?;
        let doc: toml::Table = text.parse().map_err(|e| format!("{manifest}: {e}"))?;
        let Some(package) = doc.get("package").and_then(|p| p.as_table()) else { continue };
        let dir = parent(manifest).to_string();
        let name = package.get("name").and_then(|n| n.as_str()).unwrap_or("crate").replace('-', "_");
        let edition = package.get("edition").and_then(|e| e.as_str()).unwrap_or("2015").to_string();
        let mut deps = Vec::new();
        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            for (key, dep) in doc.get(section).and_then(|d| d.as_table()).into_iter().flatten() {
                if let Some(path) = dep.get("path").and_then(|p| p.as_str()) {
                    if let Some(to) = join(&dir, path) {
                        deps.push((key.replace('-', "_"), to));
                    }
                }
            }
        }
        deps.sort();
        deps.dedup();
        let at = |p: &str| join(&dir, p).filter(|p| exists(p));
        let lib = match doc.get("lib").and_then(|l| l.get("path")).and_then(|p| p.as_str()) {
            Some(p) => at(p),
            None => at("src/lib.rs"),
        };
        if let Some(module) = lib {
            out.push(Root { dir: dir.clone(), name: name.clone(), edition: edition.clone(), module, lib: true, deps: deps.clone() });
        }
        let mut bins: Vec<String> = doc
            .get("bin")
            .and_then(|b| b.as_array())
            .into_iter()
            .flatten()
            .filter_map(|b| match b.get("path").and_then(|p| p.as_str()) {
                Some(p) => at(p),
                None => b.get("name").and_then(|n| n.as_str()).and_then(|n| at(&format!("src/bin/{n}.rs"))),
            })
            .collect();
        if let Some(main) = at("src/main.rs") {
            bins.push(main);
        }
        bins.sort();
        bins.dedup();
        for module in bins {
            out.push(Root { dir: dir.clone(), name: name.clone(), edition: edition.clone(), module, lib: false, deps: deps.clone() });
        }
    }
    Ok(out)
}

/// The `rust-project.json` for the tree at `root`, whose files are `all`.
/// A binary depends on its package's library, as Cargo has it.
pub fn project(root: &Path, all: &[String]) -> Result<Value, String> {
    let roots = roots(root, all)?;
    let lib_of: BTreeMap<&str, usize> = roots.iter().enumerate().filter(|(_, r)| r.lib).map(|(i, r)| (r.dir.as_str(), i)).collect();
    let abs = |p: &str| root.join(p).to_string_lossy().into_owned();
    let crates: Vec<Value> = roots
        .iter()
        .map(|r| {
            let mut deps: Vec<Value> = r.deps.iter().filter_map(|(name, dir)| Some(json!({ "crate": lib_of.get(dir.as_str())?, "name": name }))).collect();
            if !r.lib {
                if let Some(&lib) = lib_of.get(r.dir.as_str()) {
                    deps.insert(0, json!({ "crate": lib, "name": r.name }));
                }
            }
            json!({
                "display_name": r.name,
                "root_module": abs(&r.module),
                "edition": r.edition,
                "deps": deps,
                "is_workspace_member": true,
                "source": { "include_dirs": [abs(&r.dir)], "exclude_dirs": [abs(&join(&r.dir, "target").unwrap_or_default())] },
                "cfg": [],
                "env": {},
                "is_proc_macro": false,
            })
        })
        .collect();
    Ok(json!({ "crates": crates }))
}

/// Writes the tree's `rust-project.json` and configures rust-analyzer to
/// read only it.
pub fn setup(root: &Path, _files: &[String]) -> Result<Setup, String> {
    let project = project(root, &crate::all_files(root)?)?;
    let dir = root.join(SCRATCH_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join("rust-project.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&project).unwrap()).map_err(|e| format!("{}: {e}", path.display()))?;
    let options = json!({
        "linkedProjects": [path.to_string_lossy()],
        "cargo": { "buildScripts": { "enable": false }, "sysroot": null, "autoreload": false },
        "procMacro": { "enable": false },
        "checkOnSave": false,
        "cachePriming": { "enable": false },
        "diagnostics": { "enable": false },
    });
    Ok(Setup { settings: json!({ "rust-analyzer": options.clone() }), options, settle: true, ..Setup::default() })
}

/// A top-level `DocumentSymbol` as a declaration. `impl` blocks and `mod`
/// items, which the server lists too, are not: a module is its file.
pub fn symbol(s: &Value, module: &str, lines: &[&str]) -> Option<Symbol> {
    const MODULE: u64 = 2;
    let l = listed(s)?;
    if l.kind == MODULE || l.name.starts_with("impl ") || l.name.starts_with("impl<") {
        return None;
    }
    let kind = match l.kind {
        STRUCT | ENUM => Kind::Class,
        INTERFACE => Kind::Interface,
        _ => Kind::Other,
    };
    let exported = words(&text(lines, l.start, l.at)).any(|w| w == "pub");
    let decl = Decl { module: module.to_string(), name: l.name.to_string(), kind, exported, lines: Lines::new(l.start.0 as u32, l.end.0 as u32) };
    Some(Symbol { decl, at: l.at, start: l.start })
}

/// Where the type an implementation is for is named, given where the
/// server put the implementation: at its `impl` keyword, the last segment
/// of the path after `for`; anywhere else, there already.
pub fn impl_target(lines: &[&str], at: (u64, u64)) -> Option<(u64, u64)> {
    let first: String = lines.get(at.0 as usize)?.chars().skip(at.1 as usize).collect();
    if !(first.starts_with("impl ") || first.starts_with("impl<") || first == "impl") {
        return Some(at);
    }
    for (l, line) in lines.iter().enumerate().skip(at.0 as usize).take(8) {
        let chars: Vec<char> = line.chars().collect();
        let from = if l == at.0 as usize { at.1 as usize } else { 0 };
        let mut i = from;
        while i + 3 <= chars.len() {
            let word = chars[i..i + 3] == ['f', 'o', 'r'];
            let before = i == 0 || !(chars[i - 1].is_alphanumeric() || chars[i - 1] == '_');
            let after = chars.get(i + 3).is_none_or(|c| !(c.is_alphanumeric() || *c == '_'));
            if word && before && after {
                let mut j = i + 3;
                while j < chars.len() && (chars[j].is_whitespace() || chars[j] == '&') {
                    j += 1;
                }
                if chars[j..].starts_with(&['m', 'u', 't', ' ']) {
                    j += 4;
                }
                let mut last = j;
                while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == ':') {
                    if chars[j] == ':' {
                        last = j + 1;
                    }
                    j += 1;
                }
                return (last < j).then_some((l as u64, last as u64));
            }
            i += 1;
        }
        if line.contains('{') {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::tests::listed;

    const FUNCTION: u64 = 12;
    const OBJECT: u64 = 19;

    #[test]
    fn rust_symbols_are_classified() {
        let lines = ["pub trait Ledger {", "}", "pub(crate) struct Memory;", "enum Mode { A }", "fn helper() {}", "impl Ledger for Memory {}"];
        let got = |s: Value| symbol(&s, "src/lib.rs", &lines).map(|s| (s.decl.name, s.decl.kind, s.decl.exported));
        assert_eq!(got(listed("Ledger", INTERFACE, [0, 0, 1, 1], [0, 10])), Some(("Ledger".into(), Kind::Interface, true)));
        assert_eq!(got(listed("Memory", STRUCT, [2, 0, 2, 25], [2, 18])), Some(("Memory".into(), Kind::Class, true)));
        assert_eq!(got(listed("Mode", ENUM, [3, 0, 3, 15], [3, 5])), Some(("Mode".into(), Kind::Class, false)));
        assert_eq!(got(listed("helper", FUNCTION, [4, 0, 4, 14], [4, 3])), Some(("helper".into(), Kind::Other, false)));
        assert_eq!(got(listed("impl Ledger for Memory", OBJECT, [5, 0, 5, 25], [5, 16])), None);
        assert_eq!(got(listed("memory", 2, [4, 0, 4, 14], [4, 3])), None, "a mod item");
    }

    #[test]
    fn an_impl_names_its_type() {
        let lines = ["impl<T: Clone> ledger::Ledger for crate::mem::Memory<T> {", "impl Ledger", "    for &mut Book", "{"];
        assert_eq!(impl_target(&lines, (0, 0)), Some((0, 46)));
        assert_eq!(impl_target(&lines, (1, 0)), Some((2, 13)));
        assert_eq!(impl_target(&lines, (0, 46)), Some((0, 46)), "already at the type");
    }

    #[test]
    fn a_rust_project_is_written_from_the_manifests() {
        let dir = crate::Scratch::new().unwrap();
        let root = &dir.0;
        let write = |p: &str, s: &str| {
            std::fs::create_dir_all(root.join(p).parent().unwrap()).unwrap();
            std::fs::write(root.join(p), s).unwrap();
        };
        write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
        write("crates/ledger/Cargo.toml", "[package]\nname = \"shop-ledger\"\nedition = \"2021\"\n");
        write("crates/ledger/src/lib.rs", "");
        write("crates/app/Cargo.toml", "[package]\nname = \"app\"\nedition = \"2021\"\n[dependencies]\nshop-ledger = { path = \"../ledger\" }\nserde = \"1\"\n[[bin]]\nname = \"tool\"\npath = \"src/tool.rs\"\n");
        write("crates/app/src/main.rs", "");
        write("crates/app/src/tool.rs", "");
        let p = project(root, &crate::all_files(root).unwrap()).unwrap();
        let abs = |s: &str| root.join(s).to_string_lossy().into_owned();
        let krate = |name: &str, module: &str, dir: &str, deps: Value| {
            json!({
                "display_name": name, "root_module": abs(module), "edition": "2021", "deps": deps, "is_workspace_member": true,
                "source": { "include_dirs": [abs(dir)], "exclude_dirs": [abs(&format!("{dir}/target"))] },
                "cfg": [], "env": {}, "is_proc_macro": false,
            })
        };
        assert_eq!(
            p,
            json!({ "crates": [
                krate("app", "crates/app/src/main.rs", "crates/app", json!([{ "crate": 2, "name": "shop_ledger" }])),
                krate("app", "crates/app/src/tool.rs", "crates/app", json!([{ "crate": 2, "name": "shop_ledger" }])),
                krate("shop_ledger", "crates/ledger/src/lib.rs", "crates/ledger", json!([])),
            ]})
        );
    }
}
