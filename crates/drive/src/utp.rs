//! uTP over the socket at the port peers come to: one task that has the socket and every
//! connection over it, and streams that read and write like any other.
//!
//! The socket is the one the node of the DHT speaks by: a peer is told of the one port,
//! and a router that lets the one through lets the other. What comes to it is told apart
//! by how it begins. A packet of uTP is given to the connection it is for
//! (`torrent_core::utp`), which says what to send back; whatever else comes is the
//! node's.
//!
//! One task does all of it, so nothing is locked for long: a connection is locked while
//! it is told something or asked what it has to say, and never while anything is waited
//! for. A stream reads what its connection has and gives it what is to be sent; the task
//! is told there is something to say and says it.
//!
//! Anybody can say they are anywhere and ask for a connection. One who asks is answered,
//! with a packet no longer than their own, and is handed on as a peer that came only
//! once it shows that the answer reached it: until then it is one of a few that are
//! waited for, the oldest of which gives way to the next.
//!
//! What shows it is a number of sixteen bits out of the answer, which is all uTP has:
//! one who cannot see the answer can guess. So a connection waited for is told a wrong
//! number three times and no more, and from one address a few that have not shown it
//! are begun in ten seconds and no more: at that, the number is guessed for an address
//! once in some hours, where it would be once in a second, and what is sent to somebody
//! who never asked, at the word of somebody who says they are them, is next to nothing.
//! One that shows the answer reached it is not counted: so many may come from one
//! address as will. What somebody who says they are at another's address can do by
//! this is keep that other from coming over uTP for as long as they go on, and no more:
//! it comes over TCP, and is gone to, all the same.

use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, VecDeque, hash_map::RandomState},
    hash::BuildHasher,
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{Notify, mpsc, oneshot, watch},
    task::JoinHandle,
};
use torrent_core::{
    dht::krpc::LONGEST_PACKET,
    kept_out::KeptOut,
    time::Time,
    utp::{self, Connection, Kind, Packet, State, Why},
};

use crate::{announce::unguessable, net::Udp};

/// The most connections there are at once, and the most of them that came and have not
/// shown yet that they are where they say.
const MOST: usize = 2048;
const MOST_UNMET: usize = 256;
/// How many times one that came may say something that does not show the answer
/// reached it, before it is waited for no longer.
const MOST_WRONG: u8 = 3;
/// How many connections that have not shown the answer reached them may be asked for
/// from one address in so long. Addresses are
/// counted in so many places, each in the one a number nobody outside knows puts it in:
/// two addresses in one place are counted as one, which is seldom and does no harm
/// that lasts, and no number of addresses asks for more room than this.
const FROM_ONE: u8 = 8;
const FROM_ONE_WITHIN: Duration = Duration::from_secs(10);
const PLACES: usize = 4096;
/// The most packets for nobody that are answered in a second: anybody can send them,
/// and say they came from anywhere.
const MOST_REFUSED: u32 = 50;
/// How long a packet is waited with for the socket to take it.
const SENT_WITHIN: Duration = Duration::from_millis(50);
/// How much room a connection has to have again for whoever waits to write to it to be
/// told so.
const ROOM_WORTH_TELLING: usize = 16 * 1024;
/// A connection is not asked again what it has to say sooner than this, whatever it
/// says of when.
const SOONEST: Duration = Duration::from_millis(1);
/// How many packets one connection sends before the others, and what comes, have their
/// turn.
const AT_A_TIME: usize = 64;
/// How long a connection nobody has any more is kept, for what was written to it to
/// get there.
const LEFT_TO_ARRIVE: Duration = Duration::from_secs(10);
/// How many times noted for no connection are let lie before they are cleared away.
const STALE: usize = 1024;
/// How many times running the socket may say something is wrong before it is left
/// alone a moment.
const WRONGS: u32 = 16;

/// Which connection: where its other end is, and the number it goes by here.
type Key = (SocketAddr, u16);

struct Inner {
    core: Connection,
    /// Who waits to read of it, and to write to it.
    reader: Option<Waker>,
    writer: Option<Waker>,
    /// The task has been told there is something to say, and has not said it yet.
    prodded: bool,
    /// Whoever writes to it said that was all.
    shut: bool,
    /// The task is no more: nothing will come of it or go by it.
    gone: bool,
}

impl Inner {
    /// Wakes whoever waits for what there now is.
    fn wake(&mut self) {
        let over = self.gone || matches!(self.core.state(), State::Closed(_));
        if (over || self.core.unread() > 0 || self.core.ended())
            && let Some(reader) = self.reader.take()
        {
            reader.wake();
        }
        if (over || self.core.takes() >= ROOM_WORTH_TELLING)
            && let Some(writer) = self.writer.take()
        {
            writer.wake();
        }
    }
}

struct Shared {
    inner: Mutex<Inner>,
    /// Told whenever the task has done something with it.
    changed: Notify,
}

