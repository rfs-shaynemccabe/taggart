//! The example scripts, run in batch mode against their golden output, in
//! process and through a daemon. `TAGGART_BLESS=1` rewrites the `.out`
//! files.
//!
//! Law and source fingerprints change with every build, so they are
//! compared as the `{{package}}` placeholder they were stamped from. Other
//! digests that follow from them (the law root, suites) are `{{hash}}`, and
//! the workspace path is `<root>`.

mod common;

use std::process::Command;

use common::{examples, fingerprints, Scratch};

fn mask(text: &str) -> String {
    let mut text = text.replace(&taggart_lawbuild::workspace_root().display().to_string(), "<root>");
    for (fp, placeholder) in fingerprints() {
        text = text.replace(fp.as_str(), placeholder).replace(&fp[..12], placeholder);
    }
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for ch in text.chars().chain(std::iter::once('\0')) {
        if ch.is_ascii_digit() || ('a'..='f').contains(&ch) {
            run.push(ch);
            continue;
        }
        out.push_str(if run.len() >= 12 { "{{hash}}" } else { &run });
        run.clear();
        if ch != '\0' {
            out.push(ch);
        }
    }
    out
}

fn taggart(args: &[&str]) -> std::process::Output {
    taggart_with(args, &[])
}

/// With `vars` set, and no Inference-Server or Confluence relay of the
/// caller's. A daemon a
/// run starts stops by itself a minute after its last client, should a
/// test fail before stopping it.
fn taggart_with(args: &[&str], vars: &[(&str, &str)]) -> std::process::Output {
    fingerprints();
    Command::new(env!("CARGO_BIN_EXE_taggart"))
        .env_remove("TAGGART_INFERENCE_URL")
        .env_remove("TAGGART_INFERENCE_TOKEN")
        .env_remove("TAGGART_CONFLUENCE_RELAY")
        .env_remove("TAGGART_CONFLUENCE_CLOUD_ID")
        .env_remove("TAGGART_CONFLUENCE_TOKEN")
        .env_remove("TAGGART_CONFLUENCE_TOKEN_FILE")
        .env_remove("TAGGARTD_EMBEDDER")
        .env("TAGGARTD_IDLE_TIMEOUT", "60")
        .envs(vars.iter().copied())
        .arg("--batch")
        .arg("--prebuilt")
        .arg("--root")
        .arg(taggart_lawbuild::workspace_root())
        .args(args)
        .current_dir(examples())
        .output()
        .expect("running taggart")
}

/// Output without the echoed input lines.
fn results(out: &std::process::Output) -> Vec<String> {
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.starts_with("> ")).map(String::from).collect()
}

fn run(name: &str) {
    run_with(name, &[]);
}

fn run_with(name: &str, vars: &[(&str, &str)]) {
    run_flagged(name, &[], vars);
}

/// With boot flags before the script.
fn run_flagged(name: &str, flags: &[&str], vars: &[(&str, &str)]) {
    let script = format!("{name}.tgr");
    let mut args = flags.to_vec();
    args.push(&script);
    let out = taggart_with(&args, vars);
    let golden = examples().join(format!("{name}.out"));
    if std::env::var_os("TAGGART_BLESS").is_some() {
        std::fs::write(&golden, mask(&String::from_utf8(out.stdout).expect("utf-8 output"))).unwrap();
        return;
    }
    check(name, &out, "");
}

/// Runs the script through a daemon of its own, on a store in a file:
/// the output is the same `.out`.
fn through_the_daemon(name: &str) {
    through_the_daemon_with(name, &[]);
}

fn through_the_daemon_with(name: &str, vars: &[(&str, &str)]) {
    through_the_daemon_flagged(name, &[], vars);
}

fn through_the_daemon_flagged(name: &str, flags: &[&str], vars: &[(&str, &str)]) {
    if std::env::var_os("TAGGART_BLESS").is_some() {
        return;
    }
    let scratch = Scratch::new(&format!("golden-{name}"));
    let (store, script) = (scratch.store_arg(), format!("{name}.tgr"));
    let mut args = flags.to_vec();
    args.extend(["--store", store.as_str(), script.as_str()]);
    let out = taggart_with(&args, vars);
    check(name, &out, &scratch.log());
}

fn check(name: &str, out: &std::process::Output, log: &str) {
    let text = mask(&String::from_utf8_lossy(&out.stdout));
    let golden = examples().join(format!("{name}.out"));
    let want = std::fs::read_to_string(&golden)
        .unwrap_or_else(|_| panic!("{} is missing; run with TAGGART_BLESS=1", golden.display()));
    if text != want {
        let stderr = String::from_utf8_lossy(&out.stderr);
        panic!("{name}.tgr differs from {name}.out (TAGGART_BLESS=1 to accept)\n--- got\n{text}\n--- stderr\n{stderr}\n--- daemon log\n{log}");
    }
}

macro_rules! golden {
    ($($name:ident / $daemon:ident),* $(,)?) => {$(
        #[test]
        fn $name() {
            run(stringify!($name));
        }

        #[test]
        fn $daemon() {
            through_the_daemon(stringify!($name));
        }
    )*};
}

