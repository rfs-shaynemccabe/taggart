//! A blocking client over a store's socket, and starting the store's
//! daemon when none is running.

use std::ffi::OsString;
use std::io::{self, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::request::{Hello, Request};
use crate::response::{Reply, Response, Welcome};
use crate::{decode_response, encode_request, paths, read_frame};

/// `taggartd`'s exit status when another daemon already holds the store.
pub const LOCKED_EXIT: i32 = 3;

/// How soon a daemon that lost the lock is started again.
const RESTART: Duration = Duration::from_secs(1);

/// Something that answers requests: a socket, or a daemon in process.
pub trait Transport {
    fn call(&mut self, request: Request) -> Result<Response, String>;

    /// Calls, and when the request starts an operation, polls it until it
    /// finishes: the response is then the operation's answer, or why it
    /// failed, with the notes it raised.
    fn call_finished(&mut self, request: Request) -> Result<Response, String> {
        let started = self.call(request)?;
        let Some(crate::Reply::Started(op)) = &started.result else { return Ok(started) };
        let (id, mut notes) = (op.id, started.notes.clone());
        let mut pause = Duration::from_millis(1);
        loop {
            let mut polled = self.call(Request::Operation { id })?;
            notes.append(&mut polled.notes);
            let op = match polled.result {
                Some(crate::Reply::Operation(op)) if op.status.finished() => op,
                Some(crate::Reply::Operation(_)) => {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(Duration::from_millis(100));
                    continue;
                }
                _ => return Ok(polled),
            };
            notes.extend(op.notes);
            let mut done = match (op.status, op.result, op.error) {
                (crate::OpStatus::Done, Some(reply), _) => Response::ok(started.id, *reply),
                (_, _, Some(e)) => Response::err(started.id, e),
                (status, ..) => Response::err(started.id, crate::Error::engine(format!("operation {id} was {}", status.name()))),
            };
            done.notes = notes;
            return Ok(done);
        }
    }
}

pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
    pub welcome: Welcome,
}

impl Client {
    /// Connects and says hello.
    pub fn connect(socket: &Path, hello: Hello) -> Result<Client, String> {
        let stream = UnixStream::connect(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
        Client::over(stream, hello)
    }

    /// Says hello over a connected stream.
    pub fn over(stream: UnixStream, hello: Hello) -> Result<Client, String> {
        let writer = stream.try_clone().map_err(|e| e.to_string())?;
        let mut c = Client { reader: BufReader::new(stream), writer, next: 1, welcome: placeholder() };
        match c.call(Request::Hello(hello))?.into_result() {
            Ok(Reply::Welcome(w)) => c.welcome = w,
            Ok(other) => return Err(format!("the daemon answered hello with {other:?}")),
            Err(e) => return Err(e.message),
        }
        Ok(c)
    }
}

fn placeholder() -> Welcome {
    Welcome {
        protocol: String::new(),
        daemon: String::new(),
        pid: 0,
        tier: crate::Class::Read,
        principal: String::new(),
        store: None,
        kernel: String::new(),
        law_root: String::new(),
        head: 0,
        boot: Default::default(),
    }
}

impl Transport for Client {
    fn call(&mut self, request: Request) -> Result<Response, String> {
        let id = self.next;
        self.next += 1;
        let mut line = encode_request(id, &request);
        line.push('\n');
        self.writer.write_all(line.as_bytes()).and_then(|_| self.writer.flush()).map_err(|e| format!("the daemon went away: {e}"))?;
        loop {
            let line = read_frame(&mut self.reader)
                .map_err(|e| format!("the daemon went away: {e}"))?
                .ok_or("the daemon closed the connection")?;
            let response = decode_response(&line)?;
            if response.id == id || response.id == 0 {
                return Ok(response);
            }
        }
    }
}

/// How to start a store's daemon.
#[derive(Clone, Debug)]
pub struct Spawn {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Where it logs.
    pub log: PathBuf,
    /// Its working directory.
    pub dir: PathBuf,
    /// How long to wait for it to answer.
    pub timeout: Duration,
}

/// Whether a failed connect means nobody is listening.
fn nobody_listening(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
}

/// Connects to the store's daemon, starting one with `spawn` if nobody is
/// listening. Returns the client and whether this call started the daemon.
/// If another client starts one at the same time, the daemon that loses
/// the store's lock exits, and both clients reach the one that won. A
/// daemon that is stopping holds the lock a moment after its socket goes,
/// so one that loses the lock to nobody listening is started again.
pub fn connect_or_spawn(store: &Path, hello: Hello, spawn: &Spawn) -> Result<(Client, bool), String> {
    let socket = paths::socket(store).map_err(|e| format!("the socket for {}: {e}", store.display()))?;
    match UnixStream::connect(&socket) {
        Ok(s) => return Ok((Client::over(s, hello)?, false)),
        Err(e) if nobody_listening(&e) => {}
        Err(e) => return Err(format!("{}: {e}", socket.display())),
    }
    let mut child = start(spawn)?;
    let mut started = Instant::now();
    let deadline = started + spawn.timeout;
    let mut wait = Duration::from_millis(25);
    loop {
        std::thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_millis(250));
        match UnixStream::connect(&socket) {
            Ok(s) => {
                let client = Client::over(s, hello)?;
                let ours = client.welcome.pid == child.id();
                return Ok((client, ours));
            }
            Err(e) if nobody_listening(&e) => {}
            Err(e) => return Err(format!("{}: {e}", socket.display())),
        }
        if let Ok(Some(status)) = child.try_wait() {
            if status.code() != Some(LOCKED_EXIT) {
                return Err(format!("taggartd exited ({status}) before it listened{}", tail(&spawn.log)));
            }
            if started.elapsed() >= RESTART {
                child = start(spawn)?;
                started = Instant::now();
            }
        }
        if Instant::now() > deadline {
            return Err(format!("taggartd did not listen on {} within {:?}{}", socket.display(), spawn.timeout, tail(&spawn.log)));
        }
    }
}

fn start(spawn: &Spawn) -> Result<Child, String> {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&spawn.log)
        .map_err(|e| format!("{}: {e}", spawn.log.display()))?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    Command::new(&spawn.program)
        .args(&spawn.args)
        .current_dir(&spawn.dir)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("starting {}: {e}", spawn.program.display()))
}

/// The end of a daemon's log, to say why it did not come up.
fn tail(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let last = lines[lines.len().saturating_sub(5)..].join("\n  ");
    if last.is_empty() {
        format!("; see {}", log.display())
    } else {
        format!("; {} ends:\n  {last}", log.display())
    }
}
