use std::net::SocketAddr;
use std::net::SocketAddrV4;
use std::net::SocketAddrV6;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use futures::StreamExt;
use futures::stream::BoxStream;
use futures::stream::FuturesUnordered;
use tracing::Instrument;
use tracing::debug;
use tracing::debug_span;
use tracing::trace;
use tracing::trace_span;
use url::Url;

use crate::board;
use crate::board::Answer;
use crate::board::Board;
use crate::board::Kind;
use crate::board::TrackerState;
use crate::reach;
use crate::tracker_comms_http;
use crate::tracker_comms_udp;
use crate::tracker_comms_udp::UdpTrackerClient;
use librqbit_core::hash_id::Id20;

pub struct TrackerComms {
    info_hash: Id20,
    peer_id: Id20,
    stats: Box<dyn TorrentStatsProvider>,
    force_tracker_interval: Option<Duration>,
    tx: Sender,
    // This MUST be set as trackers don't work with 0 port.
    announce_port: u16,
    reqwest_client: reqwest::Client,
    key: u32,
    local_trackers: bool,
    // Ours: what is known of each tracker, and which of them there are (board.rs).
    board: Arc<Board>,
    udp_client: UdpTrackerClient,
    /// Which of the board's runs this is.
    run: u64,
    /// Ours: told the address a tracker saw us at, when one says it (BEP 24).
    seen_at: Option<SeenAt>,
}

/// Ours: what is told the address a tracker saw the request come from.
pub type SeenAt = std::sync::Arc<dyn Fn(std::net::IpAddr) + Send + Sync>;

// Ours. What a tracker is told has happened, besides the numbers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Event {
    None,
    Started,
    Completed,
    Stopped,
}

/// A tracker that has not answered in this long has failed.
const ANSWER_WITHIN: Duration = Duration::from_secs(30);
/// How long a tracker is given to hear that we have stopped: nobody waits for it.
const GOODBYE_WITHIN: Duration = Duration::from_secs(5);
/// What is said to be left to download while the size of the torrent is not known (a
/// magnet link whose torrent has not been fetched yet). Nothing left would be the word
/// of a peer that has it all, and trackers do not give such a peer the others that do.
const LEFT_UNKNOWN: u64 = 16 * 1024;

/// How long after a failure a tracker is asked again: ten seconds, then twice as long
/// each time up to ten minutes, and a little more so that they do not all come at once.
fn again_after(failures: u32) -> Duration {
    let ms = 10_000u64.saturating_mul(1 << failures.saturating_sub(1).min(6)).min(600_000);
    Duration::from_millis(ms + rand::random::<u64>() % (ms / 4))
}

#[derive(Default)]
pub enum TrackerCommsStatsState {
    #[default]
    None,
    Initializing,
    Paused,
    Live,
}

#[derive(Default)]
pub struct TrackerCommsStats {
    pub uploaded_bytes: u64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub torrent_state: TrackerCommsStatsState,
}

impl TrackerCommsStats {
    pub fn get_left_to_download_bytes(&self) -> u64 {
        let total = self.total_bytes;
        let down = self.downloaded_bytes;
        // Ours.
        if total == 0 {
            return LEFT_UNKNOWN;
        }
        if total >= down {
            return total - down;
        }
        0
    }

    pub fn is_completed(&self) -> bool {
        self.downloaded_bytes >= self.total_bytes
    }

    /// Ours. Whether all of the torrent is there, when that is known: it is not while
    /// its files are being checked, nor before what is in it has been learnt.
    pub fn has_all(&self) -> Option<bool> {
        matches!(self.torrent_state, TrackerCommsStatsState::Live).then(|| self.is_completed())
    }
}

pub trait TorrentStatsProvider: Send + Sync {
    fn get(&self) -> TrackerCommsStats;
}

impl TorrentStatsProvider for () {
    fn get(&self) -> TrackerCommsStats {
        Default::default()
    }
}

