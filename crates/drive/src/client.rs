//! A client: the port peers come to, and the torrents behind it.
//!
//! Each torrent is one task that owns a `torrent_core::torrent::Torrent` and is the only
//! one to touch it. Everything that happens reaches that task as an event (a message
//! from a peer, a piece hashed, a tracker's peers, a second gone by); it tells the
//! torrent, and then does whatever the torrent says is to be done. The task never waits
//! on a socket or on the disk: a peer too slow to be written to is dropped, and the disk
//! answers when it has.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc, watch},
    task::JoinHandle,
    time::MissedTickBehavior,
};
use torrent_core::{
    Bitfield, InfoHash, PeerId,
    metainfo::{Info, Metainfo},
    picker::PeerKey,
    time::Time,
    torrent::{Hello, Holdup, Output, Torrent, Verdict, Why},
    wire::{Decoder, HANDSHAKE_LEN, Handshake, PIECE_HEADER_LEN, Reserved, normalised},
};

use crate::{
    announce::{Counters, Phase, Tier, Tracker, TrackerState, chance},
    disk::{Disk, Done, Held, Job, Start},
    peer::{self, FromPeer, Line, ToPeer},
};

/// How a client is set up.
#[derive(Debug, Clone)]
pub struct Config {
    /// Where peers come to. Port 0 is "whichever is free".
    pub listen: SocketAddr,
    /// The most peers one torrent is connected to.
    pub most_peers: usize,
    /// The most peers being reached at once, for one torrent.
    pub dials_at_once: usize,
    /// How each torrent is to behave.
    pub torrent: torrent_core::torrent::Config,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            listen: ([0, 0, 0, 0], 6881).into(),
            most_peers: 50,
            dials_at_once: 8,
            torrent: torrent_core::torrent::Config::default(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    /// A torrent with the hash trees of v2 and nothing else. They are not asked of peers
    /// yet, and a piece cannot be checked without them.
    #[error("a torrent of the second version only cannot be downloaded yet")]
    OnlyV2,
    #[error("the torrent is here already")]
    AlreadyHere,
}

/// A torrent to add.
#[derive(Debug, Clone)]
pub struct Add {
    pub info: Arc<Info>,
    pub info_hash: InfoHash,
    /// The trackers, in their tiers.
    pub trackers: Vec<Vec<String>>,
    /// The folder its files go in.
    pub dir: PathBuf,
    /// The folder its journal is kept in.
    pub state: PathBuf,
    pub start: Start,
    /// Peers known already.
    pub peers: Vec<SocketAddr>,
}

impl Add {
    pub fn new(torrent: Metainfo, dir: impl Into<PathBuf>, state: impl Into<PathBuf>) -> Add {
        Add {
            info: Arc::new(torrent.info),
            info_hash: torrent.info_hash,
            trackers: torrent.announce,
            dir: dir.into(),
            state: state.into(),
            start: Start::default(),
            peers: Vec::new(),
        }
    }
}

/// How a torrent stands.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub pieces: u32,
    pub have: u32,
    /// Bytes of all its pieces, and of those still to come.
    pub size: u64,
    pub left: u64,
    /// Bytes that came and were kept, sent, and that came for nothing.
    pub downloaded: u64,
    pub uploaded: u64,
    pub wasted: u64,
    /// Bytes a second, over the last few.
    pub down_rate: f64,
    pub up_rate: f64,
    pub peers: usize,
    /// Peers heard of and not connected to.
    pub known: usize,
    pub finished: bool,
    /// Why nothing is coming, when nothing is.
    pub holdup: Option<Holdup>,
    /// The disk would not, and the torrent has stopped: why.
    pub error: Option<String>,
    /// Why the connection that ended last ended, as the socket had it.
    pub last_parting: Option<String>,
    pub trackers: Vec<Tracker>,
}

pub(crate) enum Event {
    Peer(PeerKey, FromPeer),
    Disk(Done),
    /// A peer came to us, and has said who it is.
    Came {
        stream: TcpStream,
        theirs: Handshake,
        addr: SocketAddr,
    },
    /// A peer we went to was reached, or was not.
    Dialed {
        addr: SocketAddr,
        result: io::Result<(TcpStream, Handshake)>,
    },
    /// Peers heard of.
    Found(Vec<SocketAddr>),
    Stop,
}

