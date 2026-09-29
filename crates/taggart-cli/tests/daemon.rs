//! `taggartd` itself: one daemon per store, started by whichever client
//! comes first, shared by the rest, and gone when it is stopped or idle.

mod common;

use std::ffi::OsString;
use std::process::Command;
use std::time::Duration;

use common::{fingerprints, gone, hello, Scratch};
use taggart_wire::{
    self as wire, ClaimInput, Class, Client, ErrorCode, Page, Reply, Request, Spawn, Transport, View, LOCKED_EXIT,
};

fn taggartd() -> &'static str {
    env!("CARGO_BIN_EXE_taggartd")
}

fn flags(scratch: &Scratch, extra: &[&str]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["--prebuilt".into(), "--root".into(), taggart_lawbuild::workspace_root().into()];
    args.extend(["--store".into(), scratch.store().into()]);
    args.extend(extra.iter().map(OsString::from));
    args
}

fn spawn(scratch: &Scratch, extra: &[&str]) -> Spawn {
    fingerprints();
    Spawn {
        program: taggartd().into(),
        args: flags(scratch, extra),
        log: wire::paths::log(&scratch.store()),
        dir: taggart_lawbuild::workspace_root(),
        timeout: Duration::from_secs(180),
    }
}

/// Connects as the owner at the operator tier, starting the daemon if need be.
fn connect(scratch: &Scratch, extra: &[&str]) -> (Client, bool) {
    wire::connect_or_spawn(&scratch.store(), hello("user:owner", Class::Operator), &spawn(scratch, extra))
        .unwrap_or_else(|e| panic!("{e}\n--- daemon log\n{}", scratch.log()))
}

fn ok(c: &mut Client, r: Request) -> Reply {
    let op = r.op();
    c.call(r).expect("the daemon").into_result().unwrap_or_else(|e| panic!("{op}: {e}"))
}

fn write(c: &mut Client, text: &str) {
    match ok(c, Request::Write { claims: vec![ClaimInput::Text(text.into())], stamp: false, request_key: None }) {
        Reply::Outcomes(os) => assert!(os.iter().all(|o| o.is_committed()), "{os:?}"),
        r => panic!("{r:?}"),
    }
}

fn about(c: &mut Client, node: &str) -> usize {
    match ok(c, Request::About { view: View::default(), node: node.into(), page: Page::default() }) {
        Reply::Claims(page) => page.total,
        r => panic!("{r:?}"),
    }
}

