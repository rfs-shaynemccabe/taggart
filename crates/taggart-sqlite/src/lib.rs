//! The SQLite backend (README section 10.1, D10).
//!
//! Every port works on one connection to one file in WAL mode, inside a
//! transaction that is always open: [`Backend::sync`] commits it and opens
//! the next, so what the engine wrote between two syncs becomes durable
//! together or not at all. Facts, the projection, and the log's revisions
//! read through an access-epoch cache ([`cache`]); the rest of the log,
//! blobs, the queue, and state read SQL directly. The vector index uses
//! sqlite-vec, compiled in.

mod blobs;
mod cache;
mod facts;
mod index;
mod log;
mod projection;
mod queue;
mod state;

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Once;

use rusqlite::{params, Connection, OptionalExtension};
use taggart_ports::{Backend, PortResult, Stores};

pub use blobs::SqliteBlobs;
pub use facts::SqliteFacts;
pub use index::SqliteIndex;
pub use log::SqliteLog;
pub use projection::SqliteProjection;
pub use queue::SqliteQueue;
pub use state::SqliteState;

const SCHEMA: &str = include_str!("../schema.sql");
const SCHEMA_VERSION: i64 = 1;

/// How a store is opened.
#[derive(Clone, Debug)]
pub struct SqliteOptions {
    /// How many reads and writes through the cached ports an entry stays
    /// cached without being touched. The default is where the bench stops
    /// getting faster (README section 10.1).
    pub cache_window: u64,
}

impl Default for SqliteOptions {
    fn default() -> Self {
        SqliteOptions { cache_window: 1 << 16 }
    }
}

pub struct Sqlite;

impl Backend for Sqlite {
    type Log = SqliteLog;
    type Facts = SqliteFacts;
    type Projection = SqliteProjection;
    type Index = SqliteIndex;
    type Queue = SqliteQueue;
    type Blobs = SqliteBlobs;
    type State = SqliteState;

    const DURABLE: bool = true;

    /// A fresh store in an in-memory database.
    fn open() -> Stores<Self> {
        register_vec();
        let conn = Connection::open_in_memory().expect("opening an in-memory database");
        Sqlite::stores(conn, &SqliteOptions::default()).expect("creating the schema")
    }

    fn sync(stores: &mut Stores<Self>) -> PortResult<()> {
        stores.log.db.sync();
        Ok(())
    }
}

impl Sqlite {
    /// Opens the store at `path`, creating it if it does not exist. Jobs
    /// leased when the store was last closed go back to the queue.
    pub fn open_path(path: impl AsRef<Path>, options: SqliteOptions) -> Result<Stores<Sqlite>, String> {
        register_vec();
        let conn = Connection::open(path.as_ref()).map_err(|e| format!("{}: {e}", path.as_ref().display()))?;
        Sqlite::stores(conn, &options)
    }

    /// Drops everything written since the last sync and closes the store,
    /// as a crash would.
    pub fn abandon(stores: Stores<Sqlite>) {
        stores.log.db.abandon();
    }

    /// Deletes the store at `path`, with its WAL files. No store may be open
    /// on it.
    pub fn remove(path: impl AsRef<Path>) -> std::io::Result<()> {
        let path = path.as_ref();
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.as_os_str().to_owned();
            p.push(suffix);
            match std::fs::remove_file(&p) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// How many log, facts, and projection entries are cached now.
    pub fn cached(stores: &Stores<Sqlite>) -> usize {
        stores.log.cached() + stores.facts.cached() + stores.projection.cached()
    }

    fn stores(conn: Connection, options: &SqliteOptions) -> Result<Stores<Sqlite>, String> {
        let db = Rc::new(Db::new(conn, options)?);
        Ok(Stores {
            log: SqliteLog::new(db.clone()),
            facts: SqliteFacts::new(db.clone()),
            projection: SqliteProjection::new(db.clone()),
            index: SqliteIndex::new(db.clone()),
            queue: SqliteQueue::new(db.clone()),
            blobs: SqliteBlobs::new(db.clone()),
            state: SqliteState::new(db),
        })
    }
}

/// Registers sqlite-vec with every connection opened after it, so it must
/// run before a connection opens.
fn register_vec() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        type Init = unsafe extern "C" fn(
            *mut rusqlite::ffi::sqlite3,
            *mut *mut std::os::raw::c_char,
            *const rusqlite::ffi::sqlite3_api_routines,
        ) -> std::os::raw::c_int;
        let init = std::mem::transmute::<*const (), Init>(sqlite_vec::sqlite3_vec_init as *const ());
        rusqlite::ffi::sqlite3_auto_extension(Some(init));
    });
}