type Sender = tokio::sync::mpsc::Sender<SocketAddr>;

#[derive(Clone, Copy, Debug)]
enum UdpTrackerResolveResult {
    One(SocketAddr),
    Two(SocketAddrV4, SocketAddrV6),
}

// Ours: `local` is whether a tracker on this machine or the local network may be asked
// (see reach.rs). The address that comes out of here is the one the request is sent to.
async fn udp_tracker_to_socket_addrs(
    host: url::Host<&str>,
    port: u16,
    local: bool,
) -> anyhow::Result<UdpTrackerResolveResult> {
    let res = match host {
        url::Host::Domain(name) => {
            // Use the first IPv4 and the first IPv6 addresses only.

            let mut v4: Option<SocketAddrV4> = None;
            let mut v6: Option<SocketAddrV6> = None;
            let found = tokio::net::lookup_host((name, port))
                .await
                .with_context(|| format!("error looking up hostname {name}"))?;
            let found: Vec<SocketAddr> = if local {
                found.collect()
            } else {
                reach::elsewhere(name, found)?
            };
            for addr in found {
                match (v4, v6, addr) {
                    (None, _, SocketAddr::V4(addr)) => v4 = Some(addr),
                    (_, None, SocketAddr::V6(addr)) => v6 = Some(addr),
                    _ => continue,
                }
            }
            let res = match (v4, v6) {
                (Some(v4), Some(v6)) => UdpTrackerResolveResult::Two(v4, v6),
                (Some(v4), None) => UdpTrackerResolveResult::One(v4.into()),
                (None, Some(v6)) => UdpTrackerResolveResult::One(v6.into()),
                _ => anyhow::bail!("zero addresses returned looking up {name}"),
            };
            trace!(?res, "resolved");
            res
        }
        url::Host::Ipv4(addr) => UdpTrackerResolveResult::One((addr, port).into()),
        url::Host::Ipv6(addr) => UdpTrackerResolveResult::One((addr, port).into()),
    };
    if !local
        && let UdpTrackerResolveResult::One(addr) = res
        && reach::is_local(addr.ip())
    {
        bail!("{} is {}", addr.ip(), reach::LOCAL);
    }
    Ok(res)
}

