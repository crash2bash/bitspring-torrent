//! Asking trackers, over the network.
//!
//! What is asked and how the answer reads is `torrent_core::tracker`'s; here are the
//! sockets, and the keeping of a tier: its trackers are asked in turn until one answers,
//! that one is asked first from then on, and none is asked sooner than it said. And a
//! torrent's tiers together ([`Trackers`]): trackers are added and taken away while it
//! runs, and asked by hand, which is no sooner than a tracker lets itself be asked.

use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    sync::watch,
    task::JoinHandle,
    time::{Instant, sleep_until, timeout, timeout_at},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, crypto::aws_lc_rs, pki_types::ServerName},
};
use torrent_core::{
    PeerId,
    reach::{Trust, ends_in_a_number, local_by_its_look},
    socks::{Proxy, To},
    tracker::{self, Announce, Answer, Event, HttpReply, HttpUrl, Scrape, udp},
};

use crate::{
    beat::Beat,
    net::Net,
    proxy::{through, went},
};

pub(crate) const AGENT: &str = concat!("BitSpring/", env!("CARGO_PKG_VERSION"));
/// How long a tracker has to answer over HTTP, from reaching it to its last byte.
const HTTP_WITHIN: Duration = Duration::from_secs(30);
/// How long a packet's answer is waited for the first time; twice as long the second.
const UDP_WITHIN: Duration = Duration::from_secs(15);
/// How long it is waited to be told whose a tracker's name is: less than a tracker
/// has to answer in, so that one whose name nobody would say anything of is not
/// said to have been there and silent.
const FOUND_WITHIN: Duration = Duration::from_secs(10);
const UDP_TRIES: u32 = 2;
/// How long a tracker that is being left is waited for.
const PARTING_WITHIN: Duration = Duration::from_secs(5);
/// How long is waited after a tier where nobody answered, the first time; twice as long
/// each time after, up to the longest.
const FIRST_RETRY: Duration = Duration::from_secs(30);
const LONGEST_RETRY: Duration = Duration::from_secs(30 * 60);
/// How many peers a tracker is asked for.
const WANT: u32 = 100;
/// And how many by one that has nothing left to fetch: half its places are for those
/// it goes to, and of those a tracker tells of many want nothing either.
const WANT_WITH_NOTHING_LEFT: u32 = 50;
/// How soon after it was last asked a tracker is asked by hand, if it did not say how
/// soon it may be.
const BY_HAND_AFTER: Duration = Duration::from_secs(60);

/// A number nobody could guess: for transactions, keys and the order of a tier.
pub(crate) fn chance() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish()
}

/// Twenty bytes nobody could guess, from where the system keeps its own: for what a
/// secret is made of. Were the system to have none to give, there are none: nothing less
/// is made do with for a secret.
pub(crate) fn unguessable() -> io::Result<[u8; 20]> {
    let mut out = [0; 20];
    let filled = aws_lc_rs::default_provider().secure_random.fill(&mut out);
    filled.map(|()| out).map_err(|_| io::Error::other("the system has no randomness to give"))
}

/// Who a server over TLS is believed to be: whoever this system believes, by its own
/// store of authorities and its own rules, as a browser on it would.
fn as_the_system_has_it() -> Result<TlsConnector, String> {
    static TLS: OnceLock<Result<TlsConnector, String>> = OnceLock::new();
    let made = TLS.get_or_init(|| {
        use rustls_platform_verifier::BuilderVerifierExt;
        let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .and_then(BuilderVerifierExt::with_platform_verifier)
            .map_err(|error| error.to_string())?;
        Ok(TlsConnector::from(Arc::new(config.with_no_client_auth())))
    });
    made.clone()
}

/// Sends a request and reads what comes back, until it is all there or the other side
/// has said all it will.
async fn talk(mut stream: impl AsyncRead + AsyncWrite + Unpin, request: &[u8]) -> io::Result<Vec<u8>> {
    stream.write_all(request).await?;
    stream.flush().await?;
    let mut bytes = Vec::new();
    let mut some = [0; 4096];
    while bytes.len() <= tracker::LONGEST_ANSWER && !tracker::http_whole(&bytes) {
        match stream.read(&mut some).await {
            Ok(0) => break,
            Ok(read) => bytes.extend_from_slice(&some[..read]),
            // A server that hangs up without the word TLS has for it. What it sent is
            // what it sent; whether that is a whole answer is for whoever reads it.
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
    }
    Ok(bytes)
}

/// A connection that is there made one nobody between can read, with the server shown
/// to be the one of that name: by whoever the system believes, or by `tls` if given.
pub(crate) async fn secured(
    stream: TcpStream,
    host: &str,
    tls: Option<&TlsConnector>,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    let said = |error: io::Error| error.to_string();
    let tls = match tls {
        Some(tls) => tls.clone(),
        None => as_the_system_has_it()?,
    };
    let name = ServerName::try_from(host.to_owned()).map_err(|_| "not a name a certificate could be for")?;
    // In a task of its own: where the system's way of checking a certificate has not been
    // set up (on Android it is the app that hands it over), asking it is a panic, and
    // that is to be one tracker not answering and not the end of asking the others.
    // And not left behind when whoever asked has stopped waiting: a server that takes
    // the connection and never finishes greeting would keep a socket each time it is tried.
    struct Ended(tokio::task::JoinHandle<io::Result<tokio_rustls::client::TlsStream<TcpStream>>>);
    impl Drop for Ended {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let mut greeting = Ended(tokio::spawn(async move { tls.connect(name, stream).await }));
    match (&mut greeting.0).await {
        Ok(stream) => stream.map_err(said),
        Err(_) => Err("certificates cannot be checked here".to_owned()),
    }
}

/// How trackers are gone to, and which of them are.
#[derive(Clone, Default)]
pub(crate) struct Way {
    /// Through this proxy, and those that cannot be are not asked.
    pub proxy: Option<Arc<Proxy>>,
    /// By this network: any, or the one everything goes by.
    pub net: Net,
    /// Trackers on this machine, the wire it is on and networks of somebody's own
    /// are asked as others are.
    pub local: bool,
    pub trust: Trust,
    /// What of the tiers is asked.
    pub tiers: Tiers,
    /// Told where a tracker says it saw us (BEP 24).
    pub seen: Option<Arc<dyn Fn(IpAddr) + Send + Sync>>,
    /// When what can wait is asked, where that is together with what else can.
    pub beat: Beat,
    /// A tracker is not told what client asks it ([`crate::Config::nameless`]).
    pub nameless: bool,
}

/// What of a torrent's tiers of trackers is asked (BEP 12). As it is unless said
/// otherwise: every tier, and of each tier one tracker at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tiers {
    /// Every tracker of a tier is asked, each by itself. Else one of them at a time,
    /// the others its stand-ins for when it does not answer: the trackers of a tier
    /// are, as a rule, one tracker at several addresses.
    pub every_tracker: bool,
    /// Every tier is asked. Else the first that has a tracker answering, the rest
    /// kept in reserve for when it has none, as the specification has it.
    pub every_tier: bool,
}

impl Default for Tiers {
    fn default() -> Tiers {
        Tiers { every_tracker: false, every_tier: true }
    }
}

/// How it stands with what is kept of a tier, for those after it to know whether
/// their turn has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// It has not been asked yet, or is being for the first time since its turn came.
    Trying,
    /// A tracker of it answered when it was last asked.
    Up,
    /// None did.
    Down,
}

/// Every tier being kept, by a number of its own, with which tier it is.
type Board = std::collections::BTreeMap<u64, (usize, Standing)>;

/// A tier's place on the board, which is nobody's once the tier is kept no more.
struct Place {
    board: watch::Sender<Board>,
    id: u64,
    tier: usize,
}

impl Place {
    fn set(&self, standing: Standing) {
        let new = (self.tier, standing);
        self.board.send_if_modified(|board| board.insert(self.id, new) != Some(new));
    }

    /// Whether nobody of it answered when it was last asked.
    fn down(&self) -> bool {
        self.board.borrow().get(&self.id).is_some_and(|(_, standing)| *standing == Standing::Down)
    }

    /// Whether every tier before this one has nobody answering: then this one is asked,
    /// where only the first tier that answers is.
    fn turn(&self) -> bool {
        let before = |(tier, standing): &(usize, Standing)| *tier >= self.tier || *standing == Standing::Down;
        self.board.borrow().values().all(before)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.board.send_modify(|board| {
            board.remove(&self.id);
        });
    }
}

const NOT_FOR_US: &str = "it is on this machine or a network of somebody's own, where a torrent may send nobody";
/// Why a tracker by a name is not asked through a proxy that looks names up.
const NOT_A_TRACKERS: &str =
    "where its name leads is the proxy's to know, and what is asked of it there is not what is asked of a tracker";

/// Whether what is asked is what is asked of a tracker, by its look: one of the parts
/// of the path begins with `announce`, as it does with trackers and with little else;
/// or with `scrape`, which is where such a one is asked how a swarm stands.
fn a_trackers_by_its_look(path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let begins =
        |part: &str, with: &str| part.get(..with.len()).is_some_and(|begins| begins.eq_ignore_ascii_case(with));
    path.split('/').any(|part| begins(part, "announce") || begins(part, "scrape"))
}