struct Shared {
    peer_id: PeerId,
    port: u16,
    key: u32,
    config: Config,
    torrents: Mutex<HashMap<[u8; 20], mpsc::Sender<Event>>>,
}

impl Shared {
    fn torrents(&self) -> std::sync::MutexGuard<'_, HashMap<[u8; 20], mpsc::Sender<Event>>> {
        self.torrents.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The port peers come to and the torrents behind it. Dropping it closes the port; each
/// torrent runs until its [`Handle`] stops it.
pub struct Client {
    shared: Arc<Shared>,
    accepting: JoinHandle<()>,
}

/// How many peers that came may be saying who they are at once. More are not let in:
/// each is a socket held for as long as it says nothing.
const GREETINGS_AT_ONCE: usize = 64;
/// How many events wait for a torrent's task before those who bring them wait themselves.
const EVENTS: usize = 4096;
/// How many messages wait to be written to a peer before it is taken for one that does
/// not read.
const TO_WRITE: usize = 2048;
/// The most peers heard of that are kept to be tried.
const MOST_KNOWN: usize = 5000;
/// How long a peer that could not be reached, or was parted with, is left alone; twice
/// as long each time, up to the longest.
const FIRST_REDIAL: Duration = Duration::from_secs(60);
const LONGEST_REDIAL: Duration = Duration::from_secs(60 * 60);
/// The most peers remembered as tried.
const MOST_TRIED: usize = 20_000;

impl Client {
    pub async fn start(config: Config) -> io::Result<Client> {
        let listener = TcpListener::bind(config.listen).await?;
        let port = listener.local_addr()?.port();
        let random = chance().to_le_bytes();
        let more = chance().to_le_bytes();
        let random: [u8; 12] = std::array::from_fn(|at| {
            // Letters and digits: some trackers will have nothing else in an id.
            let byte = if at < 8 { random[at] } else { more[at - 8] };
            b"0123456789abcdefghijklmnopqrstuvwxyz"[(byte % 36) as usize]
        });
        let peer_id = PeerId::ours(*b"BS", *b"0200", random);
        let shared =
            Arc::new(Shared { peer_id, port, key: chance() as u32, config, torrents: Mutex::new(HashMap::new()) });
        let greetings = Arc::new(Semaphore::new(GREETINGS_AT_ONCE));
        let accepting = tokio::spawn({
            let shared = shared.clone();
            async move {
                loop {
                    let Ok((mut stream, addr)) = listener.accept().await else {
                        // Out of sockets, most likely: there will be some again.
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let Ok(turn) = greetings.clone().try_acquire_owned() else { continue };
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        let theirs = peer::greeted(&mut stream).await;
                        drop(turn);
                        let Ok(theirs) = theirs else { return };
                        let torrent = shared.torrents().get(&theirs.info_hash).cloned();
                        if let Some(torrent) = torrent {
                            let _ = torrent.try_send(Event::Came { stream, theirs, addr });
                        }
                    });
                }
            }
        });
        Ok(Client { shared, accepting })
    }

    /// The port peers come to.
    pub fn port(&self) -> u16 {
        self.shared.port
    }

    pub fn peer_id(&self) -> PeerId {
        self.shared.peer_id
    }