// Ours from here on: the published crate's monitors (one loop for HTTP, one for UDP, each
// with its own way of trying again) are one loop that writes what happens on the board
// and is told by it when to ask.
impl TrackerComms {
    // TODO: fix too many args
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        info_hash: Id20,
        peer_id: Id20,
        // The torrent's trackers. They may be added to and taken from while the stream
        // lives, so there is a stream even when there are none.
        board: Arc<Board>,
        stats: Box<dyn TorrentStatsProvider>,
        force_interval: Option<Duration>,
        announce_port: u16,
        reqwest_client: reqwest::Client,
        udp_client: UdpTrackerClient,
        // Whether trackers on this machine or the local network are asked too (see
        // reach.rs). The HTTP client has its own half of this: `reach::internet_only`.
        local_trackers: bool,
        seen_at: Option<SeenAt>,
    ) -> BoxStream<'static, SocketAddr> {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<SocketAddr>(16);

        let s = async_stream::stream! {
            // The run begins when somebody listens, and ends with the stream.
            let run = board.begin();
            let comms = Arc::new(Self {
                info_hash,
                peer_id,
                stats,
                force_tracker_interval: force_interval,
                tx,
                announce_port,
                reqwest_client,
                key: rand::random(),
                local_trackers,
                board,
                udp_client,
                run,
                seen_at,
            });
            let _end = End(comms.clone());
            let mut askers = FuturesUnordered::new();
            loop {
                let woken = comms.board.woken();
                tokio::pin!(woken);
                // Before looking at the list: a tracker added in between must wake us.
                woken.as_mut().enable();
                for (id, url) in comms.board.take_unasked(run) {
                    askers.push(comms.ask_tracker(id, url));
                }
                loop {
                    tokio::select! {
                        addr = rx.recv() => {
                            if let Some(addr) = addr {
                                yield addr;
                            }
                        }
                        _ = askers.next(), if !askers.is_empty() => {}
                        _ = &mut woken => break,
                    }
                }
            }
        };

        s.boxed()
    }

    /// One tracker, for as long as it is on the list and the run goes on.
    async fn ask_tracker(&self, id: u64, url: Url) {
        let kind = match board::kind(&url, self.local_trackers) {
            Ok(kind) => kind,
            Err((state, why)) => {
                if state == TrackerState::Refused {
                    tracing::warn!(info_hash = ?self.info_hash, "not asking tracker {url}: {why}");
                } else {
                    debug!("not asking tracker {url}: {why}");
                }
                self.board.never(id, state, why);
                return;
            }
        };
        let span = debug_span!(parent: None, "tracker", tracker = %url, info_hash = ?self.info_hash);
        async {
            // "started" goes with the first request that is answered, "completed" with
            // the first one after the torrent became whole while we were asking: a
            // torrent that was whole from the start has completed nothing.
            let mut started = false;
            let mut had_all: Option<bool> = None;
            let mut failures = 0u32;
            let mut addrs = None;
            while self.board.due(id, self.run).await {
                self.board.asking(id);
                let stats = self.stats.get();
                let all = stats.has_all();
                let event = if !started {
                    Event::Started
                } else if all == Some(true) && had_all == Some(false) {
                    Event::Completed
                } else {
                    Event::None
                };
                let asked = tokio::time::timeout(ANSWER_WITHIN, self.ask(&kind, &url, &stats, event, &mut addrs))
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("no answer in {} s", ANSWER_WITHIN.as_secs())));
                match asked {
                    Ok((answer, peers)) => {
                        trace!(?event, peers = peers.len(), "the tracker answered");
                        started = true;
                        had_all = all.or(had_all);
                        failures = 0;
                        self.board.answered(id, answer, self.force_tracker_interval);
                        for peer in peers {
                            if self.tx.send(peer).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        failures += 1;
                        let again_in = again_after(failures);
                        debug!(?again_in, "error calling tracker: {e:#}");
                        self.board.failed(id, format!("{e:#}"), again_in);
                    }
                }
            }
        }
        .instrument(span)
        .await
    }

    /// One request and its answer: what the tracker said, and the peers it gave.
    async fn ask(
        &self,
        kind: &Kind,
        url: &Url,
        stats: &TrackerCommsStats,
        event: Event,
        // Where a UDP tracker was when its name was last looked up: used when the name
        // cannot be looked up now.
        addrs: &mut Option<UdpTrackerResolveResult>,
    ) -> anyhow::Result<(Answer, Vec<SocketAddr>)> {
        match kind {
            Kind::Http => self.ask_http(url, stats, event).await,
            Kind::Udp => {
                let (host, port) = (
                    url.host().context("missing host")?,
                    url.port().context("missing port")?,
                );
                let found = match udp_tracker_to_socket_addrs(host, port, self.local_trackers)
                    .instrument(trace_span!("resolve"))
                    .await
                {
                    Ok(found) => found,
                    Err(e) => addrs.ok_or(e)?,
                };
                *addrs = Some(found);
                match found {
                    UdpTrackerResolveResult::One(addr) => self.ask_udp(addr, stats, event).await,
                    UdpTrackerResolveResult::Two(v4, v6) => {
                        let (r4, r6) = tokio::join!(
                            self.ask_udp(v4.into(), stats, event),
                            self.ask_udp(v6.into(), stats, event)
                        );
                        match (r4, r6) {
                            (Ok((mut answer, mut peers)), Ok((other, more))) => {
                                answer.peers += other.peers;
                                answer.seeders = answer.seeders.max(other.seeders);
                                answer.leechers = answer.leechers.max(other.leechers);
                                peers.extend(more);
                                Ok((answer, peers))
                            }
                            (Ok(one), Err(_)) | (Err(_), Ok(one)) => Ok(one),
                            (Err(e), Err(_)) => Err(e),
                        }
                    }
                }
            }
        }
    }

    async fn ask_http(
        &self,
        tracker_url: &Url,
        stats: &TrackerCommsStats,
        event: Event,
    ) -> anyhow::Result<(Answer, Vec<SocketAddr>)> {
        use tracker_comms_http::TrackerRequestEvent as E;
        let request = tracker_comms_http::TrackerRequest {
            info_hash: &self.info_hash,
            peer_id: &self.peer_id,
            port: self.announce_port,
            uploaded: stats.uploaded_bytes,
            downloaded: stats.downloaded_bytes,
            left: stats.get_left_to_download_bytes(),
            compact: true,
            no_peer_id: false,
            event: match event {
                Event::None => None,
                Event::Started => Some(E::Started),
                Event::Completed => Some(E::Completed),
                Event::Stopped => Some(E::Stopped),
            },
            ip: None,
            // Leaving: no peers wanted.
            numwant: (event == Event::Stopped).then_some(0),
            key: Some(self.key),
            trackerid: None,
        };

        let mut url = tracker_url.clone();

        let mut queries = request.as_querystring();
        if let Some(url_query) = url.query() {
            queries.push_str(&format!("&{}", url_query));
        }
        url.set_query(Some(&queries));

        // The address is long and is the tracker's own: what went wrong reads better
        // without it.
        let response: reqwest::Response =
            self.reqwest_client.get(url).send().await.map_err(|e| e.without_url())?;
        if !response.status().is_success() {
            anyhow::bail!("tracker responded with {:?}", response.status());
        }
        let bytes = response.bytes().await.map_err(|e| e.without_url())?;
        if let Ok((error, _)) =
            bencode::from_bytes_with_rest::<tracker_comms_http::TrackerError>(&bytes)
        {
            anyhow::bail!(
                "the tracker says: {}",
                String::from_utf8_lossy(error.failure_reason.as_ref())
            )
        };
        let response = bencode::from_bytes_with_rest::<tracker_comms_http::TrackerResponse>(&bytes)
            .map_err(|e| {
                tracing::trace!("error deserializing TrackerResponse: {e:#}");
                e.into_kind()
            })?
            .0;

        if let (Some(ip), Some(f)) = (response.external_ip(), &self.seen_at) {
            f(ip);
        }
        let peers: Vec<SocketAddr> = response.iter_peers().collect();
        let answer = Answer {
            interval: Duration::from_secs(response.interval),
            min_interval: response.min_interval.map(Duration::from_secs),
            peers: u32::try_from(peers.len()).unwrap_or(u32::MAX),
            // A tracker that does not count them leaves both out, which reads as zero.
            seeders: (response.complete + response.incomplete > 0)
                .then(|| u32::try_from(response.complete).unwrap_or(u32::MAX)),
            leechers: (response.complete + response.incomplete > 0)
                .then(|| u32::try_from(response.incomplete).unwrap_or(u32::MAX)),
            message: response
                .warning_message
                .as_ref()
                .map(|m| String::from_utf8_lossy(m.as_ref()).into_owned()),
        };
        Ok((answer, peers))
    }

    async fn ask_udp(
        &self,
        addr: SocketAddr,
        stats: &TrackerCommsStats,
        event: Event,
    ) -> anyhow::Result<(Answer, Vec<SocketAddr>)> {
        use tracker_comms_udp::*;

        let request = AnnounceFields {
            info_hash: self.info_hash,
            peer_id: self.peer_id,
            downloaded: stats.downloaded_bytes,
            left: stats.get_left_to_download_bytes(),
            uploaded: stats.uploaded_bytes,
            event: match event {
                Event::None => EVENT_NONE,
                Event::Started => EVENT_STARTED,
                Event::Completed => EVENT_COMPLETED,
                Event::Stopped => EVENT_STOPPED,
            },
            key: self.key,
            port: self.announce_port,
        };

        let response = self
            .udp_client
            .announce(addr, request)
            .instrument(trace_span!("udp request", ?addr))
            .await
            .inspect_err(|e| debug!(?addr, "error reading announce response: {e:#}"))?;
        trace!(len = response.addrs.len(), "received announce response");
        let answer = Answer {
            interval: Duration::from_secs(response.interval.into()),
            min_interval: None,
            peers: u32::try_from(response.addrs.len()).unwrap_or(u32::MAX),
            seeders: Some(response.seeders),
            leechers: Some(response.leechers),
            message: None,
        };
        Ok((answer, response.addrs))
    }

    /// The trackers that know of us are told we have stopped, so that they stop giving
    /// our address to others. Nobody waits for this, and a tracker that does not hear it
    /// forgets us by itself in time.
    async fn say_stopped(&self, urls: Vec<Url>) {
        let stats = self.stats.get();
        let stats = &stats;
        futures::future::join_all(urls.iter().map(|url| async move {
            // Started again already: to the tracker we have not stopped.
            if !self.board.is_stopped_since(self.run) {
                return;
            }
            let Ok(kind) = board::kind(url, self.local_trackers) else {
                return;
            };
            let said = tokio::time::timeout(GOODBYE_WITHIN, self.ask(&kind, url, stats, Event::Stopped, &mut None)).await;
            trace!(%url, heard = matches!(said, Ok(Ok(_))), "told the tracker we have stopped");
        }))
        .await;
    }
}

