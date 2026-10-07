//! taggartd's actors over a store file: reads answered by the reader pool
//! agree with the writer, each connection reads its own writes, and a read
//! does not wait for the writer.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use taggart_daemon::{reader, server, Options, Service};
use taggart_wire::{self as wire, ClaimInput, Class, Client, Hello, Page, Reply, Request, Transport, View};

fn root() -> PathBuf {
    taggart_lawbuild::workspace_root()
}

fn connect(socket: &Path, principal: &str) -> Client {
    let hello = Hello { protocol: wire::PROTOCOL.into(), client: "concurrency".into(), principal: principal.into(), tier: Class::Operator };
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match Client::connect(socket, hello.clone()) {
            Ok(c) => return c,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => panic!("connecting: {e}"),
        }
    }
}

fn ok(c: &mut Client, r: Request) -> Reply {
    let op = r.op();
    c.call(r).expect("the transport").into_result().unwrap_or_else(|e| panic!("{op}: {e}"))
}

fn find(c: &mut Client, subject: &str, relation: &str, object: &str) -> Vec<String> {
    let r = Request::Find { view: View::default(), subject: subject.into(), relation: relation.into(), object: object.into(), page: Page::default() };
    match ok(c, r) {
        Reply::Claims(p) => p.items.into_iter().map(|r| r.id.0).collect(),
        r => panic!("find: {r:?}"),
    }
}

fn about(c: &mut Client, node: &str) -> Vec<(String, String)> {
    match ok(c, Request::About { view: View::default(), node: node.into(), page: Page::default() }) {
        Reply::Claims(p) => p.items.into_iter().map(|r| (r.id.0, format!("{:?}", r.belief))).collect(),
        r => panic!("about: {r:?}"),
    }
}

fn write(c: &mut Client, text: &str) {
    match ok(c, Request::Write { claims: vec![ClaimInput::Text(text.into())], stamp: false, request_key: None }) {
        Reply::Outcomes(os) => assert!(os.iter().all(|o| o.is_committed()), "{os:?}"),
        r => panic!("write: {r:?}"),
    }
}

#[test]
fn readers_answer_reads_beside_the_writer() {
    taggart_lawbuild::built_for_tests().expect("building the laws and sources");
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("TAGGART_RUNTIME_DIR", dir.path().join("run"));
    std::env::set_var("TAGGARTD_READERS", "2");
    let store = dir.path().join("store.db");
    let socket = server::socket(&store).unwrap();
    let daemon = {
        let (store, socket) = (store.clone(), socket.clone());
        std::thread::spawn(move || {
            let mut options = Options::new(root());
            options.prebuilt = true;
            options.store = Some(store);
            let mut service = Service::boot(options).expect("booting");
            server::serve(&mut service, &socket, None).unwrap();
        })
    };
    let mut a = connect(&socket, "user:owner");
    let mut b = connect(&socket, "user:owner");
    let dialect = std::fs::read_to_string(root().join("crates/taggart-testkit/fixtures/dialect-code.tg")).unwrap();
    ok(&mut a, Request::Install { label: "dialect/code".into(), text: dialect, stamp: true });

    let deadline = Instant::now() + Duration::from_secs(120);
    while reader::up() < 2 {
        assert!(Instant::now() < deadline, "the readers did not come up");
        std::thread::sleep(Duration::from_millis(50));
    }

    for i in 0..40 {
        write(&mut a, &format!("mod:m{i} MUST IS Module\ncap:c{i} MUST IS Capability\nmod:m{i} MUST PROVIDES cap:c{i}"));
        assert_eq!(find(&mut a, &format!("mod:m{i}"), "PROVIDES", &format!("cap:c{i}")).len(), 1, "a connection reads its own write {i}");
        assert_eq!(find(&mut b, &format!("mod:m{i}"), "IS", "Module").len(), 1, "a write answered before the read is in the read's snapshot");
    }
    let before = about(&mut a, "mod:m3");
    write(&mut a, "mod:m3 LIKELY REQUIRES cap:c4");
    let after = about(&mut b, "mod:m3");
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
    for (id, belief) in &before {
        assert!(after.iter().any(|(i, b)| i == id && b == belief), "an untouched claim resolves as before: {id}");
    }

    ok(&mut a, Request::Shutdown);
    daemon.join().unwrap();
}
