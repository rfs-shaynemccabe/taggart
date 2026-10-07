use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rusqlite::{params, OptionalExtension};
use taggart_model::{Claim, ClaimId, ClaimKey, KeyObject};
use taggart_ports::{Assertion, FactPort, Generation, NodeGenerations, PortError, PortResult, Seq, StoredClaim, Support, SupportId, SupportKind};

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
    /// Keyed by `relation\0object`.
    object: EpochCache<String, Vec<ClaimId>>,
    /// Keyed by `relation\0subject`.
    subject_relation: EpochCache<String, Vec<ClaimId>>,
    /// Keyed by `relation\0node`.
    about_relation: EpochCache<String, Vec<ClaimId>>,
    /// Keyed by `relation\0subject\0object`.
    triple: EpochCache<String, Vec<ClaimId>>,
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
        self.object.evict(epoch, window);
        self.subject_relation.evict(epoch, window);
        self.about_relation.evict(epoch, window);
        self.triple.evict(epoch, window);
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
            + self.object.len()
            + self.subject_relation.len()
            + self.about_relation.len()
            + self.triple.len()
            + self.labeled.len()
    }
}

pub struct SqliteFacts {
    db: Rc<Db>,
    next_ord: Cell<i64>,
    cache: RefCell<Caches>,
    generation: Generation,
    nodes: NodeGenerations,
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
        SqliteFacts { db, next_ord: Cell::new(next), cache: RefCell::default(), generation: Generation::default(), nodes: NodeGenerations::default() }
    }

    pub(crate) fn cached(&self) -> usize {
        self.cache.borrow().len()
    }

    /// Forgets what is cached of `touched` and the lists that may hold
    /// them, or everything for `None`, and moves the generations on.
    pub(crate) fn refresh(&mut self, touched: Option<&[ClaimId]>) {
        self.generation.bump();
        let mut cache = self.cache.borrow_mut();
        let Some(touched) = touched else {
            *cache = Caches::default();
            return;
        };
        cache.labeled.clear();
        for id in touched {
            cache.claims.remove(id);
            cache.series.remove(id);
            cache.supports.remove(id);
            cache.dependents.remove(id);
            let Some(stored) = self.load_claim(id) else { continue };
            let key = &stored.key;
            self.nodes.touch(key);
            cache.relation.remove(&key.relation);
            cache.subject.remove(&key.subject);
            cache.about.remove(&key.subject);
            let by_subject = object_key(&key.subject, &key.relation);
            cache.subject_relation.remove(&by_subject);
            cache.about_relation.remove(&by_subject);
            if let KeyObject::Node(o) = &key.object {
                cache.about.remove(o);
                cache.about_relation.remove(&object_key(o, &key.relation));
                cache.object.remove(&object_key(o, &key.relation));
                cache.triple.remove(&triple_key(&key.subject, &key.relation, o));
            }
        }
    }

    /// Counts an access and drops what fell out of the window.
    fn tick(&self) -> u64 {
        let e = self.db.tick();
        self.cache.borrow_mut().evict(e, self.db.window);
        e
    }

    /// A keyed page: each claim's `ord` and id.
    fn keyed(&self, sql: &str, params: impl rusqlite::Params) -> Vec<(u64, ClaimId)> {
        let mut s = ok(self.db.conn.prepare_cached(sql));
        ok(s.query_map(params, |r| Ok((r.get::<_, i64>(0)? as u64, ClaimId(r.get(1)?)))).and_then(|rows| rows.collect()))
    }

    fn ids(&self, sql: &str, param: &str) -> Vec<ClaimId> {
        self.ids_by(sql, [param])
    }

    fn ids_by(&self, sql: &str, params: impl rusqlite::Params) -> Vec<ClaimId> {
        let mut s = ok(self.db.conn.prepare_cached(sql));
        ok(s.query_map(params, |r| Ok(ClaimId(r.get(0)?))).and_then(|rows| rows.collect()))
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

    /// Like [`SqliteFacts::list`], for a node and a relation.
    fn list_by(&self, which: fn(&mut Caches) -> &mut EpochCache<String, Vec<ClaimId>>, node: &str, relation: &str, sql: &str) -> Vec<ClaimId> {
        let epoch = self.tick();
        let key = object_key(node, relation);
        if let Some(ids) = which(&mut self.cache.borrow_mut()).get(&key, epoch) {
            return ids;
        }
        let ids = self.ids_by(sql, [node, relation]);
        which(&mut self.cache.borrow_mut()).put(key, ids.clone(), epoch);
        ids
    }
}