/// No more addresses of one name are tried than this.
const MOST_ADDRESSES: usize = 4;

impl Way {
    fn may(&self, ip: IpAddr) -> bool {
        tracker::somewhere_to_ask(ip, self.local, self.trust)
    }

    /// Goes to a tracker over TCP, at an address that was looked at: by the one gone
    /// to and no other, a name being somewhere else the next time it is asked after
    /// if whoever has it likes.
    async fn reach(&self, host: &str, port: u16, path: &str) -> Result<TcpStream, Unanswered> {
        // A proxy that looks names up is given the name, and where that leads is not
        // ours to see: what can be told of it is told by how it looks, which keeps
        // out what a torrent names in passing. One who means to get in has a name
        // that looks like anybody's lead where the proxy is at home: so by a name
        // nothing is asked but what is asked of a tracker, which is little use to
        // such a one, unless trackers on a network of somebody's own may be asked.
        if let Some(proxy) = self.proxy.as_deref().filter(|proxy| proxy.names) {
            let may = match host.parse::<IpAddr>() {
                Ok(ip) => self.may(ip),
                // What the proxy might read as an address is not looked at as one
                // here, and is not given it whatever may be asked otherwise.
                Err(_) if ends_in_a_number(host) => false,
                Err(_) if self.local => true,
                Err(_) if !a_trackers_by_its_look(path) => return Err(not_asked(NOT_A_TRACKERS)),
                Err(_) => !local_by_its_look(host),
            };
            if !may {
                return Err(not_asked(NOT_FOR_US));
            }
            // Whether the name is anybody's is the proxy's to find, and it does not
            // say which it was that there was no getting to.
            return through(&self.net, proxy, To::Name(host, port)).await.map_err(unreached);
        }
        let mut found = whose(&self.net, host, port).await?.into_iter().peekable();
        let mut why = if found.peek().is_some() { not_asked(NOT_FOR_US) } else { not_found(NOBODYS) };
        // So many of those that may be asked, however many that may not come before.
        for addr in found.filter(|addr| self.may(addr.ip())).take(MOST_ADDRESSES) {
            let reached = match &self.proxy {
                Some(proxy) => went(&self.net, proxy, To::Addr(addr)).await,
                None => self.net.tcp(addr).await.map_err(|error| (true, error)),
            };
            match reached {
                Ok(stream) => return Ok(stream),
                // The next of its addresses, where there was no getting to this one;
                // none of them where the proxy is not there or will not let us in.
                Err((true, error)) => why = unreached(error),
                Err((false, error)) => return Err(unreached(error)),
            }
        }
        Err(why)
    }
}

/// The addresses a tracker's name is the name of, as whoever the system asks has it.
async fn whose(net: &Net, host: &str, port: u16) -> Result<Vec<SocketAddr>, Unanswered> {
    let found = timeout(FOUND_WITHIN, net.names((host.to_owned(), port))).await;
    found.map_err(|_| not_found("nobody would say whose its name is"))?.map_err(not_found)
}

async fn fetch(
    url: &HttpUrl<'_>,
    request: &[u8],
    tls: Option<&TlsConnector>,
    way: &Way,
) -> Result<Vec<u8>, Unanswered> {
    let stream = way.reach(url.host, url.port, url.path).await?;
    if !url.secure {
        return talk(stream, request).await.map_err(unreached);
    }
    talk(secured(stream, url.host, tls).await.map_err(unreached)?, request).await.map_err(unreached)
}

async fn over_http(
    url: &str,
    announce: &Announce,
    tracker_id: Option<&[u8]>,
    tls: Option<&TlsConnector>,
    way: &Way,
) -> Result<Answer, Unanswered> {
    let mut url = url.to_owned();
    // A tracker that has moved is followed, and not for ever.
    for _ in 0..3 {
        let parsed = HttpUrl::parse(&url).ok_or_else(|| not_asked(NO_ADDRESS))?;
        let agent = if way.nameless { "" } else { AGENT };
        let request = tracker::http_request(&parsed, announce, tracker_id, agent);
        let bytes = fetch(&parsed, &request, tls, way).await?;
        // One that took us in and hung up has said nothing, which is not the same
        // as having said what a tracker does not.
        if bytes.is_empty() {
            return Err(unreached("it hung up and said nothing"));
        }
        let scheme = if parsed.secure { "https" } else { "http" };
        match tracker::http_reply(&bytes)? {
            HttpReply::Body(body) => return Ok(tracker::http_answer(&body)?),
            HttpReply::Moved(to) if to.starts_with('/') => url = format!("{scheme}://{}{to}", parsed.host_line()),
            // What was asked in secret, a passkey with it, is not asked again in the open.
            HttpReply::Moved(to) if parsed.secure && !HttpUrl::parse(&to).is_some_and(|to| to.secure) => {
                return Err(not_asked("it has moved to where nothing is secret"));
            }
            HttpReply::Moved(to) => url = to,
        }
    }
    // It was got to each time, and what it said each time was to go elsewhere.
    Err(Unanswered { how: Failure::NotUnderstood, why: "it has moved too many times".to_owned() })
}

