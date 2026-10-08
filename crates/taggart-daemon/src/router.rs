//! The router: where each request goes.
//!
//! The reads that work the store (finds, resolves, queries, scans, the log)
//! go to the reader pool, when a reader is up; everything else goes to the
//! writer, in the order the connection sent it. A connection reads its own
//! writes: a reader answers only from a snapshot holding the connection's
//! last write.

use taggart_bus::{Requester, Watcher};
use taggart_ports::Seq;
use taggart_wire::{Class, Request};

use crate::reader::Read;
use crate::service::ConnInfo;
use crate::writer::{Answer, Cmd};

#[derive(Clone)]
pub(crate) struct Router {
    writer: Requester<Cmd, Answer>,
    readers: Option<(Requester<Read, Answer>, Watcher<usize>)>,
}

/// A connection as the router knows it.
pub(crate) struct Conn {
    pub id: u64,
    pub info: ConnInfo,
    /// The log's head after the last request the writer answered for it.
    pub after: Seq,
}

impl Conn {
    pub fn new(id: u64) -> Conn {
        Conn { id, info: ConnInfo { principal: String::new(), tier: Class::Read, ready: false }, after: 0 }
    }
}

/// Whether a reader answers `request`. The rest read state only the writer
/// holds (warnings, sources, laws, the law root) or are not reads.
fn for_readers(request: &Request) -> bool {
    matches!(
        request,
        Request::Find { .. }
            | Request::Get { .. }
            | Request::About { .. }
            | Request::Why { .. }
            | Request::Query { .. }
            | Request::Lookup { .. }
            | Request::Taint { .. }
            | Request::Log { .. }
            | Request::Freshness { .. }
            | Request::Stale { .. }
            | Request::Head
            | Request::Search { .. }
            | Request::Operations { .. }
            | Request::Operation { .. }
    )
}

impl Router {
    pub fn new(writer: Requester<Cmd, Answer>, readers: Option<(Requester<Read, Answer>, Watcher<usize>)>) -> Router {
        Router { writer, readers }
    }

    /// Answers request `id` on `conn`; `None` once the server stops.
    pub async fn call(&self, conn: &mut Conn, id: u64, request: Request) -> Option<Answer> {
        if let Some((pool, ready)) = &self.readers {
            if conn.info.ready && request.class() <= conn.info.tier && for_readers(&request) && ready.get() > 0 {
                let read = Read { conn: conn.info.clone(), id, request: request.clone(), after: conn.after };
                let mut gone = ready.clone();
                let answered = tokio::select! {
                    answer = pool.request_async(read) => answer.ok(),
                    _ = gone.wait_until_async(|n| *n == 0) => None,
                };
                if let Some(a) = answered {
                    return Some(a);
                }
            }
        }
        let answer = self.writer.request_async(Cmd::Call { conn: conn.id, id, request }).await.ok()?;
        conn.info = answer.conn.clone();
        conn.after = answer.seq;
        Some(answer)
    }

    /// Connection `conn` closed.
    pub fn closed(&self, conn: u64) {
        let _ = self.writer.tell(Cmd::Closed(conn));
    }
}
