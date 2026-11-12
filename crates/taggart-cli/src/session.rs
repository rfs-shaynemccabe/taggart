//! A session: a `taggart/1` connection to a store's daemon, or to one in
//! process, and what belongs to the REPL alone: the view it reads in, its
//! marks, the numbered rows of the last listing, the transcript, and the
//! default extractor.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use taggart_daemon::{Local, Options, Service};
use taggart_model::io::RevPoint;
use taggart_model::ClaimId;
use taggart_wire::{
    self as wire, ClaimInput, ClaimRef, Class, Content, ErrorCode, Hello, Note, NoteKind, Outcome, Page, Paged, Reply, Request, Transport,
    View, Welcome,
};

use crate::command::{self, Command, ViewArg};
use crate::input::{self, Block};
use crate::render;

pub const DEFAULT_EXTRACTOR: &str = "extractor:text";

/// How long to wait for a daemon this session starts: `$TAGGARTD_TIMEOUT`
/// seconds, else a minute.
fn daemon_timeout() -> Duration {
    Duration::from_secs(std::env::var("TAGGARTD_TIMEOUT").ok().and_then(|s| s.parse().ok()).unwrap_or(60))
}

/// `taggartd` beside this binary, unless `$TAGGARTD` names another.
fn taggartd() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("TAGGARTD") {
        return Ok(PathBuf::from(p));
    }
    let exe = std::env::current_exe().map_err(|e| format!("finding taggartd: {e}"))?;
    Ok(exe.with_file_name("taggartd"))
}