/// Sends a packet and waits for its answer, twice if need be.
async fn exchange<T>(
    socket: &UdpSocket,
    packet: impl Fn(u32) -> Vec<u8>,
    read: impl Fn(&[u8], u32) -> Result<T, tracker::Error>,
) -> Result<T, Unanswered> {
    let mut answer = vec![0; udp::LONGEST_PACKET];
    for attempt in 0..UDP_TRIES {
        let transaction = chance() as u32;
        socket.send(&packet(transaction)).await.map_err(unreached)?;
        let until = Instant::now() + UDP_WITHIN * 2u32.pow(attempt);
        loop {
            let length = match timeout_at(until, socket.recv(&mut answer)).await {
                Err(_) => break,
                Ok(Err(error)) => return Err(unreached(error)),
                Ok(Ok(length)) => length,
            };
            match read(&answer[..length], transaction) {
                Ok(read) => return Ok(read),
                // An answer to what was asked before and given up on.
                Err(tracker::Error::AnotherTransaction) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Err(unreached(NO_ANSWER))
}

/// A socket to a tracker over UDP, where it is, and the number it gave to speak under.
async fn spoken_to(url: &str, way: &Way) -> Result<(UdpSocket, SocketAddr, u64), Unanswered> {
    let (host, port) = tracker::udp_host(url).ok_or_else(|| not_asked(NO_ADDRESS))?;
    let mut found = whose(&way.net, host, port).await?.into_iter().peekable();
    found.peek().ok_or_else(|| not_found(NOBODYS))?;
    // The address asked is one that was looked at, each time the name is looked up.
    let addr = found.find(|addr| way.may(addr.ip())).ok_or_else(|| not_asked(NOT_FOR_US))?;
    let ours: SocketAddr = if addr.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
    let socket = way.net.udp(ours).await.map_err(unreached)?;
    socket.connect(addr).await.map_err(unreached)?;
    let connection = exchange(&socket, |transaction| udp::connect(transaction).to_vec(), udp::connected).await?;
    Ok((socket, addr, connection))
}

async fn over_udp(url: &str, announce: &Announce, way: &Way) -> Result<Answer, Unanswered> {
    let (socket, addr, connection) = spoken_to(url, way).await?;
    let packet = |transaction| udp::announce(connection, transaction, announce).to_vec();
    exchange(&socket, packet, |packet, transaction| udp::announced(packet, transaction, addr.is_ipv6())).await
}

/// How long a tracker is waited for to say how a swarm stands: nothing waits for it.
const COUNTED_WITHIN: Duration = Duration::from_secs(20);
/// A tracker is asked how a swarm stands no more often than this, however often it
/// is told of us.
const COUNTED_EVERY: Duration = Duration::from_secs(15 * 60);
const NOT_THROUGH_A_PROXY: &str = "a tracker over UDP is not asked through a proxy";

/// Asks one tracker how the swarm stands, and nothing else (BEP 48; BEP 15 over UDP):
/// by the way it is told of us, and where that may not be gone it is not asked this
/// either. One over HTTP is asked where its address says ([`tracker::scrape_url`]),
/// if it says, and is not followed where it has moved.
pub(crate) async fn scrape(url: &str, swarm: &[u8; 20], way: &Way) -> Result<Scrape, Unanswered> {
    let asked = async {
        if tracker::udp_host(url).is_some() {
            if way.proxy.is_some() {
                return Err(not_asked(NOT_THROUGH_A_PROXY));
            }
            let (socket, _, connection) = spoken_to(url, way).await?;
            let packet = |transaction| udp::scrape(connection, transaction, swarm).to_vec();
            return exchange(&socket, packet, udp::scraped).await;
        }
        let url = tracker::scrape_url(url).ok_or_else(|| not_asked("it has nowhere to be asked how a swarm stands"))?;
        let parsed = HttpUrl::parse(&url).ok_or_else(|| not_asked(NO_ADDRESS))?;
        let agent = if way.nameless { "" } else { AGENT };
        let request = tracker::http_scrape_request(&parsed, swarm, agent);
        let bytes = fetch(&parsed, &request, None, way).await?;
        match tracker::http_reply(&bytes)? {
            HttpReply::Body(body) => Ok(tracker::http_scraped(&body, swarm)?),
            HttpReply::Moved(_) => Err(not_asked("it has moved")),
        }
    };
    timeout(COUNTED_WITHIN, asked).await.unwrap_or_else(|_| Err(unreached(NO_ANSWER)))
}

/// Asks one tracker.
pub(crate) async fn ask(
    url: &str,
    announce: &Announce,
    tracker_id: Option<&[u8]>,
    way: &Way,
) -> Result<Answer, Unanswered> {
    if tracker::udp_host(url).is_some() {
        // What is to go through a proxy goes through it or not at all: asked from
        // here, it would be told where we are, which the proxy is there to keep.
        if way.proxy.is_some() {
            return Err(not_asked(NOT_THROUGH_A_PROXY));
        }
        over_udp(url, announce, way).await
    } else {
        let asked = timeout(HTTP_WITHIN, over_http(url, announce, tracker_id, None, way)).await;
        asked.unwrap_or_else(|_| Err(unreached(NO_ANSWER)))
    }
}

const NO_ANSWER: &str = "no answer";
const NO_ADDRESS: &str = "not an address of a tracker";
const NOBODYS: &str = "its name is nobody's";

/// How a tracker did not answer, as far as one way is told from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Where it is could not be found: its name is nobody's, or there was nobody to
    /// say whose it is, which is what a machine with no network finds of every name.
    /// A tracker that is no more is found so from then on.
    NotFound,
    /// It was not asked: it is not where a torrent may send us, or not in a way that
    /// is asked from here. Asking again finds the same until what may be asked changes.
    NotAsked,
    /// There was no getting to it, or to the proxy before it; it said nothing in
    /// time, or nothing at all, or was not shown to be the one it is said to be. Through a proxy that
    /// looks names up, a name that is nobody's is found so too: the proxy does not
    /// say which it was.
    Unreached,
    /// What came back is no answer of a tracker: something else is at its address,
    /// its server is in the way, or it sends us on from one place to another without end.
    NotUnderstood,
    /// It understood and said no, in its own words: the torrent is not one of its,
    /// or we are not let in.
    Refused,
}

/// A tracker that did not answer: how, and why in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unanswered {
    pub how: Failure,
    pub why: String,
}

fn not_found(why: impl ToString) -> Unanswered {
    Unanswered { how: Failure::NotFound, why: why.to_string() }
}

fn not_asked(why: impl ToString) -> Unanswered {
    Unanswered { how: Failure::NotAsked, why: why.to_string() }
}

fn unreached(why: impl ToString) -> Unanswered {
    Unanswered { how: Failure::Unreached, why: why.to_string() }
}

impl From<tracker::Error> for Unanswered {
    fn from(error: tracker::Error) -> Unanswered {
        let how = match error {
            tracker::Error::Refused(_) => Failure::Refused,
            _ => Failure::NotUnderstood,
        };
        Unanswered { how, why: error.to_string() }
    }
}

/// How it stands with one tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracker {
    pub url: String,
    /// Which of the torrent's tiers it is in: those of one tier are each other's
    /// stand-ins. Counted from 0 in the order the tiers came, with no number used twice.
    pub tier: usize,
    pub state: TrackerState,
    /// When it is asked next, if it is known: of one that answered, when it said
    /// to ask again; and where none of its tier did, of the one that is tried first,
    /// when that is, which is each time later. Sooner if it is asked for by hand, or
    /// the torrent becomes whole or stops; and of one that stands in for another, or
    /// stands back for another tier, it is not known.
    pub next: Option<std::time::Instant>,
    /// How the swarm stands by its count, when it was last asked that and said: it
    /// is asked after it has answered what it is told of us, and not often. Nothing,
    /// of one that has nowhere to be asked it, or would not say.
    pub scraped: Option<Scrape>,
    /// Which keeping of a tier asks it: one put in a tier, out of it and in it again
    /// is another's to ask, and not still the first's.
    pub(crate) kept: u64,
    /// The keepings of tiers it has left that have yet to let it go: until each has
    /// said to it what it had to say, which may be that we are leaving, the one that
    /// has it now does not ask it. A keeping that is no more holds nothing.
    pub(crate) held_by: Vec<u64>,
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
    /// It did not, or would not: how, and why in words.
    Failed(Failure, String),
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
    /// It has all of it that is wanted, and not all of it: it fetches no more, as
    /// things stand.
    Paused,
    /// It was whole when it was started: there is no completing to tell of.
    Whole,
    /// It became whole while running.
    Completed,
    /// It has stopped; `completed` if it became whole while it ran.
    Stopped {
        completed: bool,
    },
}

/// What the tiers of a torrent are told besides where the torrent is: each number is
/// one more every time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Word {
    /// The trackers are to be asked now, by hand.
    asked: u64,
    /// Some were taken off the list.
    list: u64,
    /// One of them is to be asked now, by hand: which is not said here, a word that
    /// is heard late being the last of those said meanwhile.
    named: u64,
    /// The torrent fetches no more, as things stand: what it asks again can wait.
    waits: bool,
}

/// When a tier is asked next, and how soon it may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Due {
    at: Instant,
    /// When it would be asked if it were not asked together with whatever else can
    /// wait: when it is asked after all, once the torrent waits for nothing.
    alone: Instant,
    /// When it is asked for something that is not waited with, if there is such a
    /// thing: asked for by hand, or with something to tell it. Whatever else can
    /// wait, this does not.
    pressing: Option<Instant>,
    soonest: Instant,
    /// How soon the tracker itself said it may be asked, if it said.
    said: Option<Instant>,
}

impl Due {
    /// Of a tier asked at `asked`, to be asked again `wait` from `now`; and by hand no
    /// sooner than `least` after it was asked, or a minute if the tracker did not say.
    fn new(asked: Instant, now: Instant, wait: Duration, least: Option<Duration>) -> Due {
        let said = least.map(|least| asked + least);
        let (at, soonest) = (now + wait, asked + least.unwrap_or(BY_HAND_AFTER));
        Due { at, alone: at, pressing: None, soonest, said }
    }

    /// There is something to tell it that it is not waited with: at once, or as soon
    /// as it said it may be asked, if it said. Never later for that.
    fn for_news(&mut self, now: Instant) -> Instant {
        self.press(self.said.map_or(now, |said| said.max(now)))
    }

    /// It is asked for by hand: when it is asked, then. Never later for that.
    fn by_hand(&mut self, now: Instant) -> Instant {
        self.press(self.soonest.max(now))
    }

    fn press(&mut self, at: Instant) -> Instant {
        self.pressing = Some(self.pressing.map_or(at, |pressing| pressing.min(at)));
        self.at = self.at.min(at);
        self.at
    }

    /// What it is asked again and again can wait, and is asked with whatever else
    /// can: on the beat, if there is one. Never sooner for that, so no sooner than
    /// a tracker said it may be. What it is asked for that is not waited with is
    /// asked when it was to be.
    fn together(&mut self, beat: &Beat) {
        let on = Instant::from_std(beat.later(self.alone.into_std()));
        self.at = self.pressing.map_or(on, |pressing| pressing.min(on));
    }

    /// It waits for nothing after all: when it was to be asked before it was to be
    /// asked together.
    fn apart(&mut self) {
        self.at = self.pressing.map_or(self.alone, |pressing| pressing.min(self.alone));
    }
}

type Found = Arc<dyn Fn(Vec<SocketAddr>) + Send + Sync>;

/// A torrent's trackers: its tiers, each kept by itself (the trackers of one are each
/// other's stand-ins, and those of another are another way to the swarm), and what is
/// known of each tracker.
pub(crate) struct Trackers {
    swarm: [u8; 20],
    peer_id: PeerId,
    port: u16,
    key: u32,
    counters: watch::Receiver<Counters>,
    phase: watch::Receiver<Phase>,
    states: Arc<Mutex<Vec<Tracker>>>,
    word: watch::Sender<Word>,
    /// The trackers asked for by hand, each by its name, that the tiers they are of
    /// have not heard of yet.
    named: Arc<Mutex<Vec<String>>>,
    /// Given the peers a tracker names.
    found: Found,
    /// How they are gone to, and which of them are.
    way: Way,
    tiers: Vec<(Vec<String>, JoinHandle<()>)>,
    /// The number of the next tier.
    next: usize,
    board: watch::Sender<Board>,
    /// How many tiers have been kept, each with a place of its own on the board.
    kept: u64,
}

/// A tier that was left saying that the torrent stopped: its trackers, and what has
/// it say no more.
pub type Left = (Vec<String>, tokio::task::AbortHandle);

