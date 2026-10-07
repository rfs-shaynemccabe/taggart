//! The dialect of a live store, read through its `taggartd`. The server
//! only reads: it connects at the read tier and never starts a daemon.

use std::collections::BTreeSet;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lsp_types::Url;
use taggart_wire::{paths, Checked, Class, Client, Hello, Page, Reply, Request, Transport, View};

use crate::analysis::{self, Kind};
use crate::dialect::Dialect;

/// Where the store's dialect is served, as claim text.
pub const STORE_URI: &str = "taggart:/store.tg";

/// How often the store's head is read, at most.
const POLL: Duration = Duration::from_secs(2);
/// How often a daemon that was not there is looked for again.
const RETRY: Duration = Duration::from_secs(30);
/// How long an answer may take before the daemon counts as gone.
const TIMEOUT: Duration = Duration::from_secs(10);
/// How many claims about one declared name are read.
const ABOUT_LIMIT: usize = 1000;

/// The declarations the dialect is read from, by the names they declare.
const DECLARED: &[&str] = &[
    "?n MUST IS Relation",
    "?n MUST IS Attribute",
    "?n MUST IS Type",
    "?n MUST ALIAS ?m",
    "?n MUST RENAMED-TO ?m",
    "?m MUST DEPRECATES ?n",
];

pub struct Live {
    store: Option<PathBuf>,
    roots: Vec<PathBuf>,
    conn: Option<Conn>,
    last_try: Instant,
    last_poll: Instant,
    offline: bool,
}

struct Conn {
    client: Client,
    store: String,
    owner: String,
    head: u64,
    dialect: Dialect,
    text: String,
}

impl Live {
    /// Connects to the daemon serving `store`, or without one to a daemon
    /// already serving a store inside `roots`.
    pub fn new(store: Option<&Path>, roots: &[PathBuf]) -> Live {
        let mut live = Live {
            store: store.map(Path::to_path_buf),
            roots: roots.to_vec(),
            conn: None,
            last_try: Instant::now(),
            last_poll: Instant::now(),
            offline: false,
        };
        live.connect();
        live
    }

    /// One that never looks for a daemon.
    pub fn offline() -> Live {
        Live { store: None, roots: Vec::new(), conn: None, last_try: Instant::now(), last_poll: Instant::now(), offline: true }
    }

    pub fn dialect(&self) -> Option<&Dialect> {
        self.conn.as_ref().map(|c| &c.dialect)
    }

    /// The store's dialect as claim text, served at [`STORE_URI`].
    pub fn text(&self) -> Option<&str> {
        self.conn.as_ref().map(|c| c.text.as_str())
    }

    /// Who writes when a session has not said `:as`.
    pub fn owner(&self) -> Option<&str> {
        self.conn.as_ref().map(|c| c.owner.as_str())
    }

    pub fn describe(&self) -> String {
        match (&self.conn, &self.store) {
            _ if self.offline => "the workspace's .tg files, offline".into(),
            (Some(c), _) => format!("the dialect of {} at seq {}, through taggartd", c.store, c.head),
            (None, Some(s)) => format!("no taggartd is serving {}; the workspace's .tg files", s.display()),
            (None, None) => "the workspace's .tg files; no taggartd is serving a store in the workspace".into(),
        }
    }

    /// Reads the head at most every [`POLL`], and the dialect again when
    /// the head has moved; looks for a daemon every [`RETRY`] while there
    /// is none. True when the dialect changed, or the daemon came or went.
    pub fn refresh(&mut self) -> bool {
        let Some(conn) = self.conn.as_mut() else {
            return !self.offline && self.last_try.elapsed() >= RETRY && self.connect();
        };
        if self.last_poll.elapsed() < POLL {
            return false;
        }
        self.last_poll = Instant::now();
        match head(&mut conn.client) {
            Some(h) if h == conn.head => false,
            Some(_) => {
                match read(&mut conn.client) {
                    Some((dialect, text, head)) => (conn.dialect, conn.text, conn.head) = (dialect, text, head),
                    None => self.conn = None,
                }
                true
            }
            None => {
                self.conn = None;
                true
            }
        }
    }

    fn connect(&mut self) -> bool {
        self.last_try = Instant::now();
        let client = match &self.store {
            Some(store) => paths::socket(store).ok().and_then(|s| connect(&s)),
            None => discover(&self.roots),
        };
        let Some(mut client) = client else { return false };
        let Some((dialect, text, head)) = read(&mut client) else { return false };
        let store = client.welcome.store.clone().unwrap_or_else(|| "a store in memory".into());
        let owner = client.welcome.boot.owner.clone();
        self.conn = Some(Conn { client, store, owner, head, dialect, text });
        true
    }

    /// What writing each claim in `text` as `principal` would get.
    pub fn check(&mut self, text: &str, principal: Option<&str>) -> Option<Vec<Checked>> {
        let conn = self.conn.as_mut()?;
        let request = Request::Check { text: text.into(), principal: principal.map(str::to_string), stamp: false };
        match conn.client.call(request) {
            Ok(r) => match r.into_result() {
                Ok(Reply::Checked(v)) => Some(v),
                _ => None,
            },
            Err(_) => {
                self.conn = None;
                None
            }
        }
    }
}

fn hello() -> Hello {
    Hello {
        protocol: taggart_wire::PROTOCOL.into(),
        client: format!("taggart-ls {}", env!("CARGO_PKG_VERSION")),
        principal: "agent:taggart-ls".into(),
        tier: Class::Read,
    }
}

fn connect(socket: &Path) -> Option<Client> {
    let stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    Client::over(stream, hello()).ok()
}

/// A daemon already serving a store inside one of `roots`.
fn discover(roots: &[PathBuf]) -> Option<Client> {
    let dir = paths::runtime_dir().ok()?;
    let mut sockets: Vec<PathBuf> =
        std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "sock")).collect();
    sockets.sort();
    sockets.into_iter().filter_map(|s| connect(&s)).find(|c| {
        let store = c.welcome.store.as_deref().map(Path::new);
        store.is_some_and(|s| roots.iter().any(|r| s.starts_with(r)))
    })
}

fn call(client: &mut Client, request: Request) -> Option<Reply> {
    client.call(request).ok()?.into_result().ok()
}

fn head(client: &mut Client) -> Option<u64> {
    match call(client, Request::Head)? {
        Reply::Head { seq } => Some(seq),
        _ => None,
    }
}

/// The store's dialect: what it says about each name it declares, printed
/// as claim text and read the way a dialect file is.
fn read(client: &mut Client) -> Option<(Dialect, String, u64)> {
    let head = head(client)?;
    let mut names = BTreeSet::new();
    for pattern in DECLARED {
        let mut cursor = None;
        loop {
            let page = Page { limit: None, cursor };
            let Reply::Matches(page) = call(client, Request::Query { pattern: pattern.to_string(), stamp: false, page })? else {
                return None;
            };
            names.extend(page.items.into_iter().flat_map(|row| row.bindings.into_values()));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
    }
    let mut text = String::new();
    for name in names {
        let page = Page { limit: Some(ABOUT_LIMIT), cursor: None };
        let view = View { branch: None, as_of: Some(head) };
        let Reply::Claims(page) = call(client, Request::About { view, node: name.clone(), page })? else { return None };
        for r in page.items.into_iter().filter(|r| r.claim.subject_id() == name) {
            text.push_str(&taggart_syntax::print::claim(&r.claim));
            text.push('\n');
        }
    }
    let uri = Url::parse(STORE_URI).expect("a valid URI");
    Some((analysis::declarations(Kind::Claims, &uri, &text), text, head))
}