fn is_hex(s: &str) -> bool {
    s.len() >= 4 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// A reply that is not the one a request expects.
fn unexpected(r: Reply) -> String {
    format!("the daemon answered with an unexpected {r:?}")
}

pub struct Session {
    conn: Box<dyn Transport>,
    welcome: Welcome,
    /// Whether the store is a daemon's, rather than in process.
    daemon: bool,
    /// The source written as.
    source: String,
    view: View,
    /// The view's `as-of` point as it was given: a mark or a number.
    as_of: Option<String>,
    marks: BTreeMap<String, u64>,
    /// The claim each row of the last listing names, if it names one.
    rows: Vec<Option<ClaimId>>,
    transcript: Vec<String>,
    extractor: String,
    /// The notes the current command's requests got.
    notes: Vec<Note>,
    pub quit: bool,
}

impl Session {
    /// Connects to the daemon for `options.store`, starting one if none
    /// is running; or, with no store or with `in_process`, boots the store
    /// in this process. `notice` says what is happening, for the REPL.
    pub fn boot(options: Options, in_process: bool, notice: &dyn Fn(&str)) -> Result<Session, String> {
        let hello = Hello {
            protocol: wire::PROTOCOL.into(),
            client: format!("taggart {}", env!("CARGO_PKG_VERSION")),
            principal: options.owner.clone(),
            tier: Class::Operator,
        };
        let (conn, welcome, daemon): (Box<dyn Transport>, Welcome, bool) = match (&options.store, in_process) {
            (Some(store), false) => {
                notice(&format!("connecting to taggartd for {} (starting it if it is not running)...", store.display()));
                let spawn = wire::Spawn {
                    program: taggartd()?,
                    args: options.flags(),
                    log: wire::paths::log(store),
                    dir: options.root.clone(),
                    timeout: daemon_timeout(),
                };
                let (client, spawned) = wire::connect_or_spawn(store, hello, &spawn)?;
                let welcome = client.welcome.clone();
                if !spawned && welcome.boot != options.boot() {
                    eprintln!(
                        "taggart: note: the running taggartd for {} was booted with {:?}; boot flags apply only when taggart starts the daemon",
                        store.display(),
                        welcome.boot
                    );
                }
                (Box::new(client), welcome, true)
            }
            _ => {
                notice(&format!("building law packages and sources, and booting {}...", taggart_kernel::LABEL));
                let mut local = Local::new(Service::boot(options).map_err(|e| e.to_string())?);
                let welcome = match local.call(Request::Hello(hello))?.into_result() {
                    Ok(Reply::Welcome(w)) => w,
                    Ok(r) => return Err(unexpected(r)),
                    Err(e) => return Err(e.message),
                };
                (Box::new(local), welcome, false)
            }
        };
        Ok(Session {
            conn,
            source: welcome.principal.clone(),
            welcome,
            daemon,
            view: View::default(),
            as_of: None,
            marks: BTreeMap::new(),
            rows: Vec::new(),
            transcript: Vec::new(),
            extractor: DEFAULT_EXTRACTOR.to_string(),
            notes: Vec::new(),
            quit: false,
        })
    }

    pub fn kernel(&self) -> &str {
        &self.welcome.kernel
    }

    pub fn prompt(&self) -> String {
        let mut p = self.source.clone();
        if let Some(b) = &self.view.branch {
            p.push_str(&format!(" on {b}"));
        }
        if let Some(s) = &self.as_of {
            p.push_str(&format!(" as of {s}"));
        }
        p.push_str("> ");
        p
    }

    /// Sends a request; keeps its notes for the end of the command. A paged
    /// read follows its cursors, a page at a time, to the last page.
    /// Answers `request`, following its cursors to the last page, and
    /// waiting for the operation it starts to finish.
    fn call(&mut self, mut request: Request) -> Result<Reply, String> {
        let mut reply = self.call_once(request.clone())?;
        if let Reply::Started(op) = reply {
            return self.wait(op.id);
        }
        while let Some(next) = next_cursor(&reply) {
            let Some(page) = request.page_mut() else { break };
            page.cursor = Some(next);
            let more = self.call_once(request.clone())?;
            if !extend(&mut reply, more) {
                break;
            }
        }
        Ok(reply)
    }

    fn call_once(&mut self, request: Request) -> Result<Reply, String> {
        let mut response = self.conn.call(request)?;
        self.notes.append(&mut response.notes);
        response.into_result().map_err(message)
    }

    /// Polls operation `id` until it finishes: its answer, with the notes
    /// it raised, or why it failed.
    fn wait(&mut self, id: u64) -> Result<Reply, String> {
        let mut pause = Duration::from_millis(2);
        loop {
            let op = match self.call_once(Request::Operation { id })? {
                Reply::Operation(op) => op,
                r => return Err(unexpected(r)),
            };
            if op.status.finished() {
                self.notes.extend(op.notes);
                return match (op.status, op.result, op.error) {
                    (wire::OpStatus::Done, Some(reply), _) => Ok(*reply),
                    (_, _, Some(e)) => Err(message(e)),
                    (status, ..) => Err(format!("operation {id} {}", status.name())),
                };
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(100));
        }
    }

    fn outcomes(&mut self, request: Request) -> Result<Vec<Outcome>, String> {
        match self.call(request)? {
            Reply::Outcomes(os) => Ok(os),
            r => Err(unexpected(r)),
        }
    }

    /// Runs a script, echoing each block as `> ` lines before its output.
    /// Returns the output and how many blocks failed.
    pub fn script(&mut self, path: &Path) -> (String, usize) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => return (format!("error: {}: {e}\n", path.display()), 1),
        };
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let blocks = match input::split(&text) {
            Ok(b) => b,
            Err(e) => return (format!("error: {}: {e}\n", path.display()), 1),
        };
        let mut out = String::new();
        let mut failed = 0;
        for b in blocks {
            for l in b.text().lines() {
                let _ = writeln!(out, "> {l}");
            }
            match self.run(&b, &base) {
                Ok(text) => out.push_str(&text),
                Err(e) => {
                    failed += 1;
                    let _ = writeln!(out, "error: {}:{}: {e}", path.display(), b.line);
                }
            }
            if self.quit {
                break;
            }
        }
        (out, failed)
    }

    /// Runs one block. Paths are relative to `base`.
    pub fn run(&mut self, block: &Block, base: &Path) -> Result<String, String> {
        let cmd = command::parse(block)?;
        self.notes.clear();
        let mut out = String::new();
        let record = self.exec(&cmd, block, base, &mut out)?;
        let notes = std::mem::take(&mut self.notes);
        for n in notes.iter().filter(|n| n.kind != NoteKind::Echo) {
            let _ = writeln!(out, "warning: {}", n.text);
        }
        for n in notes.iter().filter(|n| n.kind == NoteKind::Echo) {
            let _ = writeln!(out, "{}", n.text);
        }
        if let Some(r) = record {
            self.transcript.push(r);
        }
        Ok(out)
    }

    /// How a block is kept in the transcript so it re-runs the same way.
    fn recorded(block: &Block, cmd: &Command) -> String {
        match cmd {
            Command::Commit { content, .. } | Command::Observe { content, .. } | Command::Refresh { content, .. } => {
                format!("{}\n:{{\n{content}\n:}}", block.head.trim())
            }
            Command::Write(text) if text.lines().skip(1).any(|l| !l.starts_with([' ', '\t'])) => {
                format!(":{{\n{text}\n:}}")
            }
            _ => block.text(),
        }
    }

    /// Runs a command. Returns what to keep in the transcript.
    fn exec(&mut self, cmd: &Command, block: &Block, base: &Path, out: &mut String) -> Result<Option<String>, String> {
        let keep = Some(Self::recorded(block, cmd));
        match cmd {
            Command::Help => {
                let width = command::HELP.iter().map(|(u, _)| u.len()).max().unwrap_or(0);
                for (u, d) in command::HELP {
                    let _ = writeln!(out, "  {u:<width$}  {d}");
                }
                return Ok(None);
            }
            Command::Quit => {
                self.quit = true;
                return Ok(None);
            }
            Command::As(s) => {
                self.call(Request::SetPrincipal { principal: s.clone() })?;
                self.source = s.clone();
                let _ = writeln!(out, "writing as {s}");
            }
            Command::Source(f) => {
                let path = base.join(f);
                let (text, failed) = self.script(&path);
                out.push_str(&text);
                if failed > 0 {
                    return Err(format!("{failed} blocks of {} failed", path.display()));
                }
                return Ok(None);
            }
            Command::Transcript(f) => {
                let path = base.join(f);
                let mut text = self.transcript.join("\n\n");
                text.push('\n');
                std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
                let _ = writeln!(out, "saved {} inputs to {}", self.transcript.len(), path.display());
                return Ok(None);
            }
            Command::Reset => {
                self.call(Request::Reset)?;
                self.source = self.welcome.principal.clone();
                self.view = View::default();
                self.as_of = None;
                self.marks.clear();
                self.rows.clear();
                self.transcript.clear();
                self.extractor = DEFAULT_EXTRACTOR.to_string();
                let _ = writeln!(out, "a fresh store");
                return Ok(None);
            }
            Command::Daemon => {
                let head = match self.call(Request::Head)? {
                    Reply::Head { seq } => seq,
                    r => return Err(unexpected(r)),
                };
                let w = &self.welcome;
                let serving = if self.daemon {
                    format!("{} ({}, pid {}), serving {}", w.daemon, w.protocol, w.pid, w.store.as_deref().unwrap_or("(in memory)"))
                } else {
                    format!("no daemon: the store is in this process ({})", w.store.as_deref().unwrap_or("in memory"))
                };
                let _ = writeln!(out, "{serving}");
                let _ = writeln!(out, "{}, law root sha256:{}, head {head}", w.kernel, w.law_root);
                let _ = writeln!(out, "connected as {} at the {} tier", w.principal, w.tier.name());
                let b = &w.boot;
                let _ = writeln!(
                    out,
                    "booted for {} with root {}{}{}{}{}",
                    b.owner,
                    b.root,
                    b.registry.as_ref().map(|r| format!(", registry {r}")).unwrap_or_default(),
                    if b.genesis { "" } else { ", no genesis" },
                    if b.embed { ", embedding" } else { "" },
                    if b.prebuilt { ", prebuilt" } else { "" },
                );
                return Ok(None);
            }
            Command::Shutdown => {
                if !self.daemon {
                    return Err("the store is in this process; there is no daemon to stop".into());
                }
                self.call(Request::Shutdown)?;
                let _ = writeln!(out, "taggartd stopped");
                self.quit = true;
                return Ok(None);
            }
            Command::Write(text) => {
                let os = self.outcomes(Request::Write { claims: vec![ClaimInput::Text(text.clone())], stamp: true, request_key: None })?;
                let rows = os.iter().map(|o| (o.id.clone(), render::outcome(o))).collect();
                self.list(out, rows);
            }
            Command::Retract(r) => {
                let r = r.trim();
                let id = if r.starts_with('%') || is_hex(r) { self.reference(r).ok() } else { None };
                let request = match id {
                    Some(id) => Request::Retract { id: Some(id), claim: None, expect: None, stamp: false, request_key: None },
                    None => Request::Retract { id: None, claim: Some(ClaimInput::Text(r.to_string())), expect: None, stamp: true, request_key: None },
                };
                let os = self.outcomes(request)?;
                let rows = os
                    .iter()
                    .map(|o| {
                        let line = match (&o.submitted, o.is_committed()) {
                            (Some(c), true) => format!("retracted {}", render::claim(c)),
                            _ => render::outcome(o),
                        };
                        (o.id.clone(), line)
                    })
                    .collect();
                self.list(out, rows);
            }
            Command::Install { label, file } => {
                let path = base.join(file);
                let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                let installed = match self.call(Request::Install { label: label.clone(), text, stamp: true })? {
                    Reply::Installed(i) => i,
                    r => return Err(unexpected(r)),
                };
                for nv in &installed.not_vendored {
                    let _ = writeln!(out, "not vendored: {}: {}", nv.law, nv.why);
                }
                let outcomes = &installed.outcomes;
                let committed = outcomes.iter().filter(|o| o.is_committed()).count();
                let _ = writeln!(out, "installed {label}: {committed} of {} claims committed", outcomes.len());
                let mut refused: Vec<(Option<ClaimId>, String)> = Vec::new();
                let mut counts: Vec<usize> = Vec::new();
                for o in outcomes.iter().filter(|o| !o.is_committed()) {
                    let line = render::outcome(o);
                    match refused.iter().position(|(_, l)| *l == line) {
                        Some(i) => counts[i] += 1,
                        None => {
                            refused.push((None, line));
                            counts.push(1);
                        }
                    }
                }
                for ((_, line), n) in refused.iter_mut().zip(counts) {
                    if n > 1 {
                        line.push_str(&format!(" ({n} claims)"));
                    }
                }
                if !refused.is_empty() {
                    self.list(out, refused);
                }
                let abs = std::fs::canonicalize(&path).unwrap_or(path);
                return Ok(Some(format!(":install {label} {}", abs.display())));
            }
            Command::Genesis(p) => {
                let os = self.outcomes(Request::Genesis { principal: p.clone() })?;
                let rows = os.iter().map(|o| (o.id.clone(), render::outcome(o))).collect();
                self.list(out, rows);
            }
            Command::Find { subject, relation, object } => {
                let request = Request::Find {
                    view: self.view.clone(),
                    subject: subject.clone(),
                    relation: relation.clone(),
                    object: self.object(object),
                    page: Page::default(),
                };
                self.claims(request, out)?;
            }
            Command::Get { subject, modality, relation, object } => {
                let request = Request::Get {
                    view: self.view.clone(),
                    subject: subject.clone(),
                    modality: modality.name().to_string(),
                    relation: relation.clone(),
                    object: self.object(object),
                };
                let rows = match self.call(request)? {
                    Reply::Claim(claim) => claim.iter().map(|r| (Some(r.id.clone()), render::resolved(r))).collect(),
                    r => return Err(unexpected(r)),
                };
                self.list(out, rows);
            }
            Command::About(node) => {
                self.claims(Request::About { view: self.view.clone(), node: node.clone(), page: Page::default() }, out)?;
            }
            Command::Why(r) => {
                let id = self.reference(r)?;
                let w = match self.call(Request::Why { claim: ClaimRef::Id(id), stamp: false })? {
                    Reply::Why(w) => w,
                    r => return Err(unexpected(r)),
                };
                let _ = writeln!(out, "{} [{}]", w.text, render::short(&w.id));
                let _ = writeln!(out, "{}", render::why(&w));
            }
            Command::Query(p) => {
                let page = match self.call(Request::Query { pattern: p.clone(), stamp: true, page: Page::default() })? {
                    Reply::Matches(m) => m,
                    r => return Err(unexpected(r)),
                };
                let _ = writeln!(out, "{} match{}", page.total, if page.total == 1 { "" } else { "es" });
                let listed = page
                    .items
                    .iter()
                    .map(|row| {
                        let binds: Vec<String> = row.bindings.iter().map(|(k, v)| format!("?{k} = {v}")).collect();
                        let first = row.claims.first().cloned();
                        let ids: Vec<&str> = row.claims.iter().map(render::short).collect();
                        (first, format!("{}  [{}]", binds.join(", "), ids.join(" ")))
                    })
                    .collect::<Vec<_>>();
                if listed.is_empty() {
                    self.rows.clear();
                } else {
                    self.list(out, listed);
                }
            }
            Command::Rules => self.lines(Request::Rules { page: Page::default() }, out)?,
            Command::Laws => {
                let laws = match self.call(Request::Laws)? {
                    Reply::Laws(l) => l,
                    r => return Err(unexpected(r)),
                };
                let rows = laws
                    .into_iter()
                    .map(|l| {
                        let fp = l.fingerprint.as_deref().map(render::fingerprint).unwrap_or("unpinned");
                        let state = l.error.map(|e| format!(" (unresolved: {e})")).unwrap_or_default();
                        format!("{} on {} @ {fp}{state}", l.label, l.hook)
                    })
                    .collect();
                self.plain(out, rows);
            }
            Command::Warnings => self.lines(Request::Warnings { page: Page::default() }, out)?,
            Command::Held => self.held(Request::Held { page: Page::default() }, out)?,
            Command::Blocked => {
                let rows = match self.call(Request::Blocked)? {
                    Reply::Blocked(b) => b.into_iter().map(|b| format!("#{} on {}", b.proposal, b.law)).collect(),
                    r => return Err(unexpected(r)),
                };
                self.plain(out, rows);
            }
            Command::Review(q) => self.held(Request::ReviewQueue { queue: q.clone(), page: Page::default() }, out)?,
            Command::Closure => self.lines(Request::Closure { page: Page::default() }, out)?,
            Command::Taint(source) => self.claims(Request::Taint { source: source.clone(), page: Page::default() }, out)?,
            Command::Degraded => self.lines(Request::Degraded, out)?,
            Command::Calls => {
                let rows = match self.call(Request::Calls { page: Page::default() })? {
                    Reply::Calls(c) => c.items.iter().map(render::call).collect(),
                    r => return Err(unexpected(r)),
                };
                self.plain(out, rows);
            }
            Command::View(v) => {
                match v {
                    ViewArg::Head => {
                        self.view = View::default();
                        self.as_of = None;
                    }
                    ViewArg::Branch(b) => self.view.branch = Some(b.clone()),
                    ViewArg::AsOf(at) => {
                        let seq = match self.marks.get(at) {
                            Some(s) => *s,
                            None => at.parse().map_err(|_| format!("`{at}` is neither a sequence number nor a mark"))?,
                        };
                        self.view.as_of = Some(seq);
                        self.as_of = Some(at.clone());
                    }
                }
                let _ = writeln!(out, "reading {}", self.describe_view());
            }
            Command::Mark(name) => {
                let seq = match self.call(Request::Head)? {
                    Reply::Head { seq } => seq,
                    r => return Err(unexpected(r)),
                };
                self.marks.insert(name.clone(), seq);
                let _ = writeln!(out, "marked {name}");
            }
            Command::Commit { node, content } => {
                let rev = self.commit(node, content)?;
                let _ = writeln!(out, "recorded {node}@{rev}");
            }
            Command::Snapshot { node, dir } => {
                let path = base.join(dir);
                use taggart_runner::pack;
                let (files, left_out) = pack::snapshot_files(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                let tree = pack::pack_files(&files).map_err(|e| format!("{}: {e}", path.display()))?;
                let rev = self.record(node, Content::from_bytes(tree), false)?;
                let ignored = match left_out {
                    0 => String::new(),
                    n => format!(" ({n} paths left out by {})", pack::SNAPSHOT_IGNORE),
                };
                let _ = writeln!(out, "recorded {node}@{rev}: a tree of {} files{ignored}", files.len());
                let abs = std::fs::canonicalize(&path).unwrap_or(path);
                return Ok(Some(format!(":snapshot {node} {}", abs.display())));
            }
            Command::Extract { extractor, node } => {
                self.report(Request::Extract { extractor: extractor.clone(), node: node.clone() }, out)?;
            }
            Command::Emit { extractor, node } => self.report(Request::Emit { extractor: extractor.clone(), node: node.clone() }, out)?,
            Command::Observe { node, content } => {
                let rev = self.commit(node, content)?;
                let _ = writeln!(out, "recorded {node}@{rev}");
                let extractor = self.extractor.clone();
                self.report(Request::Extract { extractor, node: node.clone() }, out)?;
            }
            Command::Extractor(e) => {
                self.extractor = e.clone();
                let _ = writeln!(out, ":observe runs {e}");
            }
            Command::Sources => {
                let rows = match self.call(Request::Sources)? {
                    Reply::Sources(s) => s.iter().map(render::source).collect(),
                    r => return Err(unexpected(r)),
                };
                self.plain(out, rows);
            }
            Command::Root(None) => {
                let root = match self.call(Request::Root { label: None })? {
                    Reply::Root(r) => r,
                    r => return Err(unexpected(r)),
                };
                let _ = writeln!(out, "law root sha256:{}", root.hash);
                let _ = writeln!(out, "{} laws; {} roots in the chain", root.leaves.len(), root.chain);
                let rows = root.leaves.iter().map(render::leaf).collect();
                self.plain(out, rows);
            }
            Command::Root(Some(label)) => {
                let p = match self.call(Request::Root { label: Some(label.clone()) })? {
                    Reply::Proof(p) => p,
                    r => return Err(unexpected(r)),
                };
                let _ = writeln!(out, "{label} is leaf {} of {} in law root sha256:{}", p.index + 1, p.size, p.root);
                let _ = writeln!(out, "leaf {}", render::leaf(&p.leaf));
                for (i, h) in p.path.iter().enumerate() {
                    let _ = writeln!(out, "  {} sha256:{h}", i + 1);
                }
                let _ = writeln!(out, "{}", if p.verified { "the proof verifies" } else { "the proof does not verify" });
            }
            Command::Resolve { package, export, range } => {
                let pin = match self.call(Request::ResolvePin { package: package.clone(), export: export.clone(), range: range.clone() })? {
                    Reply::Pin(p) => p,
                    r => return Err(unexpected(r)),
                };
                if let Some(label) = pin.accepted_by {
                    let _ = writeln!(out, "{label} accepts it, and so does every law that requires something of it");
                }
                let _ = writeln!(out, "{}", pin.pin);
            }
            Command::Ref { name, heads } => {
                let points = heads.iter().map(|(n, r)| RevPoint::new(n.as_str(), r.as_str())).collect();
                self.call(Request::SetRef { name: name.clone(), heads: points })?;
                let at: Vec<String> = heads.iter().map(|(n, r)| format!("{n}@{r}")).collect();
                let _ = writeln!(out, "{name} is at {}", at.join(" "));
            }
            Command::Log(n) => {
                let entries = match self.call(Request::Log { tail: Some(n.unwrap_or(20)), page: Page::default() })? {
                    Reply::Log(l) => l.items,
                    r => return Err(unexpected(r)),
                };
                for e in &entries {
                    let _ = writeln!(out, "{}", render::record(e));
                }
            }
            Command::Retain => {
                let swept = match self.call(Request::Retain)? {
                    Reply::Swept(s) => s,
                    r => return Err(unexpected(r)),
                };
                let points = |ps: &[RevPoint]| {
                    if ps.is_empty() {
                        "(none)".to_string()
                    } else {
                        ps.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(" ")
                    }
                };
                let _ = writeln!(out, "kept {}", points(&swept.kept));
                let _ = writeln!(out, "evicted {}", points(&swept.evicted));
            }
            Command::Replay => {
                let replayed = match self.call(Request::Replay)? {
                    Reply::Replayed(r) => r,
                    r => return Err(unexpected(r)),
                };
                for u in &replayed.unreplayable {
                    let _ = writeln!(out, "unreplayable: {u}");
                }
                if replayed.mismatches.is_empty() {
                    let _ = writeln!(out, "replay reproduces the store: every claim's series, supports and intervals match");
                } else {
                    for m in &replayed.mismatches {
                        let _ = writeln!(out, "mismatch: {m}");
                    }
                }
            }
            Command::Background(inner) => {
                let request = match &**inner {
                    Command::Extract { extractor, node } => Request::Extract { extractor: extractor.clone(), node: node.clone() },
                    Command::Jobs => Request::RunJobs,
                    Command::Retain => Request::Retain,
                    Command::Replay => Request::Replay,
                    Command::Reindex => Request::Reindex,
                    c => return Err(format!("{c:?} is not an operation")),
                };
                let op = match self.call_once(request)? {
                    Reply::Started(op) => op,
                    r => return Err(unexpected(r)),
                };
                let _ = writeln!(out, "started {}", render::op(&op));
                return Ok(None);
            }
            Command::Ops => {
                let rows = match self.call(Request::Operations { page: Page::default() })? {
                    Reply::Operations(p) => p.items.iter().map(render::op).collect(),
                    r => return Err(unexpected(r)),
                };
                self.plain(out, rows);
                return Ok(None);
            }
            Command::Op(id) | Command::Pause(id) | Command::Resume(id) | Command::Cancel(id) => {
                let id = *id;
                let request = match cmd {
                    Command::Op(_) => Request::Operation { id },
                    Command::Pause(_) => Request::Pause { id },
                    Command::Resume(_) => Request::Resume { id },
                    _ => Request::Cancel { id },
                };
                let op = match self.call_once(request)? {
                    Reply::Operation(op) => op,
                    r => return Err(unexpected(r)),
                };
                let _ = writeln!(out, "{}", render::op(&op));
                for n in &op.notes {
                    let _ = writeln!(out, "   {}: {}", if n.kind == NoteKind::Echo { "echo" } else { "warning" }, n.text);
                }
                if let Some(e) = &op.error {
                    let _ = writeln!(out, "   error: {}", message(e.clone()));
                }
                if let Some(r) = &op.result {
                    let _ = writeln!(out, "   {}", render::answer(r));
                }
                return Ok(None);
            }
            Command::Tick(n) => {
                self.call(Request::Tick { ticks: *n })?;
                let _ = writeln!(out, "the clock advanced {n}");
            }
            Command::Jobs => {
                let os = self.outcomes(Request::RunJobs)?;
                let rows: Vec<_> = os.iter().map(|o| (o.id.clone(), render::outcome(o))).collect();
                let _ = writeln!(out, "{} proposals from jobs", rows.len());
                if !rows.is_empty() {
                    self.list(out, rows);
                }
            }
            Command::Settle { session, scope } => {
                let os = self.outcomes(Request::Settle { session: session.clone(), scope: scope.clone() })?;
                let rows = os.iter().map(|o| (o.id.clone(), render::outcome(o))).collect();
                self.list(out, rows);
            }
            Command::Attach { producer, fingerprint, template } => {
                self.call(Request::AttachEcho { producer: producer.clone(), fingerprint: fingerprint.clone(), template: template.clone() })?;
                let _ = writeln!(out, "attached {producer}");
            }
            Command::Detach(p) => {
                let detached = match self.call(Request::Detach { producer: p.clone() })? {
                    Reply::Detached { detached } => detached,
                    r => return Err(unexpected(r)),
                };
                let _ = writeln!(out, "{}", if detached { format!("detached {p}") } else { format!("{p} is not attached") });
            }
            Command::Deliveries(p) => {
                let rows = match self.call(Request::Deliveries { producer: p.clone(), page: Page::default() })? {
                    Reply::Deliveries(d) => d.items.iter().map(|d| (Some(d.id.clone()), render::delivery(d))).collect(),
                    r => return Err(unexpected(r)),
                };
                self.list(out, rows);
            }
            Command::Fresh(node) => {
                let (f, contract) = self.freshness(node)?;
                let _ = writeln!(out, "{}", render::freshness(&f));
                if let Some(c) = contract {
                    let _ = writeln!(out, "{}", render::contract(&c));
                }
            }
            Command::Stale => {
                let rows = match self.call(Request::Stale { page: Page::default() })? {
                    Reply::Stale(s) => s.items.iter().map(render::stale).collect(),
                    r => return Err(unexpected(r)),
                };
                self.plain(out, rows);
            }
            Command::Search { k, types, text } => {
                let rows = match self.call(Request::Search { text: text.clone(), k: *k, types: types.clone() })? {
                    Reply::Hits(hits) => hits.iter().map(render::hit).collect(),
                    r => return Err(unexpected(r)),
                };
                self.plain(out, rows);
            }
            Command::Reindex => {
                let indexed = match self.call(Request::Reindex)? {
                    Reply::Indexed(i) => i,
                    r => return Err(unexpected(r)),
                };
                let _ = writeln!(out, "{}", render::answer(&Reply::Indexed(indexed.clone())));
                for f in &indexed.failed {
                    let _ = writeln!(out, "   not indexed: {f}");
                }
            }
            Command::Refresh { node, basis, content } => {
                let basis = match basis.as_str() {
                    "-" => self.freshness(node)?.0.basis,
                    b => b.to_string(),
                };
                let os = self.outcomes(Request::Refresh { node: node.clone(), basis, content: Content::Text(content.clone()), request_key: None })?;
                let rows = os.iter().map(|o| (o.id.clone(), render::outcome(o))).collect();
                self.list(out, rows);
            }
        }
        Ok(keep)
    }

    fn freshness(&mut self, node: &str) -> Result<(taggart_model::query::FreshnessInfo, Option<wire::Contract>), String> {
        match self.call(Request::Freshness { node: node.to_string() })? {
            Reply::Freshness { freshness, contract } => Ok((freshness, contract)),
            r => Err(unexpected(r)),
        }
    }

    /// Lists the claims a read returns.
    fn claims(&mut self, request: Request, out: &mut String) -> Result<(), String> {
        let rows = match self.call(request)? {
            Reply::Claims(page) => page.items.iter().map(|r| (Some(r.id.clone()), render::resolved(r))).collect(),
            r => return Err(unexpected(r)),
        };
        self.list(out, rows);
        Ok(())
    }

    fn lines(&mut self, request: Request, out: &mut String) -> Result<(), String> {
        match self.call(request)? {
            Reply::Lines(l) => self.plain(out, l.items),
            r => return Err(unexpected(r)),
        }
        Ok(())
    }

    fn held(&mut self, request: Request, out: &mut String) -> Result<(), String> {
        let rows = match self.call(request)? {
            Reply::Held(h) => h.items.iter().map(|h| (None, render::held(h))).collect(),
            r => return Err(unexpected(r)),
        };
        self.list(out, rows);
        Ok(())
    }

    fn report(&mut self, request: Request, out: &mut String) -> Result<(), String> {
        let report = match self.call(request)? {
            Reply::Report(r) => r,
            r => return Err(unexpected(r)),
        };
        let mut rows: Vec<_> = report.outcomes.iter().map(|o| (o.id.clone(), render::outcome(o))).collect();
        rows.extend(report.retracted.iter().map(|o| {
            let line = match (&o.claim, o.is_committed()) {
                (Some(c), true) => format!("no longer emitted: {}", render::claim(c)),
                _ => render::outcome(o),
            };
            (o.id.clone(), line)
        }));
        let _ = writeln!(out, "{} on {}@{}:", report.extractor, report.node, report.rev);
        self.list(out, rows);
        Ok(())
    }

    fn describe_view(&self) -> String {
        match (&self.view.branch, &self.as_of) {
            (None, None) => "the head".into(),
            (Some(b), None) => format!("branch {b}"),
            (None, Some(s)) => format!("as of {s}"),
            (Some(b), Some(s)) => format!("branch {b} as of {s}"),
        }
    }

    /// Prints numbered rows and makes them the rows `%N` names.
    fn list(&mut self, out: &mut String, rows: Vec<(Option<ClaimId>, String)>) {
        if rows.is_empty() {
            let _ = writeln!(out, "(none)");
        }
        for (i, (_, text)) in rows.iter().enumerate() {
            let _ = writeln!(out, "%{} {text}", i + 1);
        }
        self.rows = rows.into_iter().map(|(id, _)| id).collect();
    }

    fn plain(&mut self, out: &mut String, rows: Vec<String>) {
        self.list(out, rows.into_iter().map(|r| (None, r)).collect());
    }

    /// An object as `find` keys it: a quoted or backticked literal is its text.
    fn object(&self, o: &str) -> String {
        let quoted = |q: char| o.len() >= 2 && o.starts_with(q) && o.ends_with(q);
        if quoted('"') || quoted('`') {
            o[1..o.len() - 1].to_string()
        } else {
            o.to_string()
        }
    }

    /// `%N`, a claim-id prefix, or claim text of a live claim, as a full id.
    fn reference(&mut self, r: &str) -> Result<ClaimId, String> {
        let r = r.trim();
        if let Some(n) = r.strip_prefix('%') {
            let n: usize = n.parse().map_err(|_| format!("`{r}` is not a row"))?;
            return match self.rows.get(n.wrapping_sub(1)) {
                Some(Some(id)) => Ok(id.clone()),
                Some(None) => Err(format!("row {n} names no claim")),
                None => Err(format!("the last listing has no row {n}")),
            };
        }
        if is_hex(r) {
            let mut response =
                self.conn.call(Request::Lookup { view: View::default(), claim: ClaimRef::Prefix(r.to_string()), stamp: false })?;
            self.notes.append(&mut response.notes);
            match response.into_result() {
                Ok(Reply::Found(f)) => return Ok(f.id),
                Ok(other) => return Err(unexpected(other)),
                Err(e) if e.code == ErrorCode::NotFound => {}
                Err(e) => {
                    let mut m = e.message;
                    for c in &e.candidates {
                        m.push_str(&format!("\n  {} {}", render::short(&c.id), c.text));
                    }
                    return Err(m);
                }
            }
        }
        match self.call(Request::Lookup { view: self.view.clone(), claim: ClaimRef::Text(r.to_string()), stamp: true })? {
            Reply::Found(f) => Ok(f.id),
            other => Err(unexpected(other)),
        }
    }

    fn commit(&mut self, node: &str, content: &str) -> Result<String, String> {
        self.record(node, Content::Text(content.to_string()), true)
    }

    /// Records the next revision of `node` (r1, r2, ...).
    fn record(&mut self, node: &str, content: Content, stamp: bool) -> Result<String, String> {
        let content = if content.len() > taggart_wire::CHUNK { self.chunked(&content.bytes()?)? } else { content };
        match self.call(Request::RecordRevision { node: node.to_string(), rev: None, content, stamp })? {
            Reply::Recorded(r) => Ok(r.rev),
            r => Err(unexpected(r)),
        }
    }

    /// Puts `bytes` to the daemon a chunk at a time: content that names them.
    fn chunked(&mut self, bytes: &[u8]) -> Result<Content, String> {
        let mut shas = Vec::new();
        for part in bytes.chunks(taggart_wire::CHUNK) {
            match self.call(Request::PutChunk { content: Content::from_bytes(part.to_vec()) })? {
                Reply::Chunk { sha256, .. } => shas.push(sha256),
                r => return Err(unexpected(r)),
            }
        }
        Ok(Content::Chunks(shas))
    }

    pub fn base_dir() -> PathBuf {
        std::env::current_dir().unwrap_or_default()
    }
}

