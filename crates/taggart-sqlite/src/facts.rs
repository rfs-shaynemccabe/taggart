use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rusqlite::{params, OptionalExtension};
use taggart_model::{Claim, ClaimId, ClaimKey, KeyObject};
use taggart_ports::{Assertion, FactPort, Generation, PortError, PortResult, Seq, StoredClaim, Support, SupportId, SupportKind};

use crate::cache::EpochCache;
use crate::{decode, encode, ok, Db};

#[derive(Default)]
struct Caches {
    claims: EpochCache<ClaimId, Option<StoredClaim>>,
    series: EpochCache<ClaimId, Vec<Assertion>>,
    supports: EpochCache<ClaimId, Vec<Support>>,
    dependents: EpochCache<ClaimId, Vec<Support>>,
    about: EpochCache<String, Vec<ClaimId>>,
    subject: EpochCache<String, Vec<ClaimId>>,
    relation: EpochCache<String, Vec<ClaimId>>,
    labeled: EpochCache<String, Vec<ClaimId>>,
}

impl Caches {
    fn evict(&mut self, epoch: u64, window: u64) {
        self.claims.evict(epoch, window);
        self.series.evict(epoch, window);
        self.supports.evict(epoch, window);
        self.dependents.evict(epoch, window);
        self.about.evict(epoch, window);
        self.subject.evict(epoch, window);
        self.relation.evict(epoch, window);
        self.labeled.evict(epoch, window);
    }

    fn len(&self) -> usize {
        self.claims.len()
            + self.series.len()
            + self.supports.len()
            + self.dependents.len()
            + self.about.len()
            + self.subject.len()
            + self.relation.len()
            + self.labeled.len()
    }
}

pub struct SqliteFacts {
    db: Rc<Db>,
    next_ord: Cell<i64>,
    cache: RefCell<Caches>,
    generation: Generation,
}

fn kind_name(kind: SupportKind) -> &'static str {
    match kind {
        SupportKind::Derivation => "derivation",
        SupportKind::Existence => "existence",
        SupportKind::Asserted => "asserted",
        SupportKind::Pin => "pin",
    }
}

fn kind_of(name: &str) -> SupportKind {
    match name {
        "derivation" => SupportKind::Derivation,
        "existence" => SupportKind::Existence,
        "asserted" => SupportKind::Asserted,
        "pin" => SupportKind::Pin,
        other => panic!("sqlite: unknown support kind {other}"),
    }
}

impl SqliteFacts {
    pub(crate) fn new(db: Rc<Db>) -> SqliteFacts {
        let next: i64 = ok(db.conn.query_row("SELECT coalesce(max(ord), 0) + 1 FROM claims", [], |r| r.get(0)));
        SqliteFacts { db, next_ord: Cell::new(next), cache: RefCell::default(), generation: Generation::default() }
    }

    pub(crate) fn cached(&self) -> usize {
        self.cache.borrow().len()
    }

    /// Counts an access and drops what fell out of the window.
    fn tick(&self) -> u64 {
        let e = self.db.tick();
        self.cache.borrow_mut().evict(e, self.db.window);
        e
    }

    fn ids(&self, sql: &str, param: &str) -> Vec<ClaimId> {
        let mut s = ok(self.db.conn.prepare_cached(sql));
        ok(s.query_map([param], |r| Ok(ClaimId(r.get(0)?))).and_then(|rows| rows.collect()))
    }

