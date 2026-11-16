//! Calls through a dispatching RESTlet: a browser page or a script posts
//! `{ module: '../Functions/pick', command: 'collect', data }`, and one
//! RESTlet loads the module the path names, relative to its own folder,
//! and calls the method the command names on it (on an instance, when the
//! module's value is a constructor).
//!
//! A RESTlet is a dispatcher when an SDF record deploys it ([`crate::sdf`])
//! and it reads both `.module` and `.command` off what it is sent. A call is
//! an object literal with a `module` key and a `command` key whose value is
//! a string literal; its module is a string literal, or a name the file
//! binds to one (`var appServiceLocation = '../Functions/pick'`). Other
//! modules and commands are computed, and are not guessed at.
//!
//! The caller `REQUIRES` the method, `cap:<module>#<Class>.<command>`, when
//! a class of the module declares it, and else the module's factory value,
//! `cap:<module>#default`: the method may be inherited, or added at run
//! time.

use std::collections::{BTreeMap, BTreeSet};

use crate::amd::{tokens, Resolver, Target, Tok, Token};
use crate::code::{Decl, Findings};
use crate::sdf::Project;
use crate::{Lines, Span};

/// One call in a file: the module path as written, the command, and the
/// line of the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub module: String,
    pub command: String,
    pub line: u32,
}

/// Whether a RESTlet's tokens read `.module` and `.command`.
pub(crate) fn dispatches(toks: &[Token]) -> bool {
    let reads = |key: &str| toks.windows(2).any(|w| matches!((&w[0].tok, &w[1].tok), (Tok::Punct('.'), Tok::Ident(k)) if k == key));
    reads("module") && reads("command")
}