/// Where a paged reply goes on, if it does.
/// An error's message, with the candidates of an ambiguous reference.
fn message(e: wire::Error) -> String {
    let mut m = e.message;
    for c in &e.candidates {
        m.push_str(&format!("\n  {} {}", render::short(&c.id), c.text));
    }
    m
}

fn next_cursor(reply: &Reply) -> Option<String> {
    match reply {
        Reply::Claims(p) => p.next_cursor.clone(),
        Reply::Lines(p) => p.next_cursor.clone(),
        Reply::Held(p) => p.next_cursor.clone(),
        Reply::Suggestions(p) => p.next_cursor.clone(),
        Reply::Matches(p) => p.next_cursor.clone(),
        Reply::Calls(p) => p.next_cursor.clone(),
        Reply::Log(p) => p.next_cursor.clone(),
        Reply::Deliveries(p) => p.next_cursor.clone(),
        Reply::Stale(p) => p.next_cursor.clone(),
        Reply::Operations(p) => p.next_cursor.clone(),
        _ => None,
    }
}

/// Adds the next page of a paged reply to the pages before it; false if
/// it is not the same kind of page.
fn extend(acc: &mut Reply, next: Reply) -> bool {
    fn join<T>(acc: &mut Paged<T>, next: Paged<T>) -> bool {
        acc.items.extend(next.items);
        (acc.total, acc.next_cursor, acc.complete) = (next.total, next.next_cursor, next.complete);
        true
    }
    match (acc, next) {
        (Reply::Claims(a), Reply::Claims(n)) => join(a, n),
        (Reply::Lines(a), Reply::Lines(n)) => join(a, n),
        (Reply::Held(a), Reply::Held(n)) => join(a, n),
        (Reply::Suggestions(a), Reply::Suggestions(n)) => join(a, n),
        (Reply::Matches(a), Reply::Matches(n)) => join(a, n),
        (Reply::Calls(a), Reply::Calls(n)) => join(a, n),
        (Reply::Log(a), Reply::Log(n)) => join(a, n),
        (Reply::Deliveries(a), Reply::Deliveries(n)) => join(a, n),
        (Reply::Stale(a), Reply::Stale(n)) => join(a, n),
        (Reply::Operations(a), Reply::Operations(n)) => join(a, n),
        _ => false,
    }
}