impl Trackers {
    pub fn new(
        (swarm, peer_id, port, key): ([u8; 20], PeerId, u16, u32),
        counters: watch::Receiver<Counters>,
        phase: watch::Receiver<Phase>,
        found: impl Fn(Vec<SocketAddr>) + Send + Sync + 'static,
        way: Way,
    ) -> Trackers {
        let (states, word) = (Arc::default(), watch::Sender::new(Word::default()));
        Trackers {
            swarm,
            peer_id,
            port,
            key,
            counters,
            phase,
            states,
            word,
            named: Arc::default(),
            found: Arc::new(found),
            way,
            tiers: Vec::new(),
            next: 0,
            board: watch::Sender::new(Board::new()),
            kept: 0,
        }
    }

    /// Keeps these trackers as a tier, or as part of one, from now: asked until the
    /// torrent stops or none of them is left.
    fn keep(&mut self, urls: Vec<String>, tier: usize) {
        // Its place is taken before it is first asked: those after it wait for that.
        let place = Place { board: self.board.clone(), id: self.kept, tier };
        self.kept += 1;
        place.set(Standing::Trying);
        // And its trackers are its own before it first looks for them.
        {
            let mut states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let its = |tracker: &&mut Tracker| tracker.tier == tier && urls.contains(&tracker.url);
            states.iter_mut().filter(its).for_each(|tracker| tracker.kept = place.id);
        }
        let its = urls.clone();
        let tier = Tier {
            urls,
            tier,
            alone: self.way.tiers.every_tracker,
            asked: Instant::now(),
            soonest: None,
            plain: Vec::new(),
            held: Vec::new(),
            counted: None,
            swarm: self.swarm,
            peer_id: self.peer_id,
            port: self.port,
            key: self.key,
            counters: self.counters.clone(),
            phase: self.phase.clone(),
            word: self.word.subscribe(),
            named: self.named.clone(),
            states: self.states.clone(),
            way: self.way.clone(),
            board: self.board.subscribe(),
            place,
        };
        let found = self.found.clone();
        self.tiers.push((its, tokio::spawn(tier.keep(move |peers| found(peers)))));
    }

    /// Whether this is something a tracker can be asked at.
    pub fn is_one(url: &str) -> bool {
        tracker::udp_host(url).is_some() || HttpUrl::parse(url).is_some()
    }

    /// Takes on tiers of trackers, each asked from now until the torrent stops or it is
    /// taken away. A tracker the torrent has already is not taken twice. Gives how many
    /// were new.
    pub fn add(&mut self, tiers: Vec<Vec<String>>) -> usize {
        self.tiers.retain(|(_, tier)| !tier.is_finished());
        let mut new = 0;
        for tier in tiers {
            let mut urls = Vec::new();
            {
                let mut states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                for url in tier {
                    if states.iter().all(|tracker| tracker.url != url) {
                        states.push(Tracker {
                            url: url.clone(),
                            tier: self.next,
                            state: TrackerState::NotAsked,
                            next: None,
                            scraped: None,
                            kept: 0,
                            held_by: Vec::new(),
                        });
                        urls.push(url);
                    }
                }
            }
            if urls.is_empty() {
                continue;
            }
            new += urls.len();
            let tier = self.next;
            self.next += 1;
            if self.way.tiers.every_tracker {
                urls.into_iter().for_each(|url| self.keep(vec![url], tier));
            } else {
                self.keep(urls, tier);
            }
        }
        new
    }

    /// Puts a tracker in another of the torrent's tiers, counted from 0 as they stand
    /// now, or, one past the last of them, in a tier of its own after them. It is the
    /// last of the tier it goes to, which asks it when its turn comes and the tier it
    /// left has let it go: that one tells it we are leaving if it was the one asked
    /// there, and goes on with the next of its own.
    /// Whether it was done: not if it is none of the torrent's, or there is no such
    /// tier.
    pub fn set_tier(&mut self, url: &str, to: usize) -> bool {
        self.tiers.retain(|(_, tier)| !tier.is_finished());
        let (tier, alone) = {
            let mut states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(at) = states.iter().position(|tracker| tracker.url == url) else { return false };
            let mut tiers: Vec<usize> = states.iter().map(|tracker| tracker.tier).collect();
            tiers.dedup();
            let (tier, new) = match tiers.get(to) {
                Some(tier) => (*tier, false),
                None if to == tiers.len() => (self.next, true),
                None => return false,
            };
            if states[at].tier == tier {
                return true;
            }
            let mut tracker = Tracker { tier, state: TrackerState::NotAsked, next: None, ..states.remove(at) };
            // The keeping it leaves has it still, until that one has said so: it may
            // have to tell it we are leaving, and that is to be said before whoever
            // has it next says anything.
            let board = self.board.borrow();
            tracker.held_by.retain(|keeping| board.contains_key(keeping));
            if board.contains_key(&tracker.kept) && !tracker.held_by.contains(&tracker.kept) {
                tracker.held_by.push(tracker.kept);
            }
            drop(board);
            // After the last of the tier it goes to: they stand in the order of their tiers.
            let place = states.iter().rposition(|other| other.tier <= tier).map_or(0, |last| last + 1);
            states.insert(place, tracker);
            if new {
                self.next += 1;
            }
            (tier, new || self.way.tiers.every_tracker)
        };
        // A tier there is takes it in when it hears the list has changed; one there
        // is not, or a tracker asked by itself, is kept from now.
        if alone {
            self.keep(vec![url.to_owned()], tier);
        }
        self.word.send_modify(|word| word.list += 1);
        true
    }

    /// Takes trackers away: they are asked no more, and one that knew of us is told we
    /// are leaving it. Gives how many there were of them.
    pub fn remove(&mut self, urls: &[String]) -> usize {
        let gone = {
            let mut states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let were = states.len();
            states.retain(|tracker| !urls.contains(&tracker.url));
            were - states.len()
        };
        // One asked for by its name and gone before its tier heard is not asked for.
        self.named.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|url| !urls.contains(url));
        if gone > 0 {
            self.word.send_modify(|word| word.list += 1);
        }
        gone
    }

    /// The trackers are asked by hand: now, or as soon as each may be. Not if there is
    /// none to ask.
    pub fn announce(&self) -> bool {
        let any = !self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_empty();
        if any {
            self.word.send_modify(|word| word.asked += 1);
        }
        any
    }

    /// One of the trackers is asked by hand, by its name: the tier it is of is asked
    /// as it is when all are, now or as soon as it may be, and no other. Not if it
    /// is none of the torrent's.
    pub fn announce_to(&self, url: &str) -> bool {
        let one = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().any(|it| it.url == url);
        if one {
            let mut named = self.named.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !named.iter().any(|named| named == url) {
                named.push(url.to_owned());
            }
            drop(named);
            self.word.send_modify(|word| word.named += 1);
        }
        one
    }

    /// Whether the torrent fetches no more, as things stand: what its trackers are
    /// asked again can wait then, where what can wait is asked together.
    pub fn waits(&mut self, waits: bool) {
        self.word.send_if_modified(|word| std::mem::replace(&mut word.waits, waits) != waits);
    }

    /// How it stands with each, in the order they came.
    pub fn list(&self) -> Vec<Tracker> {
        self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// The tiers saying what they say last, the torrent having stopped: to be waited
    /// for, by whoever has the time. They say it whether they are waited for or not;
    /// and with them, by the trackers each has, what has it say no more, for whoever
    /// would have it silent after all, as when the torrent is here again and asks
    /// those very trackers before it has said it.
    pub fn parting(&mut self) -> (impl Future<Output = ()> + Send + 'static, Vec<Left>) {
        let tiers = std::mem::take(&mut self.tiers);
        let silent = tiers.iter().map(|(urls, tier)| (urls.clone(), tier.abort_handle())).collect();
        let said = async move {
            for (_, tier) in tiers {
                let _ = tier.await;
            }
        };
        (said, silent)
    }
}

/// One tier of a torrent's trackers, kept until the torrent stops or none of it is left.
struct Tier {
    urls: Vec<String>,
    /// Which of the torrent's tiers it is: a tracker taken away and given again is in
    /// another, and is not this one's any more.
    tier: usize,
    /// These are not all of the tier, each of its trackers being asked by itself: one
    /// put in the tier is another's to ask.
    alone: bool,
    /// When a tracker was last asked.
    asked: Instant,
    /// The tracker that last answered, and how soon it may be asked again, as it
    /// said: kept while the tier stands back for one before it, whose turn may pass
    /// soon. It is that tracker's and no other's: with another first, nothing waits.
    soonest: Option<(String, Instant)>,
    /// Those of its trackers that said no to `paused` and took the regular word:
    /// they are told that one, by one that has all it wants and not all there is.
    plain: Vec<String>,
    /// Those of its trackers that the tiers they left had yet to let go, when last
    /// looked at.
    held: Vec<String>,
    /// When one of its trackers was last asked how the swarm stands.
    counted: Option<Instant>,
    swarm: [u8; 20],
    peer_id: PeerId,
    port: u16,
    key: u32,
    counters: watch::Receiver<Counters>,
    phase: watch::Receiver<Phase>,
    word: watch::Receiver<Word>,
    named: Arc<Mutex<Vec<String>>>,
    states: Arc<Mutex<Vec<Tracker>>>,
    way: Way,
    board: watch::Receiver<Board>,
    place: Place,
}