impl Shared {
    fn new(core: Connection) -> Arc<Shared> {
        let inner = Inner { core, reader: None, writer: None, prodded: false, shut: false, gone: false };
        Arc::new(Shared { inner: Mutex::new(inner), changed: Notify::new() })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// What the task is told.
enum Prod {
    /// This connection has something to say.
    Say(Key),
    /// Nobody has this connection any more.
    Dropped(Key, Arc<Shared>),
    /// Somebody wants a connection to there.
    Dial(SocketAddr, oneshot::Sender<io::Result<Stream>>),
    Stop,
}

struct Handle {
    shared: Arc<Shared>,
    key: Key,
    prods: mpsc::UnboundedSender<Prod>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.prods.send(Prod::Dropped(self.key, self.shared.clone()));
    }
}

/// A connection over uTP, to read of and write to. Another of the same connection may
/// be had, so that one task reads and another writes. When the last is dropped, what
/// was written is given a while to get there, and then the other end is told there is
/// no such connection any more.
#[derive(Clone)]
pub(crate) struct Stream {
    handle: Arc<Handle>,
}

/// An older address that came by a socket of the newer kind, as the older address it
/// is. A newer one is left as it came: which network it is on is part of it.
fn plain(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(newer) => match newer.ip().to_ipv4_mapped() {
            Some(older) => SocketAddr::new(older.into(), newer.port()),
            None => addr,
        },
        older => older,
    }
}

fn why(why: Why) -> io::Error {
    match why {
        Why::Done => io::ErrorKind::BrokenPipe.into(),
        Why::Reset => io::ErrorKind::ConnectionReset.into(),
        Why::Silent => io::ErrorKind::TimedOut.into(),
    }
}

fn no_socket() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "the socket it went by is closed")
}

impl Stream {
    /// Tells the task there is something to say, unless it has been told already.
    fn prod(&self, mut inner: MutexGuard<'_, Inner>) {
        let told = std::mem::replace(&mut inner.prodded, true);
        drop(inner);
        if !told {
            let _ = self.handle.prods.send(Prod::Say(self.handle.key));
        }
    }
}

impl AsyncRead for Stream {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, into: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let mut inner = self.handle.shared.lock();
        let read = inner.core.read(into.initialize_unfilled());
        if read > 0 {
            into.advance(read);
            // There is room again that the other end thinks there is not.
            if inner.core.owes() {
                self.prod(inner);
            }
            return Poll::Ready(Ok(()));
        }
        match inner.core.state() {
            // It said all it had: the end.
            _ if inner.core.ended() => Poll::Ready(Ok(())),
            State::Closed(Why::Done) => Poll::Ready(Ok(())),
            State::Closed(other) => Poll::Ready(Err(why(other))),
            _ if inner.gone => Poll::Ready(Err(no_socket())),
            _ => {
                inner.reader = Some(context.waker().clone());
                Poll::Pending
            }
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let mut inner = self.handle.shared.lock();
        if let State::Closed(closed) = inner.core.state() {
            return Poll::Ready(Err(why(closed)));
        }
        if inner.gone {
            return Poll::Ready(Err(no_socket()));
        }
        if inner.shut {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        let taken = inner.core.give(bytes);
        if taken == 0 && !bytes.is_empty() {
            inner.writer = Some(context.waker().clone());
            return Poll::Pending;
        }
        self.prod(inner);
        Poll::Ready(Ok(taken))
    }

    /// What was written is sent as the way allows: there is nothing to hurry.
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut inner = self.handle.shared.lock();
        inner.shut = true;
        inner.core.close();
        self.prod(inner);
        Poll::Ready(Ok(()))
    }
}

/// By which connections over uTP are asked for.
#[derive(Clone)]
pub(crate) struct Dialer {
    prods: mpsc::UnboundedSender<Prod>,
    /// By which those at the newer kind of address are asked for, where there is a
    /// socket for that kind apart.
    newer: Option<mpsc::UnboundedSender<Prod>>,
}

impl Dialer {
    /// The same, with those at the newer kind of address gone to by another socket,
    /// which is of that kind: the one this is of is not, and does not get there.
    pub(crate) fn with(self, newer: Option<&Socket>) -> Dialer {
        Dialer { newer: newer.map(|socket| socket.prods.clone()), ..self }
    }

    /// A connection to `addr`, once whoever is there has answered.
    pub(crate) async fn dial(&self, addr: SocketAddr) -> io::Result<Stream> {
        let (reply, made) = oneshot::channel();
        let prods = match (&self.newer, plain(addr)) {
            (Some(newer), SocketAddr::V6(_)) => newer,
            _ => &self.prods,
        };
        prods.send(Prod::Dial(addr, reply)).map_err(|_| no_socket())?;
        let stream = made.await.map_err(|_| no_socket())??;
        let shared = stream.handle.shared.clone();
        loop {
            // Listened for from before it is looked at, so that nothing is missed between.
            let changed = shared.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let (state, gone) = {
                let inner = shared.lock();
                (inner.core.state(), inner.gone)
            };
            match state {
                State::Open => return Ok(stream),
                State::Closed(closed) => return Err(why(closed)),
                State::Opening if gone => return Err(no_socket()),
                State::Opening => changed.await,
            }
        }
    }
}

/// The task, as whoever started it has it. Letting go of this does not end it: it goes
/// on for as long as anybody has a connection by it or a way to ask for one, as a
/// connection over TCP goes on when whoever listened for it listens no more.
pub(crate) struct Socket {
    prods: mpsc::UnboundedSender<Prod>,
    task: Option<JoinHandle<()>>,
}

