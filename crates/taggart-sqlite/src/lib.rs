//! The SQLite backend (ARCHITECTURE section 10.1, D10).
//!
//! Every port works on one connection to one file in WAL mode, inside a
//! transaction that is open whenever the engine works: [`Backend::sync`]
//! commits it and opens the next, so what the engine wrote between two syncs
//! becomes durable together or not at all. A writer with nothing to do
//! [`Sqlite::release`]s the write lock the transaction holds, so another
//! process may write the file (Litestream records its position and
//! checkpoints so), and [`Sqlite::resume`]s before it works again. Facts, the projection, and the log's revisions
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

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Once;

use rusqlite::{params, Connection, OptionalExtension};
use taggart_model::ClaimId;
use taggart_ports::{Backend, PortResult, Seq, Stores};

pub use blobs::SqliteBlobs;
pub use facts::SqliteFacts;
pub use index::SqliteIndex;
pub use log::SqliteLog;
pub use projection::SqliteProjection;
pub use queue::SqliteQueue;
pub use state::SqliteState;

const SCHEMA: &str = include_str!("../schema.sql");
const SCHEMA_VERSION: i64 = 3;

/// How long the writer waits for the write lock another process holds.
const WRITER_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How a store is opened.
#[derive(Clone, Debug)]
pub struct SqliteOptions {
    /// How many reads and writes through the cached ports an entry stays
    /// cached without being touched. The default is where the bench stops
    /// getting faster (ARCHITECTURE section 10.1).
    pub cache_window: u64,
}

impl Default for SqliteOptions {
    fn default() -> Self {
        SqliteOptions { cache_window: 1 << 16 }
    }
}

pub struct Sqlite;