impl Tier {
    /// Whether one of its trackers was asked for by hand, by its name, since this was
    /// last looked at: which it is from now heard to have been. Its trackers as they
    /// are written down for the torrent, and not as this has them: one put in another
    /// tier a moment before is that tier's to hear of, though this has yet to let it
    /// go and that one to take it in. Where each is asked by itself, the one this
    /// keeps; otherwise whatever is of this tier, which is this one's to take in.
    fn asked_by_name(&self) -> bool {
        let states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let its = |tracker: &Tracker| tracker.tier == self.tier && (!self.alone || tracker.kept == self.place.id);
        let mut named = self.named.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let were = named.len();
        named.retain(|url| !states.iter().any(|tracker| tracker.url == *url && its(tracker)));
        named.len() != were
    }

    /// Whether this is the tracker at `url` as this keeping of the tier has it.
    fn mine(&self, tracker: &Tracker, url: &str) -> bool {
        tracker.tier == self.tier && tracker.url == url && tracker.kept == self.place.id
    }

    fn note(&self, url: &str, state: TrackerState) {
        let mut states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(tracker) = states.iter_mut().find(|tracker| self.mine(tracker, url)) {
            // When it is asked next is for whoever asked it to say, once it is known
            // how this asking went.
            (tracker.state, tracker.next) = (state, None);
        }
    }

    /// The tier is asked again then, which is said of the tracker that is asked first:
    /// the one that answered, or, where none did, the first of them that may be asked.
    /// Whether the others are asked at all is as that one answers: nothing is said of
    /// when. With `None`, the tier is not asked again as things stand.
    fn asked_next(&self, at: Option<Instant>) {
        let first = self.urls.iter().find(|url| !self.held(url)).cloned();
        let mut states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for tracker in states.iter_mut().filter(|tracker| tracker.tier == self.tier && tracker.kept == self.place.id) {
            let asked = Some(&tracker.url) == first.as_ref() && tracker.state != TrackerState::NotAsked;
            tracker.next = at.filter(|_| asked).map(Instant::into_std);
        }
    }

    /// Whether the tracker is still one of the torrent's, of this tier, and this
    /// keeping's to ask.
    fn listed(&self, url: &str) -> bool {
        let states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        states.iter().any(|tracker| self.mine(tracker, url))
    }

    /// Whether a tier the tracker left has yet to let it go: it is not asked until
    /// then. A keeping that is no more holds nothing, however it came to end.
    fn held(&self, url: &str) -> bool {
        let states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let board = self.board.borrow();
        let held = |tracker: &Tracker| tracker.held_by.iter().any(|keeping| board.contains_key(keeping));
        states.iter().any(|tracker| self.mine(tracker, url) && held(tracker))
    }

    /// Whether one of its trackers that was held when last looked at is let go.
    fn let_go(&mut self) -> bool {
        let held: Vec<String> = self.urls.iter().filter(|url| self.held(url)).cloned().collect();
        let freed = self.held.iter().any(|url| self.urls.contains(url) && !held.contains(url));
        self.held = held;
        freed
    }

    /// Waits for something to change, or for `until` to come. `false` is "there is
    /// nothing more to wait for".
    async fn wait(&mut self, until: Option<Instant>) -> bool {
        tokio::select! {
            () = sleep_until(until.unwrap_or_else(Instant::now)), if until.is_some() => true,
            changed = self.board.changed() => changed.is_ok(),
            changed = self.phase.changed() => changed.is_ok(),
            changed = self.word.changed() => changed.is_ok(),
        }
    }

    /// Tells a tracker, in the words it will have: one that says no to `paused`, which
    /// was never a word of all of them, and over UDP has no number written down, is
    /// told the regular word in its place, and from then on. What is left is said to
    /// be left either way.
    async fn tell(&mut self, url: &str, event: Event, tracker_id: Option<&[u8]>) -> Result<Answer, Unanswered> {
        if event != Event::Paused || self.plain.iter().any(|plain| plain == url) {
            let event = if event == Event::Paused { Event::None } else { event };
            return self.say(url, event, tracker_id).await;
        }
        match self.say(url, Event::Paused, tracker_id).await {
            Err(unanswered) if unanswered.how == Failure::Refused => {
                let told = self.say(url, Event::None, tracker_id).await;
                if told.is_ok() {
                    self.plain.push(url.to_owned());
                }
                told
            }
            told => told,
        }
    }

    async fn say(&self, url: &str, event: Event, tracker_id: Option<&[u8]>) -> Result<Answer, Unanswered> {
        let Counters { uploaded, downloaded, left } = *self.counters.borrow();
        // One with nothing left to fetch asks who is there as well, and for fewer: it
        // goes to those that cannot come to it (`Running::dial`).
        let want = match (event, left) {
            (Event::Stopped, _) => 0,
            (Event::Paused, _) | (_, 0) => WANT_WITH_NOTHING_LEFT,
            _ => WANT,
        };
        let Tier { swarm, peer_id, port, key, .. } = *self;
        let announce = Announce { swarm, peer_id, port, uploaded, downloaded, left, event, want, key };
        ask(url, &announce, tracker_id, &self.way).await
    }

    /// Has the tracker that answered asked how the swarm stands, behind what is done
    /// here, which does not wait for it: what it says is written down beside it when
    /// it comes, if the tracker is still this keeping's then. Not often, and not of
    /// one that is being left.
    fn count(&mut self, url: &str) {
        if self.counted.is_some_and(|at| at.elapsed() < COUNTED_EVERY) {
            return;
        }
        self.counted = Some(Instant::now());
        let (states, way, swarm, url) = (self.states.clone(), self.way.clone(), self.swarm, url.to_owned());
        let (tier, kept) = (self.tier, self.place.id);
        tokio::spawn(async move {
            let Ok(counted) = scrape(&url, &swarm, &way).await else { return };
            let mut states = states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let mine = |tracker: &&mut Tracker| tracker.tier == tier && tracker.url == url && tracker.kept == kept;
            if let Some(tracker) = states.iter_mut().find(mine) {
                tracker.scraped = Some(counted);
            }
        });
    }

    /// Asks the tier's trackers in turn until one answers, which is asked first from then
    /// on. `Err` if none did: with `true`, the first of them was taken away while it
    /// was asked, or the turn of this tier passed, and what is to be done then is not
    /// this round's to say.
    async fn round(&mut self, event: Event, tracker_id: &mut Option<Vec<u8>>) -> Result<Answer, bool> {
        for at in 0..self.urls.len() {
            let url = self.urls[at].clone();
            if !self.listed(&url) || self.held(&url) {
                continue;
            }
            // A tier before this one answered while the last was asked: the rest of
            // this one are not asked after that.
            if at > 0 && !self.way.tiers.every_tier && !self.place.turn() {
                return Err(true);
            }
            self.note(&url, TrackerState::Asking);
            self.asked = Instant::now();
            match self.tell(&url, event, tracker_id.as_deref()).await {
                Ok(answer) => {
                    let Answer { seeders, leechers, .. } = answer;
                    let (peers, warning) = (answer.peers.len(), answer.warning.clone());
                    self.note(&url, TrackerState::Answered { peers, seeders, leechers, warning });
                    if answer.tracker_id.is_some() {
                        tracker_id.clone_from(&answer.tracker_id);
                    }
                    let answered = self.urls.remove(at);
                    self.urls.insert(0, answered);
                    if event != Event::Stopped {
                        self.count(&url);
                    }
                    return Ok(answer);
                }
                // The first taken away meanwhile, whichever of them was being asked.
                Err(_) if !self.urls.first().is_some_and(|first| self.listed(first)) => return Err(true),
                // A stand-in taken away while it was asked: the next is asked as ever.
                Err(Unanswered { how, why }) => self.note(&url, TrackerState::Failed(how, why)),
            }
        }
        Err(false)
    }