impl Socket {
    /// Starts reading `udp`. What is not uTP goes to `others`, if anybody is to have it.
    /// With `speaks`, those who come by uTP are answered and handed to `came` once they
    /// are known to be where they say, and connections can be asked for; without, what
    /// is uTP is let lie.
    #[cfg(test)]
    pub(crate) fn start(
        udp: Arc<Udp>,
        speaks: bool,
        others: Option<mpsc::Sender<(Vec<u8>, SocketAddr)>>,
        came: mpsc::Sender<(Stream, SocketAddr)>,
    ) -> Socket {
        Socket::start_keeping_out(udp, speaks, others, came, None)
    }

    /// [`Socket::start`], with those to whom uTP is not spoken at all, as they are
    /// from one moment to the next: what comes from one of them as uTP is let lie,
    /// unanswered, as it is where uTP is not spoken. What is not uTP is the others'
    /// still, whoever sent it.
    pub(crate) fn start_keeping_out(
        udp: Arc<Udp>,
        speaks: bool,
        others: Option<mpsc::Sender<(Vec<u8>, SocketAddr)>>,
        came: mpsc::Sender<(Stream, SocketAddr)>,
        kept_out: Option<watch::Receiver<Arc<KeptOut>>>,
    ) -> Socket {
        let (prods, prodded) = mpsc::unbounded_channel();
        let mux = Mux {
            newer: udp.is_ipv6(),
            waited: false,
            udp,
            prods: prods.downgrade(),
            conns: HashMap::new(),
            timers: BinaryHeap::new(),
            unmet: VecDeque::new(),
            came,
            others,
            speaks,
            kept_out,
            began: Instant::now(),
            datagram: Vec::with_capacity(utp::DATAGRAM),
            refused: (Time::START, 0),
            asked: (Time::START, Box::new([0; PLACES]), RandomState::new()),
        };
        Socket { prods, task: Some(tokio::spawn(mux.run(prodded))) }
    }

    pub(crate) fn dialer(&self) -> Dialer {
        Dialer { prods: self.prods.clone(), newer: None }
    }