    fn load_claim(&self, id: &ClaimId) -> Option<StoredClaim> {
        let row: Option<(Vec<u8>, Vec<u8>, Seq)> = ok(self
            .db
            .conn
            .prepare_cached("SELECT c.key, c.claim, c.first_seq FROM claims c JOIN ids i ON i.n = c.n WHERE i.hex = ?1")
            .and_then(|mut s| s.query_row([&id.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()));
        row.map(|(key, claim, first_seq)| StoredClaim { id: id.clone(), key: decode(&key), claim: decode(&claim), first_seq })
    }

    fn load_series(&self, id: &ClaimId) -> Vec<Assertion> {
        let mut s = ok(self.db.conn.prepare_cached(
            "SELECT a.assertion FROM assertions a JOIN ids i ON i.n = a.claim WHERE i.hex = ?1 ORDER BY a.pos",
        ));
        let rows: Vec<Vec<u8>> = ok(s.query_map([&id.0], |r| r.get(0)).and_then(|rows| rows.collect()));
        rows.iter().map(|b| decode(b)).collect()
    }

    fn load_support(&self, id: i64) -> Option<Support> {
        let row: Option<(String, String, String)> = ok(self
            .db
            .conn
            .prepare_cached("SELECT i.hex, s.kind, s.via FROM supports s JOIN ids i ON i.n = s.claim WHERE s.id = ?1")
            .and_then(|mut s| s.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()));
        let (claim, kind, via) = row?;
        let mut s = ok(self.db.conn.prepare_cached(
            "SELECT i.hex FROM support_premises p JOIN ids i ON i.n = p.premise WHERE p.support = ?1 ORDER BY p.pos",
        ));
        let because = ok(s.query_map([id], |r| Ok(ClaimId(r.get(0)?))).and_then(|rows| rows.collect()));
        Some(Support { id: SupportId(id as u64), claim: ClaimId(claim), kind: kind_of(&kind), via, because })
    }

    fn load_supports(&self, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Vec<Support> {
        let mut s = ok(self.db.conn.prepare_cached(sql));
        let ids: Vec<i64> = ok(s.query_map(p, |r| r.get(0)).and_then(|rows| rows.collect()));
        ids.into_iter().filter_map(|id| self.load_support(id)).collect()
    }

    fn supports_of(&self, id: &ClaimId, epoch: u64) -> Vec<Support> {
        if let Some(s) = self.cache.borrow_mut().supports.get(id, epoch) {
            return s;
        }
        let s = self.load_supports(
            "SELECT s.id FROM supports s JOIN ids i ON i.n = s.claim WHERE i.hex = ?1 ORDER BY s.id",
            &[&id.0],
        );
        self.cache.borrow_mut().supports.put(id.clone(), s.clone(), epoch);
        s
    }

    fn list(&self, which: fn(&mut Caches) -> &mut EpochCache<String, Vec<ClaimId>>, key: &str, sql: &str) -> Vec<ClaimId> {
        let epoch = self.tick();
        if let Some(ids) = which(&mut self.cache.borrow_mut()).get(&key.to_string(), epoch) {
            return ids;
        }
        let ids = self.ids(sql, key);
        which(&mut self.cache.borrow_mut()).put(key.to_string(), ids.clone(), epoch);
        ids
    }
}

const ABOUT: &str = "SELECT i.hex FROM (
        SELECT n, ord FROM claims WHERE subject = ?1
        UNION SELECT n, ord FROM claims WHERE object_kind = 'node' AND object = ?1
    ) c JOIN ids i ON i.n = c.n ORDER BY c.ord";
const WITH_SUBJECT: &str = "SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n WHERE c.subject = ?1 ORDER BY c.ord";
const WITH_RELATION: &str = "SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n WHERE c.relation = ?1 ORDER BY c.ord";
const LABELED: &str = "SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n WHERE c.label = ?1 ORDER BY i.hex";

impl FactPort for SqliteFacts {
    fn upsert_claim(&mut self, id: &ClaimId, key: &ClaimKey, claim: &Claim, seq: Seq) -> bool {
        self.generation.bump();
        let epoch = self.tick();
        let n = self.db.intern(&id.0);
        let old: Option<Option<String>> = ok(self
            .db
            .conn
            .prepare_cached("SELECT label FROM claims WHERE n = ?1")
            .and_then(|mut s| s.query_row([n], |r| r.get(0)).optional()));
        let mut cache = self.cache.borrow_mut();
        if let Some(old) = old {
            ok(self
                .db
                .conn
                .prepare_cached("UPDATE claims SET claim = ?2, label = ?3 WHERE n = ?1")
                .and_then(|mut s| s.execute(params![n, encode(claim), claim.label])));
            cache.claims.update(id, epoch, |c| {
                if let Some(c) = c {
                    c.claim = claim.clone();
                }
            });
            if old != claim.label {
                for label in old.iter().chain(claim.label.iter()) {
                    cache.labeled.remove(label);
                }
            }
            return false;
        }
        let (object_kind, object) = match &key.object {
            KeyObject::Node(o) => ("node", Some(o.as_str())),
            KeyObject::Attr => ("attr", None),
            KeyObject::Value(v) => ("value", Some(v.as_str())),
        };
        let ord = self.next_ord.get();
        self.next_ord.set(ord + 1);
        ok(self
            .db
            .conn
            .prepare_cached(
                "INSERT INTO claims (n, ord, subject, relation, modality, object_kind, object, label, first_seq, key, claim)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .and_then(|mut s| {
                s.execute(params![
                    n,
                    ord,
                    key.subject,
                    key.relation,
                    format!("{:?}", key.modality),
                    object_kind,
                    object,
                    claim.label,
                    seq,
                    encode(key),
                    encode(claim)
                ])
            }));
        let stored = StoredClaim { id: id.clone(), key: key.clone(), claim: claim.clone(), first_seq: seq };
        cache.claims.put(id.clone(), Some(stored), epoch);
        cache.relation.update(&key.relation, epoch, |ids| ids.push(id.clone()));
        cache.subject.update(&key.subject, epoch, |ids| ids.push(id.clone()));
        cache.about.update(&key.subject, epoch, |ids| ids.push(id.clone()));
        if let KeyObject::Node(o) = &key.object {
            if o != &key.subject {
                cache.about.update(o, epoch, |ids| ids.push(id.clone()));
            }
        }
        if let Some(label) = &claim.label {
            cache.labeled.remove(label);
        }
        true
    }

    fn claim(&self, id: &ClaimId) -> Option<StoredClaim> {
        let epoch = self.tick();
        if let Some(c) = self.cache.borrow_mut().claims.get(id, epoch) {
            return c;
        }
        let c = self.load_claim(id);
        self.cache.borrow_mut().claims.put(id.clone(), c.clone(), epoch);
        c
    }

    fn claims(&self) -> Vec<ClaimId> {
        let mut s = ok(self.db.conn.prepare_cached("SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n ORDER BY c.ord"));
        ok(s.query_map([], |r| Ok(ClaimId(r.get(0)?))).and_then(|rows| rows.collect()))
    }

    fn with_relation(&self, relation: &str) -> Vec<ClaimId> {
        self.list(|c| &mut c.relation, relation, WITH_RELATION)
    }

    fn with_subject(&self, node: &str) -> Vec<ClaimId> {
        self.list(|c| &mut c.subject, node, WITH_SUBJECT)
    }

    fn about(&self, node: &str) -> Vec<ClaimId> {
        self.list(|c| &mut c.about, node, ABOUT)
    }

    fn assert(&mut self, id: &ClaimId, assertion: Assertion) -> PortResult<()> {
        let epoch = self.tick();
        let n = self.db.lookup(&id.0).filter(|n| {
            ok(self
                .db
                .conn
                .prepare_cached("SELECT 1 FROM claims WHERE n = ?1")
                .and_then(|mut s| s.query_row([n], |_| Ok(())).optional()))
            .is_some()
        });
        let Some(n) = n else { return Err(PortError::UnknownClaim(id.clone())) };
        ok(self
            .db
            .conn
            .prepare_cached(
                "INSERT INTO assertions (claim, pos, source, seq, retracted, anchor, assertion)
                 VALUES (?1, (SELECT count(*) FROM assertions WHERE claim = ?1), ?2, ?3, ?4, ?5, ?6)",
            )
            .and_then(|mut s| {
                s.execute(params![n, assertion.source, assertion.seq, assertion.retracted, assertion.anchor, encode(&assertion)])
            }));
        self.cache.borrow_mut().series.update(id, epoch, |s| s.push(assertion));
        Ok(())
    }

    fn series(&self, id: &ClaimId) -> Vec<Assertion> {
        let epoch = self.tick();
        if let Some(s) = self.cache.borrow_mut().series.get(id, epoch) {
            return s;
        }
        let s = self.load_series(id);
        self.cache.borrow_mut().series.put(id.clone(), s.clone(), epoch);
        s
    }

    fn add_support(&mut self, claim: &ClaimId, kind: SupportKind, via: &str, because: &[ClaimId]) -> SupportId {
        let epoch = self.tick();
        if let Some(existing) = self.supports_of(claim, epoch).into_iter().find(|s| s.kind == kind && s.via == via && s.because == because) {
            return existing.id;
        }
        let n = self.db.intern(&claim.0);
        ok(self
            .db
            .conn
            .prepare_cached("INSERT INTO supports (claim, kind, via) VALUES (?1, ?2, ?3)")
            .and_then(|mut s| s.execute(params![n, kind_name(kind), via])));
        let id = self.db.conn.last_insert_rowid();
        for (pos, p) in because.iter().enumerate() {
            let premise = self.db.intern(&p.0);
            ok(self
                .db
                .conn
                .prepare_cached("INSERT INTO support_premises (support, pos, premise) VALUES (?1, ?2, ?3)")
                .and_then(|mut s| s.execute(params![id, pos as i64, premise])));
        }
        let support = Support { id: SupportId(id as u64), claim: claim.clone(), kind, via: via.to_string(), because: because.to_vec() };
        let mut cache = self.cache.borrow_mut();
        cache.supports.update(claim, epoch, |s| s.push(support.clone()));
        for p in because {
            cache.dependents.update(p, epoch, |s| {
                if !s.iter().any(|x| x.id == support.id) {
                    s.push(support.clone());
                }
            });
        }
        support.id
    }

    fn remove_support(&mut self, id: SupportId) -> Option<Support> {
        let epoch = self.tick();
        let s = self.load_support(id.0 as i64)?;
        ok(self.db.conn.prepare_cached("DELETE FROM supports WHERE id = ?1").and_then(|mut st| st.execute([id.0 as i64])));
        let mut cache = self.cache.borrow_mut();
        cache.supports.update(&s.claim, epoch, |v| v.retain(|x| x.id != id));
        for p in &s.because {
            cache.dependents.update(p, epoch, |v| v.retain(|x| x.id != id));
        }
        Some(s)
    }

    fn supports(&self, claim: &ClaimId) -> Vec<Support> {
        let epoch = self.tick();
        self.supports_of(claim, epoch)
    }

    fn dependents(&self, premise: &ClaimId) -> Vec<Support> {
        let epoch = self.tick();
        if let Some(s) = self.cache.borrow_mut().dependents.get(premise, epoch) {
            return s;
        }
        let s = self.load_supports(
            "SELECT DISTINCT p.support FROM support_premises p JOIN ids i ON i.n = p.premise WHERE i.hex = ?1 ORDER BY p.support",
            &[&premise.0],
        );
        self.cache.borrow_mut().dependents.put(premise.clone(), s.clone(), epoch);
        s
    }

    fn labeled(&self, label: &str) -> Vec<ClaimId> {
        self.list(|c| &mut c.labeled, label, LABELED)
    }

    fn supports_via(&self, kind: SupportKind, via: &str) -> Vec<Support> {
        self.load_supports("SELECT id FROM supports WHERE kind = ?1 AND via = ?2 ORDER BY id", &[&kind_name(kind), &via])
    }

    fn generation(&self) -> u64 {
        self.generation.get()
    }
}
