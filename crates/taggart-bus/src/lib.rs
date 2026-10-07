//! taggartd's internal sockets (ARCHITECTURE section 10.2).
//!
//! The daemon's actors (connection tasks, the writer, the reader pool,
//! extractor workers) share no state; they pass messages through these
//! sockets, in the patterns ZeroMQ names:
//!
//! - [`req_rep`]: a request and its one reply. Many requesters, and any
//!   number of repliers sharing the work.
//! - [`push_pull`]: a bounded queue. A full queue blocks the pusher, which
//!   is how a slow consumer slows its producer.
//! - [`pub_sub`]: every subscriber gets every message. One that falls more
//!   than the capacity behind gets [`Event::Lagged`] and resynchronizes from
//!   a [`watch`].
//! - [`watch`]: the latest value, and a wait until it satisfies a test.
//!
//! Every socket works from plain threads (blocking calls) and from async
//! tasks (`_async` calls), so the engine's actors stay threads while the
//! I/O runs on tokio. The sockets are typed and in process; the daemon's
//! messages are its wire types, which serialize, so a transport could carry
//! the same patterns between processes.

use std::fmt;
use std::time::Duration;

/// The other end of the socket is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Closed;

impl fmt::Display for Closed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the other end of the socket is gone")
    }
}

impl std::error::Error for Closed {}

// ------------------------------------------------------------- req/rep

/// A request with the way back to its requester.
pub struct Request<Q, A> {
    pub msg: Q,
    reply: flume::Sender<A>,
}

impl<Q, A> Request<Q, A> {
    /// Answers the request. A requester that stopped waiting is not an error.
    pub fn reply(self, answer: A) {
        let _ = self.reply.send(answer);
    }

    /// The message, and the reply to send later, perhaps from elsewhere.
    pub fn into_parts(self) -> (Q, Reply<A>) {
        (self.msg, Reply(self.reply))
    }
}

/// The way back to one requester.
pub struct Reply<A>(flume::Sender<A>);

impl<A> Reply<A> {
    pub fn send(self, answer: A) {
        let _ = self.0.send(answer);
    }
}

/// A reply still to come.
pub struct Pending<A>(flume::Receiver<A>);

impl<A> Pending<A> {
    pub fn wait(self) -> Result<A, Closed> {
        self.0.recv().map_err(|_| Closed)
    }

    pub async fn wait_async(self) -> Result<A, Closed> {
        self.0.recv_async().await.map_err(|_| Closed)
    }

    /// The reply if it has come.
    pub fn try_take(&self) -> Result<Option<A>, Closed> {
        match self.0.try_recv() {
            Ok(a) => Ok(Some(a)),
            Err(flume::TryRecvError::Empty) => Ok(None),
            Err(flume::TryRecvError::Disconnected) => Err(Closed),
        }
    }
}

/// Sends requests and waits for their replies.
pub struct Requester<Q, A> {
    tx: flume::Sender<Request<Q, A>>,
}

impl<Q, A> Clone for Requester<Q, A> {
    fn clone(&self) -> Self {
        Requester { tx: self.tx.clone() }
    }
}

impl<Q, A> Requester<Q, A> {
    /// Sends a request and blocks until it is answered.
    pub fn request(&self, msg: Q) -> Result<A, Closed> {
        let (reply, answer) = flume::bounded(1);
        self.tx.send(Request { msg, reply }).map_err(|_| Closed)?;
        answer.recv().map_err(|_| Closed)
    }

    pub async fn request_async(&self, msg: Q) -> Result<A, Closed> {
        let (reply, answer) = flume::bounded(1);
        self.tx.send_async(Request { msg, reply }).await.map_err(|_| Closed)?;
        answer.recv_async().await.map_err(|_| Closed)
    }

    /// Sends a request whose reply nobody waits for.
    pub fn tell(&self, msg: Q) -> Result<(), Closed> {
        let (reply, _) = flume::bounded(1);
        self.tx.send(Request { msg, reply }).map_err(|_| Closed)
    }

    /// Sends a request and returns at once; its reply comes later.
    pub fn send(&self, msg: Q) -> Result<Pending<A>, Closed> {
        let (reply, answer) = flume::bounded(1);
        self.tx.send(Request { msg, reply }).map_err(|_| Closed)?;
        Ok(Pending(answer))
    }

    /// Whether every replier is gone.
    pub fn is_closed(&self) -> bool {
        self.tx.is_disconnected()
    }
}

/// Takes requests. Clones share one queue, so a pool of repliers splits
/// the work.
pub struct Replier<Q, A> {
    rx: flume::Receiver<Request<Q, A>>,
}