    /// Tells every other end there is no such connection any more, and ends.
    pub(crate) async fn stop(mut self) {
        let _ = self.prods.send(Prod::Stop);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

struct Conn {
    shared: Arc<Shared>,
    /// When the task will next ask it what it has to say.
    scheduled: Option<Time>,
    /// It came, and has not been handed on as a peer yet; and how many times it has
    /// said what does not show that the answer reached it.
    coming: bool,
    wrong: u8,
    /// Where it is counted among those asked for from its address, and since when
    /// they are counted there.
    counted: Option<(usize, Time)>,
    /// Nobody has it any more, and it is kept until then for what was written to it
    /// to get there.
    left: Option<Time>,
}

struct Mux {
    udp: Arc<Udp>,
    /// By which the task is told things: its own hold on it is not one that keeps
    /// the task going, which goes on for as long as anybody else has one.
    prods: mpsc::WeakUnboundedSender<Prod>,
    conns: HashMap<Key, Conn>,
    timers: BinaryHeap<Reverse<(Time, SocketAddr, u16)>>,
    /// Those that came and were not handed on, the oldest first.
    unmet: VecDeque<Key>,
    came: mpsc::Sender<(Stream, SocketAddr)>,
    others: Option<mpsc::Sender<(Vec<u8>, SocketAddr)>>,
    speaks: bool,
    /// Those to whom it is not spoken.
    kept_out: Option<watch::Receiver<Arc<KeptOut>>>,
    began: Instant,
    datagram: Vec<u8>,
    /// Since when packets for nobody are counted, and how many were answered since.
    refused: (Time, u32),
    /// Since when connections asked for are counted, how many from each place, and
    /// what puts an address in its place.
    asked: (Time, Box<[u8; PLACES]>, RandomState),
    /// The socket is of the newer kind of address: an older one is written to as the
    /// newer kind has it.
    newer: bool,
    /// The socket has been waited for since something else was last seen to: it is
    /// not waited for again until then.
    waited: bool,
}

impl Mux {
    fn now(&self) -> Time {
        Time::from_micros(self.began.elapsed().as_micros() as u64)
    }

    async fn run(mut self, mut prods: mpsc::UnboundedReceiver<Prod>) {
        let mut packet = vec![0u8; 65_536];
        let mut wrongs = 0;
        loop {
            self.waited = false;
            let due = self.timers.peek().map(|Reverse((at, ..))| self.began + Duration::from_micros(at.micros()));
            let sleep = async {
                match due {
                    Some(due) => tokio::time::sleep_until(due.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                received = self.udp.recv_from(&mut packet) => match received {
                    Ok((length, from)) => {
                        wrongs = 0;
                        self.packet(&packet[..length], from).await;
                    }
                    // Some systems tell here of a packet of ours that nobody took. It
                    // is nothing, and nobody else is kept waiting for it; but a socket
                    // that says nothing else is not asked again at once, without end.
                    Err(_) => {
                        wrongs += 1;
                        if wrongs > WRONGS {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                },
                prod = prods.recv() => match prod {
                    None | Some(Prod::Stop) => break,
                    Some(Prod::Say(key)) => self.flush(key).await,
                    Some(Prod::Dropped(key, shared)) => self.dropped(key, &shared).await,
                    Some(Prod::Dial(addr, reply)) => {
                        // If nobody waits for it any more, it is dropped, and comes
                        // back here as one nobody has.
                        let made = self.dial(addr).await;
                        let _ = reply.send(made);
                    }
                },
                () = sleep => self.timed().await,
            }
        }
        let now = self.now();
        let conns: Vec<(Key, Conn)> = self.conns.drain().collect();
        for (key, conn) in conns {
            let reset = {
                let mut inner = conn.shared.lock();
                inner.gone = true;
                let over = matches!(inner.core.state(), State::Closed(_));
                inner.reader.take().into_iter().chain(inner.writer.take()).for_each(Waker::wake);
                (!over).then(|| inner.core.reset(now))
            };
            conn.shared.changed.notify_waiters();
            if let Some(reset) = reset {
                self.datagram = reset;
                self.send(key.0).await;
            }
        }
    }

    /// Sends the packet that was made last, and says whether the socket took it. A
    /// socket takes a packet at once, or all but: it is waited on a moment, once, and
    /// not again until whatever else there is has been seen to, since it is this task
    /// that reads what comes too. What it did not take is as one lost on the way.
    async fn send(&mut self, to: SocketAddr) -> bool {
        // Nothing goes to one that is kept out: not what was still to arrive of a
        // connection that was let go, said again until it does, and not that there
        // is none. It is as lost on the way.
        if self.out(to) {
            return true;
        }
        // A socket of the newer kind of address goes to an older one by its newer name.
        let to = match to {
            SocketAddr::V4(older) if self.newer => SocketAddr::new(older.ip().to_ipv6_mapped().into(), older.port()),
            to => to,
        };
        match self.udp.try_send_to(&self.datagram, to) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if std::mem::replace(&mut self.waited, true) {
                    return false;
                }
                matches!(tokio::time::timeout(SENT_WITHIN, self.udp.send_to(&self.datagram, to)).await, Ok(Ok(_)))
            }
            // What the socket will not send at all is lost, and there is no waiting for it.
            _ => true,
        }
    }

    /// Whether uTP is not spoken to whoever is there.
    fn out(&self, there: SocketAddr) -> bool {
        self.kept_out.as_ref().is_some_and(|out| out.borrow().has(there.ip()))
    }

    async fn packet(&mut self, bytes: &[u8], from: SocketAddr) {
        let Some(packet) = Packet::read(bytes) else {
            if let Some(others) = &self.others
                && bytes.len() <= LONGEST_PACKET
            {
                let _ = others.try_send((bytes.to_vec(), from));
            }
            return;
        };
        if !self.speaks || self.out(from) {
            return;
        }
        let now = self.now();
        // An older address that came by a socket of the newer kind is the older address.
        let from = plain(from);
        let known = |id: &u16| self.conns.contains_key(&(from, *id));
        let id = match packet.kind {
            // One that says there is no such connection marks it with the number of
            // either end, and the two are one apart: it is for the connection that
            // goes by that number, or whose other end does, and for no neighbour of it.
            Kind::Reset => {
                [packet.conn, packet.conn.wrapping_sub(1), packet.conn.wrapping_add(1)].into_iter().find(|id| {
                    let conn = self.conns.get(&(from, *id));
                    conn.is_some_and(|conn| *id == packet.conn || conn.shared.lock().core.theirs() == packet.conn)
                })
            }
            _ => Some(packet.to()).filter(known),
        };
        match id {
            Some(id) => {
                let key = (from, id);
                if let Some(conn) = self.conns.get_mut(&key) {
                    let met = {
                        let mut inner = conn.shared.lock();
                        inner.core.heard(&packet, now);
                        inner.core.met()
                    };
                    // One that cannot see the answer guesses at it: a few times, and
                    // then there is nothing left to guess at.
                    if conn.coming && !met && packet.kind != Kind::Syn {
                        conn.wrong += 1;
                        if conn.wrong >= MOST_WRONG {
                            self.conns.remove(&key);
                            self.unmet.retain(|unmet| *unmet != key);
                            return;
                        }
                    }
                }
                self.flush(key).await;
            }
            None if packet.kind == Kind::Syn => self.asked(&packet, from, now).await,
            None => self.refuse(&packet, from, now).await,
        }
    }

    /// Somebody asks for a connection.
    async fn asked(&mut self, syn: &Packet<'_>, from: SocketAddr, now: Time) {
        if self.conns.len() >= MOST {
            return;
        }
        // From one address, or one network of the newer kind, which is one's own to
        // take addresses in.
        let (since, places, places_by) = &mut self.asked;
        if now.since(*since) >= FROM_ONE_WITHIN {
            (*since, **places) = (now, [0; PLACES]);
        }
        let whence = match from.ip() {
            IpAddr::V4(ip) => u128::from(u32::from(ip)),
            IpAddr::V6(ip) => u128::from(ip) >> 64 << 64 | 1,
        };
        let place = places_by.hash_one(whence) as usize % PLACES;
        if places[place] >= FROM_ONE {
            return;
        }
        places[place] += 1;
        let counted = Some((place, *since));
        let Ok(chance) = unguessable() else { return };
        let Some(core) = Connection::from(syn, u16::from_be_bytes([chance[0], chance[1]]), now) else { return };
        let key = (from, core.id());
        // A connection goes by two numbers, one apart, and one that says there is no
        // such connection names either: so no two with one address are neighbours.
        if [key.1.wrapping_sub(1), key.1.wrapping_add(1)].iter().any(|id| self.conns.contains_key(&(from, *id))) {
            return;
        }
        // No more are waited for than so many: the one that has waited longest gives way.
        while self.unmet.len() >= MOST_UNMET {
            if let Some(oldest) = self.unmet.pop_front() {
                self.conns.remove(&oldest);
            }
        }
        self.unmet.push_back(key);
        let conn = Conn { shared: Shared::new(core), scheduled: None, coming: true, wrong: 0, counted, left: None };
        self.conns.insert(key, conn);
        self.flush(key).await;
    }

    /// Answers a packet that is for no connection here, so that whoever sent it stops.
    async fn refuse(&mut self, packet: &Packet<'_>, from: SocketAddr, now: Time) {
        if now.since(self.refused.0) >= Duration::from_secs(1) {
            self.refused = (now, 0);
        }
        if self.refused.1 >= MOST_REFUSED {
            return;
        }
        if let Some(refusal) = utp::refusal(packet, now) {
            self.refused.1 += 1;
            self.datagram = refusal;
            self.send(from).await;
        }
    }

    /// Makes a connection to `addr` and asks for it.
    async fn dial(&mut self, addr: SocketAddr) -> io::Result<Stream> {
        if !self.speaks {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "uTP is not spoken here"));
        }
        let addr = plain(addr);
        if addr.is_ipv6() && !self.newer {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "the socket does not go there"));
        }
        if self.conns.len() >= MOST {
            return Err(io::Error::other("too many connections over uTP"));
        }
        let chance = unguessable()?;
        // A number no connection with that address goes by, nor is one away from: the
        // other end will go by the one after it.
        let mut id = u16::from_be_bytes([chance[0], chance[1]]);
        let taken = |id: u16| (0..3).any(|by| self.conns.contains_key(&(addr, id.wrapping_add(by).wrapping_sub(1))));
        let mut tries = 0;
        while taken(id) {
            tries += 1;
            if tries > 64 {
                return Err(io::Error::other("too many connections over uTP to one address"));
            }
            id = id.wrapping_add(u16::from(chance[4 + tries % 16]) + 3);
        }
        let seq = u16::from_be_bytes([chance[2], chance[3]]);
        let key = (addr, id);
        let shared = Shared::new(Connection::to(id, seq, self.now()));
        let conn = Conn { shared: shared.clone(), scheduled: None, coming: false, wrong: 0, counted: None, left: None };
        self.conns.insert(key, conn);
        self.flush(key).await;
        let prods = self.prods.upgrade().ok_or_else(no_socket)?;
        Ok(Stream { handle: Arc::new(Handle { shared, key, prods }) })
    }

