use taggart_model::io::RevPoint;
use taggart_model::{Claim, ClaimId, ClaimKey, KeyObject, Modality, Term, Write};
use taggart_ports::{
    conformance, Assertion, Backend, BlobPort, FactPort, IndexPort, LogPort, LogRecord, PortError, ProjectionPort, ProposalId,
    QueuePort, Revision, StatePort, Stores, SupportKind,
};
use taggart_sqlite::{Sqlite, SqliteOptions};

#[test]
fn sqlite_passes_the_port_conformance_suite() {
    conformance::run::<Sqlite>();
}

fn id(s: &str) -> ClaimId {
    ClaimId(s.to_string())
}

fn sample(subject: &str, object: &str) -> (ClaimKey, Claim) {
    let claim = Claim::new(Term::node(subject), Modality::Observed, "REQUIRES", Term::node(object));
    let key = ClaimKey {
        subject: subject.into(),
        relation: "REQUIRES".into(),
        modality: Modality::Observed,
        object: KeyObject::Node(object.into()),
        contexts: Vec::new(),
    };
    (key, claim)
}

fn assertion(claim: &Claim, seq: u64) -> Assertion {
    Assertion {
        source: "lsp".into(),
        seq,
        claim: claim.clone(),
        confidence: 1000,
        negated: false,
        tags: vec!["t".into()],
        lineage: true,
        anchor: Some("h".into()),
        valid_at: None,
        retracted: false,
        context: None,
    }
}

fn open(path: &std::path::Path) -> Stores<Sqlite> {
    Sqlite::open_path(path, SqliteOptions::default()).unwrap()
}

/// Writes one of everything.
fn fill(s: &mut Stores<Sqlite>) {
    let (k, c) = sample("mod:a", "cap:x");
    s.log.append(LogRecord::Proposal { id: ProposalId(1), write: Write::new(c.clone(), "tester") }).unwrap();
    s.log
        .append(LogRecord::Revision(Revision {
            node: "mod:a".into(),
            rev: "r1".into(),
            parents: vec![],
            content_hash: "h".into(),
            author: None,
            fingerprint: None,
            inputs: Some(vec![]),
        }))
        .unwrap();
    s.log.set_ref("main", vec![RevPoint { node: "mod:a".into(), rev: "r1".into() }]).unwrap();
    s.facts.upsert_claim(&id("1"), &k, &c, 1);
    s.facts.assert(&id("1"), assertion(&c, 1)).unwrap();
    s.facts.add_support(&id("1"), SupportKind::Derivation, "rule/r", &[id("p")]);
    s.projection.open(&id("1"), 1).unwrap();
    s.projection.set_continuity(&id("0"), &id("1"));
    s.queue.enqueue("extract", b"job".to_vec(), 0);
    s.queue.set_cursor("run/x", 3);
    let h = s.blobs.put(b"bytes".to_vec());
    s.blobs.pin(&h, "commit:1").unwrap();
    s.index.upsert("m", "a", vec![1.0, 0.0]);
    s.state.put("held", "1", Some(b"write".to_vec()));
}

fn same(a: &Stores<Sqlite>, b: &Stores<Sqlite>) {
    assert_eq!(a.log.since(0), b.log.since(0), "the log");
    assert_eq!(a.log.revision("mod:a", "r1"), b.log.revision("mod:a", "r1"));
    assert_eq!(a.log.ref_heads("main", None), b.log.ref_heads("main", None));
    assert_eq!(a.facts.claims(), b.facts.claims());
    assert_eq!(a.facts.claim(&id("1")), b.facts.claim(&id("1")));
    assert_eq!(a.facts.series(&id("1")), b.facts.series(&id("1")));
    assert_eq!(a.facts.supports(&id("1")), b.facts.supports(&id("1")));
    assert_eq!(a.projection.intervals(&id("1")), b.projection.intervals(&id("1")));
    assert_eq!(a.projection.current_id(&id("0")), b.projection.current_id(&id("0")));
    assert_eq!(a.queue.pending(), b.queue.pending());
    assert_eq!(a.queue.cursor("run/x"), b.queue.cursor("run/x"));
    assert_eq!(a.blobs.get(&taggart_model::sha256_hex(b"bytes")), b.blobs.get(&taggart_model::sha256_hex(b"bytes")));
    assert_eq!(a.index.nearest("m", &[1.0, 0.0], 1), b.index.nearest("m", &[1.0, 0.0], 1));
    assert_eq!(a.state.load("held"), b.state.load("held"));
}

#[test]
fn a_reopened_store_holds_what_every_port_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let mut s = open(&path);
    fill(&mut s);
    let mut reference = Sqlite::open();
    fill(&mut reference);
    Sqlite::sync(&mut s).unwrap();
    drop(s);
    let mut s = open(&path);
    same(&s, &reference);
    let (k, c) = sample("mod:b", "cap:x");
    assert!(s.facts.upsert_claim(&id("2"), &k, &c, 9), "new claims keep going after a reopen");
    assert_eq!(s.facts.claims(), vec![id("1"), id("2")], "in first-seen order");
    assert_eq!(s.log.append(LogRecord::Release { law: "l".into(), fingerprint: "f".into() }).unwrap(), 4);
    assert!(s.log.append(LogRecord::Genesis { claim: id("g"), writer: "w".into() }).is_ok());
    drop(s);
    let s = open(&path);
    assert_eq!(s.log.head(), 5, "a store closed without a sync keeps what it wrote");
    assert!(s.log.genesis().is_some());
}