    /// Adds a torrent and starts it. With [`Start::Check`] this is as long as reading
    /// all its files takes.
    pub async fn add(&self, add: Add) -> Result<Handle, Error> {
        let Add { info, info_hash, trackers, dir, state, start, peers } = add;
        let swarm = match info_hash.v1() {
            Some(v1) if info.v1_pieces.is_some() => v1.0,
            _ => return Err(Error::OnlyV2),
        };
        let (events, coming) = mpsc::channel(EVENTS);
        {
            let mut torrents = self.shared.torrents();
            if torrents.contains_key(&swarm) {
                return Err(Error::AlreadyHere);
            }
            torrents.insert(swarm, events.clone());
        }
        let journal = state.join(format!("{}.journal", torrent_core::ids::to_hex(&swarm)));
        let report = {
            let events = events.clone();
            move |done| drop(events.blocking_send(Event::Disk(done)))
        };
        let opening = {
            let info = info.clone();
            tokio::task::spawn_blocking(move || Disk::open(&dir, &journal, info, swarm, start, report))
        };
        let opened = match opening.await {
            Ok(opened) => opened,
            Err(_) => Err(io::Error::other("the disk's thread could not be started")),
        };
        let (disk, have) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                self.shared.torrents().remove(&swarm);
                return Err(error.into());
            }
        };

        let layout = Arc::new(info.layout.clone());
        let here: u64 = have.ones().map(|piece| u64::from(layout.piece_len(piece))).sum();
        let whole = have.all();
        let config = torrent_core::torrent::Config { seed: chance(), ..self.shared.config.torrent.clone() };
        let torrent = Torrent::new(layout, &have, config);
        let counters = Counters { uploaded: 0, downloaded: 0, left: info.layout.size() - here };
        let (counters_out, counters_in) = watch::channel(counters);
        let (phase_out, phase_in) = watch::channel(if whole { Phase::Whole } else { Phase::Fetching });
        // How it stands is known from the start, not from the first second on.
        let size = info.layout.size();
        let stats = Stats {
            pieces: have.len(),
            have: have.count(),
            size,
            left: size - here,
            finished: torrent.is_finished(),
            ..Stats::default()
        };
        let (stats_out, stats_in) = watch::channel(stats);

        // Each tier is kept by itself: the trackers of one are each other's stand-ins, and
        // those of another are another way to the swarm.
        let states = Arc::new(Mutex::new(Vec::new()));
        let mut tiers = Vec::new();
        for tier in trackers {
            let mut urls = Vec::new();
            for url in tier {
                let mut states = states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                urls.push((url.clone(), states.len()));
                states.push(Tracker { url, state: TrackerState::NotAsked });
            }
            let tier = Tier {
                urls,
                swarm,
                peer_id: self.shared.peer_id,
                port: self.shared.port,
                key: self.shared.key,
                counters: counters_in.clone(),
                phase: phase_in.clone(),
                states: states.clone(),
            };
            let events = events.clone();
            tiers.push(tokio::spawn(tier.keep(move |peers| drop(events.try_send(Event::Found(peers))))));
        }

        let running = Running {
            shared: self.shared.clone(),
            decoder: Decoder::for_pieces(info.piece_count()),
            info,
            swarm,
            torrent,
            disk: Some(disk),
            events: events.clone(),
            lines: HashMap::new(),
            air: HashMap::new(),
            next_key: 0,
            began: Instant::now(),
            known: VecDeque::new(),
            queued: HashSet::new(),
            tried: HashMap::new(),
            banned: HashSet::new(),
            ourselves: HashSet::new(),
            dialing: HashSet::new(),
            here,
            error: None,
            last_parting: None,
            rates: Rates::default(),
            stats: stats_out,
            phase: phase_out,
            counters: counters_out,
            states,
            tiers,
        };
        let _ = events.try_send(Event::Found(peers));
        let task = tokio::spawn(running.run(coming));
        Ok(Handle { stats: stats_in, events, task })
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

/// A torrent that is running.
pub struct Handle {
    stats: watch::Receiver<Stats>,
    events: mpsc::Sender<Event>,
    task: JoinHandle<()>,
}

impl Handle {
    /// How it stands now. Told anew every second, and at once when the torrent is whole.
    pub fn stats(&self) -> Stats {
        self.stats.borrow().clone()
    }

    /// Waits until how it stands has been told anew.
    pub async fn changed(&mut self) -> Stats {
        let _ = self.stats.changed().await;
        self.stats.borrow_and_update().clone()
    }

    /// Waits until everything wanted is here; or until the torrent has stopped for good,
    /// with why.
    pub async fn finished(&mut self) -> Result<(), String> {
        loop {
            {
                let stats = self.stats.borrow_and_update();
                if let Some(error) = &stats.error {
                    return Err(error.clone());
                }
                if stats.finished {
                    return Ok(());
                }
            }
            if self.stats.changed().await.is_err() {
                return Err("the torrent was stopped".to_owned());
            }
        }
    }

    /// Tells it of peers.
    pub fn add_peers(&self, peers: Vec<SocketAddr>) {
        let _ = self.events.try_send(Event::Found(peers));
    }

    /// Stops it: its trackers are told, and what was written is made safe before this
    /// returns.
    pub async fn stop(self) {
        let _ = self.events.send(Event::Stop).await;
        let _ = self.task.await;
    }
}

struct Conn {
    line: Line,
    addr: SocketAddr,
    id: PeerId,
}

#[derive(Clone, Copy)]
struct Tried {
    at: Instant,
    times: u32,
}

/// Bytes a second, from what the counters were a second ago, smoothed.
#[derive(Default)]
struct Rates {
    downloaded: u64,
    uploaded: u64,
    down: f64,
    up: f64,
    at: Option<Instant>,
}

