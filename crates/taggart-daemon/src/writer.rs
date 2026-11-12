//! The writer actor: the one thread that holds the read-write engine.
//!
//! It takes commands from the router over a request/reply socket and
//! answers them one at a time, in the order they arrive, so the log's
//! order is the order the writer took its commands in. It commits after
//! every command that is not a read, before it answers, and each commit
//! is published to the readers as it is made. Between commands it runs
//! the operations a slice at a time, committing after each. While it waits
//! for a command it holds no write lock, so another process, such as
//! Litestream replicating the store, may write the file.

use std::collections::HashMap;
use std::time::Duration;

use taggart_bus::{Publisher, Replier, Watcher};
use taggart_ports::Seq;
use taggart_wire::{Class, Request, Response};

use crate::reader::Change;
use crate::service::{Activity, ConnInfo, ConnState, Service};

/// How often the writer looks in on operations that are waiting.
const WAIT: Duration = Duration::from_millis(20);

/// What the router and the runtime ask of the writer.
pub(crate) enum Cmd {
    /// A request on connection `conn`.
    Call { conn: u64, id: u64, request: Request },
    /// Connection `conn` closed.
    Closed(u64),
    /// Stop serving, saying why.
    Stop(String),
}

pub(crate) struct Answer {
    pub response: Response,
    /// The connection closes after this response: a failed `hello`.
    pub close: bool,
    /// The connection's session after the request.
    pub conn: ConnInfo,
    /// The log's head once the request's writes were committed.
    pub seq: Seq,
}

/// Publishes each commit `service` makes on `changes`.
pub(crate) fn publish(service: &Service, changes: &Publisher<Change>) {
    let changes = changes.clone();
    service.on_commit(Box::new(move |seq, touched| {
        changes.publish(Change::Committed { seq, touched: touched.into() });
    }));
}

/// Answers commands until one stops the writer or every requester is gone.
pub(crate) fn run(service: &mut Service, inbox: Replier<Cmd, Answer>, connections: &Watcher<usize>, changes: &Publisher<Change>) {
    let mut conns: HashMap<u64, ConnState> = HashMap::new();
    let mut activity = Activity::Waiting;
    loop {
        let waits = !matches!(activity, Activity::Busy);
        if waits {
            service.release();
        }
        let next = match activity {
            Activity::Busy => inbox.try_recv(),
            Activity::Waiting => inbox.recv_timeout(WAIT),
            Activity::Idle => inbox.recv().map(Some),
        };
        if waits {
            service.resume();
        }
        let r = match next {
            Ok(Some(r)) => r,
            Ok(None) => {
                activity = service.ops_slice();
                service.commit();
                continue;
            }
            Err(_) => return,
        };
        activity = Activity::Busy;
        let (cmd, reply) = r.into_parts();
        match cmd {
            Cmd::Call { conn, id, request } => {
                service.connections = connections.get();
                let state = conns.entry(conn).or_default();
                let hello = !state.ready;
                let (read, reset) = (request.class() == Class::Read, matches!(request, Request::Reset));
                let response = service.handle(state, id, request);
                if reset && response.error.is_none() {
                    changes.publish(Change::Reopened);
                    publish(service, changes);
                }
                if !read {
                    service.commit();
                }
                let close = hello && response.error.is_some();
                reply.send(Answer { response, close, conn: state.info(), seq: service.head() });
                if service.shutdown {
                    println!("taggartd: shutting down, as asked");
                    return;
                }
            }
            Cmd::Closed(conn) => {
                conns.remove(&conn);
            }
            Cmd::Stop(why) => {
                println!("{why}");
                return;
            }
        }
    }
}