impl<Q, A> Clone for Replier<Q, A> {
    fn clone(&self) -> Self {
        Replier { rx: self.rx.clone() }
    }
}

impl<Q, A> Replier<Q, A> {
    pub fn recv(&self) -> Result<Request<Q, A>, Closed> {
        self.rx.recv().map_err(|_| Closed)
    }

    /// The next request, or `None` if none came within `timeout`.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<Request<Q, A>>, Closed> {
        match self.rx.recv_timeout(timeout) {
            Ok(r) => Ok(Some(r)),
            Err(flume::RecvTimeoutError::Timeout) => Ok(None),
            Err(flume::RecvTimeoutError::Disconnected) => Err(Closed),
        }
    }

    /// The next request if one is waiting.
    pub fn try_recv(&self) -> Result<Option<Request<Q, A>>, Closed> {
        match self.rx.try_recv() {
            Ok(r) => Ok(Some(r)),
            Err(flume::TryRecvError::Empty) => Ok(None),
            Err(flume::TryRecvError::Disconnected) => Err(Closed),
        }
    }

    pub async fn recv_async(&self) -> Result<Request<Q, A>, Closed> {
        self.rx.recv_async().await.map_err(|_| Closed)
    }

    /// How many requests wait.
    pub fn len(&self) -> usize {
        self.rx.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rx.is_empty()
    }
}

/// A request/reply socket; `capacity` bounds the requests waiting, and
/// `None` leaves them unbounded.
pub fn req_rep<Q, A>(capacity: Option<usize>) -> (Requester<Q, A>, Replier<Q, A>) {
    let (tx, rx) = match capacity {
        Some(n) => flume::bounded(n),
        None => flume::unbounded(),
    };
    (Requester { tx }, Replier { rx })
}

// ------------------------------------------------------------- push/pull

/// Why a push did not go through at once.
#[derive(Debug, PartialEq, Eq)]
pub enum PushError<T> {
    /// The queue is at its capacity; the message comes back.
    Full(T),
    Closed(T),
}

pub struct Pusher<T> {
    tx: flume::Sender<T>,
}

impl<T> Clone for Pusher<T> {
    fn clone(&self) -> Self {
        Pusher { tx: self.tx.clone() }
    }
}

impl<T> Pusher<T> {
    /// Queues a message, blocking while the queue is full.
    pub fn push(&self, msg: T) -> Result<(), Closed> {
        self.tx.send(msg).map_err(|_| Closed)
    }

    pub async fn push_async(&self, msg: T) -> Result<(), Closed> {
        self.tx.send_async(msg).await.map_err(|_| Closed)
    }

    /// Pushes, waiting at most `timeout` for room.
    pub fn push_timeout(&self, msg: T, timeout: Duration) -> Result<(), PushError<T>> {
        self.tx.send_timeout(msg, timeout).map_err(|e| match e {
            flume::SendTimeoutError::Timeout(m) => PushError::Full(m),
            flume::SendTimeoutError::Disconnected(m) => PushError::Closed(m),
        })
    }

    pub fn try_push(&self, msg: T) -> Result<(), PushError<T>> {
        self.tx.try_send(msg).map_err(|e| match e {
            flume::TrySendError::Full(m) => PushError::Full(m),
            flume::TrySendError::Disconnected(m) => PushError::Closed(m),
        })
    }
}

/// Takes queued messages. Clones share the queue.
pub struct Puller<T> {
    rx: flume::Receiver<T>,
}

impl<T> Clone for Puller<T> {
    fn clone(&self) -> Self {
        Puller { rx: self.rx.clone() }
    }
}

impl<T> Puller<T> {
    pub fn pull(&self) -> Result<T, Closed> {
        self.rx.recv().map_err(|_| Closed)
    }

    pub fn pull_timeout(&self, timeout: Duration) -> Result<Option<T>, Closed> {
        match self.rx.recv_timeout(timeout) {
            Ok(m) => Ok(Some(m)),
            Err(flume::RecvTimeoutError::Timeout) => Ok(None),
            Err(flume::RecvTimeoutError::Disconnected) => Err(Closed),
        }
    }

    /// The next message if one is queued. A closed queue still gives up what
    /// it holds before it reports [`Closed`].
    pub fn try_pull(&self) -> Result<Option<T>, Closed> {
        match self.rx.try_recv() {
            Ok(m) => Ok(Some(m)),
            Err(flume::TryRecvError::Empty) => Ok(None),
            Err(flume::TryRecvError::Disconnected) => Err(Closed),
        }
    }

    pub async fn pull_async(&self) -> Result<T, Closed> {
        self.rx.recv_async().await.map_err(|_| Closed)
    }

