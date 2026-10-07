use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use rusqlite::{params, OptionalExtension};
use taggart_model::io::RevPoint;
use taggart_model::ClaimId;
use taggart_ports::{LogKind, LogPort, LogRecord, PortError, PortResult, ProposalId, Revision, RevisionInfo, Seq};

use crate::cache::EpochCache;
use crate::{decode, encode, ok, Db};

/// Revisions never change once recorded, so they are cached like facts.
#[derive(Default)]
struct Caches {
    revisions: EpochCache<(String, String), Option<RevisionInfo>>,
    heads: EpochCache<String, Option<String>>,
}

pub struct SqliteLog {
    pub(crate) db: Rc<Db>,
    head: Cell<Seq>,
    genesis: RefCell<Option<ClaimId>>,
    cache: RefCell<Caches>,
}

fn read_head(db: &Db) -> Seq {
    ok(db.conn.query_row("SELECT coalesce(max(seq), 0) FROM log", [], |r| r.get(0)))
}

fn read_genesis(db: &Db) -> Option<ClaimId> {
    let genesis: Option<Vec<u8>> = ok(db.conn.query_row("SELECT record FROM log WHERE kind = 'genesis'", [], |r| r.get(0)).optional());
    genesis.and_then(|b| match decode(&b) {
        LogRecord::Genesis { claim, .. } => Some(claim),
        _ => None,
    })
}

impl SqliteLog {
    pub(crate) fn new(db: Rc<Db>) -> SqliteLog {
        let (head, genesis) = (read_head(&db), read_genesis(&db));
        SqliteLog { db, head: Cell::new(head), genesis: RefCell::new(genesis), cache: RefCell::default() }
    }

    /// Reads the head and genesis again, and forgets the heads and the
    /// revisions found missing: a reader's writer may have moved them.
    pub(crate) fn refresh(&mut self) {
        self.head.set(read_head(&self.db));
        if self.genesis.borrow().is_none() {
            *self.genesis.borrow_mut() = read_genesis(&self.db);
        }
        let mut c = self.cache.borrow_mut();
        c.heads.clear();
        c.revisions.retain(Option::is_some);
    }

    pub(crate) fn cached(&self) -> usize {
        let c = self.cache.borrow();
        c.revisions.len() + c.heads.len()
    }

    /// Counts an access and drops what fell out of the window.
    fn tick(&self) -> u64 {
        let e = self.db.tick();
        let mut c = self.cache.borrow_mut();
        c.revisions.evict(e, self.db.window);
        c.heads.evict(e, self.db.window);
        e
    }

    fn generation(&self, node: &str, rev: &str) -> Option<u64> {
        self.revision(node, rev).map(|r| r.generation)
    }

    fn record_revision(&self, r: &Revision, seq: Seq) -> PortResult<()> {
        if self.generation(&r.node, &r.rev).is_some() {
            return Err(PortError::DuplicateRevision { node: r.node.clone(), rev: r.rev.clone() });
        }
        let mut generation = 1;
        for parent in &r.parents {
            let g = self.generation(&r.node, parent).ok_or_else(|| PortError::UnknownParent {
                node: r.node.clone(),
                rev: r.rev.clone(),
                parent: parent.clone(),
            })?;
            generation = generation.max(g + 1);
        }
        let c = &self.db.conn;
        ok(c.prepare_cached(
            "INSERT INTO revisions (node, rev, generation, seq, content_hash, author, fingerprint, revision)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .and_then(|mut s| {
            s.execute(params![r.node, r.rev, generation, seq, r.content_hash, r.author, r.fingerprint, encode(r)])
        }));
        for parent in &r.parents {
            ok(c.prepare_cached("INSERT OR IGNORE INTO revision_parents (node, rev, parent) VALUES (?1, ?2, ?3)")
                .and_then(|mut s| s.execute(params![r.node, r.rev, parent])));
        }
        for input in r.inputs.iter().flatten() {
            ok(c.prepare_cached(
                "INSERT OR IGNORE INTO revision_inputs (node, rev, input_node, input_rev) VALUES (?1, ?2, ?3, ?4)",
            )
            .and_then(|mut s| s.execute(params![r.node, r.rev, input.node, input.rev])));
        }
        ok(c.prepare_cached("INSERT OR REPLACE INTO heads (node, rev) VALUES (?1, ?2)")
            .and_then(|mut s| s.execute(params![r.node, r.rev])));
        let epoch = self.tick();
        let info = RevisionInfo { revision: r.clone(), generation, seq };
        let mut cache = self.cache.borrow_mut();
        cache.revisions.put((r.node.clone(), r.rev.clone()), Some(info), epoch);
        cache.heads.put(r.node.clone(), Some(r.rev.clone()), epoch);
        Ok(())
    }
}

impl SqliteLog {
    fn select(&self, sql: &str, params: impl rusqlite::Params) -> Vec<(Seq, LogRecord)> {
        let mut s = ok(self.db.conn.prepare_cached(sql));
        let rows: Vec<(Seq, Vec<u8>)> = ok(s.query_map(params, |r| Ok((r.get(0)?, r.get(1)?))).and_then(|rows| rows.collect()));
        rows.into_iter().map(|(seq, b)| (seq, decode(&b))).collect()
    }
}