const ABOUT: &str = "SELECT i.hex FROM (
        SELECT n, ord FROM claims WHERE subject = ?1
        UNION SELECT n, ord FROM claims WHERE object_kind = 'node' AND object = ?1
    ) c JOIN ids i ON i.n = c.n ORDER BY c.ord";
const WITH_SUBJECT: &str = "SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n WHERE c.subject = ?1 ORDER BY c.ord";
const WITH_RELATION: &str = "SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n WHERE c.relation = ?1 ORDER BY c.ord";
const WITH_OBJECT: &str = "SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n
    WHERE c.object_kind = 'node' AND c.object = ?1 AND c.relation = ?2 ORDER BY c.ord";
const WITH_SUBJECT_RELATION: &str = "SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n
    WHERE c.subject = ?1 AND c.relation = ?2 ORDER BY c.ord";
const ABOUT_RELATION: &str = "SELECT i.hex FROM (
        SELECT n, ord FROM claims WHERE subject = ?1 AND relation = ?2
        UNION SELECT n, ord FROM claims WHERE object_kind = 'node' AND object = ?1 AND relation = ?2
    ) c JOIN ids i ON i.n = c.n ORDER BY c.ord";
const WITH_TRIPLE: &str = "SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n
    WHERE c.subject = ?1 AND c.relation = ?2 AND c.object_kind = 'node' AND c.object = ?3 ORDER BY c.ord";
const LABELED: &str = "SELECT i.hex FROM claims c JOIN ids i ON i.n = c.n WHERE c.label = ?1 ORDER BY i.hex";

const ABOUT_AFTER: &str = "SELECT c.ord, i.hex FROM (
        SELECT n, ord FROM claims WHERE subject = ?1 AND ord > ?2
        UNION SELECT n, ord FROM claims WHERE object_kind = 'node' AND object = ?1 AND ord > ?2
    ) c JOIN ids i ON i.n = c.n ORDER BY c.ord LIMIT ?3";
const WITH_SUBJECT_RELATION_AFTER: &str = "SELECT c.ord, i.hex FROM claims c JOIN ids i ON i.n = c.n
    WHERE c.subject = ?1 AND c.relation = ?2 AND c.ord > ?3 ORDER BY c.ord LIMIT ?4";
const WITH_RELATION_AFTER: &str = "SELECT c.ord, i.hex FROM claims c JOIN ids i ON i.n = c.n
    WHERE c.relation = ?1 AND c.ord > ?2 ORDER BY c.ord LIMIT ?3";

fn object_key(object: &str, relation: &str) -> String {
    format!("{relation}\0{object}")
}

fn triple_key(subject: &str, relation: &str, object: &str) -> String {
    format!("{relation}\0{subject}\0{object}")
}