/// What [`Sqlite::on_commit`] calls: the head, and the claims written.
pub type CommitHook = Box<dyn FnMut(Seq, Vec<ClaimId>)>;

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

    fn abandon(stores: Stores<Self>) {
        stores.log.db.abandon();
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

    /// Opens the store at `path` to read beside the process that writes it.
    /// The connection is `query_only`, and holds no transaction until
    /// [`Sqlite::begin_read`]: each read sees the snapshot its transaction
    /// began at, which WAL keeps while the writer commits.
    pub fn open_reader(path: impl AsRef<Path>, options: SqliteOptions) -> Result<Stores<Sqlite>, String> {
        register_vec();
        let conn = Connection::open(path.as_ref()).map_err(|e| format!("{}: {e}", path.as_ref().display()))?;
        let db = Rc::new(Db::reader(conn, &options)?);
        Ok(Sqlite::over(db))
    }

    /// Calls `hook` after each commit with the log's head and the claims
    /// the commit wrote: their facts, assertions, supports (with the
    /// premises they name), liveness, or continuity. A reader beside the
    /// writer forgets what it cached of them.
    pub fn on_commit(stores: &Stores<Sqlite>, hook: CommitHook) {
        let db = &stores.log.db;
        db.touched.borrow_mut().get_or_insert_with(Vec::new);
        *db.hook.borrow_mut() = Some(hook);
    }

    /// Ends a reader's transaction, if one is open, and begins the next at
    /// the latest commit. Returns the log's head in that snapshot.
    pub fn begin_read(stores: &Stores<Sqlite>) -> Seq {
        let db = &stores.log.db;
        if !db.conn.is_autocommit() {
            ok(db.conn.execute_batch("COMMIT;"));
        }
        ok(db.conn.execute_batch("BEGIN;"));
        ok(db.conn.query_row("SELECT coalesce(max(seq), 0) FROM log", [], |r| r.get(0)))
    }

    /// Commits the writer's transaction and opens none, so the write lock
    /// is free until [`Sqlite::resume`]. Only between syncs: nothing may
    /// be written until then.
    pub fn release(stores: &Stores<Sqlite>) {
        stores.log.db.commit();
    }

    /// Opens the writer's transaction again after [`Sqlite::release`],
    /// waiting out another process's write.
    pub fn resume(stores: &Stores<Sqlite>) {
        stores.log.db.begin();
    }

    /// Ends a reader's transaction, so the writer may checkpoint past it.
    pub fn end_read(stores: &Stores<Sqlite>) {
        let db = &stores.log.db;
        if !db.conn.is_autocommit() {
            ok(db.conn.execute_batch("COMMIT;"));
        }
    }

    /// Brings a reader's caches to the snapshot [`Sqlite::begin_read`] began:
    /// what is cached of the `touched` claims goes, with the lists that hold
    /// them, and each port's generation moves on. `None` drops every cache.
    pub fn refresh(stores: &mut Stores<Sqlite>, touched: Option<&[ClaimId]>) {
        stores.log.refresh();
        stores.facts.refresh(touched);
        stores.projection.refresh(touched);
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
        Ok(Sqlite::over(Rc::new(Db::new(conn, options)?)))
    }

    fn over(db: Rc<Db>) -> Stores<Sqlite> {
        Stores {
            log: SqliteLog::new(db.clone()),
            facts: SqliteFacts::new(db.clone()),
            projection: SqliteProjection::new(db.clone()),
            index: SqliteIndex::new(db.clone()),
            queue: SqliteQueue::new(db.clone()),
            blobs: SqliteBlobs::new(db.clone()),
            state: SqliteState::new(db),
        }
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

/// Version 2 to 3: `blobs` becomes a rowid table, its rows and pins kept.
/// Rebuilding a referenced table needs foreign keys off, which only takes
/// effect outside a transaction.
fn migrate_blobs(conn: &Connection) -> Result<(), String> {
    let fail = |e: rusqlite::Error| format!("migrating the store to schema version 3: {e}");
    conn.pragma_update(None, "foreign_keys", "OFF").map_err(fail)?;
    conn.execute_batch(
        "BEGIN;
         CREATE TABLE blobs_v3 (hash TEXT PRIMARY KEY, size INTEGER NOT NULL, bytes BLOB);
         INSERT INTO blobs_v3 (hash, size, bytes) SELECT hash, size, bytes FROM blobs;
         DROP TABLE blobs;
         ALTER TABLE blobs_v3 RENAME TO blobs;",
    )
    .map_err(fail)?;
    let dangling: i64 = conn.query_row("SELECT count(*) FROM pragma_foreign_key_check('blob_pins')", [], |r| r.get(0)).map_err(fail)?;
    if dangling > 0 {
        let _ = conn.execute_batch("ROLLBACK;");
        return Err(format!("migrating the store to schema version 3: {dangling} blob pins name no blob"));
    }
    conn.execute_batch("PRAGMA user_version = 3; COMMIT;").map_err(fail)?;
    conn.pragma_update(None, "foreign_keys", "ON").map_err(fail)
}

/// The connection every port shares, and the access clock of the caches.
pub(crate) struct Db {
    pub conn: Connection,
    abandoned: Cell<bool>,
    epoch: Cell<u64>,
    pub window: u64,
    /// The claims written since the last commit, once [`Sqlite::on_commit`] asks.
    touched: RefCell<Option<Vec<ClaimId>>>,
    hook: RefCell<Option<CommitHook>>,
}

impl Db {
    fn new(conn: Connection, options: &SqliteOptions) -> Result<Db, String> {
        let fail = |e: rusqlite::Error| e.to_string();
        conn.pragma_update(None, "journal_mode", "WAL").map_err(fail)?;
        conn.pragma_update(None, "synchronous", "NORMAL").map_err(fail)?;
        conn.pragma_update(None, "foreign_keys", "ON").map_err(fail)?;
        conn.busy_timeout(WRITER_BUSY_TIMEOUT).map_err(fail)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(fail)?;
        match version {
            0 => {
                conn.execute_batch(&format!("BEGIN; {SCHEMA} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;")).map_err(fail)?;
                let vec: String = conn.query_row("SELECT vec_version()", [], |r| r.get(0)).map_err(fail)?;
                conn.execute("INSERT INTO meta (key, value) VALUES ('sqlite-vec', ?1)", params![vec]).map_err(fail)?;
            }
            2 => migrate_blobs(&conn)?,
            SCHEMA_VERSION => {}
            v => {
                return Err(format!(
                    "the store has schema version {v}; this build reads version {SCHEMA_VERSION}: rebuild it from its sources"
                ))
            }
        }
        conn.execute_batch("BEGIN IMMEDIATE; UPDATE jobs SET leased = 0 WHERE leased = 1;").map_err(fail)?;
        Ok(Db::over(conn, options))
    }

    fn over(conn: Connection, options: &SqliteOptions) -> Db {
        Db { conn, abandoned: Cell::new(false), epoch: Cell::new(0), window: options.cache_window.max(1), touched: RefCell::new(None), hook: RefCell::new(None) }
    }

    /// A connection that only reads a store its writer keeps current.
    fn reader(conn: Connection, options: &SqliteOptions) -> Result<Db, String> {
        let fail = |e: rusqlite::Error| e.to_string();
        conn.pragma_update(None, "query_only", "ON").map_err(fail)?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(fail)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(fail)?;
        if version != SCHEMA_VERSION {
            return Err(format!("the store has schema version {version}; a reader reads version {SCHEMA_VERSION}, after its writer migrates it"));
        }
        Ok(Db::over(conn, options))
    }

    /// Records that a write touched `id`, when touches are tracked.
    pub fn touch(&self, id: &ClaimId) {
        if let Some(t) = self.touched.borrow_mut().as_mut() {
            t.push(id.clone());
        }
    }

    /// Commits the open transaction and opens the next.
    fn sync(&self) {
        self.commit();
        self.begin();
    }

    /// Commits the open transaction, if there is one.
    fn commit(&self) {
        if self.conn.is_autocommit() {
            return;
        }
        ok(self.conn.execute_batch("COMMIT;"));
        if let Some(hook) = self.hook.borrow_mut().as_mut() {
            let head: Seq = ok(self.conn.query_row("SELECT coalesce(max(seq), 0) FROM log", [], |r| r.get(0)));
            let mut touched = self.touched.borrow_mut().as_mut().map(std::mem::take).unwrap_or_default();
            touched.sort();
            touched.dedup();
            hook(head, touched);
        }
    }

    /// Opens a transaction holding the write lock, if none is open.
    fn begin(&self) {
        if self.conn.is_autocommit() {
            ok(self.conn.execute_batch("BEGIN IMMEDIATE;"));
        }
    }

    fn abandon(&self) {
        if !self.abandoned.replace(true) && !self.conn.is_autocommit() {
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
        if !self.abandoned.get() && !self.conn.is_autocommit() {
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