    pub fn len(&self) -> usize {
        self.rx.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rx.is_empty()
    }
}

/// A push/pull socket holding at most `capacity` messages, or unbounded.
pub fn push_pull<T>(capacity: Option<usize>) -> (Pusher<T>, Puller<T>) {
    let (tx, rx) = match capacity {
        Some(n) => flume::bounded(n),
        None => flume::unbounded(),
    };
    (Pusher { tx }, Puller { rx })
}

// ------------------------------------------------------------- pub/sub

/// What a subscriber receives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event<T> {
    Msg(T),
    /// This many messages were dropped before the subscriber read them.
    Lagged(u64),
}

pub struct Publisher<T> {
    tx: tokio::sync::broadcast::Sender<T>,
}

impl<T> Clone for Publisher<T> {
    fn clone(&self) -> Self {
        Publisher { tx: self.tx.clone() }
    }
}

impl<T: Clone> Publisher<T> {
    /// Sends to every subscriber now subscribed; returns how many. With
    /// none, the message is dropped.
    pub fn publish(&self, msg: T) -> usize {
        self.tx.send(msg).unwrap_or(0)
    }

    /// A subscriber that receives what is published from now on.
    pub fn subscribe(&self) -> Subscriber<T> {
        Subscriber { rx: self.tx.subscribe() }
    }
}

pub struct Subscriber<T> {
    rx: tokio::sync::broadcast::Receiver<T>,
}

fn event<T>(r: Result<T, tokio::sync::broadcast::error::RecvError>) -> Result<Event<T>, Closed> {
    use tokio::sync::broadcast::error::RecvError;
    match r {
        Ok(m) => Ok(Event::Msg(m)),
        Err(RecvError::Lagged(n)) => Ok(Event::Lagged(n)),
        Err(RecvError::Closed) => Err(Closed),
    }
}

impl<T: Clone> Subscriber<T> {
    /// Blocks for the next message. Must not be called from an async task.
    pub fn recv(&mut self) -> Result<Event<T>, Closed> {
        event(self.rx.blocking_recv())
    }

    pub async fn recv_async(&mut self) -> Result<Event<T>, Closed> {
        event(self.rx.recv().await)
    }

    /// The next message if one is waiting.
    pub fn try_recv(&mut self) -> Result<Option<Event<T>>, Closed> {
        use tokio::sync::broadcast::error::TryRecvError;
        match self.rx.try_recv() {
            Ok(m) => Ok(Some(Event::Msg(m))),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Lagged(n)) => Ok(Some(Event::Lagged(n))),
            Err(TryRecvError::Closed) => Err(Closed),
        }
    }
}

/// A publish/subscribe socket keeping up to `capacity` messages for a slow
/// subscriber.
pub fn pub_sub<T: Clone>(capacity: usize) -> Publisher<T> {
    Publisher { tx: tokio::sync::broadcast::channel(capacity.max(1)).0 }
}

// ------------------------------------------------------------- watch

pub struct Watch<T> {
    tx: std::sync::Arc<tokio::sync::watch::Sender<T>>,
}

impl<T> Clone for Watch<T> {
    fn clone(&self) -> Self {
        Watch { tx: self.tx.clone() }
    }
}

impl<T> Watch<T> {
    pub fn set(&self, value: T) {
        self.tx.send_replace(value);
    }

    /// Changes the value in place; watchers wake if `f` returns true.
    pub fn update(&self, f: impl FnOnce(&mut T) -> bool) {
        self.tx.send_if_modified(f);
    }

    pub fn subscribe(&self) -> Watcher<T> {
        Watcher { rx: self.tx.subscribe() }
    }
}

pub struct Watcher<T> {
    rx: tokio::sync::watch::Receiver<T>,
}

impl<T> Clone for Watcher<T> {
    fn clone(&self) -> Self {
        Watcher { rx: self.rx.clone() }
    }
}

impl<T: Clone> Watcher<T> {
    pub fn get(&self) -> T {
        self.rx.borrow().clone()
    }

    /// Blocks until the value satisfies `test`, and returns it.
    pub fn wait_until(&mut self, test: impl FnMut(&T) -> bool) -> Result<T, Closed> {
        futures_executor::block_on(self.wait_until_async(test))
    }

    pub async fn wait_until_async(&mut self, test: impl FnMut(&T) -> bool) -> Result<T, Closed> {
        self.rx.wait_for(test).await.map(|v| v.clone()).map_err(|_| Closed)
    }

    /// Waits until the value changes from the one last seen.
    pub async fn changed(&mut self) -> Result<T, Closed> {
        self.rx.changed().await.map_err(|_| Closed)?;
        Ok(self.rx.borrow_and_update().clone())
    }
}