impl LogPort for SqliteLog {
    fn append(&mut self, record: LogRecord) -> PortResult<Seq> {
        let seq = self.head.get() + 1;
        match &record {
            LogRecord::Genesis { claim, .. } => {
                if self.genesis.borrow().is_some() {
                    return Err(PortError::DuplicateGenesis);
                }
                *self.genesis.borrow_mut() = Some(claim.clone());
            }
            LogRecord::Revision(r) => self.record_revision(r, seq)?,
            LogRecord::Ref { name, heads } => {
                if let Some(h) = heads.iter().find(|h| self.generation(&h.node, &h.rev).is_none()) {
                    return Err(PortError::UnknownRevision { node: h.node.clone(), rev: h.rev.clone() });
                }
                let c = &self.db.conn;
                ok(c.prepare_cached("INSERT INTO ref_moves (name, seq) VALUES (?1, ?2)")
                    .and_then(|mut s| s.execute(params![name, seq])));
                for h in heads {
                    ok(c.prepare_cached("INSERT OR REPLACE INTO ref_heads (name, node, seq, rev) VALUES (?1, ?2, ?3, ?4)")
                        .and_then(|mut s| s.execute(params![name, h.node, seq, h.rev])));
                }
            }
            _ => {}
        }
        let (kind, proposal) = (record.kind().as_str(), record.proposal().map(|p| p.0));
        ok(self
            .db
            .conn
            .prepare_cached("INSERT INTO log (seq, kind, proposal, record) VALUES (?1, ?2, ?3, ?4)")
            .and_then(|mut s| s.execute(params![seq, kind, proposal, encode(&record)])));
        self.head.set(seq);
        Ok(seq)
    }

    fn get(&self, seq: Seq) -> Option<LogRecord> {
        let bytes: Option<Vec<u8>> = ok(self
            .db
            .conn
            .prepare_cached("SELECT record FROM log WHERE seq = ?1")
            .and_then(|mut s| s.query_row([seq], |r| r.get(0)).optional()));
        bytes.map(|b| decode(&b))
    }

    fn since(&self, after: Seq) -> Vec<(Seq, LogRecord)> {
        self.select("SELECT seq, record FROM log WHERE seq > ?1 ORDER BY seq", [after])
    }

    fn between(&self, after: Seq, upto: Seq) -> Vec<(Seq, LogRecord)> {
        self.select("SELECT seq, record FROM log WHERE seq > ?1 AND seq <= ?2 ORDER BY seq", [after, upto])
    }

    fn of_kind(&self, kind: LogKind) -> Vec<(Seq, LogRecord)> {
        self.select("SELECT seq, record FROM log WHERE kind = ?1 ORDER BY seq", [kind.as_str()])
    }

    fn for_proposal(&self, proposal: ProposalId) -> Vec<(Seq, LogRecord)> {
        self.select("SELECT seq, record FROM log WHERE proposal = ?1 ORDER BY seq", [proposal.0])
    }

    fn head(&self) -> Seq {
        self.head.get()
    }

    fn genesis(&self) -> Option<ClaimId> {
        self.genesis.borrow().clone()
    }

    fn revision(&self, node: &str, rev: &str) -> Option<RevisionInfo> {
        let epoch = self.tick();
        let key = (node.to_string(), rev.to_string());
        if let Some(info) = self.cache.borrow_mut().revisions.get(&key, epoch) {
            return info;
        }
        let row: Option<(Vec<u8>, u64, Seq)> = ok(self
            .db
            .conn
            .prepare_cached("SELECT revision, generation, seq FROM revisions WHERE node = ?1 AND rev = ?2")
            .and_then(|mut s| s.query_row([node, rev], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()));
        let info = row.map(|(b, generation, seq)| RevisionInfo { revision: decode(&b), generation, seq });
        self.cache.borrow_mut().revisions.put(key, info.clone(), epoch);
        info
    }

    fn head_revision(&self, node: &str) -> Option<RevisionInfo> {
        let epoch = self.tick();
        let cached = self.cache.borrow_mut().heads.get(&node.to_string(), epoch);
        let rev = match cached {
            Some(rev) => rev,
            None => {
                let rev: Option<String> = ok(self
                    .db
                    .conn
                    .prepare_cached("SELECT rev FROM heads WHERE node = ?1")
                    .and_then(|mut s| s.query_row([node], |r| r.get(0)).optional()));
                self.cache.borrow_mut().heads.put(node.to_string(), rev.clone(), epoch);
                rev
            }
        };
        rev.and_then(|rev| self.revision(node, &rev))
    }

    fn is_ancestor(&self, node: &str, ancestor: &str, descendant: &str) -> bool {
        let Some(target) = self.generation(node, ancestor) else { return false };
        let mut stack = vec![descendant.to_string()];
        let mut seen = BTreeSet::new();
        while let Some(rev) = stack.pop() {
            if rev == ancestor {
                return true;
            }
            if !seen.insert(rev.clone()) {
                continue;
            }
            if let Some(info) = self.revision(node, &rev).filter(|r| r.generation > target) {
                stack.extend(info.revision.parents);
            }
        }
        false
    }

    fn ref_heads(&self, name: &str, at: Option<Seq>) -> Option<Vec<RevPoint>> {
        let at = at.unwrap_or(Seq::MAX >> 1);
        let exists: Option<i64> = ok(self
            .db
            .conn
            .prepare_cached("SELECT 1 FROM ref_moves WHERE name = ?1 AND seq <= ?2 LIMIT 1")
            .and_then(|mut s| s.query_row(params![name, at], |r| r.get(0)).optional()));
        exists?;
        let mut s = ok(self.db.conn.prepare_cached(
            "SELECT h.node, h.rev FROM ref_heads h
             WHERE h.name = ?1 AND h.seq = (SELECT max(seq) FROM ref_heads WHERE name = ?1 AND node = h.node AND seq <= ?2)
             ORDER BY h.node",
        ));
        Some(ok(s
            .query_map(params![name, at], |r| Ok(RevPoint { node: r.get(0)?, rev: r.get(1)? }))
            .and_then(|rows| rows.collect())))
    }
}