impl Rates {
    fn measure(&mut self, downloaded: u64, uploaded: u64) {
        let now = Instant::now();
        if let Some(passed) = self.at.map(|at| now.duration_since(at).as_secs_f64()).filter(|passed| *passed > 0.0) {
            let smooth = |was: f64, bytes: u64| 0.7 * was + 0.3 * (bytes as f64 / passed);
            self.down = smooth(self.down, downloaded - self.downloaded);
            self.up = smooth(self.up, uploaded - self.uploaded);
        }
        (self.downloaded, self.uploaded, self.at) = (downloaded, uploaded, Some(now));
    }
}

struct Running {
    shared: Arc<Shared>,
    decoder: Decoder,
    info: Arc<Info>,
    swarm: [u8; 20],
    torrent: Torrent,
    disk: Option<Disk>,
    events: mpsc::Sender<Event>,
    lines: HashMap<PeerKey, Conn>,
    /// Blocks of pieces that are not whole yet.
    air: HashMap<u32, Vec<Option<Held>>>,
    next_key: u32,
    began: Instant,
    /// Peers heard of, to be tried in the order they were heard of.
    known: VecDeque<SocketAddr>,
    queued: HashSet<SocketAddr>,
    /// Peers that were tried, and when: they are left alone for a while.
    tried: HashMap<SocketAddr, Tried>,
    /// Where a peer that lied came from. Nothing from there is taken again.
    banned: HashSet<IpAddr>,
    /// Addresses that turned out to be our own.
    ourselves: HashSet<SocketAddr>,
    dialing: HashSet<SocketAddr>,
    /// Bytes of the pieces that are here.
    here: u64,
    error: Option<String>,
    last_parting: Option<String>,
    rates: Rates,
    stats: watch::Sender<Stats>,
    phase: watch::Sender<Phase>,
    counters: watch::Sender<Counters>,
    states: Arc<Mutex<Vec<Tracker>>>,
    tiers: Vec<JoinHandle<()>>,
}

impl Running {
    fn now(&self) -> Time {
        Time::from_micros(self.began.elapsed().as_micros() as u64)
    }

    fn ours(&self) -> Handshake {
        let v2 = matches!(self.info.version, torrent_core::metainfo::Version::Hybrid);
        Handshake { reserved: Reserved::ours(false, v2), info_hash: self.swarm, peer_id: self.shared.peer_id }
    }

