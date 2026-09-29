//! The resolver against each form: a directory, a git commit, and a registry
//! package served over HTTP, plus a pin that does not match.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;

use taggart_runner::manifest::Entry;
use taggart_runner::{pack, scratch, Registry, ResolveError, Resolver};

fn artifact(dir: &Path, marker: &str) {
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("bin/run.sh"), format!("#!/bin/sh\necho {marker}\n")).unwrap();
    pack::set_executable(&dir.join("bin/run.sh"), true).unwrap();
    std::fs::write(
        dir.join("taggart.json"),
        r#"{ "entries": { "default": { "kind": "process", "command": ["bin/run.sh"] } } }"#,
    )
    .unwrap();
}

fn resolver(root: &Path, registry: Registry) -> Resolver {
    Resolver::new(root.join("cache"), root, registry)
}

#[test]
fn a_directory_resolves_and_is_cached() {
    let root = scratch("resolve-file");
    artifact(&root.join("src/text"), "one");
    let fp = pack::fingerprint(&root.join("src/text")).unwrap();
    let r = resolver(&root, Registry::dir(&root.join("registry")));

    let got = r.resolve(&format!("file://src/text@sha256:{fp}")).unwrap();
    assert_eq!(got.fingerprint(), fp);
    assert_eq!(got.entry_name, "default");
    assert_eq!(got.entry, Entry::Process { command: vec!["bin/run.sh".into()] });
    assert!(got.dir.starts_with(root.join("cache/artifacts")));
    assert_eq!(pack::fingerprint(&got.dir).unwrap(), fp, "the cached copy is the pinned artifact");

    std::fs::remove_dir_all(root.join("src/text")).unwrap();
    let again = r.resolve(&format!("file://src/text@sha256:{fp}")).unwrap();
    assert_eq!(again.dir, got.dir, "a cached fingerprint is not fetched again");
}

#[test]
fn a_pin_that_does_not_match_is_refused_and_nothing_is_cached() {
    let root = scratch("resolve-mismatch");
    artifact(&root.join("src/text"), "one");
    let pinned = pack::fingerprint(&root.join("src/text")).unwrap();
    std::fs::write(root.join("src/text/bin/run.sh"), "#!/bin/sh\necho tampered\n").unwrap();
    let r = resolver(&root, Registry::dir(&root.join("registry")));

    let e = r.resolve(&format!("file://src/text@sha256:{pinned}")).unwrap_err();
    let ResolveError::Mismatch { pinned: p, got } = &e else { panic!("{e}") };
    assert_eq!(p, &pinned);
    assert_eq!(got, &pack::fingerprint(&root.join("src/text")).unwrap());
    assert!(r.cache.lookup(&pinned).is_none());
    assert!(r.cache.lookup(got).is_none());
    let staging = root.join("cache/staging");
    assert_eq!(std::fs::read_dir(&staging).map(|d| d.count()).unwrap_or(0), 0, "staging is cleaned up");
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn a_git_commit_resolves_and_later_commits_do_not_move_it() {
    let root = scratch("resolve-git");
    let repo = root.join("repo");
    artifact(&repo, "one");
    // A checkout would honor this and write CRLF; the committed bytes are LF.
    std::fs::write(repo.join(".gitattributes"), "* text eol=crlf\n").unwrap();
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);
    let first = git(&repo, &["rev-parse", "HEAD"]);
    let fp = pack::fingerprint(&{
        let copy = root.join("expected");
        pack::copy_dir(&repo, &copy).unwrap();
        copy
    })
    .unwrap();

    std::fs::write(repo.join("bin/run.sh"), "#!/bin/sh\necho two\n").unwrap();
    git(&repo, &["commit", "--quiet", "-am", "two"]);

    let r = resolver(&root, Registry::dir(&root.join("registry")));
    let url = format!("file://{}", repo.display());
    let got = r.resolve(&format!("git+{url}#{first}@sha256:{fp}")).unwrap();
    assert_eq!(std::fs::read_to_string(got.dir.join("bin/run.sh")).unwrap(), "#!/bin/sh\necho one\n");
    assert!(!got.dir.join(".git").exists());
    assert!(pack::files(&got.dir).unwrap().iter().any(|f| f.path == "bin/run.sh" && f.executable));

    let e = r.resolve(&format!("git+{url}#{}@sha256:{}", "0".repeat(40), "11".repeat(32))).unwrap_err();
    assert!(matches!(&e, ResolveError::Fetch(m) if m.contains("has no commit")), "{e}");

    let head = git(&repo, &["rev-parse", "HEAD"]);
    let cached = r.resolve(&format!("git+{url}#{head}@sha256:{fp}")).unwrap();
    assert_eq!(cached.dir, got.dir, "a cached fingerprint answers for any spelling");
    let fresh = Resolver::new(root.join("cache2"), &root, Registry::dir(&root.join("registry")));
    let e = fresh.resolve(&format!("git+{url}#{head}@sha256:{fp}")).unwrap_err();
    assert!(matches!(e, ResolveError::Mismatch { .. }), "{e}");
}

