//! Asking trackers, over the network.
//!
//! What is asked and how the answer reads is `torrent_core::tracker`'s; here are the
//! sockets, and the keeping of a tier: its trackers are asked in turn until one answers,
//! that one is asked first from then on, and none is asked sooner than it said.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket, lookup_host},
    sync::watch,
    time::{Instant, sleep, timeout, timeout_at},
};
use torrent_core::{
    PeerId,
    tracker::{self, Announce, Answer, Event, HttpReply, HttpUrl, udp},
};

const AGENT: &str = concat!("BitSpring/", env!("CARGO_PKG_VERSION"));
/// How long a tracker has to answer over HTTP, from reaching it to its last byte.
const HTTP_WITHIN: Duration = Duration::from_secs(30);
/// How long a packet's answer is waited for the first time; twice as long the second.
const UDP_WITHIN: Duration = Duration::from_secs(15);
const UDP_TRIES: u32 = 2;
/// How long a tracker that is being left is waited for.
const PARTING_WITHIN: Duration = Duration::from_secs(5);
/// How long is waited after a tier where nobody answered, the first time; twice as long
/// each time after, up to the longest.
const FIRST_RETRY: Duration = Duration::from_secs(30);
const LONGEST_RETRY: Duration = Duration::from_secs(30 * 60);
/// How many peers a tracker is asked for.
const WANT: u32 = 100;

/// A number nobody could guess: for transactions, keys and the order of a tier.
pub(crate) fn chance() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish()
}

async fn fetch(host: &str, port: u16, request: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect((host, port)).await?;
    stream.write_all(request).await?;
    let mut bytes = Vec::new();
    let mut some = [0; 4096];
    while bytes.len() <= tracker::LONGEST_ANSWER && !tracker::http_whole(&bytes) {
        match stream.read(&mut some).await? {
            0 => break,
            read => bytes.extend_from_slice(&some[..read]),
        }
    }
    Ok(bytes)
}

async fn over_http(url: &str, announce: &Announce, tracker_id: Option<&[u8]>) -> Result<Answer, String> {
    let mut url = url.to_owned();
    // A tracker that has moved is followed, and not for ever.
    for _ in 0..3 {
        let parsed = HttpUrl::parse(&url).ok_or("not an address of a tracker")?;
        if parsed.secure {
            return Err("trackers over https are not spoken to yet".to_owned());
        }
        let request = tracker::http_request(&parsed, announce, tracker_id, AGENT);
        let bytes = fetch(parsed.host, parsed.port, &request).await.map_err(|error| error.to_string())?;
        match tracker::http_reply(&bytes).map_err(|error| error.to_string())? {
            HttpReply::Body(body) => return tracker::http_answer(&body).map_err(|error| error.to_string()),
            HttpReply::Moved(to) if to.starts_with('/') => url = format!("http://{}{to}", parsed.host_line()),
            HttpReply::Moved(to) => url = to,
        }
    }
    Err("it has moved too many times".to_owned())
}