    async fn run(mut self, mut coming: mpsc::Receiver<Event>) {
        let mut second = tokio::time::interval(Duration::from_secs(1));
        second.set_missed_tick_behavior(MissedTickBehavior::Skip);
        self.tell();
        'running: loop {
            tokio::select! {
                event = coming.recv() => {
                    let Some(event) = event else { break };
                    if !self.happened(event) {
                        break;
                    }
                    // Whatever else has come meanwhile, before anything is done about it:
                    // a peer is asked once for what ten blocks arriving made room for.
                    for _ in 0..256 {
                        let Ok(event) = coming.try_recv() else { break };
                        if !self.happened(event) {
                            break 'running;
                        }
                    }
                }
                _ = second.tick() => {
                    let now = self.now();
                    self.torrent.tick(now);
                    self.act();
                    self.tell();
                }
            }
            self.act();
            self.dial();
        }
        self.wind_up().await;
    }

    /// Something happened. `false` is "stop".
    fn happened(&mut self, event: Event) -> bool {
        let now = self.now();
        match event {
            Event::Peer(key, _) if !self.lines.contains_key(&key) => {}
            Event::Peer(key, FromPeer::Frame(frame)) => match self.decoder.decode(&frame) {
                Ok(Some((message, _))) => {
                    if let Verdict::Keep(block) = self.torrent.message(key, &message, now) {
                        let blocks = self.info.layout.blocks_in(block.piece) as usize;
                        let piece = self.air.entry(block.piece).or_insert_with(|| (0..blocks).map(|_| None).collect());
                        if let Some(place) = piece.get_mut(block.index as usize) {
                            *place = Some(Held { frame, at: PIECE_HEADER_LEN });
                        }
                    }
                }
                Ok(None) | Err(_) => self.part(key),
            },
            Event::Peer(key, FromPeer::Sent(request)) => self.torrent.sent(key, request, now),
            Event::Peer(key, FromPeer::Closed(why)) => {
                self.last_parting = Some(why);
                self.part(key);
            }
            Event::Disk(Done::Checked { piece, result }) => self.torrent.checked(piece, result, now),
            Event::Disk(Done::Read { peer, request, data }) => {
                let full = self
                    .lines
                    .get(&peer)
                    .is_some_and(|conn| conn.line.to_write.try_send(ToPeer::Block { request, data }).is_err());
                if full {
                    self.part(peer);
                }
            }
            Event::Disk(Done::Failed(why)) => {
                // Nothing can be kept and nothing given: the torrent stands still, and says why.
                self.error = Some(why);
                for key in self.lines.keys().copied().collect::<Vec<_>>() {
                    self.part(key);
                }
                self.disk = None;
                self.tell();
            }
            Event::Came { stream, theirs, addr } => self.meet(stream, theirs, addr, false),
            Event::Dialed { addr, result } => {
                self.dialing.remove(&addr);
                match result {
                    Ok((stream, theirs)) => self.meet(stream, theirs, addr, true),
                    Err(_) => self.leave_alone(addr),
                }
            }
            Event::Found(peers) => {
                for addr in peers {
                    let addr = normalised(addr);
                    let resting = self.tried.get(&addr).is_some_and(|tried| {
                        let rest = FIRST_REDIAL * 2u32.saturating_pow(tried.times.saturating_sub(1)).min(64);
                        tried.at.elapsed() < rest.min(LONGEST_REDIAL)
                    });
                    let connected = self.lines.values().any(|conn| conn.addr == addr);
                    let not_one = self.banned.contains(&addr.ip()) || self.ourselves.contains(&addr);
                    let taken = resting || connected || self.dialing.contains(&addr) || not_one;
                    if !taken && self.known.len() < MOST_KNOWN && self.queued.insert(addr) {
                        self.known.push_back(addr);
                    }
                }
            }
            Event::Stop => return false,
        }
        true
    }

    /// A peer and we have shaken hands, or it has and we are about to.
    fn meet(&mut self, stream: TcpStream, theirs: Handshake, addr: SocketAddr, we_went: bool) {
        let addr = normalised(addr);
        if theirs.peer_id == self.shared.peer_id {
            // Ourselves, by an address a tracker gave us: not one to go to again. The
            // address and not all of where it is: others may be behind it with us.
            self.ourselves.insert(addr);
            return;
        }
        let twice = self.lines.values().any(|conn| conn.id == theirs.peer_id);
        let full = self.lines.len() >= self.shared.config.most_peers;
        if twice || full || self.error.is_some() || self.banned.contains(&addr.ip()) {
            return;
        }
        let key = PeerKey(self.next_key);
        self.next_key += 1;
        let mut greeting = Vec::new();
        if !we_went {
            greeting.reserve(HANDSHAKE_LEN);
            self.ours().encode(&mut greeting);
        }
        let wrap = move |what| Event::Peer(key, what);
        let line = peer::run(stream, greeting, self.decoder, TO_WRITE, self.events.clone(), wrap);
        self.lines.insert(key, Conn { line, addr, id: theirs.peer_id });
        // What we know is in our handshake always; what both know is what the peer's adds.
        let hello = Hello { fast: theirs.reserved.fast(), extended: theirs.reserved.extension_protocol() };
        let now = self.now();
        self.torrent.peer_connected(key, hello, now);
    }

    /// A peer is not to be tried again for a while, longer each time.
    fn leave_alone(&mut self, addr: SocketAddr) {
        let times = self.tried.get(&addr).map_or(0, |tried| tried.times) + 1;
        // Those left alone longest ago have had their rest, whatever it was.
        if self.tried.len() >= MOST_TRIED {
            self.tried.retain(|_, tried| tried.at.elapsed() < LONGEST_REDIAL);
        }
        if self.tried.len() < MOST_TRIED {
            self.tried.insert(addr, Tried { at: Instant::now(), times });
        }
    }

    /// A connection is over, by the peer's doing or the socket's.
    fn part(&mut self, key: PeerKey) {
        if let Some(conn) = self.lines.remove(&key) {
            self.leave_alone(conn.addr);
            let now = self.now();
            self.torrent.peer_closed(key, now);
        }
    }

    /// Does everything the torrent says is to be done.
    fn act(&mut self) {
        while let Some(output) = self.torrent.poll() {
            match output {
                Output::Send { peer, message } => {
                    let full = self
                        .lines
                        .get(&peer)
                        .is_some_and(|conn| conn.line.to_write.try_send(ToPeer::Message(message)).is_err());
                    if full {
                        self.part(peer);
                    }
                }
                Output::Upload { peer, request } => self.ask(Job::Read { peer, request }),
                Output::Check { piece } => {
                    let blocks: Option<Vec<Held>> =
                        self.air.remove(&piece).and_then(|blocks| blocks.into_iter().collect());
                    match blocks {
                        Some(blocks) => self.ask(Job::Check { piece, blocks }),
                        // The torrent counted blocks that are not here: it is told the
                        // piece is wrong, and fetches it again.
                        None => {
                            let now = self.now();
                            self.torrent.checked(piece, torrent_core::torrent::Checked::Bad, now);
                        }
                    }
                }
                Output::Save { piece } => {
                    self.here += u64::from(self.info.layout.piece_len(piece));
                    self.ask(Job::Save { piece });
                }
                Output::Discard { piece, remember } => {
                    self.air.remove(&piece);
                    self.ask(Job::Discard { piece, remember });
                }
                Output::DiscardBlocks { piece, blocks } => {
                    if let Some(held) = self.air.get_mut(&piece) {
                        for block in blocks {
                            if let Some(place) = held.get_mut(block as usize) {
                                *place = None;
                            }
                        }
                    }
                }
                Output::Close { peer, why } => {
                    if let Some(conn) = self.lines.remove(&peer) {
                        if why == Why::Lied {
                            self.banned.insert(conn.addr.ip());
                        }
                        self.leave_alone(conn.addr);
                    }
                }
                Output::Finished => {
                    self.phase.send_if_modified(|phase| {
                        let fetching = *phase == Phase::Fetching;
                        if fetching {
                            *phase = Phase::Completed;
                        }
                        fetching
                    });
                    self.tell();
                }
            }
        }
    }

    fn ask(&mut self, job: Job) {
        if let Some(disk) = &self.disk {
            disk.ask(job);
        }
    }

    /// Goes to peers heard of, while there is room for more and something to get.
    fn dial(&mut self) {
        let config = &self.shared.config;
        while self.error.is_none()
            && !self.torrent.is_finished()
            && self.dialing.len() < config.dials_at_once
            && self.lines.len() + self.dialing.len() < config.most_peers
        {
            let Some(addr) = self.known.pop_front() else { break };
            self.queued.remove(&addr);
            if self.banned.contains(&addr.ip()) || self.lines.values().any(|conn| conn.addr == addr) {
                continue;
            }
            self.dialing.insert(addr);
            let (events, ours) = (self.events.clone(), self.ours());
            tokio::spawn(async move {
                let result = peer::dial(addr, ours).await;
                let _ = events.send(Event::Dialed { addr, result }).await;
            });
        }
    }

    /// Says how the torrent stands, to whoever watches and to the trackers.
    fn tell(&mut self) {
        let size = self.info.layout.size();
        let (downloaded, uploaded) = (self.torrent.downloaded(), self.torrent.uploaded());
        self.rates.measure(downloaded, uploaded);
        let left = size - self.here.min(size);
        self.counters.send_replace(Counters { uploaded, downloaded, left });
        let have: &Bitfield = self.torrent.have();
        let stats = Stats {
            pieces: have.len(),
            have: have.count(),
            size,
            left,
            downloaded,
            uploaded,
            wasted: self.torrent.wasted(),
            down_rate: self.rates.down,
            up_rate: self.rates.up,
            peers: self.lines.len(),
            known: self.known.len(),
            finished: self.torrent.is_finished(),
            holdup: self.torrent.holdup(self.now()),
            error: self.error.clone(),
            last_parting: self.last_parting.clone(),
            trackers: self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone(),
        };
        self.stats.send_replace(stats);
    }

    /// Stops: the trackers are told, the peers let go, and what was written made safe.
    async fn wind_up(mut self) {
        let completed = *self.phase.borrow() == Phase::Completed;
        self.phase.send_replace(Phase::Stopped { completed });
        self.lines.clear();
        for tier in self.tiers.drain(..) {
            let _ = tier.await;
        }
        if let Some(disk) = self.disk.take() {
            let _ = tokio::task::spawn_blocking(move || disk.close()).await;
        }
        self.shared.torrents().remove(&self.swarm);
        self.tell();
    }
}
