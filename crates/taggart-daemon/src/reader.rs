//! Reader actors: read-only engines beside the writer, each on its own
//! thread and its own `query_only` connection.
//!
//! A reader answers each read in one SQLite read transaction, so it sees one
//! committed snapshot. Before it answers, it catches up with every commit
//! that snapshot holds: the writer publishes the claims each commit wrote,
//! the moment it commits, and the reader forgets what it cached of them.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use taggart_bus::{Event, Publisher, Replier, Subscriber, Watch};
use taggart_model::ClaimId;
use taggart_ports::Seq;
use taggart_wire::Request;

use crate::service::{ConnInfo, ConnState, Seed, Service};
use crate::writer::Answer;

/// What the writer publishes.
#[derive(Clone, Debug)]
pub(crate) enum Change {
    /// A commit: the log's head after it, and the claims it wrote.
    Committed { seq: Seq, touched: Arc<[ClaimId]> },
    /// The store was deleted and booted again: readers of the old one stop.
    Reopened,
}

/// A read for the pool.
pub(crate) struct Read {
    pub conn: ConnInfo,
    pub id: u64,
    pub request: Request,
    /// The connection's last write: the snapshot must hold it.
    pub after: Seq,
}

/// Readers up in this process, across its servers.
static UP: AtomicUsize = AtomicUsize::new(0);

/// How many readers are up in this process.
pub fn up() -> usize {
    UP.load(Ordering::SeqCst)
}

/// How many commits a reader may fall behind before it forgets its caches.
pub(crate) const BACKLOG: usize = 4096;

/// How many readers to run: `$TAGGARTD_READERS`, else up to four.
pub(crate) fn count() -> usize {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::env::var("TAGGARTD_READERS").ok().and_then(|s| s.parse().ok()).unwrap_or(cores.min(4))
}

/// Starts `n` readers taking reads from `jobs`. Each counts itself in
/// `ready` once it has booted, and out when it stops.
pub(crate) fn spawn(n: usize, seed: &Seed, jobs: &Replier<Read, Answer>, changes: &Publisher<Change>, ready: &Watch<usize>) {
    for i in 0..n {
        let (seed, jobs, ready) = (seed.clone(), jobs.clone(), ready.clone());
        let changes = changes.subscribe();
        let spawned = std::thread::Builder::new().name(format!("taggartd-reader-{i}")).spawn(move || run(i, seed, jobs, changes, ready));
        if let Err(e) = spawned {
            eprintln!("taggartd: starting a reader: {e}");
        }
    }
}

/// The commits a reader has heard of and not yet caught up with.
struct Behind {
    /// Each commit's head and the claims it wrote, oldest first.
    commits: Vec<(Seq, Arc<[ClaimId]>)>,
    /// The latest head heard of.
    heard: Seq,
    /// Commits were missed: every cache goes.
    lagged: bool,
}

impl Behind {
    /// Takes what `changes` holds now; false once the writer is gone or
    /// the store was reopened.
    fn hear(&mut self, changes: &mut Subscriber<Change>) -> bool {
        loop {
            match changes.try_recv() {
                Ok(Some(e)) => {
                    if !self.take(e) {
                        return false;
                    }
                }
                Ok(None) => return true,
                Err(_) => return false,
            }
        }
    }

    /// Waits for the commit that made `head`; false as for [`Behind::hear`].
    fn wait_for(&mut self, head: Seq, changes: &mut Subscriber<Change>) -> bool {
        while self.heard < head {
            match changes.recv() {
                Ok(e) => {
                    if !self.take(e) {
                        return false;
                    }
                }
                Err(_) => return false,
            }
        }
        true
    }

    fn take(&mut self, e: Event<Change>) -> bool {
        match e {
            Event::Msg(Change::Committed { seq, touched }) => {
                self.heard = self.heard.max(seq);
                self.commits.push((seq, touched));
            }
            Event::Msg(Change::Reopened) => return false,
            Event::Lagged(_) => self.lagged = true,
        }
        true
    }
}

fn run(i: usize, seed: Seed, jobs: Replier<Read, Answer>, mut changes: Subscriber<Change>, ready: Watch<usize>) {
    let booting = Instant::now();
    let (mut service, mut at) = match Service::boot_reader(seed) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("taggartd: a reader did not boot: {e}");
            return;
        }
    };
    service.end_read();
    let mut behind = Behind { commits: Vec::new(), heard: at, lagged: false };
    println!("taggartd: reader {i} is up, at {at}, after {:.1}s", booting.elapsed().as_secs_f64());
    UP.fetch_add(1, Ordering::SeqCst);
    ready.update(|n| {
        *n += 1;
        true
    });
    while let Ok(job) = jobs.recv() {
        let (read, reply) = job.into_parts();
        let Some(head) = catch_up(&mut service, &mut behind, &mut changes, at, read.after) else {
            // Unanswered, the read goes to the writer.
            drop(reply);
            break;
        };
        at = head;
        let mut conn = ConnState::reading(&read.conn);
        let response = service.handle(&mut conn, read.id, read.request);
        service.end_read();
        reply.send(Answer { response, close: false, conn: read.conn, seq: read.after });
    }
    UP.fetch_sub(1, Ordering::SeqCst);
    ready.update(|n| {
        *n -= 1;
        true
    });
}

/// Opens the snapshot a read runs in, at least `after`, and catches up with
/// the commits it holds. Returns its head; `None` if the reader must stop.
fn catch_up(service: &mut Service, behind: &mut Behind, changes: &mut Subscriber<Change>, at: Seq, after: Seq) -> Option<Seq> {
    if !behind.hear(changes) {
        return None;
    }
    let mut head = service.begin_read();
    while head < after {
        if !behind.wait_for(after, changes) {
            return None;
        }
        head = service.begin_read();
    }
    // The writer publishes each commit as it makes it, so this waits only
    // on a commit that landed between the two reads.
    if !behind.wait_for(head, changes) {
        return None;
    }
    if std::mem::take(&mut behind.lagged) {
        behind.commits.clear();
        service.catch_up(None).ok()?;
        return Some(head);
    }
    if head == at && behind.commits.is_empty() {
        return Some(head);
    }
    let mut touched: Vec<ClaimId> = behind.commits.iter().flat_map(|(_, t)| t.iter().cloned()).collect();
    touched.sort();
    touched.dedup();
    // A commit past this snapshot is forgotten again at the next one, which
    // may hold it: what this read caches of its claims is older than it.
    behind.commits.retain(|(seq, _)| *seq > head);
    if let Err(e) = service.catch_up(Some(&touched)) {
        eprintln!("taggartd: a reader could not catch up: {e}");
        return None;
    }
    Some(head)
}
