use std::rc::Rc;

use rusqlite::{params, OptionalExtension};
use taggart_model::sha256_hex;
use taggart_ports::{BlobPort, PortError, PortResult};

use crate::{ok, Db};

pub struct SqliteBlobs {
    db: Rc<Db>,
}

impl SqliteBlobs {
    pub(crate) fn new(db: Rc<Db>) -> SqliteBlobs {
        SqliteBlobs { db }
    }

    /// Whether a row exists, and whether it still has its bytes. `typeof`
    /// reads the column's type without loading the bytes.
    fn row(&self, hash: &str) -> Option<bool> {
        ok(self
            .db
            .conn
            .prepare_cached("SELECT typeof(bytes) <> 'null' FROM blobs WHERE hash = ?1")
            .and_then(|mut s| s.query_row([hash], |r| r.get(0)).optional()))
    }
}

impl BlobPort for SqliteBlobs {
    fn put(&mut self, bytes: Vec<u8>) -> String {
        let hash = sha256_hex(&bytes);
        if self.row(&hash) != Some(true) {
            ok(self
                .db
                .conn
                .prepare_cached("INSERT OR REPLACE INTO blobs (hash, size, bytes) VALUES (?1, ?2, ?3)")
                .and_then(|mut s| s.execute(params![hash, bytes.len() as i64, bytes])));
        }
        hash
    }

    fn get(&self, hash: &str) -> Option<Vec<u8>> {
        ok(self
            .db
            .conn
            .prepare_cached("SELECT bytes FROM blobs WHERE hash = ?1 AND bytes IS NOT NULL")
            .and_then(|mut s| s.query_row([hash], |r| r.get(0)).optional()))
    }

    fn has(&self, hash: &str) -> bool {
        self.row(hash) == Some(true)
    }

    fn pin(&mut self, hash: &str, by: &str) -> PortResult<()> {
        // `blob_pins.hash` references `blobs`, so the insert's own foreign key check finds the row.
        let inserted = self
            .db
            .conn
            .prepare_cached("INSERT OR IGNORE INTO blob_pins (hash, by) VALUES (?1, ?2)")
            .and_then(|mut s| s.execute([hash, by]));
        match inserted {
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY => {
                Err(PortError::UnknownBlob(hash.to_string()))
            }
            inserted => {
                ok(inserted);
                Ok(())
            }
        }
    }

    fn unpin(&mut self, hash: &str, by: &str) {
        ok(self
            .db
            .conn
            .prepare_cached("DELETE FROM blob_pins WHERE hash = ?1 AND by = ?2")
            .and_then(|mut s| s.execute([hash, by])));
    }

    fn evict(&mut self, hash: &str) -> PortResult<()> {
        let by: Option<String> = ok(self
            .db
            .conn
            .prepare_cached("SELECT by FROM blob_pins WHERE hash = ?1 ORDER BY by LIMIT 1")
            .and_then(|mut s| s.query_row([hash], |r| r.get(0)).optional()));
        if let Some(by) = by {
            return Err(PortError::Pinned { hash: hash.to_string(), by });
        }
        if self.row(hash).is_none() {
            return Err(PortError::UnknownBlob(hash.to_string()));
        }
        ok(self.db.conn.prepare_cached("UPDATE blobs SET bytes = NULL WHERE hash = ?1").and_then(|mut s| s.execute([hash])));
        Ok(())
    }
}