/// A registry over HTTP: each request path maps to a body.
fn serve(routes: BTreeMap<String, Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap() == 0 || h == "\r\n" {
                    break;
                }
            }
            let (status, body) = match routes.get(&path) {
                Some(b) => ("200 OK", b.clone()),
                None => ("404 Not Found", b"not found".to_vec()),
            };
            let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(&body);
        }
    });
    format!("http://{addr}")
}

#[test]
fn a_registry_package_resolves_over_http() {
    let root = scratch("resolve-registry");
    let src = root.join("pkg");
    artifact(&src, "one");
    let fp = pack::fingerprint(&src).unwrap();
    let meta = serde_json::json!({
        "name": "@test/text",
        "versions": { "1.2.0": { "dist": { "tarball": "/tarballs/text-1.2.0.tgz" } } },
    });
    let routes = BTreeMap::from([
        ("/@test%2ftext".to_string(), serde_json::to_vec(&meta).unwrap()),
        ("/tarballs/text-1.2.0.tgz".to_string(), pack::tarball(&src).unwrap()),
    ]);
    let registry = Registry::new(serve(routes));
    assert_eq!(registry.versions("@test/text").unwrap(), vec!["1.2.0".to_string()]);

    let r = resolver(&root, registry);
    let got = r.resolve(&format!("@test/text@1.2.0@sha256:{fp}")).unwrap();
    assert_eq!(pack::fingerprint(&got.dir).unwrap(), fp);
    assert!(pack::files(&got.dir).unwrap().iter().any(|f| f.executable), "the exec bit survives the tarball");

    let e = r.resolve(&format!("@test/text@9.9.9@sha256:{fp}")).unwrap();
    assert_eq!(e.dir, got.dir, "the fingerprint is what is cached, not the name");
    let e = r.resolve(&format!("@test/text@9.9.9@sha256:{}", "00".repeat(32))).unwrap_err();
    assert!(matches!(&e, ResolveError::Fetch(m) if m.contains("no @test/text@9.9.9")), "{e}");
}

#[test]
fn a_file_registry_reads_what_publish_writes() {
    let root = scratch("resolve-publish");
    let src = root.join("pkg");
    artifact(&src, "one");
    let fp = pack::fingerprint(&src).unwrap();
    let dir = root.join("registry");
    taggart_runner::registry::publish(&dir, "@test/text", "1.0.0", &src).unwrap();
    artifact(&src, "two");
    taggart_runner::registry::publish(&dir, "@test/text", "1.1.0", &src).unwrap();

    let registry = Registry::dir(&dir);
    let mut versions = registry.versions("@test/text").unwrap();
    versions.sort();
    assert_eq!(versions, ["1.0.0", "1.1.0"]);
    let got = resolver(&root, registry).resolve(&format!("@test/text@1.0.0@sha256:{fp}")).unwrap();
    assert_eq!(std::fs::read_to_string(got.dir.join("bin/run.sh")).unwrap(), "#!/bin/sh\necho one\n");
}
