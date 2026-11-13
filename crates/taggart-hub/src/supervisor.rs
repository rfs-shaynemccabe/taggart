//! Runs each store's `taggartd` under `litestream replicate -exec`, started
//! when the store is first used and stopped when it has gone unused.
//!
//! A store's files live in `DATA/stores/<id>/`: `store.db`, Litestream's
//! generated `litestream.yml`, and `litestream.log` with both processes'
//! output. Before a start, the database is restored from the replica if it
//! is missing. A store that is not being created boots with
//! `--no-genesis`, and one whose database and replica are both missing is
//! not booted at all: an empty store is never mistaken for a lost one.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taggart_wire::{paths, Class, Client, Hello};

use crate::api::{Store, StoreStatus};
use crate::config::{Config, Taggartd, HUB_PRINCIPAL};

/// How long a store's processes get to stop before they are killed.
const STOP_GRACE: Duration = Duration::from_secs(30);

/// The longest a failed store waits before it is started again.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// A run this long resets a store's failures.
const HEALTHY_RUN: Duration = Duration::from_secs(60);

enum State {
    Stopped,
    Running { child: Child, started: Instant, last_used: Instant },
    /// Not started again before `until`.
    Failed { until: Instant, why: String },
}

struct Slot {
    state: Mutex<State>,
    /// Failures in a row, for the backoff.
    failures: AtomicU32,
    /// Sessions bound to the store; a held store is never idle.
    holders: AtomicUsize,
}

impl Slot {
    fn new() -> Slot {
        Slot { state: Mutex::new(State::Stopped), failures: AtomicU32::new(0), holders: AtomicUsize::new(0) }
    }

    /// The backoff after one more failure.
    fn failed(&self) -> Duration {
        let n = self.failures.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            return Duration::ZERO;
        }
        Duration::from_secs(1u64 << (n - 1).min(6)).min(MAX_BACKOFF)
    }
}

