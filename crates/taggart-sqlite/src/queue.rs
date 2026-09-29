use std::rc::Rc;

use rusqlite::{params, OptionalExtension, Row};
use taggart_ports::{Job, JobId, PortError, PortResult, QueuePort};

use crate::{ok, Db};

pub struct SqliteQueue {
    db: Rc<Db>,
}

impl SqliteQueue {
    pub(crate) fn new(db: Rc<Db>) -> SqliteQueue {
        SqliteQueue { db }
    }

    fn set(&self, sql: &str, id: JobId, not_before: Option<u64>) -> PortResult<()> {
        let n = ok(self.db.conn.prepare_cached(sql).and_then(|mut s| match not_before {
            Some(nb) => s.execute(params![id.0, nb]),
            None => s.execute(params![id.0]),
        }));
        if n == 0 {
            return Err(PortError::UnknownJob(id.0));
        }
        Ok(())
    }
}

const JOB: &str = "SELECT id, kind, payload, attempts, not_before, leased FROM jobs";

fn job(r: &Row) -> rusqlite::Result<Job> {
    Ok(Job {
        id: JobId(r.get(0)?),
        kind: r.get(1)?,
        payload: r.get(2)?,
        attempts: r.get(3)?,
        not_before: r.get(4)?,
        leased: r.get(5)?,
    })
}

impl QueuePort for SqliteQueue {
    fn enqueue(&mut self, kind: &str, payload: Vec<u8>, not_before: u64) -> JobId {
        ok(self
            .db
            .conn
            .prepare_cached("INSERT INTO jobs (kind, payload, not_before) VALUES (?1, ?2, ?3)")
            .and_then(|mut s| s.execute(params![kind, payload, not_before])));
        JobId(self.db.conn.last_insert_rowid() as u64)
    }

    fn lease(&mut self, kind: Option<&str>, now: u64) -> Option<Job> {
        let found = ok(match kind {
            Some(k) => self
                .db
                .conn
                .prepare_cached(&format!("{JOB} WHERE leased = 0 AND kind = ?1 AND not_before <= ?2 ORDER BY id LIMIT 1"))
                .and_then(|mut s| s.query_row(params![k, now], job).optional()),
            None => self
                .db
                .conn
                .prepare_cached(&format!("{JOB} WHERE leased = 0 AND not_before <= ?1 ORDER BY id LIMIT 1"))
                .and_then(|mut s| s.query_row(params![now], job).optional()),
        });
        let mut job = found?;
        ok(self.db.conn.prepare_cached("UPDATE jobs SET leased = 1 WHERE id = ?1").and_then(|mut s| s.execute([job.id.0])));
        job.leased = true;
        Some(job)
    }

    fn complete(&mut self, id: JobId) -> PortResult<()> {
        self.set("DELETE FROM jobs WHERE id = ?1 AND leased = 1", id, None)
    }

    fn retry(&mut self, id: JobId, not_before: u64) -> PortResult<()> {
        self.set("UPDATE jobs SET leased = 0, attempts = attempts + 1, not_before = ?2 WHERE id = ?1 AND leased = 1", id, Some(not_before))
    }

    fn pending(&self) -> Vec<Job> {
        let mut s = ok(self.db.conn.prepare_cached(&format!("{JOB} ORDER BY id")));
        ok(s.query_map([], job).and_then(|rows| rows.collect()))
    }

    fn cursor(&self, name: &str) -> Option<u64> {
        ok(self
            .db
            .conn
            .prepare_cached("SELECT value FROM cursors WHERE name = ?1")
            .and_then(|mut s| s.query_row([name], |r| r.get(0)).optional()))
    }

    fn set_cursor(&mut self, name: &str, value: u64) {
        ok(self
            .db
            .conn
            .prepare_cached("INSERT OR REPLACE INTO cursors (name, value) VALUES (?1, ?2)")
            .and_then(|mut s| s.execute(params![name, value])));
    }
}