    /// Nobody has this connection any more. What was written to it and has not got
    /// there is given a while to; then the other end is told, and it is forgotten.
    async fn dropped(&mut self, key: Key, shared: &Arc<Shared>) {
        let out = self.out(key.0);
        let Some(conn) = self.conns.get_mut(&key).filter(|conn| Arc::ptr_eq(&conn.shared, shared)) else { return };
        let now = Time::from_micros(self.began.elapsed().as_micros() as u64);
        let waits = {
            let mut inner = shared.lock();
            let waits = inner.core.state() == State::Open && !inner.core.all_arrived();
            if waits {
                inner.core.close();
            }
            waits
        };
        // What one that is kept out has not had, it is not to have: nothing is waited for.
        if waits && !out {
            conn.left = Some(now + LEFT_TO_ARRIVE);
            self.flush(key).await;
        } else {
            self.forget(key, now).await;
        }
    }

    /// Forgets a connection, telling the other end there is none if it does not know.
    async fn forget(&mut self, key: Key, now: Time) {
        let Some(conn) = self.conns.remove(&key) else { return };
        let reset = {
            let inner = conn.shared.lock();
            (!matches!(inner.core.state(), State::Closed(_))).then(|| inner.core.reset(now))
        };
        if let Some(reset) = reset {
            self.datagram = reset;
            self.send(key.0).await;
        }
    }

    /// The time has come that some connections said to be asked again at.
    async fn timed(&mut self) {
        let now = self.now();
        let mut due = Vec::new();
        while let Some(Reverse((at, addr, id))) = self.timers.peek().copied() {
            if at > now {
                break;
            }
            self.timers.pop();
            due.push((at, (addr, id)));
        }
        for (at, key) in due {
            // One that was asked meanwhile, and gave another time, is asked at that.
            if let Some(conn) = self.conns.get_mut(&key)
                && conn.scheduled == Some(at)
            {
                conn.scheduled = None;
                self.flush(key).await;
            }
        }
    }

