use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use rusqlite::{params, OptionalExtension};
use taggart_model::ClaimId;
use taggart_ports::{Generation, PortError, PortResult, ProjectionPort, Seq};

use crate::cache::EpochCache;
use crate::{ok, Db};

type Intervals = Vec<(Seq, Option<Seq>)>;

#[derive(Default)]
struct Caches {
    intervals: EpochCache<ClaimId, Intervals>,
    continuity: EpochCache<ClaimId, Option<ClaimId>>,
}

pub struct SqliteProjection {
    db: Rc<Db>,
    cache: RefCell<Caches>,
    generation: Generation,
}

impl SqliteProjection {
    pub(crate) fn new(db: Rc<Db>) -> SqliteProjection {
        SqliteProjection { db, cache: RefCell::default(), generation: Generation::default() }
    }

    pub(crate) fn cached(&self) -> usize {
        let c = self.cache.borrow();
        c.intervals.len() + c.continuity.len()
    }

    /// Forgets what is cached of `touched`, or everything for `None`.
    pub(crate) fn refresh(&mut self, touched: Option<&[ClaimId]>) {
        self.generation.bump();
        let mut c = self.cache.borrow_mut();
        match touched {
            None => *c = Caches::default(),
            Some(ids) => {
                for id in ids {
                    c.intervals.remove(id);
                    c.continuity.remove(id);
                }
            }
        }
    }

    fn tick(&self) -> u64 {
        let e = self.db.tick();
        let mut c = self.cache.borrow_mut();
        c.intervals.evict(e, self.db.window);
        c.continuity.evict(e, self.db.window);
        e
    }

    fn intervals_at(&self, id: &ClaimId, epoch: u64) -> Intervals {
        if let Some(v) = self.cache.borrow_mut().intervals.get(id, epoch) {
            return v;
        }
        let mut s = ok(self.db.conn.prepare_cached(
            "SELECT v.opened, v.closed FROM intervals v JOIN ids i ON i.n = v.claim WHERE i.hex = ?1 ORDER BY v.pos",
        ));
        let v: Intervals = ok(s.query_map([&id.0], |r| Ok((r.get(0)?, r.get(1)?))).and_then(|rows| rows.collect()));
        self.cache.borrow_mut().intervals.put(id.clone(), v.clone(), epoch);
        v
    }

    fn next(&self, old: &ClaimId, epoch: u64) -> Option<ClaimId> {
        if let Some(v) = self.cache.borrow_mut().continuity.get(old, epoch) {
            return v;
        }
        let v: Option<String> = ok(self
            .db
            .conn
            .prepare_cached(
                "SELECT n.hex FROM continuity c JOIN ids o ON o.n = c.old JOIN ids n ON n.n = c.new WHERE o.hex = ?1",
            )
            .and_then(|mut s| s.query_row([&old.0], |r| r.get(0)).optional()));
        let v = v.map(ClaimId);
        self.cache.borrow_mut().continuity.put(old.clone(), v.clone(), epoch);
        v
    }
}

impl ProjectionPort for SqliteProjection {
    fn open(&mut self, id: &ClaimId, seq: Seq) -> PortResult<()> {
        self.db.touch(id);
        let epoch = self.tick();
        let mut v = self.intervals_at(id, epoch);
        if v.last().is_some_and(|l| l.1.is_none()) {
            return Err(PortError::AlreadyLive(id.clone()));
        }
        let n = self.db.intern(&id.0);
        ok(self
            .db
            .conn
            .prepare_cached("INSERT INTO intervals (claim, pos, opened, closed) VALUES (?1, ?2, ?3, NULL)")
            .and_then(|mut s| s.execute(params![n, v.len() as i64, seq])));
        v.push((seq, None));
        self.cache.borrow_mut().intervals.put(id.clone(), v, epoch);
        self.generation.bump();
        Ok(())
    }

    fn close(&mut self, id: &ClaimId, seq: Seq) -> PortResult<()> {
        self.db.touch(id);
        let epoch = self.tick();
        let mut v = self.intervals_at(id, epoch);
        match v.last_mut() {
            Some(last) if last.1.is_none() => last.1 = Some(seq),
            _ => return Err(PortError::NotLive(id.clone())),
        }
        let n = self.db.intern(&id.0);
        ok(self
            .db
            .conn
            .prepare_cached("UPDATE intervals SET closed = ?3 WHERE claim = ?1 AND pos = ?2")
            .and_then(|mut s| s.execute(params![n, v.len() as i64 - 1, seq])));
        self.cache.borrow_mut().intervals.put(id.clone(), v, epoch);
        self.generation.bump();
        Ok(())
    }

    fn is_live(&self, id: &ClaimId) -> bool {
        let epoch = self.tick();
        self.intervals_at(id, epoch).last().is_some_and(|l| l.1.is_none())
    }

    fn live_at(&self, id: &ClaimId, seq: Seq) -> bool {
        let epoch = self.tick();
        self.intervals_at(id, epoch).iter().any(|&(from, to)| from <= seq && to.is_none_or(|to| seq < to))
    }

    fn intervals(&self, id: &ClaimId) -> Vec<(Seq, Option<Seq>)> {
        let epoch = self.tick();
        self.intervals_at(id, epoch)
    }

    fn live(&self) -> Vec<ClaimId> {
        let mut s = ok(self
            .db
            .conn
            .prepare_cached("SELECT i.hex FROM intervals v JOIN ids i ON i.n = v.claim WHERE v.closed IS NULL ORDER BY i.hex"));
        ok(s.query_map([], |r| Ok(ClaimId(r.get(0)?))).and_then(|rows| rows.collect()))
    }

    fn set_continuity(&mut self, old: &ClaimId, new: &ClaimId) {
        self.db.touch(old);
        self.db.touch(new);
        let epoch = self.tick();
        let (o, n) = (self.db.intern(&old.0), self.db.intern(&new.0));
        ok(self
            .db
            .conn
            .prepare_cached("INSERT OR REPLACE INTO continuity (old, new) VALUES (?1, ?2)")
            .and_then(|mut s| s.execute(params![o, n])));
        self.cache.borrow_mut().continuity.put(old.clone(), Some(new.clone()), epoch);
        self.generation.bump();
    }

    fn current_id(&self, id: &ClaimId) -> ClaimId {
        let epoch = self.tick();
        let mut current = id.clone();
        let mut seen = BTreeSet::from([id.clone()]);
        while let Some(next) = self.next(&current, epoch) {
            if !seen.insert(next.clone()) {
                break;
            }
            current = next;
        }
        current
    }

    fn generation(&self) -> u64 {
        self.generation.get()
    }
}
