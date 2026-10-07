//! Paged reads: their cursors, how long a page may be, and the scans that
//! later pages continue.
//!
//! A cursor is opaque to clients: `v2.` and base64 of the read it continues,
//! the log position its first page read at, and the key of the last item it
//! served. Reads over an index page by the index's key and keep nothing
//! between pages. Reads that compute their whole answer (`query`) or walk
//! as they go (`taint`) keep it in a scan, shared by every actor, which a
//! later page continues.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use taggart_engine::TaintWalk;
use taggart_ports::Seq;
use taggart_wire::{self as wire, Error, ErrorCode, Page, Paged};

/// A page's length when the read does not say.
pub const DEFAULT_LIMIT: usize = 500;
/// The longest page.
pub const MAX_LIMIT: usize = 5_000;

/// How many scans are kept, and for how long after their last page.
const SCANS: usize = 16;
const SCAN_TTL: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Cursor {
    /// The read it continues.
    pub op: String,
    /// Where the first page read; later pages read there too.
    pub as_of: Seq,
    /// The key of the last item served, in the read's order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// How many items the pages so far served.
    #[serde(default)]
    pub served: usize,
    /// The scan a computed read continues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan: Option<String>,
}

impl Cursor {
    pub fn encode(&self) -> String {
        format!("v2.{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).expect("a cursor serializes")))
    }

    /// The key as a number, for reads keyed by one.
    pub fn number(&self) -> Result<Option<u64>, Error> {
        self.key.as_deref().map(|k| k.parse().map_err(|_| Error::bad_request(format!("this cursor's key `{k}` is not a number")))).transpose()
    }
}

/// How many items a page holds.
pub fn limit(page: &Page) -> usize {
    page.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

/// The cursor `page` continues from, for a read of `op`.
pub(crate) fn cursor(page: &Page, op: &str) -> Result<Option<Cursor>, Error> {
    let Some(c) = &page.cursor else { return Ok(None) };
    let Some(body) = c.strip_prefix("v2.") else {
        return Err(Error::bad_request(format!("`{c}` is not a cursor this taggartd reads")).hint(
            "cursors are opaque `v2.` strings; read again from the first page and pass each `next_cursor` back unchanged",
        ));
    };
    let bad = || Error::bad_request(format!("`{c}` is not a cursor")).hint("pass a `next_cursor` from the page before, unchanged");
    let bytes = URL_SAFE_NO_PAD.decode(body).map_err(|_| bad())?;
    let cursor: Cursor = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    if cursor.op != op {
        return Err(Error::bad_request(format!("this cursor continues `{}`, not `{op}`", cursor.op))
            .hint("pass each read's `next_cursor` back to the same read"));
    }
    Ok(Some(cursor))
}

/// A page of keyed items, after the pages `before` served. `more` says
/// whether any item is left after them; the next page starts after the
/// last item's key.
pub(crate) fn keyed<K: ToString, T>(op: &str, at: Seq, before: Option<&Cursor>, items: Vec<(K, T)>, more: bool) -> Paged<T> {
    let served = before.map_or(0, |c| c.served) + items.len();
    let next_cursor = more.then(|| {
        let key = items.last().map(|(k, _)| k.to_string()).or_else(|| before.and_then(|c| c.key.clone()));
        Cursor { op: op.into(), as_of: at, key, served, scan: None }.encode()
    });
    Paged { items: items.into_iter().map(|(_, t)| t).collect(), total: served + usize::from(more), next_cursor, complete: !more }
}

/// A page of a listing the daemon holds whole, in the order of `key`,
/// which names each item by its position and itself. A later page starts
/// after the item its cursor names or, if that is gone, at the first item
/// whose key comes after it.
pub(crate) fn listing<T>(op: &str, at: Seq, page: &Page, items: Vec<T>, key: impl Fn(usize, &T) -> String) -> Result<Paged<T>, Error> {
    let before = cursor(page, op)?;
    let start = match before.as_ref().and_then(|c| c.key.as_deref()) {
        None => 0,
        Some(k) => match items.iter().enumerate().position(|(i, t)| key(i, t) == k) {
            Some(p) => p + 1,
            None => items.iter().enumerate().position(|(i, t)| after(&key(i, t), k)).unwrap_or(items.len()),
        },
    };
    let total = items.len();
    let end = (start + limit(page)).min(total);
    let next_cursor = (end < total).then(|| {
        let at = before.as_ref().map_or(at, |c| c.as_of);
        Cursor { op: op.into(), as_of: at, key: Some(key(end - 1, &items[end - 1])), served: end, scan: None }.encode()
    });
    let items = items.into_iter().skip(start).take(end - start).collect();
    Ok(Paged { items, total, next_cursor, complete: true })
}

/// Whether key `a` comes after `b`: as numbers if both are, else as text.
fn after(a: &str, b: &str) -> bool {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(a), Ok(b)) => a > b,
        _ => a > b,
    }
}

/// What a computed read keeps for its later pages.
pub(crate) enum Body {
    /// A query's rows, all of them.
    Rows(Vec<wire::QueryRow>),
    /// A taint walk, as far as it has gone.
    Taint(Mutex<TaintWalk>),
}

pub(crate) struct Scan {
    pub op: &'static str,
    /// What it scans: the pattern or the selector.
    pub of: String,
    pub as_of: Seq,
    pub body: Body,
}

struct Kept {
    id: String,
    scan: Arc<Scan>,
    used: Instant,
}

static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

/// Keeps a scan for later pages; returns its id. The least recently used
/// goes when too many are kept.
pub(crate) fn keep(scan: Arc<Scan>) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let id = format!("{:x}.{:x}", nanos, NEXT.fetch_add(1, Ordering::Relaxed));
    let mut kept = KEPT.lock().unwrap();
    kept.retain(|k| k.used.elapsed() < SCAN_TTL);
    if kept.len() >= SCANS {
        if let Some(oldest) = kept.iter().enumerate().min_by_key(|(_, k)| k.used).map(|(i, _)| i) {
            kept.remove(oldest);
        }
    }
    kept.push(Kept { id: id.clone(), scan, used: Instant::now() });
    id
}

/// The scan `id`, if it is still kept.
pub(crate) fn kept(id: &str) -> Option<Arc<Scan>> {
    let mut kept = KEPT.lock().unwrap();
    kept.retain(|k| k.used.elapsed() < SCAN_TTL);
    let k = kept.iter_mut().find(|k| k.id == id)?;
    k.used = Instant::now();
    Some(k.scan.clone())
}

/// The scan a later page of `op` over `of` continues: the one its cursor
/// names, or, if that is gone, `start`'s, which must read where the first
/// page did. `None` for a first page.
pub(crate) fn resume(
    before: Option<&Cursor>,
    op: &'static str,
    of: &str,
    head: Seq,
    start: impl FnOnce() -> Result<Body, Error>,
) -> Result<Arc<Scan>, Error> {
    if let Some(c) = before {
        if let Some(scan) = c.scan.as_deref().and_then(kept) {
            if scan.op != op || scan.of != of {
                return Err(Error::bad_request(format!("this cursor continues another `{op}`")).hint("pass each read's `next_cursor` back to the same read"));
            }
            return Ok(scan);
        }
        if c.as_of != head {
            return Err(Error::new(ErrorCode::Stale, format!("the scan this cursor continues is gone, and the store moved on since its first page (from {} to {head})", c.as_of))
                .hint("read again from the first page; a scan is kept 10 minutes after its last page")
                .retryable());
        }
    }
    Ok(Arc::new(Scan { op, of: of.to_string(), as_of: before.map_or(head, |c| c.as_of), body: start()? }))
}