    /// Sends what a connection has to say, wakes whoever waits for what there now is,
    /// and notes when it is to be asked again.
    async fn flush(&mut self, key: Key) {
        let Some(conn) = self.conns.get(&key) else { return };
        let shared = conn.shared.clone();
        let now = self.now();
        let (mut sent, mut took) = (0, true);
        loop {
            let more = {
                let mut inner = shared.lock();
                inner.prodded = false;
                sent < AT_A_TIME && took && inner.core.say(now, &mut self.datagram)
            };
            if !more {
                break;
            }
            took = self.send(key.0).await;
            sent += 1;
        }
        // One with much to say does not keep the rest waiting, and nor does a socket
        // that takes no more: it is told to come back, after whatever else there is.
        if (sent == AT_A_TIME || !took)
            && let Some(prods) = self.prods.upgrade()
        {
            shared.lock().prodded = true;
            let _ = prods.send(Prod::Say(key));
        }
        let (next, state, met, arrived) = {
            let mut inner = shared.lock();
            inner.wake();
            (inner.core.next(), inner.core.state(), inner.core.met(), inner.core.all_arrived())
        };
        shared.changed.notify_waiters();
        let Some(conn) = self.conns.get_mut(&key) else { return };
        if let Some(until) = conn.left {
            if arrived || now >= until || matches!(state, State::Closed(_)) {
                self.forget(key, now).await;
                return;
            }
            // It is looked at again when the time is up, whatever it says of when.
            if conn.scheduled.is_none_or(|at| until < at) {
                conn.scheduled = Some(until);
                self.timers.push(Reverse((until, key.0, key.1)));
            }
        }
        if conn.coming {
            // It never showed it was where it said: nobody has it, and nobody is told.
            if matches!(state, State::Closed(_)) {
                self.conns.remove(&key);
                self.unmet.retain(|unmet| *unmet != key);
                return;
            }
            if met {
                conn.coming = false;
                self.unmet.retain(|unmet| *unmet != key);
                // It is where it said: it is not one of those that may not be.
                if let Some((place, since)) = conn.counted.take()
                    && since == self.asked.0
                {
                    self.asked.1[place] = self.asked.1[place].saturating_sub(1);
                }
                // With nobody to take it, it is dropped, and comes back as one nobody has.
                if let Some(prods) = self.prods.upgrade() {
                    let handle = Handle { shared: shared.clone(), key, prods };
                    let _ = self.came.try_send((Stream { handle: Arc::new(handle) }, key.0));
                }
            }
        }
        if let Some(next) = next.map(|next| next.max(now + SOONEST))
            && conn.scheduled.is_none_or(|at| next < at)
        {
            conn.scheduled = Some(next);
            self.timers.push(Reverse((next, key.0, key.1)));
        }
        // Times noted for connections that are no more, or that have another time
        // since, are not looked at until they come: when they are most of what is
        // noted, what is noted is made anew.
        if self.timers.len() > 2 * self.conns.len() + STALE {
            let noted = self.conns.iter().filter_map(|(key, conn)| Some(Reverse((conn.scheduled?, key.0, key.1))));
            self.timers = noted.collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use tokio::net::UdpSocket;

    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    /// A socket of this machine's with uTP over it: where it is, how to ask for
    /// connections by it, and those that come to it.
    async fn here(speaks: bool) -> (SocketAddr, Socket, mpsc::Receiver<(Stream, SocketAddr)>) {
        let udp = Arc::new(Udp::of(UdpSocket::bind("127.0.0.1:0").await.unwrap()));
        let at = udp.local_addr().unwrap();
        let (came, coming) = mpsc::channel(16);
        (at, Socket::start(udp, speaks, None, came), coming)
    }

    fn some(length: usize, seed: u8) -> Vec<u8> {
        (0..length).map(|at| (at as u8).wrapping_mul(31).wrapping_add((at >> 8) as u8) ^ seed).collect()
    }

    #[tokio::test]
    async fn what_is_written_at_one_end_is_read_at_the_other_both_ways_at_once() {
        let (_, asking, _) = here(true).await;
        let (there, answering, mut coming) = here(true).await;
        let ours = asking.dialer().dial(there).await.unwrap();
        // The one who asked says something first, as a peer does; and then the other
        // has it as one that came.
        let (mut read, mut write) = (ours.clone(), ours);
        write.write_all(b"hello").await.unwrap();
        let (theirs, _) = tokio::time::timeout(LONG, coming.recv()).await.unwrap().unwrap();
        let (mut their_read, mut their_write) = (theirs.clone(), theirs);
        let mut hello = [0; 5];
        their_read.read_exact(&mut hello).await.unwrap();
        assert_eq!(&hello, b"hello");

        let (there_and, back) = (some(3 << 20, 1), some(2 << 20, 2));
        let writing = tokio::spawn({
            let there_and = there_and.clone();
            async move {
                write.write_all(&there_and).await.unwrap();
                write
            }
        });
        let answering_back = tokio::spawn({
            let back = back.clone();
            async move {
                their_write.write_all(&back).await.unwrap();
                their_write
            }
        });
        let reading = tokio::spawn(async move {
            let mut came = vec![0; 3 << 20];
            their_read.read_exact(&mut came).await.unwrap();
            (came, their_read)
        });
        let mut came_back = vec![0; 2 << 20];
        tokio::time::timeout(LONG, read.read_exact(&mut came_back)).await.unwrap().unwrap();
        let (came, mut their_read) = tokio::time::timeout(LONG, reading).await.unwrap().unwrap();
        assert!(came == there_and && came_back == back);
        let (write, their_write) = (writing.await.unwrap(), answering_back.await.unwrap());

        // One end says it is done: the other reads to the end, and no further.
        let mut write = write;
        write.shutdown().await.unwrap();
        assert_eq!(write.write(b"more").await.map_err(|error| error.kind()), Err(io::ErrorKind::BrokenPipe));
        let mut rest = Vec::new();
        tokio::time::timeout(LONG, their_read.read_to_end(&mut rest)).await.unwrap().unwrap();
        assert!(rest.is_empty());
        // What is written and then let go of gets there all the same; and then the
        // other end is told there is no such connection any more.
        let last = some(200_000, 3);
        let mut their_write = their_write;
        their_write.write_all(&last).await.unwrap();
        drop((their_read, their_write));
        let mut came_last = Vec::new();
        tokio::time::timeout(LONG, read.read_to_end(&mut came_last)).await.unwrap().unwrap();
        assert!(came_last == last);
        let told = async {
            loop {
                match write.write(b"more").await.map_err(|error| error.kind()) {
                    Err(io::ErrorKind::BrokenPipe) => tokio::time::sleep(Duration::from_millis(5)).await,
                    other => break other,
                }
            }
        };
        assert_eq!(tokio::time::timeout(LONG, told).await.unwrap(), Err(io::ErrorKind::ConnectionReset));
        asking.stop().await;
        answering.stop().await;
    }

    #[tokio::test]
    async fn a_socket_of_the_newer_kind_of_address_goes_to_the_older_kind_and_is_come_to_from_it() {
        // Not every machine has such a socket, or one that takes both kinds.
        let Ok(newer) = UdpSocket::bind("[::]:0").await else { return };
        if socket2::SockRef::from(&newer).only_v6().unwrap_or(true) {
            return;
        }
        let port = newer.local_addr().unwrap().port();
        let (came, mut coming_to_newer) = mpsc::channel(4);
        let newer = Socket::start(Arc::new(Udp::of(newer)), true, None, came);
        let (older_at, older, mut coming_to_older) = here(true).await;
        for (asking, there, coming, whence) in [
            (&newer, older_at, &mut coming_to_older, None),
            (&older, SocketAddr::from(([127, 0, 0, 1], port)), &mut coming_to_newer, Some(older_at)),
        ] {
            let mut ours = asking.dialer().dial(there).await.unwrap();
            ours.write_all(b"hello").await.unwrap();
            let (mut theirs, from) = tokio::time::timeout(LONG, coming.recv()).await.unwrap().unwrap();
            // Whoever comes from an older address is at that address, as it is written.
            assert!(from.is_ipv4() && whence.is_none_or(|whence| whence == from), "{from}");
            let mut hello = [0; 5];
            theirs.read_exact(&mut hello).await.unwrap();
            theirs.write_all(b"again").await.unwrap();
            ours.read_exact(&mut hello).await.unwrap();
            assert_eq!(&hello, b"again");
        }
        newer.stop().await;
        older.stop().await;
    }

    /// How fast it goes with nothing between: `cargo test --release -p torrent-drive
    /// --lib how_fast_it -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a measurement"]
    async fn how_fast_it_goes_on_one_machine() {
        let (_, asking, _) = here(true).await;
        let (there, answering, mut coming) = here(true).await;
        let mut ours = asking.dialer().dial(there).await.unwrap();
        ours.write_all(b"hello").await.unwrap();
        let (mut theirs, _) = coming.recv().await.unwrap();
        let much = 256 << 20;
        let began = Instant::now();
        let writing = tokio::spawn(async move {
            let some = some(1 << 16, 5);
            for _ in 0..much >> 16 {
                ours.write_all(&some).await.unwrap();
            }
            ours.shutdown().await.unwrap();
            ours
        });
        let mut came = 0;
        let mut some = vec![0; 1 << 16];
        loop {
            match theirs.read(&mut some).await.unwrap() {
                0 => break,
                read => came += read,
            }
        }
        let took = began.elapsed();
        assert_eq!(came, much + 5);
        println!("{} MiB in {took:.2?}: {:.0} MiB a second", much >> 20, (much >> 20) as f64 / took.as_secs_f64());
        drop(writing.await.unwrap());
        asking.stop().await;
        answering.stop().await;
    }

    #[tokio::test]
    async fn what_is_not_utp_is_somebody_elses_and_where_utp_is_not_spoken_nobody_answers() {
        // A socket where uTP is spoken, shared with whoever has the rest.
        let udp = Arc::new(Udp::of(UdpSocket::bind("127.0.0.1:0").await.unwrap()));
        let there = udp.local_addr().unwrap();
        let (others, mut to_others) = mpsc::channel(4);
        let (came, mut coming) = mpsc::channel(1);
        let shared = Socket::start(udp, true, Some(others), came);
        let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let from = stranger.local_addr().unwrap();
        stranger.send_to(b"d1:y1:qe", there).await.unwrap();
        let (bytes, whence) = tokio::time::timeout(LONG, to_others.recv()).await.unwrap().unwrap();
        assert_eq!((&bytes[..], whence), (&b"d1:y1:qe"[..], from));

        // What looks like uTP and is for no connection is answered so that it stops;
        // and one who only asks, and never says the answer came, is handed to nobody.
        let mut data = Vec::new();
        let packet = Packet {
            kind: Kind::Data,
            conn: 7,
            sent: 1,
            delay: 0,
            window: 1000,
            seq: 5,
            ack: 9,
            also: &[],
            data: b"x",
        };
        packet.write(&mut data);
        stranger.send_to(&data, there).await.unwrap();
        let mut answer = [0; 64];
        let (length, _) = tokio::time::timeout(LONG, stranger.recv_from(&mut answer)).await.unwrap().unwrap();
        let refusal = Packet::read(&answer[..length]).unwrap();
        assert_eq!((refusal.kind, refusal.conn, refusal.ack), (Kind::Reset, 7, 5));
        let mut syn = Vec::new();
        Packet { kind: Kind::Syn, conn: 40, ..packet }.write(&mut syn);
        stranger.send_to(&syn[..utp::HEADER], there).await.unwrap();
        let (length, _) = tokio::time::timeout(LONG, stranger.recv_from(&mut answer)).await.unwrap().unwrap();
        let answered = Packet::read(&answer[..length]).unwrap();
        assert_eq!((answered.kind, answered.conn, answered.ack, length), (Kind::State, 40, 5, utp::HEADER));
        assert!(tokio::time::timeout(Duration::from_millis(300), coming.recv()).await.is_err());

        // One that guesses at what the answer said is heard three times and no more:
        // after that, the right number shows nothing, and is told so.
        let says = |ack: u16| {
            let mut said = Vec::new();
            Packet { kind: Kind::Data, conn: 41, seq: 6, ack, ..packet }.write(&mut said);
            said
        };
        for wrong in 1..=3 {
            stranger.send_to(&says(answered.seq.wrapping_sub(1).wrapping_add(wrong)), there).await.unwrap();
        }
        stranger.send_to(&says(answered.seq.wrapping_sub(1)), there).await.unwrap();
        let (length, _) = tokio::time::timeout(LONG, stranger.recv_from(&mut answer)).await.unwrap().unwrap();
        assert_eq!(Packet::read(&answer[..length]).unwrap().kind, Kind::Reset);
        assert!(tokio::time::timeout(Duration::from_millis(300), coming.recv()).await.is_err());
        // Where it is not spoken, nothing of it is answered, and none can be asked for.
        let (deaf, silent, _) = here(false).await;
        stranger.send_to(&syn[..utp::HEADER], deaf).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), stranger.recv_from(&mut answer)).await.is_err());
        assert_eq!(silent.dialer().dial(there).await.err().map(|error| error.kind()), Some(io::ErrorKind::Unsupported));
        // One that asks where it is spoken and nobody takes those that come is told
        // there is no such connection, once it has said something.
        drop(coming);
        let (_, asking, _) = here(true).await;
        let mut ours = asking.dialer().dial(there).await.unwrap();
        ours.write_all(b"hello").await.unwrap();
        let mut more = [0; 1];
        let ended = tokio::time::timeout(LONG, ours.read(&mut more)).await.unwrap();
        assert_eq!(ended.map_err(|error| error.kind()), Err(io::ErrorKind::ConnectionReset));
        // A socket that is let go of goes on for those who have connections by it,
        // and for whoever can still ask for one.
        let (taking, taken, mut kept) = here(true).await;
        let (_, let_go, _) = here(true).await;
        let asks = let_go.dialer();
        let mut before = asks.dial(taking).await.unwrap();
        drop(let_go);
        let mut after = asks.dial(taking).await.unwrap();
        for ours in [&mut before, &mut after] {
            ours.write_all(b"hello").await.unwrap();
            let (mut theirs, _) = tokio::time::timeout(LONG, kept.recv()).await.unwrap().unwrap();
            theirs.write_all(b"again").await.unwrap();
            let mut again = [0; 5];
            tokio::time::timeout(LONG, ours.read_exact(&mut again)).await.unwrap().unwrap();
            assert_eq!(&again, b"again");
        }
        // And when the socket is closed, whoever has a connection by it is told.
        let (_, closing, _) = here(true).await;
        let mut held = closing.dialer().dial(taking).await.unwrap();
        closing.stop().await;
        let ended = tokio::time::timeout(LONG, held.read(&mut more)).await.unwrap();
        assert_eq!(ended.map_err(|error| error.kind()), Err(io::ErrorKind::NotConnected));
        taken.stop().await;
        // And from one address so many that do not show the answer reached them are
        // begun in ten seconds, and no more: one was, above, by the stranger. The one
        // nobody took showed it, and is not counted.
        let mut begun = 1;
        // (Not by numbers next to one another, which one address does not have two of.)
        for conn in (100..160).step_by(3) {
            let mut syn = Vec::new();
            Packet { kind: Kind::Syn, conn, ..packet }.write(&mut syn);
            stranger.send_to(&syn[..utp::HEADER], there).await.unwrap();
            if tokio::time::timeout(Duration::from_millis(200), stranger.recv_from(&mut answer)).await.is_ok() {
                begun += 1;
            } else {
                break;
            }
        }
        assert_eq!(begun, FROM_ONE);
        shared.stop().await;
    }
}
