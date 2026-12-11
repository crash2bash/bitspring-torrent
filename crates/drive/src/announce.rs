//! Asking trackers, over the network.
//!
//! What is asked and how the answer reads is `torrent_core::tracker`'s; here are the
//! sockets, and the keeping of a tier: its trackers are asked in turn until one answers,
//! that one is asked first from then on, and none is asked sooner than it said.

use std::{
    io,
    net::SocketAddr,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UdpSocket, lookup_host},
    sync::watch,
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, crypto::aws_lc_rs, pki_types::ServerName},
};
use torrent_core::{
    PeerId,
    tracker::{self, Announce, Answer, Event, HttpReply, HttpUrl, udp},
};

pub(crate) const AGENT: &str = concat!("BitSpring/", env!("CARGO_PKG_VERSION"));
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

async fn fetch(url: &HttpUrl<'_>, request: &[u8], tls: Option<&TlsConnector>) -> Result<Vec<u8>, String> {
    let said = |error: io::Error| error.to_string();
    let stream = TcpStream::connect((url.host, url.port)).await.map_err(said)?;
    if !url.secure {
        return talk(stream, request).await.map_err(said);
    }
    talk(secured(stream, url.host, tls).await?, request).await.map_err(said)
}

async fn over_http(
    url: &str,
    announce: &Announce,
    tracker_id: Option<&[u8]>,
    tls: Option<&TlsConnector>,
) -> Result<Answer, String> {
    let mut url = url.to_owned();
    // A tracker that has moved is followed, and not for ever.
    for _ in 0..3 {
        let parsed = HttpUrl::parse(&url).ok_or("not an address of a tracker")?;
        let request = tracker::http_request(&parsed, announce, tracker_id, AGENT);
        let bytes = fetch(&parsed, &request, tls).await?;
        let scheme = if parsed.secure { "https" } else { "http" };
        match tracker::http_reply(&bytes).map_err(|error| error.to_string())? {
            HttpReply::Body(body) => return tracker::http_answer(&body).map_err(|error| error.to_string()),
            HttpReply::Moved(to) if to.starts_with('/') => url = format!("{scheme}://{}{to}", parsed.host_line()),
            // What was asked in secret, a passkey with it, is not asked again in the open.
            HttpReply::Moved(to) if parsed.secure && !HttpUrl::parse(&to).is_some_and(|to| to.secure) => {
                return Err("it has moved to where nothing is secret".to_owned());
            }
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
        let asked = timeout(HTTP_WITHIN, over_http(url, announce, tracker_id, None)).await;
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

        let url = format!("https://localhost:{port}/announce");
        let answer = over_http(&url, &told(), None, Some(&believing)).await.unwrap();
        assert_eq!(answer.interval, Duration::from_secs(900));
        assert_eq!(answer.peers, ["10.0.0.1:6881".parse::<SocketAddr>().unwrap()]);
        // Moved within the same place it is followed; moved into the open it is not.
        let here = format!("https://localhost:{port}/here");
        assert_eq!(over_http(&here, &told(), None, Some(&believing)).await.unwrap().peers.len(), 1);
        let moved = format!("https://localhost:{port}/moved");
        let refused = over_http(&moved, &told(), None, Some(&believing)).await.unwrap_err();
        assert_eq!(refused, "it has moved to where nothing is secret");

        // As the system has it, a certificate nobody signed is nobody's: nothing is asked.
        let unvouched = ask(&url, &told(), None).await.unwrap_err();
        assert!(!unvouched.is_empty() && unvouched != "no answer", "{unvouched}");
    }
}