/// The calls in a file's tokens.
pub(crate) fn calls(toks: &[Token]) -> Vec<Call> {
    let mut bound: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    for w in toks.windows(5) {
        if let [Tok::Ident(decl), Tok::Ident(name), Tok::Punct('='), Tok::Str(s), next] = [&w[0].tok, &w[1].tok, &w[2].tok, &w[3].tok, &w[4].tok] {
            if matches!(decl.as_str(), "var" | "let" | "const") && !matches!(next, Tok::Punct('+' | '.' | '[' | '?')) {
                let e = bound.entry(name.as_str()).or_insert(Some(s.as_str()));
                if *e != Some(s.as_str()) {
                    *e = None;
                }
            }
        }
    }
    // The value of the key at `i`: the one token up to the `,` or `}` that
    // ends it.
    let value = |i: usize| -> Option<&Tok> {
        let v = toks.get(i + 2)?;
        matches!(toks.get(i + 3).map(|t| &t.tok), Some(Tok::Punct(',' | '}'))).then_some(&v.tok)
    };
    struct Object<'a> {
        module: Option<&'a str>,
        command: Option<(&'a str, u32)>,
    }
    let mut open: Vec<Option<Object>> = Vec::new();
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        match &t.tok {
            Tok::Punct('{') => open.push(Some(Object { module: None, command: None })),
            Tok::Punct('(' | '[') => open.push(None),
            Tok::Punct('}' | ')' | ']') => {
                if let Some(Some(Object { module: Some(m), command: Some((c, line)) })) = open.pop() {
                    out.push(Call { module: m.to_string(), command: c.to_string(), line });
                }
            }
            Tok::Ident(key) | Tok::Str(key) if matches!(key.as_str(), "module" | "command") => {
                let keyed = matches!(toks.get(i + 1).map(|t| &t.tok), Some(Tok::Punct(':')));
                let first = matches!(i.checked_sub(1).map(|p| &toks[p].tok), Some(Tok::Punct('{' | ',')));
                let Some(Some(object)) = open.last_mut().filter(|_| keyed && first) else { continue };
                match (key.as_str(), value(i)) {
                    ("module", Some(Tok::Str(s))) => object.module = Some(s),
                    ("module", Some(Tok::Ident(n))) => object.module = bound.get(n.as_str()).copied().flatten(),
                    ("command", Some(Tok::Str(s))) => object.command = Some((s, toks[i + 2].line)),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

/// The project's dispatching RESTlets among `files`.
pub(crate) fn dispatchers<'a>(project: &'a Project, texts: &BTreeMap<String, String>) -> Vec<&'a String> {
    project.restlets.iter().filter(|r| texts.get(*r).is_some_and(|t| dispatches(&tokens(t)))).collect()
}

/// Each call in the `.js` files among `files` (whose texts are `texts`),
/// with the modules it may call through the project's dispatching
/// RESTlets, by file.
pub(crate) fn targets(project: &Project, files: &[String], texts: &BTreeMap<String, String>) -> Vec<(String, Call, BTreeSet<String>)> {
    let dispatchers = dispatchers(project, texts);
    if dispatchers.is_empty() {
        return Vec::new();
    }
    let resolver = Resolver::new(&project.cabinet, files);
    let mut out = Vec::new();
    for file in files.iter().filter(|f| f.ends_with(".js")) {
        for call in calls(&tokens(&texts[file])) {
            let targets: BTreeSet<String> = dispatchers
                .iter()
                .filter_map(|r| match resolver.resolve(r, &call.module, None) {
                    Target::Module(p) if p != *file => Some(p),
                    _ => None,
                })
                .collect();
            out.push((file.clone(), call, targets));
        }
    }
    out
}

/// Links each call in the `.js` files among `files` (whose texts are
/// `texts`) to what it calls, through the project's dispatching RESTlets:
/// as a use of a method a class of the module declares, which the call
/// exports, or a dependency on the module's factory value.
pub fn link(findings: &mut Findings, project: &Project, files: &[String], texts: &BTreeMap<String, String>) {
    let mut methods: BTreeMap<(String, String), Vec<Decl>> = BTreeMap::new();
    for d in &findings.decls {
        if let Some((_, method)) = d.name.split_once('.') {
            methods.entry((d.module.clone(), method.to_string())).or_default().push(d.clone());
        }
    }
    let mut called: BTreeMap<(String, Decl), Span> = BTreeMap::new();
    for (file, call, targets) in targets(project, files, texts) {
        let span = Span::new(&file, Lines::one(call.line));
        for target in targets {
            match methods.get(&(target.clone(), call.command.clone())) {
                Some(ds) => {
                    for d in ds {
                        let e = called.entry((file.clone(), d.clone())).or_insert_with(|| span.clone());
                        if span < *e {
                            *e = span.clone();
                        }
                    }
                }
                None if findings.amd.defines.contains_key(&target) => {
                    let e = findings.amd.deps.entry((file.clone(), Target::Module(target))).or_insert_with(|| span.clone());
                    if span < *e {
                        *e = span.clone();
                    }
                }
                None => {}
            }
        }
    }
    findings.export(&called.keys().map(|(_, d)| (d.module.clone(), d.name.clone())).collect());
    for ((file, d), span) in called {
        let d = findings.decls.iter().find(|e| e.module == d.module && e.name == d.name && e.lines == d.lines).cloned().unwrap_or(d);
        let e = findings.uses.entry((file, d)).or_insert_with(|| span.clone());
        if span < *e {
            *e = span;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_is_an_object_with_a_module_and_a_literal_command() {
        let src = r#"
var appServiceLocation = '../Functions/pick';
post({ module: appServiceLocation, command: 'collect', data: { module: 'x' } });
send({
  "command": "release",
  module: '../Functions/mobile',
});
post({ module: appServiceLocation, command: name });
post({ module: base + '/x', command: 'computed' });
post({ data: { command: 'inner' }, module: '../Functions/outer' });
"#;
        let got: Vec<(String, String, u32)> = calls(&tokens(src)).into_iter().map(|c| (c.module, c.command, c.line)).collect();
        let want = |m: &str, c: &str, l| (m.to_string(), c.to_string(), l);
        assert_eq!(got, [want("../Functions/pick", "collect", 2), want("../Functions/mobile", "release", 4)], "a computed command or module is no call, nor keys of two objects");
    }

    #[test]
    fn a_name_bound_to_two_paths_names_neither() {
        let src = "var m = './a';\nif (x) { var m = './b'; }\npost({ module: m, command: 'c' });\n";
        assert!(calls(&tokens(src)).is_empty());
    }

    #[test]
    fn a_dispatcher_reads_the_module_and_the_command() {
        assert!(dispatches(&tokens("function post(data) { return load(data.module)[data.command](data.data); }")));
        assert!(!dispatches(&tokens("function post(dataIn) { return run(dataIn.command); }")), "a command alone is not a module's");
    }
}