#[test]
fn an_abandoned_store_is_as_it_was_at_the_last_sync() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let mut s = open(&path);
    let (k, c) = sample("mod:a", "cap:x");
    s.facts.upsert_claim(&id("1"), &k, &c, 1);
    Sqlite::sync(&mut s).unwrap();
    let (k2, c2) = sample("mod:b", "cap:x");
    s.facts.upsert_claim(&id("2"), &k2, &c2, 2);
    s.log.append(LogRecord::Release { law: "l".into(), fingerprint: "f".into() }).unwrap();
    s.state.put("meta", "now", Some(vec![9]));
    Sqlite::abandon(s);
    let s = open(&path);
    assert_eq!(s.facts.claims(), vec![id("1")], "what was written after the sync is gone");
    assert_eq!(s.log.head(), 0);
    assert!(s.state.load("meta").is_empty());
}

/// A version 2 store, whose `blobs` table was `WITHOUT ROWID`, opens at
/// version 3 with its blobs, evictions, and pins.
#[test]
fn a_version_2_store_keeps_its_blobs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let mut s = open(&path);
    let kept = s.blobs.put(b"bytes".to_vec());
    s.blobs.pin(&kept, "commit:1").unwrap();
    let evicted = s.blobs.put(b"gone".to_vec());
    s.blobs.evict(&evicted).unwrap();
    Sqlite::sync(&mut s).unwrap();
    drop(s);
    let table = |path: &std::path::Path| -> (i64, String) {
        let conn = rusqlite::Connection::open(path).unwrap();
        let version = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        (version, conn.query_row("SELECT sql FROM sqlite_master WHERE name = 'blobs'", [], |r| r.get(0)).unwrap())
    };
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys = OFF;
             BEGIN;
             CREATE TABLE blobs_v2 (hash TEXT PRIMARY KEY, size INTEGER NOT NULL, bytes BLOB) WITHOUT ROWID;
             INSERT INTO blobs_v2 SELECT hash, size, bytes FROM blobs;
             DROP TABLE blobs;
             ALTER TABLE blobs_v2 RENAME TO blobs;
             PRAGMA user_version = 2;
             COMMIT;",
        )
        .unwrap();
    assert!(table(&path).1.contains("WITHOUT ROWID"));

    let mut s = open(&path);
    let (version, sql) = table(&path);
    assert_eq!(version, 3);
    assert!(!sql.contains("WITHOUT ROWID"), "{sql}");
    assert_eq!(s.blobs.get(&kept), Some(b"bytes".to_vec()));
    assert!(matches!(s.blobs.evict(&kept), Err(PortError::Pinned { .. })), "its pins are kept");
    assert!(!s.blobs.has(&evicted), "an evicted blob stays evicted");
    assert!(s.blobs.pin(&evicted, "commit:2").is_ok(), "and keeps its row");
    assert!(matches!(s.blobs.pin("nope", "commit:2"), Err(PortError::UnknownBlob(_))));
    drop(s);
    assert_eq!(open(&path).blobs.get(&kept), Some(b"bytes".to_vec()), "and it opens again");
}

#[test]
fn jobs_leased_when_the_store_closed_are_leased_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    let mut s = open(&path);
    let a = s.queue.enqueue("extract", b"a".to_vec(), 0);
    assert_eq!(s.queue.lease(None, 0).unwrap().id, a);
    drop(s);
    let mut s = open(&path);
    let again = s.queue.lease(None, 0).expect("the lease did not outlive the process");
    assert_eq!((again.id, again.attempts), (a, 0));
}

#[test]
fn reads_are_right_with_the_smallest_cache() {
    let mut s = Sqlite::open_path(":memory:", SqliteOptions { cache_window: 1 }).unwrap();
    let mut m = taggart_ports::memory::Memory::open();
    for i in 0..30 {
        let (k, mut c) = sample(&format!("mod:{}", i % 7), &format!("cap:{}", i % 5));
        c.label = Some(format!("l{}", i % 3));
        let cid = id(&format!("{i:02}"));
        let prem = [id(&format!("{:02}", (i + 1) % 30))];
        for (facts, proj) in [(&mut s.facts as &mut dyn FactPort, &mut s.projection as &mut dyn ProjectionPort), (&mut m.facts, &mut m.projection)] {
            facts.upsert_claim(&cid, &k, &c, i);
            facts.assert(&cid, assertion(&c, i)).unwrap();
            facts.add_support(&cid, SupportKind::Derivation, "rule/r", &prem);
            proj.open(&cid, i).unwrap();
            if i % 4 == 0 {
                proj.close(&cid, i + 1).unwrap();
            }
        }
    }
    let sup = |f: &dyn FactPort, c: &ClaimId| f.supports(c).into_iter().map(|s| (s.kind, s.via, s.because)).collect::<Vec<_>>();
    for i in 0..30 {
        let cid = id(&format!("{i:02}"));
        assert_eq!(s.facts.claim(&cid), m.facts.claim(&cid));
        assert_eq!(s.facts.series(&cid), m.facts.series(&cid));
        assert_eq!(sup(&s.facts, &cid), sup(&m.facts, &cid));
        assert_eq!(s.facts.dependents(&cid).len(), m.facts.dependents(&cid).len());
        assert_eq!(s.projection.intervals(&cid), m.projection.intervals(&cid));
        assert_eq!(s.facts.about(&format!("mod:{}", i % 7)), m.facts.about(&format!("mod:{}", i % 7)));
        assert_eq!(s.facts.labeled(&format!("l{}", i % 3)), m.facts.labeled(&format!("l{}", i % 3)));
    }
    assert_eq!(s.facts.with_relation("REQUIRES"), m.facts.with_relation("REQUIRES"));
    assert_eq!(s.projection.live(), m.projection.live());
    assert!(Sqlite::cached(&s) < 5, "a window of one access keeps only the last few entries: {}", Sqlite::cached(&s));
}