/// The connection every port shares, and the access clock of the caches.
pub(crate) struct Db {
    pub conn: Connection,
    abandoned: Cell<bool>,
    epoch: Cell<u64>,
    pub window: u64,
}

impl Db {
    fn new(conn: Connection, options: &SqliteOptions) -> Result<Db, String> {
        let fail = |e: rusqlite::Error| e.to_string();
        conn.pragma_update(None, "journal_mode", "WAL").map_err(fail)?;
        conn.pragma_update(None, "synchronous", "NORMAL").map_err(fail)?;
        conn.pragma_update(None, "foreign_keys", "ON").map_err(fail)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(fail)?;
        match version {
            0 => {
                conn.execute_batch(&format!("BEGIN; {SCHEMA} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;")).map_err(fail)?;
                let vec: String = conn.query_row("SELECT vec_version()", [], |r| r.get(0)).map_err(fail)?;
                conn.execute("INSERT INTO meta (key, value) VALUES ('sqlite-vec', ?1)", params![vec]).map_err(fail)?;
            }
            SCHEMA_VERSION => {}
            v => return Err(format!("the store has schema version {v}; this build reads version {SCHEMA_VERSION}")),
        }
        conn.execute_batch("BEGIN IMMEDIATE; UPDATE jobs SET leased = 0 WHERE leased = 1;").map_err(fail)?;
        Ok(Db { conn, abandoned: Cell::new(false), epoch: Cell::new(0), window: options.cache_window.max(1) })
    }

    /// Commits the open transaction and opens the next.
    fn sync(&self) {
        ok(self.conn.execute_batch("COMMIT; BEGIN IMMEDIATE;"));
    }

    fn abandon(&self) {
        if !self.abandoned.replace(true) {
            ok(self.conn.execute_batch("ROLLBACK;"));
        }
    }

    /// Counts one access through a cached port; returns the new epoch.
    pub fn tick(&self) -> u64 {
        let e = self.epoch.get() + 1;
        self.epoch.set(e);
        e
    }

    /// The id's interned integer, adding it if it is new.
    pub fn intern(&self, hex: &str) -> i64 {
        ok(self.conn.prepare_cached("INSERT OR IGNORE INTO ids (hex) VALUES (?1)").and_then(|mut s| s.execute([hex])));
        ok(self.conn.prepare_cached("SELECT n FROM ids WHERE hex = ?1").and_then(|mut s| s.query_row([hex], |r| r.get(0))))
    }

    /// The id's interned integer, if it has one.
    pub fn lookup(&self, hex: &str) -> Option<i64> {
        ok(self
            .conn
            .prepare_cached("SELECT n FROM ids WHERE hex = ?1")
            .and_then(|mut s| s.query_row([hex], |r| r.get(0)).optional()))
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        if !self.abandoned.get() {
            let _ = self.conn.execute_batch("COMMIT;");
        }
    }
}

/// Storage failures are not recoverable here: the engine's ports are
/// infallible for reads, and a failed write would leave it inconsistent.
pub(crate) fn ok<T>(r: rusqlite::Result<T>) -> T {
    r.unwrap_or_else(|e| panic!("sqlite: {e}"))
}

pub(crate) fn encode<T: serde::Serialize>(value: &T) -> Vec<u8> {
    taggart_model::codec::encode(value)
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> T {
    taggart_model::codec::decode(bytes).unwrap_or_else(|e| panic!("sqlite: a stored record does not decode: {e}"))
}