    /// Leaves out the trackers that were taken off the torrent's list. The one that
    /// knows of us, if it is one of them, is told we are leaving it, and not waited
    /// for long: the next to answer is told the torrent has started, as the first was.
    /// And takes in those put in this tier since. Says whether the tier is to be asked
    /// at once for it: the one that knew of us went, or one came where nobody answers
    /// or nobody did when it was last asked.
    async fn leave_out(&mut self, reached: &mut bool, tracker_id: &mut Option<Vec<u8>>) -> bool {
        let first_went = *reached && self.urls.first().is_some_and(|first| !self.listed(first));
        if first_went {
            let first = self.urls.remove(0);
            let _ = timeout(PARTING_WITHIN, self.tell(&first, Event::Stopped, tracker_id.as_deref())).await;
            (*reached, *tracker_id) = (false, None);
            self.soonest = None;
        }
        let listed: Vec<bool> = self.urls.iter().map(|url| self.listed(url)).collect();
        let mut listed = listed.into_iter();
        self.urls.retain(|_| listed.next() == Some(true));
        // What it had to say to those that left it is said: they are let go, for
        // whoever has them now to ask. And those put in this tier since are taken in,
        // last: its stand-ins.
        let mut let_go = false;
        {
            let mut states = self.states.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            for tracker in states.iter_mut() {
                // Only one whose leaving was seen above: one put elsewhere since is
                // among this tier's still, and is let go when that has been seen, and
                // what there was to say to it said. One that is back here is its own.
                let here = tracker.tier == self.tier && tracker.kept == self.place.id;
                if here || !self.urls.contains(&tracker.url) {
                    let held = tracker.held_by.len();
                    tracker.held_by.retain(|keeping| *keeping != self.place.id);
                    let_go |= tracker.held_by.len() != held;
                }
                if !self.alone && tracker.tier == self.tier && !self.urls.contains(&tracker.url) {
                    tracker.kept = self.place.id;
                    self.urls.push(tracker.url.clone());
                    // As if it had been held: if it is not, it can be asked now.
                    self.held.push(tracker.url.clone());
                }
            }
        }
        if let_go {
            // Nothing of the board is changed: those that wait on it look again.
            self.place.board.send_modify(|_| {});
        }
        // One that can be asked now and could not be before, by the one look at them.
        let free = self.let_go();
        first_went || (free && (!*reached || self.place.down()))
    }

    /// Stands back for a tier before this one, where only the first tier that answers
    /// is asked: the tracker that knew of us is told we are leaving it, and nothing is
    /// asked until something changes. `false` is "there is nothing more to wait for".
    async fn in_reserve(&mut self, reached: &mut bool, tracker_id: &mut Option<Vec<u8>>) -> bool {
        if *reached && let Some(first) = self.urls.first().cloned() {
            let _ = timeout(PARTING_WITHIN, self.tell(&first, Event::Stopped, tracker_id.as_deref())).await;
        }
        (*reached, *tracker_id) = (false, None);
        self.urls.iter().for_each(|url| self.note(url, TrackerState::NotAsked));
        // When its turn comes it is to be tried, and those after it wait for that.
        self.place.set(Standing::Trying);
        self.wait(None).await
    }