golden! {
    basics / basics_through_the_daemon,
    patterns / patterns_through_the_daemon,
    retention / retention_through_the_daemon,
    producer / producer_through_the_daemon,
    views / views_through_the_daemon,
    sources / sources_through_the_daemon,
    laws / laws_through_the_daemon,
    lsp / lsp_through_the_daemon,
    cluster / cluster_through_the_daemon,
    generative / generative_through_the_daemon,
}

const INFERENCE_REQUESTS: usize = 14;

#[test]
fn summaries() {
    let mock = taggart_testkit::inference::MockInference::start();
    run_with("summaries", &[("TAGGART_INFERENCE_URL", &mock.url), ("TAGGART_INFERENCE_TOKEN", "test-jwt")]);
    assert_eq!(mock.requests().len(), INFERENCE_REQUESTS, "a summary and findings per module, and a domain per cluster");
}

#[test]
fn summaries_through_the_daemon() {
    let mock = taggart_testkit::inference::MockInference::start();
    through_the_daemon_with("summaries", &[("TAGGART_INFERENCE_URL", &mock.url), ("TAGGART_INFERENCE_TOKEN", "test-jwt")]);
    if std::env::var_os("TAGGART_BLESS").is_none() {
        assert_eq!(mock.requests().len(), INFERENCE_REQUESTS);
    }
}

/// Two pages tracked, then a sync that fetches both again: a fetch per
/// page, and a search for the ancestors of each delivery's pages.
const CONFLUENCE_REQUESTS: usize = 7;

/// The pages are indexed for search with the word-hashing embedder.
const CONFLUENCE_FLAGS: &[&str] = &["--embed"];

fn confluence_vars(relay: &taggart_testkit::confluence::MockConfluence) -> [(&'static str, String); 4] {
    [
        ("TAGGART_CONFLUENCE_RELAY", relay.url.clone()),
        ("TAGGART_CONFLUENCE_CLOUD_ID", taggart_testkit::confluence::CLOUD_ID.into()),
        ("TAGGART_CONFLUENCE_TOKEN", "test-jwt".into()),
        ("TAGGARTD_EMBEDDER", "hash".into()),
    ]
}

#[test]
fn confluence() {
    let relay = taggart_testkit::confluence::MockConfluence::start();
    let vars = confluence_vars(&relay);
    let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    run_flagged("confluence", CONFLUENCE_FLAGS, &vars);
    assert_eq!(relay.requests().len(), CONFLUENCE_REQUESTS);
}

#[test]
fn confluence_through_the_daemon() {
    let relay = taggart_testkit::confluence::MockConfluence::start();
    let vars = confluence_vars(&relay);
    let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    through_the_daemon_flagged("confluence", CONFLUENCE_FLAGS, &vars);
    if std::env::var_os("TAGGART_BLESS").is_none() {
        assert_eq!(relay.requests().len(), CONFLUENCE_REQUESTS);
    }
}

/// Runs store-1.tgr and then store-2.tgr on one store file, with `between`
/// run between them; together they print what one run of both scripts does.
fn store_in_two_runs(tag: &str, extra: &[&str], between: impl FnOnce(&Scratch)) {
    let scratch = Scratch::new(tag);
    let store = scratch.store_arg();
    let args = |script| {
        let mut a = vec!["--store", store.as_str()];
        a.extend_from_slice(extra);
        a.push(script);
        a
    };
    let first = taggart(&args("store-1.tgr"));
    between(&scratch);
    let second = taggart(&args("store-2.tgr"));
    let together = taggart(&["store-1.tgr", "store-2.tgr"]);
    for out in [&first, &second, &together] {
        assert!(
            out.status.success(),
            "{}\n{}\n--- daemon log\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
            scratch.log()
        );
    }
    let mut split = results(&first);
    split.extend(results(&second));
    assert_eq!(split, results(&together));
    let text = results(&second).join("\n");
    assert!(text.contains("mod:a DEPENDS-ON mod:b"), "{text}");
}

/// Two clients of one daemon, one after the other.
#[test]
fn a_store_file_is_reopened_where_it_was_left() {
    store_in_two_runs("store-clients", &[], |_| {});
}

/// The second run starts a new daemon, which reopens the file.
#[test]
fn a_store_file_outlives_its_daemon() {
    store_in_two_runs("store-restart", &[], |scratch| {
        assert!(scratch.socket().exists(), "the first run's daemon is still serving");
        common::stop(&scratch.store());
        assert!(!scratch.socket().exists());
    });
}

#[test]
fn a_store_file_opens_in_process_without_a_daemon() {
    store_in_two_runs("store-in-process", &["--no-daemon"], |scratch| {
        assert!(!scratch.socket().exists(), "no daemon was started");
    });
}

#[test]
fn a_transcript_rebuilds_the_session() {
    let dir = std::env::temp_dir().join(format!("taggart-transcript-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let save = dir.join("save.tgr");
    std::fs::write(&save, ":transcript session.tgr\n").unwrap();
    let original = taggart(&["basics.tgr", save.to_str().unwrap()]);
    let transcript = dir.join("session.tgr");
    let replayed = taggart(&[transcript.to_str().unwrap()]);
    let mut want = results(&original);
    let saved = want.pop().expect("the transcript was saved");
    assert!(saved.starts_with("saved "), "{saved}");
    assert_eq!(results(&replayed), want, "{}", std::fs::read_to_string(&transcript).unwrap());
    std::fs::remove_dir_all(&dir).unwrap();
}