/// Ends a run when the stream that was it is dropped.
struct End(Arc<TrackerComms>);

impl Drop for End {
    fn drop(&mut self) {
        let comms = self.0.clone();
        let to_tell = comms.board.end(comms.run);
        if to_tell.is_empty() {
            return;
        }
        // (No runtime: the program is closing, and there is nobody to send anything.)
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { comms.say_stopped(to_tell).await });
        }
    }
}

// Ours.
#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn a_udp_tracker_at_home() {
        for host in [
            url::Host::Domain("localhost"),
            url::Host::Domain("127.0.0.1"),
            // As the system reads a bare number: 127.0.0.1.
            url::Host::Domain("2130706433"),
            url::Host::Ipv4([192, 168, 1, 1].into()),
            url::Host::Ipv6("::1".parse().unwrap()),
        ] {
            let err = udp_tracker_to_socket_addrs(host.clone(), 6969, false)
                .await
                .unwrap_err();
            assert!(format!("{err:#}").contains(reach::LOCAL), "{host}: {err:#}");
            // Asked for, it is where it is.
            udp_tracker_to_socket_addrs(host, 6969, true).await.unwrap();
        }
        udp_tracker_to_socket_addrs(url::Host::Ipv4([8, 8, 8, 8].into()), 6969, false)
            .await
            .unwrap();
    }

    async fn start(board: &Arc<Board>, stats: Box<dyn TorrentStatsProvider>, local: bool) -> BoxStream<'static, SocketAddr> {
        start_seen(board, stats, local, None).await
    }

    async fn start_seen(board: &Arc<Board>, stats: Box<dyn TorrentStatsProvider>, local: bool, seen_at: Option<SeenAt>) -> BoxStream<'static, SocketAddr> {
        let udp = UdpTrackerClient::new(Default::default(), None).await.unwrap();
        TrackerComms::start(
            Id20::default(),
            Id20::default(),
            board.clone(),
            stats,
            None,
            4240,
            reqwest::Client::new(),
            udp,
            local,
            seen_at,
        )
    }

    async fn until(what: &str, mut is: impl FnMut() -> bool) {
        for _ in 0..500 {
            if is() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("did not come to: {what}");
    }

    #[tokio::test]
    async fn trackers_at_home_are_not_asked() {
        let home = [
            "http://127.0.0.1:8080/announce",
            "http://localhost/announce",
            "https://router.lan/apply.cgi",
            "http://2130706433/announce",
            "http://[::1]:6969/announce",
            "udp://192.168.1.1:6969/announce",
            "udp://[fe80::1]:6969",
        ];
        let board = Arc::new(Board::new(home.iter().map(|t| t.parse().unwrap()).chain(["wss://tracker.example".parse().unwrap()])));
        let mut stream = start(&board, Box::new(()), false).await;
        let listening = tokio::spawn(async move { stream.next().await });
        until("every tracker looked at", || {
            board.rows().iter().all(|r| r.state != TrackerState::Waiting && r.state != TrackerState::Idle)
        })
        .await;
        let rows = board.rows();
        assert!(rows[..home.len()].iter().all(|r| r.state == TrackerState::Refused), "{rows:?}");
        assert!(rows[0].message.as_deref().unwrap().contains(reach::LOCAL));
        assert_eq!(rows[home.len()].state, TrackerState::Unsupported);
        assert_eq!(board.announce(None), 0, "there is nobody to ask");
        listening.abort();
    }

    /// The torrent as the trackers are told of it: 0, its files are being checked; 1, it
    /// is being downloaded; 2, it is all there.
    struct Torrent(Arc<AtomicU8>);

    impl TorrentStatsProvider for Torrent {
        fn get(&self) -> TrackerCommsStats {
            let at = self.0.load(Ordering::Relaxed);
            TrackerCommsStats {
                uploaded_bytes: 5,
                downloaded_bytes: if at == 2 { 1000 } else { 400 },
                total_bytes: 1000,
                torrent_state: if at == 0 {
                    TrackerCommsStatsState::Initializing
                } else {
                    TrackerCommsStatsState::Live
                },
            }
        }
    }

    /// A tracker on this machine: says what it was asked, answers with one peer.
    async fn tracker() -> (Url, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/announce?passkey=1", listener.local_addr().unwrap()).parse().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (mut conn, _) = listener.accept().await.unwrap();
                let mut asked = Vec::new();
                while !asked.ends_with(b"\r\n\r\n") {
                    let mut byte = [0u8];
                    if conn.read_exact(&mut byte).await.is_err() {
                        break;
                    }
                    asked.push(byte[0]);
                }
                let asked = String::from_utf8_lossy(&asked).lines().next().unwrap_or_default().to_owned();
                let mut body = b"d8:completei3e11:external ip4:\x5d\xb8\xd8\x2210:incompletei4e8:intervali1800e15:warning message4:slow5:peers6:".to_vec();
                body.extend([10, 0, 0, 7, 0x1a, 0xe1]);
                body.push(b'e');
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = conn.write_all(head.as_bytes()).await;
                let _ = conn.write_all(&body).await;
                let _ = conn.shutdown().await;
                let _ = tx.send(asked);
            }
        });
        (url, rx)
    }

    #[tokio::test]
    async fn what_a_tracker_is_told_from_start_to_stop() {
        let (url, mut asked) = tracker().await;
        let board = Arc::new(Board::default());
        let at = Arc::new(AtomicU8::new(0));
        let seen = Arc::new(parking_lot::Mutex::new(None));
        let seen_at: SeenAt = {
            let seen = seen.clone();
            Arc::new(move |ip| *seen.lock() = Some(ip))
        };
        let mut stream = start_seen(&board, Box::new(Torrent(at.clone())), true, Some(seen_at)).await;
        let (peers_tx, mut peers) = tokio::sync::mpsc::unbounded_channel();
        let listening = tokio::spawn(async move {
            while let Some(peer) = stream.next().await {
                let _ = peers_tx.send(peer);
            }
        });

        // A tracker added to a running torrent is asked at once.
        until("somebody asking the trackers", || board.add([url.clone()]) == 0 || board.rows()[0].state != TrackerState::Idle).await;
        let first = asked.recv().await.unwrap();
        assert!(first.contains("event=started") && first.contains("passkey=1"), "{first}");
        assert!(first.contains("left=600") && first.contains("uploaded=5"), "{first}");
        assert_eq!(peers.recv().await.unwrap(), "10.0.0.7:6881".parse().unwrap());
        until("the answer written down", || board.rows()[0].state == TrackerState::Working).await;
        let row = board.rows().remove(0);
        assert_eq!((row.peers, row.seeders, row.leechers), (Some(1), Some(3), Some(4)));
        assert_eq!(row.message.as_deref(), Some("slow"));
        assert!(row.last.is_some());
        assert!(row.next_in.unwrap() > Duration::from_secs(1700));
        // The address it saw the request come from is passed on (BEP 24).
        assert_eq!(*seen.lock(), Some("93.184.216.34".parse().unwrap()));

        // Its files checked, the torrent turns out not to be whole; nothing to tell of.
        at.store(1, Ordering::Relaxed);
        board.announce_now();
        let second = asked.recv().await.unwrap();
        assert!(!second.contains("event="), "{second}");
        until("the second answer", || board.rows()[0].next_in.is_some_and(|n| n > Duration::from_secs(1700))).await;

        // Asked for by hand so soon after: not yet.
        assert_eq!(board.announce(None), 1);
        let next_in = board.rows()[0].next_in.unwrap();
        assert!(next_in > Duration::from_secs(50) && next_in <= Duration::from_secs(60), "{next_in:?}");

        // The download ends: said at once, and once.
        at.store(2, Ordering::Relaxed);
        board.announce_now();
        let third = asked.recv().await.unwrap();
        assert!(third.contains("event=completed") && third.contains("left=0"), "{third}");
        until("the third answer", || board.rows()[0].next_in.is_some_and(|n| n > Duration::from_secs(1700))).await;
        board.announce_now();
        let fourth = asked.recv().await.unwrap();
        assert!(!fourth.contains("event="), "{fourth}");
        until("the fourth answer", || board.rows()[0].state == TrackerState::Working).await;

        // The torrent stops: the tracker is told, and the board says nobody is asking.
        listening.abort();
        let last = asked.recv().await.unwrap();
        assert!(last.contains("event=stopped") && last.contains("numwant=0"), "{last}");
        assert_eq!(board.rows()[0].state, TrackerState::Idle);
    }

    #[tokio::test]
    async fn a_tracker_that_is_not_there() {
        // A port nobody listens on.
        let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let board = Arc::new(Board::new([format!("http://{gone}/announce").parse().unwrap()]));
        let mut stream = start(&board, Box::new(()), true).await;
        let listening = tokio::spawn(async move { stream.next().await });
        until("the failure written down", || board.rows()[0].state == TrackerState::Failed).await;
        let row = board.rows().remove(0);
        let said = row.message.unwrap();
        assert!(!said.contains("info_hash"), "the address is left out: {said}");
        let next_in = row.next_in.unwrap();
        assert!(next_in > Duration::from_secs(5) && next_in <= Duration::from_millis(12_500), "{next_in:?}");
        // It never answered: there is nobody to say goodbye to.
        listening.abort();
        until("the run ended", || board.rows()[0].state == TrackerState::Idle).await;
    }

    #[test]
    fn longer_after_each_failure() {
        for (failures, secs) in [(1, 10), (2, 20), (3, 40), (7, 600), (40, 600)] {
            let again = again_after(failures);
            assert!(again >= Duration::from_secs(secs) && again < Duration::from_secs(secs * 5 / 4), "{failures}: {again:?}");
        }
    }
}