/// A watch holding `initial`.
pub fn watch<T>(initial: T) -> (Watch<T>, Watcher<T>) {
    let (tx, rx) = tokio::sync::watch::channel(initial);
    (Watch { tx: std::sync::Arc::new(tx) }, Watcher { rx })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn a_request_gets_its_own_reply_from_whichever_replier_takes_it() {
        let (req, rep) = req_rep::<u32, u32>(None);
        let workers: Vec<_> = (0..3)
            .map(|k| {
                let rep = rep.clone();
                thread::spawn(move || {
                    let mut served = 0;
                    while let Ok(r) = rep.recv() {
                        let n = r.msg;
                        r.reply(n * 10 + k);
                        served += 1;
                    }
                    served
                })
            })
            .collect();
        drop(rep);
        let clients: Vec<_> = (0..4)
            .map(|c| {
                let req = req.clone();
                thread::spawn(move || (0..50).map(|i| (c * 100 + i, req.request(c * 100 + i).unwrap())).collect::<Vec<_>>())
            })
            .collect();
        for c in clients {
            for (sent, got) in c.join().unwrap() {
                assert_eq!(got / 10, sent, "each reply answers its own request");
            }
        }
        drop(req);
        let served: u32 = workers.into_iter().map(|w| w.join().unwrap()).sum();
        assert_eq!(served, 200);
    }

    #[tokio::test]
    async fn async_requesters_talk_to_thread_repliers() {
        let (req, rep) = req_rep::<String, usize>(Some(4));
        let worker = thread::spawn(move || {
            while let Ok(r) = rep.recv() {
                let n = r.msg.len();
                r.reply(n);
            }
        });
        assert_eq!(req.request_async("four".into()).await, Ok(4));
        drop(req);
        worker.join().unwrap();
    }

    #[test]
    fn a_request_to_a_closed_socket_fails() {
        let (req, rep) = req_rep::<u8, u8>(None);
        drop(rep);
        assert!(req.is_closed());
        assert_eq!(req.request(1), Err(Closed));
    }

    #[test]
    fn a_full_queue_pushes_back() {
        let (push, pull) = push_pull::<u8>(Some(1));
        push.try_push(1).unwrap();
        assert_eq!(push.try_push(2), Err(PushError::Full(2)));
        let pusher = {
            let push = push.clone();
            thread::spawn(move || push.push(3))
        };
        assert_eq!(pull.pull(), Ok(1));
        assert_eq!(pull.pull(), Ok(3), "the blocked push goes through once there is room");
        pusher.join().unwrap().unwrap();
        drop(push);
        assert_eq!(pull.try_pull(), Err(Closed));
    }

    #[test]
    fn a_closed_queue_gives_up_what_it_holds() {
        let (push, pull) = push_pull::<u8>(None);
        push.push(7).unwrap();
        drop(push);
        assert_eq!(pull.try_pull(), Ok(Some(7)));
        assert_eq!(pull.try_pull(), Err(Closed));
    }

    #[test]
    fn every_subscriber_gets_every_message_and_a_slow_one_learns_it_lagged() {
        let publisher = pub_sub::<u32>(2);
        let mut fast = publisher.subscribe();
        let mut slow = publisher.subscribe();
        for n in 0..2 {
            assert_eq!(publisher.publish(n), 2);
            assert_eq!(fast.try_recv(), Ok(Some(Event::Msg(n))));
        }
        publisher.publish(2);
        assert_eq!(fast.try_recv(), Ok(Some(Event::Msg(2))));
        assert_eq!(slow.try_recv(), Ok(Some(Event::Lagged(1))), "one message fell out of a two-message buffer");
        assert_eq!(slow.try_recv(), Ok(Some(Event::Msg(1))));
        assert_eq!(slow.recv(), Ok(Event::Msg(2)));
        assert_eq!(slow.try_recv(), Ok(None));
        drop(publisher);
        assert_eq!(slow.try_recv(), Err(Closed));
    }

    #[test]
    fn a_watcher_waits_until_the_value_passes_its_test() {
        let (w, watcher) = watch(0u64);
        let waiting = {
            let mut watcher = watcher.clone();
            thread::spawn(move || watcher.wait_until(|v| *v >= 3))
        };
        for v in 1..=3 {
            thread::sleep(Duration::from_millis(5));
            w.set(v);
        }
        assert_eq!(waiting.join().unwrap(), Ok(3));
        w.update(|v| {
            *v += 1;
            true
        });
        assert_eq!(watcher.get(), 4);
        drop(w);
        let mut watcher = watcher;
        assert_eq!(watcher.wait_until(|v| *v > 100), Err(Closed));
    }
}