pub struct Supervisor {
    config: Arc<Config>,
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

/// Keeps a store from being stopped as idle while it lives.
pub struct Hold {
    slot: Arc<Slot>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.slot.holders.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Supervisor {
    pub fn new(config: Arc<Config>) -> Supervisor {
        Supervisor { config, slots: Mutex::new(HashMap::new()) }
    }

    fn slot(&self, id: &str) -> Arc<Slot> {
        self.slots.lock().expect("the slots' lock").entry(id.to_string()).or_insert_with(|| Arc::new(Slot::new())).clone()
    }

    fn slots(&self) -> Vec<(String, Arc<Slot>)> {
        self.slots.lock().expect("the slots' lock").iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    pub fn dir(&self, id: &str) -> PathBuf {
        self.config.data.join("stores").join(id)
    }

    /// The store's database file.
    pub fn db(&self, id: &str) -> PathBuf {
        self.dir(id).join("store.db")
    }

    fn litestream_config(&self, id: &str) -> PathBuf {
        self.dir(id).join("litestream.yml")
    }

    pub fn log(&self, id: &str) -> PathBuf {
        self.dir(id).join("litestream.log")
    }

    pub fn replica_url(&self, id: &str) -> String {
        format!("{}/{id}", self.config.replica)
    }

    /// Starts the store if it is not running, and counts this as a use.
    /// Returns its database file, which names its daemon's socket.
    pub fn ensure(&self, store: &Store) -> Result<PathBuf, String> {
        let slot = self.slot(&store.id);
        let mut state = slot.state.lock().expect("a slot's lock");
        if let State::Running { child, started, last_used } = &mut *state {
            match child.try_wait() {
                Ok(None) => {
                    *last_used = Instant::now();
                    return Ok(self.db(&store.id));
                }
                Ok(Some(status)) => {
                    let ran = started.elapsed();
                    eprintln!("taggart-hub: {}: litestream exited ({status}) after {ran:?}{}", store.id, tail(&self.log(&store.id)));
                    if ran >= HEALTHY_RUN {
                        slot.failures.store(0, Ordering::SeqCst);
                    }
                    let until = Instant::now() + slot.failed();
                    *state = State::Failed { until, why: format!("{} stopped unexpectedly ({status})", store.id) };
                }
                Err(e) => return Err(format!("{}: {e}", store.id)),
            }
        }
        if let State::Failed { until, why } = &*state {
            if Instant::now() < *until {
                return Err(format!("{why}; it is started again in {:?}", until.saturating_duration_since(Instant::now())));
            }
        }
        self.make_room(&store.id)?;
        match self.start(store) {
            Ok(child) => {
                let now = Instant::now();
                *state = State::Running { child, started: now, last_used: now };
                Ok(self.db(&store.id))
            }
            Err(why) => {
                let until = Instant::now() + slot.failed();
                *state = State::Failed { until, why: why.clone() };
                Err(why)
            }
        }
    }

    /// Counts a use of the store, if it is running.
    pub fn touch(&self, id: &str) {
        if let Some(slot) = self.slots.lock().expect("the slots' lock").get(id).cloned() {
            if let Ok(mut state) = slot.state.try_lock() {
                if let State::Running { last_used, .. } = &mut *state {
                    *last_used = Instant::now();
                }
            }
        }
    }

    pub fn hold(&self, id: &str) -> Hold {
        let slot = self.slot(id);
        slot.holders.fetch_add(1, Ordering::SeqCst);
        Hold { slot }
    }

    pub fn running(&self, id: &str) -> bool {
        let Some(slot) = self.slots.lock().expect("the slots' lock").get(id).cloned() else { return false };
        let mut state = slot.state.lock().expect("a slot's lock");
        match &mut *state {
            State::Running { child, .. } => matches!(child.try_wait(), Ok(None)),
            _ => false,
        }
    }

    /// Stops the store if it is running.
    pub fn stop(&self, id: &str) {
        let Some(slot) = self.slots.lock().expect("the slots' lock").get(id).cloned() else { return };
        let mut state = slot.state.lock().expect("a slot's lock");
        if let State::Running { child, .. } = &mut *state {
            stop(child);
            eprintln!("taggart-hub: {id}: stopped");
        }
        *state = State::Stopped;
    }

    /// Stops every running store, in parallel.
    pub fn shutdown(&self) {
        std::thread::scope(|s| {
            for (id, _) in self.slots() {
                s.spawn(move || self.stop(&id));
            }
        });
    }

    /// Stops the stores unused for the idle time and held by no session.
    pub fn stop_idle(&self) {
        for (id, slot) in self.slots() {
            if slot.holders.load(Ordering::SeqCst) > 0 {
                continue;
            }
            let Ok(mut state) = slot.state.try_lock() else { continue };
            if let State::Running { child, last_used, .. } = &mut *state {
                if last_used.elapsed() >= self.config.idle_stop {
                    stop(child);
                    *state = State::Stopped;
                    eprintln!("taggart-hub: {id}: stopped after {:?} unused", self.config.idle_stop);
                }
            }
        }
    }

    /// Stops the least recently used store no session holds when as many
    /// as may run are running.
    fn make_room(&self, starting: &str) -> Result<(), String> {
        let mut running = Vec::new();
        for (id, slot) in self.slots() {
            if id == starting {
                continue;
            }
            let Ok(mut state) = slot.state.try_lock() else {
                // Busy: starting, or being stopped; count it as running.
                running.push((id, None));
                continue;
            };
            if let State::Running { child, last_used, .. } = &mut *state {
                if matches!(child.try_wait(), Ok(None)) {
                    let idle = slot.holders.load(Ordering::SeqCst) == 0;
                    running.push((id.clone(), idle.then_some(*last_used)));
                }
            }
        }
        if running.len() < self.config.max_running {
            return Ok(());
        }
        let lru = running.iter().filter_map(|(id, used)| used.map(|u| (u, id))).min().map(|(_, id)| id.clone());
        match lru {
            Some(id) => {
                eprintln!("taggart-hub: {id}: stopped to make room for {starting}");
                self.stop(&id);
                Ok(())
            }
            None => Err(format!("{} stores are running, the most the hub runs, and every one is in use", self.config.max_running)),
        }
    }

    fn write_litestream_config(&self, id: &str) -> Result<PathBuf, String> {
        let dir = self.dir(id);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = self.litestream_config(id);
        let text = format!(
            "# Written by taggart-hub for the store {id}.\ndbs:\n  - path: {}\n    replica:\n      url: {}\n",
            yaml_string(&self.db(id).display().to_string()),
            yaml_string(&self.replica_url(id)),
        );
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(path)
    }

    /// Restores the store's database from its replica if the database is
    /// missing, to `out` when given. Returns whether there is one now.
    fn restore(&self, id: &str, out: Option<&Path>) -> Result<bool, String> {
        let config = self.write_litestream_config(id)?;
        let db = self.db(id);
        let mut cmd = Command::new(&self.config.litestream);
        cmd.arg("restore").arg("-config").arg(&config).args(["-if-db-not-exists", "-if-replica-exists"]);
        if let Some(o) = out {
            cmd.arg("-o").arg(o);
        }
        cmd.arg(&db);
        let output = cmd.output().map_err(|e| format!("running {}: {e}", self.config.litestream.display()))?;
        append(&self.log(id), &output.stdout);
        append(&self.log(id), &output.stderr);
        if !output.status.success() {
            return Err(format!(
                "restoring {id} from {} failed ({}): {}",
                self.replica_url(id),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(out.unwrap_or(&db).exists())
    }

    /// The program and arguments that run `taggartd`.
    fn taggartd(&self) -> Result<(PathBuf, Vec<String>), String> {
        match &self.config.taggartd {
            Taggartd::Path(p) => Ok((p.clone(), Vec::new())),
            Taggartd::Hub(p) => Ok((p.clone(), vec!["taggartd".into()])),
        }
    }

    fn taggartd_args(&self, db: &Path, genesis: bool) -> Vec<String> {
        let c = &self.config;
        let mut args = vec!["--store".into(), db.display().to_string(), "--owner".into(), HUB_PRINCIPAL.into()];
        args.extend(["--root".into(), c.root.display().to_string(), "--idle-timeout".into(), "0".into()]);
        if !genesis {
            args.push("--no-genesis".into());
        }
        if let Some(r) = &c.law_registry {
            args.extend(["--registry".into(), r.clone()]);
        }
        if c.embed {
            args.push("--embed".into());
        }
        if c.prebuilt {
            args.push("--prebuilt".into());
        }
        args
    }

    /// What a daemon needs in its environment to authenticate to the
    /// CodeArtifact domain, and only there.
    fn registry_token_env(&self) -> Vec<(&'static str, String)> {
        match &self.config.codeartifact {
            Some(domain) => vec![
                ("TAGGART_REGISTRY_TOKEN_FILE", crate::codeartifact::token_file(&self.config.data).display().to_string()),
                ("TAGGART_REGISTRY_TOKEN_HOSTS", domain.host.clone()),
            ],
            None => Vec::new(),
        }
    }

    fn start(&self, store: &Store) -> Result<Child, String> {
        let id = &store.id;
        let creating = store.status == StoreStatus::Creating;
        let restored = self.restore(id, None)?;
        if !restored && !creating {
            return Err(format!(
                "{id} is {} but neither its database nor a replica at {} exists; it is not booted empty, since genesis runs only while a store is being created",
                status_name(store.status),
                self.replica_url(id)
            ));
        }
        let db = self.db(id);
        let (program, mut args) = self.taggartd()?;
        args.extend(self.taggartd_args(&db, creating));
        let exec = std::iter::once(program.display().to_string()).chain(args).map(|a| shell_quote(&a)).collect::<Vec<_>>().join(" ");
        let log = self.log(id);
        let out = OpenOptions::new().create(true).append(true).open(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let mut child = Command::new(&self.config.litestream)
            .arg("replicate")
            .arg("-config")
            .arg(self.litestream_config(id))
            .arg("-exec")
            .arg(&exec)
            .envs(self.registry_token_env())
            .current_dir(&self.config.root)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("starting {}: {e}", self.config.litestream.display()))?;
        eprintln!("taggart-hub: {id}: started litestream {} replicating to {}", child.id(), self.replica_url(id));
        if let Err(e) = wait_for_daemon(&db, &mut child, self.config.start_timeout, &log) {
            stop(&mut child);
            return Err(format!("{id}: {e}"));
        }
        Ok(child)
    }

    /// A throwaway copy of the store, restored from its replica, for trying
    /// what a change would do. It has no replica of its own.
    pub fn scratch(&self, store: &Store) -> Result<Scratch, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = self.config.data.join("scratch").join(format!("{}-{}-{}", store.id, std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let db = dir.join("store.db");
        let restored = self.restore(&store.id, Some(&db))?;
        let (program, mut args) = self.taggartd()?;
        args.extend(self.taggartd_args(&db, !restored));
        let log = dir.join("taggartd.log");
        let out = OpenOptions::new().create(true).append(true).open(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let child = Command::new(program)
            .args(args)
            .envs(self.registry_token_env())
            .current_dir(&self.config.root)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("starting taggartd: {e}"))?;
        let mut scratch = Scratch { child, dir, db };
        wait_for_daemon(&scratch.db, &mut scratch.child, self.config.start_timeout, &log).map_err(|e| format!("a scratch copy of {}: {e}", store.id))?;
        Ok(scratch)
    }

    /// When Litestream last wrote the store's replica, from its log.
    pub fn last_sync(&self, id: &str) -> Option<u64> {
        let text = std::fs::read_to_string(self.log(id)).ok()?;
        text.lines().rev().filter(|l| is_sync_line(l)).find_map(log_time)
    }
}

/// A scratch store's daemon; stopped and removed when dropped.
pub struct Scratch {
    child: Child,
    dir: PathBuf,
    db: PathBuf,
}

impl Scratch {
    pub fn db(&self) -> &Path {
        &self.db
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        stop(&mut self.child);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn status_name(s: StoreStatus) -> &'static str {
    match s {
        StoreStatus::Creating => "being created",
        StoreStatus::Active => "active",
        StoreStatus::Failed => "failed",
    }
}

/// Waits until the daemon for `db` answers `hello`, or `child` exits.
fn wait_for_daemon(db: &Path, child: &mut Child, timeout: Duration, log: &Path) -> Result<(), String> {
    let socket = paths::socket(db).map_err(|e| format!("the socket for {}: {e}", db.display()))?;
    let deadline = Instant::now() + timeout;
    let mut pause = Duration::from_millis(20);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("it exited ({status}) before its daemon listened{}", tail(log)));
        }
        let hello = Hello { protocol: taggart_wire::PROTOCOL.into(), client: "taggart-hub".into(), principal: HUB_PRINCIPAL.into(), tier: Class::Read };
        if Client::connect(&socket, hello).is_ok() {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!("its daemon did not listen within {timeout:?}{}", tail(log)));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(250));
    }
}

/// SIGTERM, then SIGKILL to the process group if it does not exit in time.
fn stop(child: &mut Child) -> Option<ExitStatus> {
    if let Ok(Some(s)) = child.try_wait() {
        return Some(s);
    }
    let pid = child.id() as libc::pid_t;
    // SAFETY: kill has no memory-safety preconditions; the pid is our child's.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let deadline = Instant::now() + STOP_GRACE;
    while Instant::now() < deadline {
        if let Ok(Some(s)) = child.try_wait() {
            return Some(s);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    // SAFETY: as above; the child leads its own process group.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    child.wait().ok()
}

fn append(log: &Path, bytes: &[u8]) {
    use std::io::Write;
    if bytes.is_empty() {
        return;
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log) {
        let _ = f.write_all(bytes);
    }
}

/// The end of a log, to say why something did not come up.
fn tail(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let last = lines[lines.len().saturating_sub(8)..].join("\n  ");
    if last.is_empty() {
        String::new()
    } else {
        format!("; {} ends:\n  {last}", log.display())
    }
}

/// A word for `-exec`, which Litestream splits as a shell would.
fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@,+".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn yaml_string(s: &str) -> String {
    serde_json::to_string(s).expect("a string serializes")
}

fn is_sync_line(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    (l.contains("sync") || l.contains("ltx") || l.contains("snapshot")) && !l.contains("level=error")
}

/// The `time=` of a Litestream log line, in seconds since the epoch.
fn log_time(line: &str) -> Option<u64> {
    let t = line.split_whitespace().find_map(|w| w.strip_prefix("time="))?;
    parse_rfc3339(t.trim_matches('"'))
}

/// `YYYY-MM-DDTHH:MM:SS[.fff](Z|±HH:MM)` in seconds since the epoch.
fn parse_rfc3339(s: &str) -> Option<u64> {
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    let rest = s.get(19..)?;
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match rest {
        "Z" | "" => 0,
        o if o.len() == 6 => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            sign * (o.get(1..3)?.parse::<i64>().ok()? * 3600 + o.get(4..6)?.parse::<i64>().ok()? * 60)
        }
        _ => return None,
    };
    // Days from the civil date (Howard Hinnant's algorithm).
    let (y, m) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + h * 3600 + mi * 60 + sec - offset).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_words_are_quoted_for_a_shell() {
        assert_eq!(shell_quote("/opt/taggart/taggartd"), "/opt/taggart/taggartd");
        assert_eq!(shell_quote("/a dir/x"), "'/a dir/x'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn log_times_are_read() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-11-12T17:30:05.353Z"), Some(1794504605));
        assert_eq!(parse_rfc3339("2026-11-12T18:30:05+01:00"), Some(1794504605));
        assert_eq!(log_time(r#"time=2026-11-12T17:30:05.353Z level=INFO msg="sync" db=/x"#), Some(1794504605));
        assert_eq!(parse_rfc3339("yesterday"), None);
    }

    #[test]
    fn backoff_grows_and_is_capped() {
        let s = Slot::new();
        let waits: Vec<u64> = (0..10).map(|_| s.failed().as_secs()).collect();
        assert_eq!(waits, [0, 1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }
}