/// Sends a packet and waits for its answer, twice if need be.
async fn exchange<T>(
    socket: &UdpSocket,
    packet: impl Fn(u32) -> Vec<u8>,
    read: impl Fn(&[u8], u32) -> Result<T, tracker::Error>,
) -> Result<T, String> {
    let mut answer = vec![0; udp::LONGEST_PACKET];
    for attempt in 0..UDP_TRIES {
        let transaction = chance() as u32;
        socket.send(&packet(transaction)).await.map_err(|error| error.to_string())?;
        let until = Instant::now() + UDP_WITHIN * 2u32.pow(attempt);
        loop {
            let length = match timeout_at(until, socket.recv(&mut answer)).await {
                Err(_) => break,
                Ok(Err(error)) => return Err(error.to_string()),
                Ok(Ok(length)) => length,
            };
            match read(&answer[..length], transaction) {
                Ok(read) => return Ok(read),
                // An answer to what was asked before and given up on.
                Err(tracker::Error::AnotherTransaction) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Err("no answer".to_owned())
}

async fn over_udp(url: &str, announce: &Announce) -> Result<Answer, String> {
    let (host, port) = tracker::udp_host(url).ok_or("not an address of a tracker")?;
    let mut found = lookup_host((host, port)).await.map_err(|error| error.to_string())?;
    let addr = found.next().ok_or("its name is nobody's")?;
    let ours: SocketAddr = if addr.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
    let socket = UdpSocket::bind(ours).await.map_err(|error| error.to_string())?;
    socket.connect(addr).await.map_err(|error| error.to_string())?;
    let connection = exchange(&socket, |transaction| udp::connect(transaction).to_vec(), udp::connected).await?;
    let packet = |transaction| udp::announce(connection, transaction, announce).to_vec();
    exchange(&socket, packet, |packet, transaction| udp::announced(packet, transaction, addr.is_ipv6())).await
}

/// Asks one tracker.
pub(crate) async fn ask(url: &str, announce: &Announce, tracker_id: Option<&[u8]>) -> Result<Answer, String> {
    if tracker::udp_host(url).is_some() {
        over_udp(url, announce).await
    } else {
        let asked = timeout(HTTP_WITHIN, over_http(url, announce, tracker_id)).await;
        asked.unwrap_or_else(|_| Err("no answer".to_owned()))
    }
}

/// How it stands with one tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracker {
    pub url: String,
    pub state: TrackerState,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TrackerState {
    /// Another of its tier answers, or its turn has not come.
    #[default]
    NotAsked,
    Asking,
    /// It answered, with this many peers.
    Answered {
        peers: usize,
        seeders: Option<u32>,
        leechers: Option<u32>,
        warning: Option<String>,
    },
    /// It did not, or would not: why.
    Failed(String),
}

/// What a tracker is told of how far the torrent is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Counters {
    pub uploaded: u64,
    pub downloaded: u64,
    pub left: u64,
}

/// Where a torrent is, as far as trackers are told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Fetching,
    /// It was whole when it was started: there is no completing to tell of.
    Whole,
    /// It became whole while running.
    Completed,
    /// It has stopped; `completed` if it became whole while it ran.
    Stopped {
        completed: bool,
    },
}

/// One tier of a torrent's trackers, kept until the torrent stops.
pub(crate) struct Tier {
    /// The trackers, and where each one's state is kept in `states`.
    pub urls: Vec<(String, usize)>,
    pub swarm: [u8; 20],
    pub peer_id: PeerId,
    pub port: u16,
    pub key: u32,
    pub counters: watch::Receiver<Counters>,
    pub phase: watch::Receiver<Phase>,
    pub states: Arc<Mutex<Vec<Tracker>>>,
}

impl Tier {
    fn note(&self, at: usize, state: TrackerState) {
        if let Some(tracker) = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(at) {
            tracker.state = state;
        }
    }

    /// Asks the tier's trackers in turn until one answers, which is asked first from then
    /// on. `None` if none did.
    async fn round(&mut self, event: Event, tracker_id: &mut Option<Vec<u8>>) -> Option<Answer> {
        let Counters { uploaded, downloaded, left } = *self.counters.borrow();
        let want = if left == 0 || event == Event::Stopped { 0 } else { WANT };
        let Tier { swarm, peer_id, port, key, .. } = *self;
        let announce = Announce { swarm, peer_id, port, uploaded, downloaded, left, event, want, key };
        for at in 0..self.urls.len() {
            let (url, state) = self.urls[at].clone();
            self.note(state, TrackerState::Asking);
            match ask(&url, &announce, tracker_id.as_deref()).await {
                Ok(answer) => {
                    let Answer { seeders, leechers, .. } = answer;
                    let (peers, warning) = (answer.peers.len(), answer.warning.clone());
                    self.note(state, TrackerState::Answered { peers, seeders, leechers, warning });
                    if answer.tracker_id.is_some() {
                        tracker_id.clone_from(&answer.tracker_id);
                    }
                    let answered = self.urls.remove(at);
                    self.urls.insert(0, answered);
                    return Some(answer);
                }
                Err(why) => self.note(state, TrackerState::Failed(why)),
            }
        }
        None
    }

    /// Keeps the tier until the torrent stops: tells it the torrent has started, then the
    /// regular word as often as it asks for, that the torrent is whole when it becomes so,
    /// and that it is leaving. The peers it names are given to `found`.
    pub async fn keep(mut self, found: impl Fn(Vec<SocketAddr>)) {
        // The trackers of a tier are tried in an order of chance (BEP 12).
        for at in (1..self.urls.len()).rev() {
            self.urls.swap(at, (chance() % (at as u64 + 1)) as usize);
        }
        let mut tracker_id = None;
        let (mut reached, mut said_completed, mut failures) = (false, false, 0u32);
        loop {
            let phase = *self.phase.borrow_and_update();
            if let Phase::Stopped { completed } = phase {
                // Only a tracker that knows of us is told we are going, and not waited for
                // long. If the torrent became whole and stopped before that was said, it
                // is said first: a tracker counts who completed.
                if reached {
                    self.urls.truncate(1);
                    if completed && !said_completed {
                        let _ = timeout(PARTING_WITHIN, self.round(Event::Completed, &mut tracker_id)).await;
                    }
                    let _ = timeout(PARTING_WITHIN, self.round(Event::Stopped, &mut tracker_id)).await;
                }
                return;
            }
            let completing = phase == Phase::Completed && !said_completed;
            let event = match () {
                () if !reached => Event::Started,
                () if completing => Event::Completed,
                () => Event::None,
            };
            let wait = match self.round(event, &mut tracker_id).await {
                Some(answer) => {
                    reached = true;
                    failures = 0;
                    said_completed |= event == Event::Completed;
                    found(answer.peers);
                    answer.interval
                }
                None => {
                    failures += 1;
                    (FIRST_RETRY * 2u32.saturating_pow(failures - 1).min(64)).min(LONGEST_RETRY)
                }
            };
            let waited = sleep(wait);
            tokio::pin!(waited);
            loop {
                tokio::select! {
                    () = &mut waited => break,
                    changed = self.phase.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let phase = *self.phase.borrow();
                        // Becoming whole is told at once, to a tracker that answers. One
                        // that does not is left its time all the same.
                        let stopped = matches!(phase, Phase::Stopped { .. });
                        if stopped || (phase == Phase::Completed && !said_completed && reached) {
                            break;
                        }
                    }
                }
            }
        }
    }
}