impl FactPort for SqliteFacts {
    fn upsert_claim(&mut self, id: &ClaimId, key: &ClaimKey, claim: &Claim, seq: Seq) -> bool {
        self.db.touch(id);
        self.generation.bump();
        self.nodes.touch(key);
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
        let by_subject = object_key(&key.subject, &key.relation);
        cache.subject_relation.update(&by_subject, epoch, |ids| ids.push(id.clone()));
        cache.about_relation.update(&by_subject, epoch, |ids| ids.push(id.clone()));
        if let KeyObject::Node(o) = &key.object {
            if o != &key.subject {
                cache.about.update(o, epoch, |ids| ids.push(id.clone()));
                cache.about_relation.update(&object_key(o, &key.relation), epoch, |ids| ids.push(id.clone()));
            }
            cache.object.update(&object_key(o, &key.relation), epoch, |ids| ids.push(id.clone()));
            cache.triple.update(&triple_key(&key.subject, &key.relation, o), epoch, |ids| ids.push(id.clone()));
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

    fn with_object(&self, object: &str, relation: &str) -> Vec<ClaimId> {
        let epoch = self.tick();
        let key = object_key(object, relation);
        if let Some(ids) = self.cache.borrow_mut().object.get(&key, epoch) {
            return ids;
        }
        let ids = self.ids_by(WITH_OBJECT, [object, relation]);
        self.cache.borrow_mut().object.put(key, ids.clone(), epoch);
        ids
    }

    fn with_subject_relation(&self, node: &str, relation: &str) -> Vec<ClaimId> {
        self.list_by(|c| &mut c.subject_relation, node, relation, WITH_SUBJECT_RELATION)
    }

    fn about_relation(&self, node: &str, relation: &str) -> Vec<ClaimId> {
        self.list_by(|c| &mut c.about_relation, node, relation, ABOUT_RELATION)
    }

    fn with_triple(&self, subject: &str, relation: &str, object: &str) -> Vec<ClaimId> {
        let epoch = self.tick();
        let key = triple_key(subject, relation, object);
        if let Some(ids) = self.cache.borrow_mut().triple.get(&key, epoch) {
            return ids;
        }
        let ids = self.ids_by(WITH_TRIPLE, [subject, relation, object]);
        self.cache.borrow_mut().triple.put(key, ids.clone(), epoch);
        ids
    }

    fn about_after(&self, node: &str, after: Option<u64>, limit: usize) -> Vec<(u64, ClaimId)> {
        self.keyed(ABOUT_AFTER, params![node, after.unwrap_or(0) as i64, limit as i64])
    }

    fn with_subject_relation_after(&self, node: &str, relation: &str, after: Option<u64>, limit: usize) -> Vec<(u64, ClaimId)> {
        self.keyed(WITH_SUBJECT_RELATION_AFTER, params![node, relation, after.unwrap_or(0) as i64, limit as i64])
    }

    fn with_relation_after(&self, relation: &str, after: Option<u64>, limit: usize) -> Vec<(u64, ClaimId)> {
        self.keyed(WITH_RELATION_AFTER, params![relation, after.unwrap_or(0) as i64, limit as i64])
    }

    fn assert(&mut self, id: &ClaimId, assertion: Assertion) -> PortResult<()> {
        self.db.touch(id);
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
        self.db.touch(claim);
        because.iter().for_each(|p| self.db.touch(p));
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
        self.db.touch(&s.claim);
        s.because.iter().for_each(|p| self.db.touch(p));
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

    fn supported_via(&self, kind: SupportKind, via: &str) -> Vec<ClaimId> {
        let mut s = ok(self.db.conn.prepare_cached(
            "SELECT i.hex FROM supports s JOIN ids i ON i.n = s.claim WHERE s.kind = ?1 AND s.via = ?2 ORDER BY s.id",
        ));
        ok(s.query_map(params![kind_name(kind), via], |r| Ok(ClaimId(r.get(0)?))).and_then(|rows| rows.collect()))
    }

    fn supports_via(&self, kind: SupportKind, via: &str) -> Vec<Support> {
        self.load_supports("SELECT id FROM supports WHERE kind = ?1 AND via = ?2 ORDER BY id", &[&kind_name(kind), &via])
    }

    fn generation(&self) -> u64 {
        self.generation.get()
    }

    fn node_generation(&self, node: &str) -> u64 {
        self.nodes.get(node)
    }
}
