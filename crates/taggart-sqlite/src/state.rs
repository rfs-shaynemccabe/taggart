use std::rc::Rc;

use rusqlite::{params, OptionalExtension};
use taggart_ports::StatePort;

use crate::{ok, Db};

pub struct SqliteState {
    db: Rc<Db>,
}

impl SqliteState {
    pub(crate) fn new(db: Rc<Db>) -> SqliteState {
        SqliteState { db }
    }
}

impl StatePort for SqliteState {
    fn put(&mut self, table: &str, key: &str, value: Option<Vec<u8>>) {
        ok(match value {
            Some(v) => self
                .db
                .conn
                .prepare_cached("INSERT OR REPLACE INTO engine_state (tbl, key, value) VALUES (?1, ?2, ?3)")
                .and_then(|mut s| s.execute(params![table, key, v])),
            None => self
                .db
                .conn
                .prepare_cached("DELETE FROM engine_state WHERE tbl = ?1 AND key = ?2")
                .and_then(|mut s| s.execute([table, key])),
        });
    }

    fn get(&self, table: &str, key: &str) -> Option<Vec<u8>> {
        ok(self
            .db
            .conn
            .prepare_cached("SELECT value FROM engine_state WHERE tbl = ?1 AND key = ?2")
            .and_then(|mut s| s.query_row([table, key], |r| r.get(0)).optional()))
    }

    fn load(&self, table: &str) -> Vec<(String, Vec<u8>)> {
        let mut s = ok(self.db.conn.prepare_cached("SELECT key, value FROM engine_state WHERE tbl = ?1 ORDER BY key"));
        ok(s.query_map([table], |r| Ok((r.get(0)?, r.get(1)?))).and_then(|rows| rows.collect()))
    }
}