#[test]
fn clients_share_one_daemon() {
    let scratch = Scratch::new("daemon-shared");
    let (mut first, spawned) = connect(&scratch, &[]);
    assert!(spawned);
    let (mut second, spawned) = connect(&scratch, &[]);
    assert!(!spawned);
    assert_eq!(first.welcome.pid, second.welcome.pid);
    assert!(first.welcome.store.as_deref().is_some_and(|s| s.ends_with("store.db")), "{:?}", first.welcome.store);

    write(&mut first, "x:a MUST IS Thing");
    assert_eq!(about(&mut second, "x:a"), 1, "one client reads what another wrote");

    // Clients writing at once are served one request at a time.
    let types: Vec<String> = (0..4).flat_map(|w| (0..10).map(move |i| format!("T{w}x{i} MUST IS Type"))).collect();
    write(&mut first, &types.join("\n"));
    let store = scratch.store();
    let spawn = spawn(&scratch, &[]);
    let writers: Vec<_> = (0..4)
        .map(|w| {
            let (store, spawn) = (store.clone(), spawn.clone());
            std::thread::spawn(move || {
                let (mut c, _) = wire::connect_or_spawn(&store, hello("user:owner", Class::Write), &spawn).unwrap();
                for i in 0..10 {
                    write(&mut c, &format!("x:b MUST IS T{w}x{i}"));
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    assert_eq!(about(&mut first, "x:b"), 40);
}

#[test]
fn a_second_daemon_for_a_store_is_refused() {
    let scratch = Scratch::new("daemon-locked");
    let (_client, _) = connect(&scratch, &[]);
    let out = Command::new(taggartd()).args(flags(&scratch, &[])).output().unwrap();
    assert_eq!(out.status.code(), Some(LOCKED_EXIT), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("lock"), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(scratch.socket().exists(), "the refused daemon left the socket alone");
}

#[test]
fn clients_racing_to_start_a_store_start_one_daemon() {
    let scratch = Scratch::new("daemon-race");
    let store = scratch.store();
    let spawn = spawn(&scratch, &[]);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let racers: Vec<_> = (0..4)
        .map(|_| {
            let (store, spawn, barrier) = (store.clone(), spawn.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                let (c, spawned) = wire::connect_or_spawn(&store, hello("user:owner", Class::Read), &spawn)?;
                Ok::<_, String>((c.welcome.pid, spawned))
            })
        })
        .collect();
    let results: Vec<(u32, bool)> =
        racers.into_iter().map(|r| r.join().unwrap().unwrap_or_else(|e| panic!("{e}\n--- log\n{}", scratch.log()))).collect();
    let pids: std::collections::BTreeSet<u32> = results.iter().map(|r| r.0).collect();
    assert_eq!(pids.len(), 1, "{results:?}");
    assert_eq!(results.iter().filter(|r| r.1).count(), 1, "one racer's daemon won: {results:?}");
}

#[test]
fn a_killed_daemons_socket_is_replaced() {
    let scratch = Scratch::new("daemon-killed");
    let (mut c, _) = connect(&scratch, &[]);
    write(&mut c, "x:a MUST IS Thing");
    let pid = c.welcome.pid;
    drop(c);
    let killed = Command::new("kill").args(["-9", &pid.to_string()]).status().unwrap();
    assert!(killed.success());
    // Its socket is left behind, and no one listens on it.
    std::thread::sleep(Duration::from_millis(300));
    assert!(scratch.socket().exists());
    assert!(std::os::unix::net::UnixStream::connect(scratch.socket()).is_err());

    let (mut c, spawned) = connect(&scratch, &[]);
    assert!(spawned);
    assert_ne!(c.welcome.pid, pid);
    write(&mut c, "x:b MUST IS Thing");
    assert_eq!(about(&mut c, "x:b"), 1);
}

#[test]
fn reset_waits_for_the_other_clients() {
    let scratch = Scratch::new("daemon-reset");
    let (mut first, _) = connect(&scratch, &[]);
    let (second, _) = connect(&scratch, &[]);
    write(&mut first, "x:a MUST IS Thing");
    let e = first.call(Request::Reset).unwrap().into_result().expect_err("another client is connected");
    assert_eq!(e.code, ErrorCode::Busy);
    assert!(e.retryable);
    assert_eq!(about(&mut first, "x:a"), 1, "nothing was reset");
    drop(second);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match first.call(Request::Reset).unwrap().into_result() {
            Ok(_) => break,
            Err(e) if e.code == ErrorCode::Busy && std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(about(&mut first, "x:a"), 0, "a fresh store");
}

#[test]
fn an_idle_daemon_stops_and_removes_its_socket() {
    let scratch = Scratch::new("daemon-idle");
    let (c, _) = connect(&scratch, &["--idle-timeout", "1"]);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(scratch.socket().exists(), "a connected client keeps it");
    drop(c);
    assert!(gone(&scratch.socket(), Duration::from_secs(20)), "{}", scratch.log());
    assert!(scratch.log().contains("no clients for 1s"), "{}", scratch.log());
}

#[test]
fn shutdown_stops_the_daemon() {
    let scratch = Scratch::new("daemon-shutdown");
    let (mut c, _) = connect(&scratch, &[]);
    let (mut other, _) = connect(&scratch, &[]);
    write(&mut c, "x:a MUST IS Thing");
    ok(&mut c, Request::Shutdown);
    assert!(gone(&scratch.socket(), Duration::from_secs(20)), "{}", scratch.log());
    assert!(other.call(Request::Head).is_err(), "the other client's connection closed");

    // What it wrote was kept.
    let (mut c, spawned) = connect(&scratch, &[]);
    assert!(spawned);
    assert_eq!(about(&mut c, "x:a"), 1);
}

#[test]
fn sigterm_stops_the_daemon_like_shutdown() {
    let scratch = Scratch::new("daemon-sigterm");
    let (mut c, _) = connect(&scratch, &[]);
    write(&mut c, "x:a MUST IS Thing");
    let pid = c.welcome.pid;
    let killed = Command::new("kill").args(["-TERM", &pid.to_string()]).status().unwrap();
    assert!(killed.success());
    assert!(gone(&scratch.socket(), Duration::from_secs(20)), "{}", scratch.log());
    assert!(scratch.log().contains("stopping on SIGTERM"), "{}", scratch.log());
    drop(c);

    let (mut c, spawned) = connect(&scratch, &[]);
    assert!(spawned);
    assert_eq!(about(&mut c, "x:a"), 1, "what it wrote was kept");
}

#[test]
fn a_write_resent_after_reconnecting_is_answered_once() {
    let scratch = Scratch::new("daemon-resend");
    let request = || Request::Write {
        claims: vec![ClaimInput::Text("x:a MUST IS Thing".into())],
        stamp: false,
        request_key: Some("write-x-a".into()),
    };
    let (mut c, _) = connect(&scratch, &[]);
    let first = c.call(request()).unwrap();
    assert!(!first.replayed && first.error.is_none(), "{first:?}");
    let head = match ok(&mut c, Request::Head) {
        Reply::Head { seq } => seq,
        r => panic!("{r:?}"),
    };
    drop(c);

    let (mut c, spawned) = connect(&scratch, &[]);
    assert!(!spawned);
    let again = c.call(request()).unwrap();
    assert!(again.replayed, "{again:?}");
    assert_eq!(again.result, first.result);
    assert_eq!(ok(&mut c, Request::Head), Reply::Head { seq: head }, "the resend wrote nothing");
}

#[test]
fn the_daemon_holds_a_connection_to_its_tier() {
    let scratch = Scratch::new("daemon-tier");
    let _ = connect(&scratch, &[]);
    let mut reader = Client::connect(&scratch.socket(), hello("agent:r", Class::Read)).unwrap();
    assert_eq!(reader.welcome.tier, Class::Read);
    let e = reader
        .call(Request::Write { claims: vec![ClaimInput::Text("x:a MUST IS Thing".into())], stamp: false, request_key: None })
        .unwrap()
        .into_result()
        .expect_err("a reader cannot write");
    assert_eq!(e.code, ErrorCode::Forbidden);

    let mut old = hello("agent:r", Class::Read);
    old.protocol = "taggart/0".into();
    let e = Client::connect(&scratch.socket(), old).err().expect("another protocol is refused");
    assert!(e.contains("taggart/1"), "{e}");
}