    /// Keeps the tier until the torrent stops: tells it the torrent has started, then the
    /// regular word as often as it asks for, that the torrent is whole when it becomes so,
    /// and that it is leaving. The peers it names are given to `found`.
    async fn keep(mut self, found: impl Fn(Vec<SocketAddr>)) {
        // The trackers of a tier are tried in an order of chance (BEP 12).
        for at in (1..self.urls.len()).rev() {
            self.urls.swap(at, (chance() % (at as u64 + 1)) as usize);
        }
        let mut tracker_id = None;
        let (mut reached, mut said_completed, mut said_paused, mut failures) = (false, false, false, 0u32);
        // Whether the last word a tracker heard of us was that no more is fetched.
        let mut heard_paused = false;
        let mut heard = *self.word.borrow_and_update();
        loop {
            let phase = *self.phase.borrow_and_update();
            if let Phase::Stopped { completed } = phase {
                // Only a tracker that knows of us is told we are going, and not waited for
                // long. If the torrent became whole and stopped before that was said, it
                // is said first: a tracker counts who completed.
                self.urls.truncate(1);
                match self.urls.first().cloned() {
                    Some(first) if reached && self.listed(&first) => {
                        if completed && !said_completed {
                            let _ = timeout(PARTING_WITHIN, self.round(Event::Completed, &mut tracker_id)).await;
                        }
                        let _ = timeout(PARTING_WITHIN, self.round(Event::Stopped, &mut tracker_id)).await;
                    }
                    // Taken away a moment ago and not told yet: it knows of us still.
                    Some(first) if reached => {
                        let going = self.tell(&first, Event::Stopped, tracker_id.as_deref());
                        let _ = timeout(PARTING_WITHIN, going).await;
                    }
                    _ => {}
                }
                return;
            }
            // Those taken off the list while the others were asked; with none left,
            // there is no tier to keep.
            heard.list = self.word.borrow_and_update().list;
            self.leave_out(&mut reached, &mut tracker_id).await;
            if self.urls.is_empty() {
                return;
            }
            // Nor while all it has are another tier's still, which has yet to say
            // what it had to say to them: nothing is asked until it has.
            self.board.borrow_and_update();
            if !self.held.is_empty() {
                self.let_go();
            }
            if self.held.len() == self.urls.len() {
                if !self.wait(None).await {
                    return;
                }
                continue;
            }
            // Not while a tier before this one is asked, where only one is.
            let one_tier = !self.way.tiers.every_tier;
            if one_tier && !self.place.turn() {
                failures = 0;
                // It was to be asked again, and is not now: before it is told so.
                self.asked_next(None);
                if !self.in_reserve(&mut reached, &mut tracker_id).await {
                    return;
                }
                continue;
            }
            // Nor sooner than the tracker that last answered said it may be asked:
            // this tier stood back for one before it, which answers no more already.
            let soonest = self.soonest.as_ref().filter(|(url, _)| self.urls.first() == Some(url)).map(|(_, at)| *at);
            if !reached && let Some(soonest) = soonest.filter(|soonest| Instant::now() < *soonest) {
                if !self.wait(Some(soonest)).await {
                    return;
                }
                continue;
            }
            let completing = phase == Phase::Completed && !said_completed;
            // One that has all it wants and not all there is says so with every
            // regular word, for a tracker to count it with neither kind (BEP 21).
            // It is its first word too, where it is so from the first: a tracker
            // that is told it has started counts it with those still fetching.
            let event = match () {
                () if phase == Phase::Paused => Event::Paused,
                () if !reached => Event::Started,
                () if completing => Event::Completed,
                () => Event::None,
            };
            let mut due = match self.round(event, &mut tracker_id).await {
                Ok(answer) => {
                    reached = true;
                    failures = 0;
                    self.place.set(Standing::Up);
                    // One that first hears of the torrent when it is whole has seen
                    // nobody complete: it is not told so, then or later.
                    said_completed |= event == Event::Completed || phase == Phase::Completed;
                    said_paused |= event == Event::Paused;
                    heard_paused = event == Event::Paused;
                    if let (Some(ip), Some(seen)) = (answer.seen_at, &self.way.seen) {
                        seen(ip);
                    }
                    found(answer.peers);
                    let due = Due::new(self.asked, Instant::now(), answer.interval, answer.min_interval);
                    self.soonest = self.urls.first().map(|first| (first.clone(), due.soonest));
                    due
                }
                // The first was taken away while it was asked: the rest are asked at
                // once, and it is no failing of theirs. Or the turn of this tier
                // passed, and it stands back.
                Err(true) => continue,
                Err(false) => {
                    // The tiers after this one may be asked, where only the first
                    // that answers is.
                    self.place.set(Standing::Down);
                    failures += 1;
                    let wait = (FIRST_RETRY * 2u32.saturating_pow(failures - 1).min(64)).min(LONGEST_RETRY);
                    Due::new(self.asked, Instant::now(), wait, None)
                }
            };
            // A torrent that fetches no more has nothing a tracker could give it that
            // it is waiting for: it is asked again with whatever else can wait. One
            // that is still fetching waits for nothing; and which it is, is what
            // whoever has the torrent says it is now, whatever a tracker was last
            // told of it.
            heard.waits = self.word.borrow().waits;
            if heard.waits {
                due.together(&self.way.beat);
            }
            // What was asked for by hand while it was being asked is answered by that.
            heard.asked = self.word.borrow().asked;
            self.asked_by_name();
            self.asked_next(Some(due.at));
            let waited = sleep_until(due.at);
            tokio::pin!(waited);
            // When it is asked for what it last heard being so no longer, if that is
            // sooner than it is asked anyway: apart from that, to be taken back when
            // what it last heard is so again.
            let mut news: Option<Instant> = None;
            let sooner = |due: &Due, news: Option<Instant>| news.map_or(due.at, |news| news.min(due.at));
            loop {
                tokio::select! {
                    () = &mut waited => break,
                    changed = self.board.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        // A tier before this one answers again: this one stands back.
                        self.board.borrow_and_update();
                        if one_tier && !self.place.turn() {
                            break;
                        }
                        // One of its own is let go by the tier it left, where nobody
                        // answers: it is asked at once.
                        if !self.held.is_empty() && self.let_go() && (!reached || self.place.down()) {
                            break;
                        }
                    }
                    changed = self.phase.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let phase = *self.phase.borrow();
                        // Becoming whole is told at once, to a tracker that answers. One
                        // that does not is left its time all the same. So is coming to
                        // have all that is wanted, the first time: what is wanted may
                        // change as often as somebody likes, and a tracker is not asked
                        // as often as that. After the first time it is told as soon as
                        // it may be asked by hand, and so is wanting more after all,
                        // by one it last heard from that no more is fetched: at once
                        // where it was asked long ago, which is how it mostly is.
                        let stopped = matches!(phase, Phase::Stopped { .. });
                        if stopped || (phase == Phase::Completed && !said_completed && reached) {
                            break;
                        }
                        // Nor sooner than the tracker said it may be asked: that a
                        // torrent is complete is what a tracker waits to hear, and
                        // this it may as well not know of.
                        if phase == Phase::Paused && !said_paused && reached {
                            waited.as_mut().reset(due.for_news(Instant::now()));
                            self.asked_next(Some(due.at));
                        } else {
                            // Not for what it was last told already: wanted again and
                            // wanted no more in a moment is no news to it, and it is
                            // asked when it was to be asked before that.
                            let changed = reached
                                && matches!(phase, Phase::Paused | Phase::Fetching)
                                && (phase == Phase::Paused) != heard_paused;
                            news = changed.then(|| due.soonest.max(Instant::now()));
                            waited.as_mut().reset(sooner(&due, news));
                            self.asked_next(Some(sooner(&due, news)));
                        }
                    }
                    changed = self.word.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let word = *self.word.borrow_and_update();
                        // Both looked at: one asked for by its name is heard of
                        // whether or not all of them were asked for as well.
                        let by_name = self.asked_by_name();
                        if word.asked != heard.asked || by_name {
                            due.by_hand(Instant::now());
                            waited.as_mut().reset(sooner(&due, news));
                            self.asked_next(Some(sooner(&due, news)));
                        }
                        // It fetches again, or no more: asked when it was to be, then,
                        // or with whatever else can wait.
                        if word.waits != heard.waits {
                            if word.waits { due.together(&self.way.beat) } else { due.apart() }
                            waited.as_mut().reset(sooner(&due, news));
                            self.asked_next(Some(sooner(&due, news)));
                        }
                        let fewer = word.list != heard.list;
                        heard = word;
                        // With the one that knew of us gone, the next is asked at once,
                        // as one that comes where nobody answers is; a stand-in gone,
                        // or come where somebody answers, changes nothing of when.
                        if fewer && (self.leave_out(&mut reached, &mut tracker_id).await || self.urls.is_empty()) {
                            break;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;
    use tokio_rustls::{
        TlsAcceptor,
        rustls::{
            RootCertStore, ServerConfig,
            pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
        },
    };

    use super::*;

    /// A piece of DER: what it is, how long, and the thing itself.
    fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
        let content = parts.concat();
        let mut out = vec![tag];
        match content.len() {
            short @ 0..=127 => out.push(short as u8),
            long @ 128..=255 => out.extend([0x81, long as u8]),
            long => out.extend([0x82, (long >> 8) as u8, long as u8]),
        }
        out.extend(content);
        out
    }

    /// A certificate for `localhost` that nobody signed but its own key, and the key:
    /// made anew each time, so that no key is kept anywhere.
    fn certificate() -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        use ::aws_lc_rs::{
            rand::SystemRandom,
            signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
        };
        const SEQUENCE: u8 = 0x30;
        let random = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref()).unwrap();

        let ecdsa_with_sha256 = der(SEQUENCE, &[&[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02]]);
        let common_name = der(SEQUENCE, &[&[0x06, 0x03, 0x55, 0x04, 0x03], &der(0x0C, &[b"localhost"])]);
        let name = der(SEQUENCE, &[&der(0x31, &[&common_name])]);
        let validity = der(SEQUENCE, &[&der(0x17, &[b"200101000000Z"]), &der(0x18, &[b"21000101000000Z"])]);
        let ec_public_key = [0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01];
        let prime256v1 = [0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
        let public = der(
            SEQUENCE,
            &[&der(SEQUENCE, &[&ec_public_key, &prime256v1]), &der(0x03, &[&[0], key.public_key().as_ref()])],
        );
        let for_localhost = der(SEQUENCE, &[&der(0x82, &[b"localhost"])]);
        let alternative_name = der(SEQUENCE, &[&[0x06, 0x03, 0x55, 0x1D, 0x11], &der(0x04, &[&for_localhost])]);
        let no_authority = der(SEQUENCE, &[]);
        let basic_constraints =
            der(SEQUENCE, &[&[0x06, 0x03, 0x55, 0x1D, 0x13], &[0x01, 0x01, 0xFF], &der(0x04, &[&no_authority])]);
        let extensions = der(0xA3, &[&der(SEQUENCE, &[&alternative_name, &basic_constraints])]);
        let version_3 = [0xA0, 0x03, 0x02, 0x01, 0x02];
        let serial = [0x02, 0x01, 0x01];
        let to_be_signed =
            der(SEQUENCE, &[&version_3, &serial, &ecdsa_with_sha256, &name, &validity, &name, &public, &extensions]);
        let signature = key.sign(&random, &to_be_signed).unwrap();
        let whole = der(SEQUENCE, &[&to_be_signed, &ecdsa_with_sha256, &der(0x03, &[&[0], signature.as_ref()])]);
        (CertificateDer::from(whole), PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8.as_ref().to_vec())))
    }

    fn told() -> Announce {
        Announce {
            swarm: [3; 20],
            peer_id: PeerId([b'p'; 20]),
            port: 6881,
            uploaded: 0,
            downloaded: 0,
            left: 9,
            event: Event::Started,
            want: 50,
            key: 1,
        }
    }

    /// A tracker over TLS on this machine: `/announce` answers, `/moved` sends to plain
    /// HTTP, `/here` sends to `/announce`.
    async fn tls_tracker() -> (u16, CertificateDer<'static>) {
        let (certificate, key) = certificate();
        let vouched_for = certificate.clone();
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    // One that does not believe the certificate goes no further than this.
                    let Ok(mut stream) = acceptor.accept(stream).await else { return };
                    let mut request = Vec::new();
                    let mut some = [0; 1024];
                    while !request.windows(4).any(|four| four == b"\r\n\r\n") {
                        let read = stream.read(&mut some).await.unwrap();
                        request.extend_from_slice(&some[..read]);
                    }
                    let request = String::from_utf8(request).unwrap();
                    let reply = if request.starts_with("GET /announce?info_hash=") {
                        let body = b"d8:intervali900e5:peers6:\x0a\x00\x00\x01\x1a\xe1e";
                        [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(), body].concat()
                    } else if request.starts_with("GET /moved?") {
                        b"HTTP/1.1 301 Moved\r\nLocation: http://localhost/announce\r\n\r\n".to_vec()
                    } else {
                        b"HTTP/1.1 302 Found\r\nLocation: /announce\r\n\r\n".to_vec()
                    };
                    stream.write_all(&reply).await.unwrap();
                    let _ = stream.shutdown().await;
                });
            }
        });
        (port, vouched_for)
    }

    #[test]
    fn what_can_wait_is_asked_on_the_beat_and_no_sooner_than_it_was_to_be() {
        let began = std::time::Instant::now();
        let (asked, minutes) = (Instant::from_std(began), |minutes: u64| Duration::from_secs(60 * minutes));
        let was = Due::new(asked, asked, minutes(30) - Duration::from_secs(7), Some(minutes(1)));
        // Every five minutes: on the one after it was to be asked, and when it may be
        // asked by hand is as the tracker said.
        let beat = Beat::new(began, Some(minutes(5)));
        let mut due = was;
        due.together(&beat);
        assert_eq!((due.at, due.soonest, due.said), (asked + minutes(30), was.soonest, was.said));
        // What it is asked by hand, or with something to tell, does not wait for the
        // rest when the torrent comes to wait: it is asked when it was to be.
        let mut by_hand = was;
        by_hand.by_hand(asked + minutes(2));
        by_hand.together(&beat);
        assert_eq!(by_hand.at, asked + minutes(2));
        let mut news = was;
        news.for_news(asked + Duration::from_secs(10));
        news.together(&beat);
        assert_eq!(news.at, asked + minutes(1));
        // Fetching again, it waits for nothing: when it was to be asked, and never
        // later for having been asked by hand meanwhile.
        let mut fetching = due;
        fetching.apart();
        assert_eq!(fetching.at, was.at);
        let mut fetching = due;
        fetching.by_hand(asked + minutes(2));
        fetching.apart();
        assert_eq!(fetching.at, asked + minutes(2));
        let mut on_it = Due::new(asked, asked, minutes(30), None);
        on_it.together(&beat);
        assert_eq!(on_it.at, asked + minutes(30));
        // Asked for by hand, or with something to tell, it is asked as soon as it
        // may be all the same.
        assert_eq!(due.by_hand(asked + minutes(2)), asked + minutes(2));
        let mut due = was;
        due.together(&beat);
        assert_eq!(due.for_news(asked + Duration::from_secs(10)), asked + minutes(1));
        // With no beat, when it was to be.
        let mut due = was;
        due.together(&Beat::default());
        assert_eq!(due, was);
    }

    #[test]
    fn a_tracker_asked_by_hand_is_asked_no_sooner_than_it_may_be_and_never_later_for_it() {
        let asked = Instant::now();
        let (second, minute) = (Duration::from_secs(1), Duration::from_secs(60));
        // It answered after a second, and is asked again in half an hour: by hand, a
        // minute after it was asked, it having said nothing of how soon.
        let mut due = Due::new(asked, asked + second, 30 * minute, None);
        assert_eq!(due.at, asked + second + 30 * minute);
        assert_eq!(due.by_hand(asked + 10 * second), asked + minute);
        // Asked for again, it is when it was; and after the minute, at once.
        assert_eq!(due.by_hand(asked + 20 * second), asked + minute);
        let mut due = Due::new(asked, asked + second, 30 * minute, None);
        assert_eq!(due.by_hand(asked + 5 * minute), asked + 5 * minute);
        // One that said how soon it may be is asked then.
        let mut due = Due::new(asked, asked + second, 30 * minute, Some(10 * minute));
        assert_eq!(due.by_hand(asked + 2 * minute), asked + 10 * minute);
        // One that did not answer is tried again in half a minute, which asking by
        // hand does not make later.
        let mut due = Due::new(asked, asked + second, minute / 2, None);
        assert_eq!(due.by_hand(asked + 2 * second), asked + second + minute / 2);
        // With something to tell it, it is asked at once, having said nothing of how
        // soon it may be; and when it may be, having said: never later for it.
        let mut due = Due::new(asked, asked + second, 30 * minute, None);
        assert_eq!(due.for_news(asked + 2 * second), asked + 2 * second);
        let mut due = Due::new(asked, asked + second, 30 * minute, Some(10 * minute));
        assert_eq!(due.for_news(asked + 2 * second), asked + 10 * minute);
        assert_eq!(due.for_news(asked + 11 * minute), asked + 10 * minute);
        let mut due = Due::new(asked, asked + second, minute / 2, Some(10 * minute));
        assert_eq!(due.for_news(asked + 2 * second), asked + second + minute / 2);
    }

    #[test]
    fn a_tracker_that_said_no_is_told_from_one_that_did_not_answer() {
        for said_no in ["no such word", ""] {
            let unanswered = Unanswered::from(tracker::Error::Refused(said_no.to_owned()));
            assert_eq!(unanswered.how, Failure::Refused);
            assert_eq!(unanswered.why, format!("the tracker refused: {said_no}"));
        }
        for other in [tracker::Error::NotAnAnswer("too short"), tracker::Error::Status(500)] {
            assert_eq!(Unanswered::from(other.clone()).how, Failure::NotUnderstood, "{other}");
        }
    }

    /// Something at a port of this machine that answers whoever comes with what it
    /// is given, once for each, and hangs up.
    async fn answering(with: &'static [&'static [u8]]) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for answer in with {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut asked = [0; 4096];
                let _ = stream.read(&mut asked).await;
                let _ = stream.write_all(answer).await;
            }
        });
        port
    }

    #[tokio::test]
    async fn how_a_tracker_did_not_answer_is_told_one_way_from_another() {
        let here = Way { local: true, ..Way::default() };
        let how = async |url: &str, way: &Way| ask(url, &told(), None, way).await.unwrap_err();
        // It said no; it said what no tracker says; its server said something else.
        let port = answering(&[
            b"HTTP/1.1 200 OK\r\nContent-Length: 35\r\n\r\nd14:failure reason13:not one of use",
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n",
            b"HTTP/1.1 302 Found\r\nLocation: /announce\r\nContent-Length: 0\r\n\r\n",
            b"HTTP/1.1 302 Found\r\nLocation: /announce\r\nContent-Length: 0\r\n\r\n",
            b"HTTP/1.1 302 Found\r\nLocation: /announce\r\nContent-Length: 0\r\n\r\n",
            b"",
        ])
        .await;
        let url = format!("http://127.0.0.1:{port}/announce");
        let refused = how(&url, &here).await;
        assert_eq!((refused.how, refused.why.as_str()), (Failure::Refused, "the tracker refused: not one of us"));
        assert_eq!(how(&url, &here).await.how, Failure::NotUnderstood);
        assert_eq!(how(&url, &here).await.how, Failure::NotUnderstood);
        // It sent us on, each time to itself; and then took us in and said nothing.
        let moved = how(&url, &here).await;
        assert_eq!((moved.how, moved.why.as_str()), (Failure::NotUnderstood, "it has moved too many times"));
        assert_eq!(how(&url, &here).await, unreached("it hung up and said nothing"));
        // Nobody is at a port that was somebody's and is let go: there is no getting to it.
        let gone = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        assert_eq!(how(&format!("http://127.0.0.1:{gone}/announce"), &here).await.how, Failure::Unreached);
        // On this machine, where a torrent may send nobody unless it is said it may;
        // what is no address of a tracker; over UDP where all goes through a proxy.
        assert_eq!(how(&url, &Way::default()).await, not_asked(NOT_FOR_US));
        assert_eq!(how("udp://127.0.0.1:9/announce", &Way::default()).await, not_asked(NOT_FOR_US));
        assert_eq!(how("http://a b/", &here).await, not_asked(NO_ADDRESS));
        let proxy = Proxy::parse("socks5://127.0.0.1:1").unwrap();
        let through = Way { proxy: Some(Arc::new(proxy)), ..here.clone() };
        assert_eq!(how("udp://127.0.0.1:9/announce", &through).await.how, Failure::NotAsked);
        // And no getting to the proxy is no getting to what is behind it.
        assert_eq!(how(&url, &through).await.how, Failure::Unreached);
    }

    #[test]
    fn what_is_no_address_of_a_tracker_is_told_from_what_is() {
        for one in
            ["http://tracker.example/announce", "https://[2001:db8::1]:8443/a?key=1", "udp://tracker.example:6969"]
        {
            assert!(Trackers::is_one(one), "{one}");
        }
        for none in ["", "tracker.example", "udp://tracker.example", "wss://tracker.example/announce", "http://a b/"] {
            assert!(!Trackers::is_one(none), "{none}");
        }
    }

    #[tokio::test]
    async fn a_tracker_is_asked_over_tls_and_one_nobody_vouches_for_is_not_believed() {
        let (port, certificate) = tls_tracker().await;
        // One who has been told to believe this certificate, as the system is told of others.
        let mut roots = RootCertStore::empty();
        roots.add(certificate).unwrap();
        let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let believing = TlsConnector::from(Arc::new(config));
        // It is on this machine, where trackers are asked only if that is said.
        let here = Way { local: true, ..Way::default() };

        let url = format!("https://localhost:{port}/announce");
        let answer = over_http(&url, &told(), None, Some(&believing), &here).await.unwrap();
        assert_eq!(answer.interval, Duration::from_secs(900));
        assert_eq!(answer.peers, ["10.0.0.1:6881".parse::<SocketAddr>().unwrap()]);
        // Moved within the same place it is followed; moved into the open it is not.
        let within = format!("https://localhost:{port}/here");
        assert_eq!(over_http(&within, &told(), None, Some(&believing), &here).await.unwrap().peers.len(), 1);
        let moved = format!("https://localhost:{port}/moved");
        let refused = over_http(&moved, &told(), None, Some(&believing), &here).await.unwrap_err();
        assert_eq!(refused, not_asked("it has moved to where nothing is secret"));
        // Where that is not said, it is not asked: nor where only this machine is
        // believed about itself, by a name that is this machine's.
        let unasked = over_http(&url, &told(), None, Some(&believing), &Way::default()).await.unwrap_err();
        assert_eq!(unasked, not_asked(NOT_FOR_US));
        let trusting = Way { trust: Trust { this_machine: true }, ..Way::default() };
        assert_eq!(over_http(&url, &told(), None, Some(&believing), &trusting).await.unwrap().peers.len(), 1);

        // Through a proxy that looks names up, a tracker by a name is asked what is
        // asked of a tracker and nothing else, the proxy being asked nothing at all
        // otherwise; by an address it is looked at as ever, whatever is asked.
        let proxy = Proxy::parse("socks5h://127.0.0.1:1").unwrap();
        let through = Way { proxy: Some(Arc::new(proxy)), ..Way::default() };
        for path in ["/", "/admin?do=announce", "/an/nounce", "/x.announce"] {
            let unasked = through.reach("tracker.example", 80, path).await.unwrap_err();
            assert_eq!(unasked, not_asked(NOT_A_TRACKERS), "{path}");
        }
        for path in ["/announce", "/announce.php?passkey=1", "/key/Announce", "/tracker.php/key/announce?x=/"] {
            let refused = through.reach("tracker.example", 80, path).await.unwrap_err();
            assert_eq!(refused.how, Failure::Unreached, "{path}: {refused:?}");
        }
        assert_eq!(through.reach("router.lan", 80, "/announce").await.unwrap_err(), not_asked(NOT_FOR_US));
        assert_eq!(through.reach("192.168.1.1", 80, "/announce").await.unwrap_err(), not_asked(NOT_FOR_US));
        let locally = Way { local: true, ..through.clone() };
        let refused = locally.reach("router.lan", 80, "/admin").await.unwrap_err();
        assert_eq!(refused.how, Failure::Unreached, "{refused:?}");

        // As the system has it, a certificate nobody signed is nobody's: nothing is asked.
        let unvouched = ask(&url, &told(), None, &here).await.unwrap_err();
        assert!(unvouched.how == Failure::Unreached && unvouched.why != NO_ANSWER, "{unvouched:?}");
    }
}
