//! Two clients of ours and a tracker, all on this machine, over real sockets and a real
//! disk: a torrent goes from one to the other, and nothing outside is spoken to.

use std::{
    collections::HashMap,
    fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    time::timeout,
};
use torrent_core::{
    PeerId,
    bencode::Item,
    dht::krpc::{self, Body, Query},
    exchange, hash,
    ids::{InfoHash, Sha256Digest},
    lsd,
    magnet::Magnet,
    merkle,
    metainfo::{Info, Limits, Metainfo, sanitise},
    punch,
    reach::Trust,
    utp,
    wire::{
        BlockRequest, Decoder, ExtendedHandshake, Handshake, HashRequest, HolepunchMessage, Message, PexFlags,
        PexMessage, Reserved, UT_HOLEPUNCH, UT_METADATA, UT_PEX,
    },
};
use torrent_drive::{
    Add, Client, Config, DhtConfig, Encryption, Failure, Folder, HIGHEST, Handle, LsdConfig, Making, NORMAL, Order,
    OwnAddress, Proxy, SKIP, SpeedLimits, Start, Stats, Tiers, Tracker, TrackerState, TrackersBy, Transport, Wanted,
    WebSeedState,
};

const LONG: Duration = Duration::from_secs(60);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("torrent-drive-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Bytes that are not all alike, the same every time.
fn bytes(length: usize, mut state: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(length + 8);
    while out.len() < length {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend(state.to_le_bytes());
    }
    out.truncate(length);
    out
}

/// Writes files under `dir/name` and makes the torrent of them.
fn make(dir: &Path, name: &str, files: &[(&[&str], Vec<u8>)], piece_length: usize, trackers: &[&[String]]) -> Vec<u8> {
    make_as(dir, name, files, piece_length, trackers, false)
}

fn make_as(
    dir: &Path,
    name: &str,
    files: &[(&[&str], Vec<u8>)],
    piece_length: usize,
    trackers: &[&[String]],
    private: bool,
) -> Vec<u8> {
    for (path, content) in files {
        let at = path.iter().fold(dir.join(name), |at, part| at.join(part));
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(at, content).unwrap();
    }
    described(name, files, piece_length, trackers, private)
}

/// The `.torrent` of some files, with nothing written anywhere: for files that somebody
/// else has, under names that are not every machine's to write.
fn described(
    name: &str,
    files: &[(&[&str], Vec<u8>)],
    piece_length: usize,
    trackers: &[&[String]],
    private: bool,
) -> Vec<u8> {
    let mut all = Vec::new();
    let mut listed = Vec::new();
    for (path, content) in files {
        all.extend_from_slice(content);
        listed.push(Item::dict([
            ("length", Item::from(content.len() as i64)),
            ("path", Item::list(path.iter().map(|part| Item::from(*part)))),
        ]));
    }
    let pieces: Vec<u8> = all.chunks(piece_length).flat_map(|piece| hash::sha1(piece).0).collect();
    let mut info = Item::dict([
        ("files", Item::list(listed)),
        ("name", Item::from(name)),
        ("piece length", Item::from(piece_length as i64)),
        ("pieces", Item::from(pieces)),
    ]);
    if private {
        info.insert("private", 1i64);
    }
    let tiers = trackers.iter().map(|tier| Item::list(tier.iter().map(|url| Item::from(url.as_str()))));
    Item::dict([("announce-list", Item::list(tiers)), ("info", info)]).encode()
}

/// The `.torrent` of some files as the second version of torrents has them and no
/// other (BEP 52): the files by their names in one folder, each with the root of its
/// hash tree, and beside the description the hashes of the pieces of those that are
/// more than a piece. Written under `dir/name`.
fn make_v2(
    dir: &Path,
    name: &str,
    files: &[(&[&str], Vec<u8>)],
    piece_length: usize,
    trackers: &[&[String]],
) -> Vec<u8> {
    let (mut tree, mut layers) = (Vec::new(), Vec::new());
    for (path, content) in files {
        fs::create_dir_all(dir.join(name)).unwrap();
        fs::write(dir.join(name).join(path[0]), content).unwrap();
        let mut said = Item::dict([("length", Item::from(content.len() as i64))]);
        if !content.is_empty() {
            let leaves = merkle::leaves_of(content);
            let root = merkle::file_root(&leaves).0.to_vec();
            said.insert("pieces root", root.clone());
            if content.len() > piece_length {
                let layer = merkle::piece_layer(&leaves, (piece_length / 16_384) as u32);
                layers.push((root, Item::from(layer.iter().flat_map(|sum| sum.0).collect::<Vec<u8>>())));
            }
        }
        tree.push((path[0], Item::dict([("", said)])));
    }
    let info = Item::dict([
        ("file tree", Item::dict(tree)),
        ("meta version", Item::from(2i64)),
        ("name", Item::from(name)),
        ("piece length", Item::from(piece_length as i64)),
    ]);
    let tiers = trackers.iter().map(|tier| Item::list(tier.iter().map(|url| Item::from(url.as_str()))));
    Item::dict([("announce-list", Item::list(tiers)), ("info", info), ("piece layers", Item::dict(layers))]).encode()
}

/// What a tracker was told, each time.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Told {
    port: u16,
    event: String,
    left: u64,
}

#[derive(Default)]
struct Swarms {
    peers: HashMap<Vec<u8>, Vec<SocketAddrV4>>,
    told: Vec<Told>,
    /// The tracker says no to one that says `paused`, as one that never heard the
    /// word may.
    no_paused: bool,
}

impl Swarms {
    /// Takes a peer in and gives the others of its swarm, as trackers write them: as
    /// many as it asks for and no more.
    fn announce(&mut self, swarm: &[u8], from: SocketAddrV4, told: Told, want: usize) -> Vec<u8> {
        let peers = self.peers.entry(swarm.to_vec()).or_default();
        let others: Vec<u8> = peers
            .iter()
            .filter(|peer| **peer != from)
            .take(want)
            .flat_map(|peer| [&peer.ip().octets()[..], &peer.port().to_be_bytes()].concat())
            .collect();
        if told.event == "stopped" {
            peers.retain(|peer| *peer != from);
        } else if !peers.contains(&from) {
            peers.push(from);
        }
        self.told.push(told);
        others
    }
}

fn unpercent(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hex = [bytes.next().unwrap(), bytes.next().unwrap()];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).unwrap(), 16).unwrap());
        } else {
            out.push(byte);
        }
    }
    out
}

/// A tracker over HTTP, as small as one can be.
async fn http_tracker() -> (String, Arc<Mutex<Swarms>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/announce?passkey=1", listener.local_addr().unwrap());
    let swarms = Arc::new(Mutex::new(Swarms::default()));
    let kept = swarms.clone();
    tokio::spawn(async move {
        loop {
            let (mut stream, from) = listener.accept().await.unwrap();
            let swarms = kept.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut some = [0; 1024];
                while !request.windows(4).any(|four| four == b"\r\n\r\n") {
                    let read = stream.read(&mut some).await.unwrap();
                    request.extend_from_slice(&some[..read]);
                }
                let request = String::from_utf8(request).unwrap();
                let line = request.lines().next().unwrap();
                assert!(request.contains("\r\nUser-Agent: BitSpring/"), "{request}");
                // Asked how a swarm stands: those it knows of, none of them counted
                // as having it all, and fetched whole nine times.
                if let Some(query) = line.strip_prefix("GET /scrape?passkey=1&info_hash=") {
                    let swarm = unpercent(query.strip_suffix(" HTTP/1.1").unwrap());
                    let there = swarms.lock().unwrap().peers.get(&swarm).map_or(0, Vec::len) as u32;
                    let counts = [("complete", 0), ("downloaded", 9), ("incomplete", there)];
                    let counts = Item::dict(counts.map(|(what, count)| (what, Item::from(count))));
                    let body = Item::dict([("files", Item::dict([(swarm, counts)]))]).encode();
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                    stream.write_all(&[head.as_bytes(), &body].concat()).await.unwrap();
                    return;
                }
                let query = line.strip_prefix("GET /announce?passkey=1&").unwrap().strip_suffix(" HTTP/1.1").unwrap();
                let asked: HashMap<&str, &str> = query.split('&').map(|pair| pair.split_once('=').unwrap()).collect();
                let SocketAddr::V4(from) = from else { panic!("not over IPv4") };
                let port = asked["port"].parse().unwrap();
                let told = Told {
                    port,
                    event: asked.get("event").unwrap_or(&"").to_string(),
                    left: asked["left"].parse().unwrap(),
                };
                assert_eq!(asked["compact"], "1");
                if told.event == "paused" && swarms.lock().unwrap().no_paused {
                    let body = Item::dict([("failure reason", Item::from(&b"no such event"[..]))]).encode();
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                    stream.write_all(&[head.as_bytes(), &body].concat()).await.unwrap();
                    return;
                }
                let others = swarms.lock().unwrap().announce(
                    &unpercent(asked["info_hash"]),
                    SocketAddrV4::new(*from.ip(), port),
                    told,
                    asked["numwant"].parse().unwrap(),
                );
                // And where it saw whoever asks, as some trackers say (BEP 24).
                let seen_at = Item::from(&from.ip().octets()[..]);
                let said = [("external ip", seen_at), ("interval", Item::from(1800u32)), ("peers", Item::from(others))];
                let body = Item::dict(said).encode();
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                stream.write_all(&[head.as_bytes(), &body].concat()).await.unwrap();
            });
        }
    });
    (url, swarms)
}

/// A tracker over UDP.
async fn udp_tracker() -> (String, Arc<Mutex<Swarms>>) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let url = format!("udp://{}/announce", socket.local_addr().unwrap());
    let swarms = Arc::new(Mutex::new(Swarms::default()));
    let kept = swarms.clone();
    tokio::spawn(async move {
        const CONNECTION: u64 = 0x1122_3344_5566_7788;
        let mut packet = [0; 2048];
        loop {
            let (length, from) = socket.recv_from(&mut packet).await.unwrap();
            let packet = &packet[..length];
            let mut reply = Vec::new();
            if length == 16 {
                assert_eq!(packet[..12], [0, 0, 4, 0x17, 0x27, 0x10, 0x19, 0x80, 0, 0, 0, 0]);
                reply.extend([0, 0, 0, 0]);
                reply.extend(&packet[12..16]);
                reply.extend(CONNECTION.to_be_bytes());
            } else if length == 36 {
                // Asked how a swarm stands: as the one over HTTP says it.
                assert_eq!((&packet[..8], &packet[8..12]), (&CONNECTION.to_be_bytes()[..], &[0, 0, 0, 2][..]));
                let there = kept.lock().unwrap().peers.get(&packet[16..36]).map_or(0, Vec::len) as u32;
                reply.extend([0, 0, 0, 2]);
                reply.extend(&packet[12..16]);
                reply.extend([[0; 4], 9u32.to_be_bytes(), there.to_be_bytes()].concat());
            } else {
                assert_eq!(length, 98);
                assert_eq!(packet[..8], CONNECTION.to_be_bytes());
                assert_eq!(packet[8..12], [0, 0, 0, 1]);
                let SocketAddr::V4(from4) = from else { panic!("not over IPv4") };
                let port = u16::from_be_bytes([packet[96], packet[97]]);
                let event = ["", "completed", "started", "stopped", "paused"][packet[83] as usize].to_owned();
                let left = u64::from_be_bytes(packet[64..72].try_into().unwrap());
                if event == "paused" && kept.lock().unwrap().no_paused {
                    reply.extend([0, 0, 0, 3]);
                    reply.extend(&packet[12..16]);
                    reply.extend(b"no such event");
                    socket.send_to(&reply, from).await.unwrap();
                    continue;
                }
                let others = kept.lock().unwrap().announce(
                    &packet[16..36],
                    SocketAddrV4::new(*from4.ip(), port),
                    Told { port, event, left },
                    u32::from_be_bytes(packet[92..96].try_into().unwrap()) as usize,
                );
                reply.extend([0, 0, 0, 1]);
                reply.extend(&packet[12..16]);
                reply.extend([0, 0, 7, 8, 0, 0, 0, 0, 0, 0, 0, 1]);
                reply.extend(others);
            }
            socket.send_to(&reply, from).await.unwrap();
        }
    });
    (url, swarms)
}

async fn client() -> Client {
    client_with(None).await
}

/// Starts a client where there is room for one. With a node of the DHT it listens at
/// one port twice over, for peers and for nodes, and the second of the two may be
/// somebody else's by the time it is asked for: so many tests run at once here.
async fn started(config: Config) -> Client {
    for _ in 0..20 {
        match Client::start(config.clone()).await {
            Ok(client) => return client,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(error) => panic!("{error}"),
        }
    }
    panic!("nowhere is free to listen at")
}

async fn client_with(dht: Option<DhtConfig>) -> Client {
    let listen = "127.0.0.1:0".parse().unwrap();
    // Everything here is on one machine, and is believed about it as nothing outside would be.
    let trust = Trust { this_machine: true };
    let torrent = torrent_core::torrent::Config { trust, ..Default::default() };
    started(Config { listen, torrent, dht, ..Config::default() }).await
}

async fn client_hiding(encryption: Encryption) -> Client {
    let listen = "127.0.0.1:0".parse().unwrap();
    let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
    started(Config { listen, torrent, encryption, ..Config::default() }).await
}

/// A client that tells the network of its torrents and listens to it: the network being
/// this machine and no more of it, at a port nobody else listens at.
async fn client_on(network: LsdConfig) -> Client {
    let listen = "127.0.0.1:0".parse().unwrap();
    let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
    // In the open, so that one gone to can be told from another by its greeting.
    let config = Config { listen, torrent, lsd: Some(network), encryption: Encryption::Off, ..Config::default() };
    let client = started(config).await;
    assert!(client.local_discovery());
    client
}

/// Listens where the clients of a network do, as one more of them.
fn on_the_network(network: &LsdConfig) -> UdpSocket {
    listening_on(network).unwrap()
}

/// A network that is this machine alone: what is said goes out by the address a machine
/// has for itself, and to a port taken for this and let go, where nobody else listens.
/// And one that listens on it already, which shows that nobody else does.
async fn a_network_of_this_machine() -> (LsdConfig, UdpSocket) {
    for _ in 0..20 {
        let port = UdpSocket::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let network = LsdConfig { group: SocketAddrV4::new(*lsd::GROUP.ip(), port), interface: Ipv4Addr::LOCALHOST };
        if let Ok(listening) = listening_on(&network) {
            return (network, listening);
        }
    }
    panic!("nowhere is free to listen at")
}

fn listening_on(network: &LsdConfig) -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
    socket.set_reuse_address(true).unwrap();
    #[cfg(unix)]
    socket.set_reuse_port(true).unwrap();
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, network.group.port()).into())?;
    socket.join_multicast_v4(network.group.ip(), &network.interface).unwrap();
    socket.set_multicast_if_v4(&network.interface).unwrap();
    socket.set_multicast_loop_v4(true).unwrap();
    socket.set_multicast_ttl_v4(1).unwrap();
    socket.set_nonblocking(true).unwrap();
    Ok(UdpSocket::from_std(socket.into()).unwrap())
}

/// Stands between whoever comes and a port on this machine: what each says is passed on
/// to the other, and kept, each one's by itself.
async fn between(port: u16) -> (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let said: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let kept = said.clone();
    tokio::spawn(async move {
        while let Ok((coming, _)) = listener.accept().await {
            let Ok(going) = TcpStream::connect(("127.0.0.1", port)).await else { continue };
            let ((from_one, to_one), (from_other, to_other)) = (coming.into_split(), going.into_split());
            for (mut from, mut to) in [(from_one, to_other), (from_other, to_one)] {
                let kept = kept.clone();
                let which = {
                    let mut kept = kept.lock().unwrap();
                    kept.push(Vec::new());
                    kept.len() - 1
                };
                tokio::spawn(async move {
                    let mut bytes = [0; 16 * 1024];
                    while let Ok(length @ 1..) = from.read(&mut bytes).await {
                        kept.lock().unwrap()[which].extend_from_slice(&bytes[..length]);
                        if to.write_all(&bytes[..length]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        }
    });
    (addr, said)
}

fn adding(torrent: &[u8], dir: &Path, start: Start) -> Add {
    let torrent = Metainfo::from_bytes(torrent, &Limits::default()).unwrap();
    Add { start, ..Add::new(torrent, dir.join("files"), dir.join("state")) }
}

async fn whole(handle: &mut Handle) {
    timeout(LONG, handle.finished()).await.expect("in a minute").expect("no stop");
}

/// Waits until the torrent stands as `so` says: it says how it stands once a second.
async fn until(handle: &mut Handle, so: impl Fn(&Stats) -> bool) -> Stats {
    let wait = async {
        let mut stats = handle.stats();
        while !so(&stats) {
            stats = handle.changed().await;
        }
        stats
    };
    timeout(LONG, wait).await.expect("in a minute")
}

fn same(a: &Path, b: &Path, files: &[(&[&str], Vec<u8>)]) {
    for (path, content) in files {
        let at = |dir: &Path| path.iter().fold(dir.to_owned(), |at, part| at.join(part));
        assert!(fs::read(at(a)).unwrap() == *content, "{path:?} as it was made");
        assert!(fs::read(at(b)).unwrap() == *content, "{path:?} as it arrived");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_goes_from_one_client_to_another_and_is_not_checked_when_taken_up_again() {
    let (seed_dir, leech_dir) = (scratch("seed"), scratch("leech"));
    let (tracker, swarms) = http_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![
        (&["a", "one.bin"], bytes(1_300_001, 1)),
        (&["nothing.txt"], Vec::new()),
        (&["two.bin"], bytes(3 * 1024 * 1024 + 77, 2)),
        (&["three.txt"], b"three".to_vec()),
    ];
    let size: u64 = files.iter().map(|(_, content)| content.len() as u64).sum();
    let torrent = make(&seed_dir.join("files"), "stuff", &files, 64 * 1024, &[&[tracker]]);

    // The one that has the files finds them all there by reading them.
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    assert_eq!((seed.stats().have, seed.stats().left), (seed.stats().pieces, 0));

    // The other has nothing, hears of the first from the tracker, and takes it all.
    let leeching = client().await;
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    assert_eq!((leech.stats().have, leech.stats().left), (0, size));
    whole(&mut leech).await;
    let stats = leech.stats();
    assert_eq!((stats.downloaded, stats.wasted, stats.left, stats.have), (size, 0, 0, stats.pieces));
    // And all of it is written: nothing waits for the disk, which is not behind.
    until(&mut leech, |stats| (stats.disk_waiting, stats.disk_behind) == (0, false)).await;
    assert!(matches!(stats.trackers[0].state, TrackerState::Answered { peers: 1, .. }), "{:?}", stats.trackers);
    leech.stop().await;
    same(&seed_dir.join("files/stuff"), &leech_dir.join("files/stuff"), &files);
    until(&mut seed, |stats| stats.uploaded == size).await;

    // The tracker was told the truth: started with everything left, completed, stopped.
    let told: Vec<Told> =
        swarms.lock().unwrap().told.iter().filter(|told| told.port == leeching.port()).cloned().collect();
    let port = leeching.port();
    let expected = [("started", size), ("completed", 0), ("stopped", 0)].map(|(event, left)| Told {
        port,
        event: event.to_owned(),
        left,
    });
    assert_eq!(told, expected);
    drop(leeching);

    // Taken up again, it is all there by the journal's word: nothing is read to find out,
    // and nobody is asked for anything.
    let leeching = client().await;
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    whole(&mut leech).await;
    assert_eq!((leech.stats().have, leech.stats().downloaded), (leech.stats().pieces, 0));
    // The tracker hears of it before it stops: one that never did is told nothing.
    until(&mut leech, |stats| matches!(stats.trackers[0].state, TrackerState::Answered { .. })).await;
    leech.stop().await;
    // One that started whole completes nothing.
    assert_eq!(
        swarms.lock().unwrap().told.last(),
        Some(&Told { port: leeching.port(), event: "stopped".to_owned(), left: 0 })
    );
    assert!(!swarms.lock().unwrap().told.iter().any(|told| told.port == leeching.port() && told.event == "completed"));
    drop(leeching);

    // A file cut short does not hold what the journal says: the pieces past its new end
    // are fetched again, and only those.
    let cut = leech_dir.join("files/stuff/two.bin");
    fs::OpenOptions::new().write(true).open(&cut).unwrap().set_len(1024 * 1024).unwrap();
    let leeching = client().await;
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    let missing = u64::from(leech.stats().pieces - leech.stats().have);
    assert!((32..=34).contains(&missing), "{missing} pieces of two mebibytes cut off");
    whole(&mut leech).await;
    assert!(leech.stats().downloaded <= missing * 64 * 1024);
    leech.stop().await;
    seed.stop().await;
    same(&seed_dir.join("files/stuff"), &leech_dir.join("files/stuff"), &files);

    fs::remove_dir_all(seed_dir).unwrap();
    fs::remove_dir_all(leech_dir).unwrap();
}

/// Whoever opens the files of a folder that is not reached by name: here, a folder
/// of this machine that the client is never told the name of, and how many times
/// it was asked to open a file, and to take one away.
struct Elsewhere {
    root: PathBuf,
    opened: std::sync::atomic::AtomicUsize,
    removed: std::sync::atomic::AtomicUsize,
    /// Whether it cannot say for now how long the file by one name is.
    cannot_say: std::sync::atomic::AtomicBool,
}

impl torrent_drive::Storage for Elsewhere {
    fn open(&self, path: &Path, write: bool, make: bool) -> std::io::Result<fs::File> {
        self.opened.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let at = self.root.join(path);
        if make && let Some(parent) = at.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::OpenOptions::new().read(true).write(write).create(make).truncate(false).open(at)
    }

    fn length(&self, path: &Path) -> std::io::Result<Option<u64>> {
        use std::io::ErrorKind::{NotADirectory, NotFound};
        if self.cannot_say.load(std::sync::atomic::Ordering::Relaxed) && path.ends_with("two.bin") {
            return Err(std::io::Error::other("the card is busy"));
        }
        match fs::metadata(self.root.join(path)) {
            Ok(is) => Ok(is.is_file().then_some(is.len())),
            Err(error) if matches!(error.kind(), NotFound | NotADirectory) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn remove(&self, path: &Path) -> std::io::Result<()> {
        self.removed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match fs::remove_file(self.root.join(path)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn remove_empty(&self, folder: &Path) -> std::io::Result<()> {
        fs::remove_dir(self.root.join(folder))
    }

    fn anything_at(&self, path: &Path) -> std::io::Result<bool> {
        let at = self.root.join(path);
        Ok(at.is_file() || fs::read_dir(at).is_ok_and(|mut in_it| in_it.next().is_some()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_kept_in_storage_that_is_not_reached_by_name_is_written_read_given_and_taken_away_there() {
    use std::sync::atomic::Ordering::Relaxed;
    let (seed_dir, leech_dir, third_dir) =
        (scratch("storage-seed"), scratch("storage-leech"), scratch("storage-third"));
    let (tracker, _swarms) = http_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![
        (&["a", "one.bin"], bytes(1_300_001, 11)),
        (&["nothing.txt"], Vec::new()),
        (&["two.bin"], bytes(700_003, 12)),
        (&["a", "deep", "three.txt"], b"three".to_vec()),
    ];
    let size: u64 = files.iter().map(|(_, content)| content.len() as u64).sum();
    let torrent = make(&seed_dir.join("files"), "stuff", &files, 64 * 1024, &[&[tracker]]);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;

    // The folder a person chose is somewhere the client has no name for: it is
    // known to it by a name of the app's own, under which there is nothing.
    let chosen = leech_dir.join("chosen by the person");
    let known_as = leech_dir.join("known/as this");
    let elsewhere = |root: PathBuf| {
        let (opened, removed, cannot_say) = Default::default();
        Arc::new(Elsewhere { root, opened, removed, cannot_say })
    };
    let storage = elsewhere(chosen.clone());
    torrent_drive::mount(&known_as, storage.clone()).unwrap();
    let kept = |start: Start| {
        let torrent = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
        Add { start, ..Add::new(torrent, known_as.join("downloads"), leech_dir.join("state")) }
    };
    let nothing_by_name = || fs::metadata(&known_as).is_ok_and(|is| is.is_file() && is.len() == 0);

    // It is fetched, and written where the person chose from the first piece.
    let leeching = client().await;
    let mut leech = leeching.add(kept(Start::Journal)).await.unwrap();
    assert_eq!((leech.stats().have, leech.stats().left), (0, size));
    whole(&mut leech).await;
    let stats = until(&mut leech, |stats| (stats.disk_waiting, stats.disk_behind) == (0, false)).await;
    assert_eq!((stats.downloaded, stats.wasted, stats.left, stats.have), (size, 0, 0, stats.pieces));
    // Its files are not taken to another folder, nor from one: it says why.
    let refused = leech.move_to(leech_dir.join("another")).await.unwrap_err();
    assert!(refused.contains(torrent_drive::NOT_BY_NAME), "{refused}");
    leech.stop().await;
    drop(leeching);
    same(&seed_dir.join("files/stuff"), &chosen.join("downloads/stuff"), &files);
    assert!(nothing_by_name() && !leech_dir.join("another").exists());
    let asked = storage.opened.load(Relaxed);
    assert!(asked >= 4, "{asked} files were opened by the storage");

    // Taken up again, it is all there by the journal's word, and by how long the
    // storage says its files are: nobody is asked for anything.
    let leeching = client().await;
    let mut leech = leeching.add(kept(Start::Journal)).await.unwrap();
    whole(&mut leech).await;
    assert_eq!((leech.stats().have, leech.stats().downloaded), (leech.stats().pieces, 0));
    leech.stop().await;
    drop(leeching);

    // One that cannot say how long a file is has not said that it is gone: the
    // torrent stands still for it, and nothing that was written down is lost.
    storage.cannot_say.store(true, Relaxed);
    let leeching = client().await;
    let why = match leeching.add(kept(Start::Journal)).await {
        Ok(mut leech) => {
            let stood = until(&mut leech, |stats| stats.error.is_some() || stats.finished).await;
            leech.stop().await;
            stood.error.unwrap_or_default()
        }
        Err(error) => error.to_string(),
    };
    assert!(why.contains("the card is busy"), "{why}");
    drop(leeching);
    storage.cannot_say.store(false, Relaxed);
    let leeching = client().await;
    let mut leech = leeching.add(kept(Start::Journal)).await.unwrap();
    whole(&mut leech).await;
    assert_eq!((leech.stats().have, leech.stats().downloaded), (leech.stats().pieces, 0));
    leech.stop().await;
    drop(leeching);

    // A file cut short there does not hold what the journal says: what is past its
    // new end is fetched again, and only that.
    fs::OpenOptions::new()
        .write(true)
        .open(chosen.join("downloads/stuff/a/one.bin"))
        .unwrap()
        .set_len(650_000)
        .unwrap();
    let leeching = client().await;
    let mut leech = leeching.add(kept(Start::Journal)).await.unwrap();
    let missing = u64::from(leech.stats().pieces - leech.stats().have);
    assert!((9..=11).contains(&missing), "{missing} pieces of 650 kilobytes cut off");
    whole(&mut leech).await;
    assert!(leech.stats().downloaded <= missing * 64 * 1024);
    until(&mut leech, |stats| (stats.disk_waiting, stats.disk_behind) == (0, false)).await;
    leech.stop().await;
    drop(leeching);
    seed.stop().await;
    drop(seeding);
    same(&seed_dir.join("files/stuff"), &chosen.join("downloads/stuff"), &files);

    // Read through there against its hashes, it is all found; and it is given to
    // another from there, which has nobody else to have it from.
    let leeching = client().await;
    let mut leech = leeching.add(kept(Start::Check)).await.unwrap();
    whole(&mut leech).await;
    assert_eq!((leech.stats().have, leech.stats().downloaded), (leech.stats().pieces, 0));
    // While it is kept there, no other storage is known by the name, nor is this
    // one taken back: what is here by its word is not looked for in another.
    let another = elsewhere(leech_dir.join("another the person chose"));
    let busy = |refused: std::io::Error| refused.kind() == std::io::ErrorKind::ResourceBusy;
    assert!(torrent_drive::mount(&known_as, another.clone()).is_err_and(busy));
    assert!(torrent_drive::unmount(&known_as).is_err_and(busy));
    torrent_drive::mount(&known_as, storage.clone()).unwrap();
    let third = client().await;
    let mut other = third.add(adding(&torrent, &third_dir, Start::Journal)).await.unwrap();
    whole(&mut other).await;
    until(&mut other, |stats| (stats.disk_waiting, stats.disk_behind) == (0, false)).await;
    other.stop().await;
    drop(third);
    same(&chosen.join("downloads/stuff"), &third_dir.join("files/stuff"), &files);
    until(&mut leech, |stats| stats.uploaded == size).await;
    assert!(torrent_drive::mount(&known_as, another.clone()).is_err_and(busy));

    // Taken away with its files, they are taken away by whoever opens them there,
    // with the folders that leaves empty: and never the folder it was added to.
    let left = leech.remove(true).await.unwrap();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(storage.removed.load(Relaxed), 4);
    let downloads = chosen.join("downloads");
    assert!(downloads.is_dir() && fs::read_dir(&downloads).unwrap().next().is_none());
    assert!(nothing_by_name());
    drop(leeching);

    // A torrent kept in a folder that is reached by name has no file by a name a
    // storage is known by, nor under one: it would be opened by neither, and what
    // is by that name is not a file to write a torrent into.
    let beside = leech_dir.join("by name");
    let marker = beside.join("files/stuff/two.bin");
    torrent_drive::mount(&marker, another.clone()).unwrap();
    let leeching = client().await;
    assert!(leeching.add(adding(&torrent, &beside, Start::Journal)).await.is_err(), "added over a storage's name");
    drop(leeching);
    assert!(torrent_drive::unmount(&marker).unwrap() && fs::metadata(&marker).unwrap().len() == 0);
    assert_eq!(another.opened.load(Relaxed), 0);

    // And with nobody to open the files there any more, nothing is written
    // anywhere for a torrent added there: the name is no folder.
    assert!(torrent_drive::unmount(&known_as).unwrap());
    let leeching = client().await;
    assert!(leeching.add(kept(Start::Journal)).await.is_err(), "added where nothing can be written");
    drop(leeching);
    assert!(nothing_by_name() && fs::read_dir(&downloads).unwrap().next().is_none());

    for dir in [seed_dir, leech_dir, third_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journals_are_not_kept_where_a_torrent_writes() {
    let dir = scratch("inside");
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(5000, 1))];
    let torrent = make(&dir.join("files"), "stuff", &files, 16 * 1024, &[]);
    let torrent = || Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
    let client = client().await;
    // A torrent could name a file as a journal is named, and what it has would be
    // taken on its own word another time. However the folder is spelt.
    let inside = [dir.join("files"), dir.join("files").join("state"), dir.join("state").join("..").join("files")];
    for state in inside {
        let refused = client.add(Add::new(torrent(), dir.join("files"), state.clone())).await;
        assert!(refused.is_err_and(|error| error.to_string().contains("journals")), "{state:?}");
    }
    let taken = client.add(Add::new(torrent(), dir.join("files"), dir.join("state"))).await.unwrap();
    taken.stop().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tracker_that_is_not_there_does_not_keep_one_that_is_from_being_asked() {
    let (seed_dir, leech_dir) = (scratch("udp-seed"), scratch("udp-leech"));
    let (tracker, swarms) = udp_tracker().await;
    // A port nobody listens on, in a tier of its own before the one that answers.
    let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let gone = format!("http://{nobody}/announce");
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], bytes(900_000, 3))];
    let torrent = make(&seed_dir.join("files"), "one", &files, 32 * 1024, &[&[gone], &[tracker]]);

    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let leeching = client().await;
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    whole(&mut leech).await;
    let stats = leech.stats();
    assert!(matches!(stats.trackers[0].state, TrackerState::Failed(..)), "{:?}", stats.trackers);
    assert!(
        matches!(stats.trackers[1].state, TrackerState::Answered { peers: 1, seeders: Some(1), .. }),
        "{:?}",
        stats.trackers
    );
    leech.stop().await;
    seed.stop().await;
    same(&seed_dir.join("files/one"), &leech_dir.join("files/one"), &files);
    let events: Vec<String> = swarms
        .lock()
        .unwrap()
        .told
        .iter()
        .filter(|told| told.port == leeching.port())
        .map(|told| told.event.clone())
        .collect();
    assert_eq!(events, ["started", "completed", "stopped"]);

    fs::remove_dir_all(seed_dir).unwrap();
    fs::remove_dir_all(leech_dir).unwrap();
}

/// A peer written by hand, to say to a client what a client of ours never would.
struct Stranger {
    stream: TcpStream,
}

impl Stranger {
    async fn come(port: u16) -> Stranger {
        Stranger { stream: TcpStream::connect(("127.0.0.1", port)).await.unwrap() }
    }

    async fn shake(port: u16, swarm: [u8; 20]) -> Stranger {
        Stranger::shake_as(port, swarm, b'x').await
    }

    /// One of several at once: a client takes no two that say they are the same.
    async fn shake_as(port: u16, swarm: [u8; 20], who: u8) -> Stranger {
        let mut stranger = Stranger::come(port).await;
        let mut ours = Vec::new();
        Handshake { reserved: Reserved::ours(false, false), info_hash: swarm, peer_id: PeerId([who; 20]) }
            .encode(&mut ours);
        stranger.stream.write_all(&ours).await.unwrap();
        let mut theirs = [0; 68];
        timeout(LONG, stranger.stream.read_exact(&mut theirs)).await.expect("a handshake back").unwrap();
        let theirs = Handshake::decode(&theirs).unwrap().unwrap();
        assert_eq!(theirs.info_hash, swarm);
        assert!(theirs.reserved.fast() && theirs.reserved.extension_protocol());
        stranger
    }

    async fn say(&mut self, message: Message<'_>) {
        let mut bytes = Vec::new();
        message.encode(&mut bytes);
        self.stream.write_all(&bytes).await.unwrap();
    }

    /// The next message, as its bytes; nothing if the connection is over.
    async fn hear(&mut self) -> Option<Vec<u8>> {
        let mut frame = vec![0; 4];
        timeout(LONG, self.stream.read_exact(&mut frame)).await.expect("something, or the end").ok()?;
        let length = u32::from_be_bytes(frame[..4].try_into().unwrap()) as usize;
        frame.resize(4 + length, 0);
        timeout(LONG, self.stream.read_exact(&mut frame[4..])).await.expect("the rest of it").ok()?;
        Some(frame)
    }

    /// The next message of an extension, under the number it was said under.
    async fn hear_extended(&mut self, id: u8) -> Vec<u8> {
        loop {
            let frame = self.hear().await.expect("a message of an extension");
            if let Message::Extended { id: under, payload } = Decoder::default().decode(&frame).unwrap().unwrap().0
                && under == id
            {
                return payload.to_vec();
            }
        }
    }

    /// Waits to be let go of: whatever is still said to it first, and then the end.
    async fn let_go(mut self) {
        while self.hear().await.is_some() {}
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn strangers_that_talk_nonsense_are_let_go_and_one_that_asks_properly_is_given() {
    let (seed_dir, leech_dir) = (scratch("strange-seed"), scratch("strange-leech"));
    let content = bytes(500_000, 4);
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], content.clone())];
    let torrent = make(&seed_dir.join("files"), "one", &files, 32 * 1024, &[]);
    let swarm = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info_hash.v1().unwrap().0;
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let port = seeding.port();

    // Not a handshake at all; and a handshake for a torrent that is not here.
    let mut rubbish = Stranger::come(port).await;
    rubbish.stream.write_all(&[0xFF; 200]).await.unwrap();
    rubbish.let_go().await;
    let mut elsewhere = Stranger::come(port).await;
    let mut other = Vec::new();
    Handshake { reserved: Reserved::default(), info_hash: [9; 20], peer_id: PeerId([b'y'; 20]) }.encode(&mut other);
    elsewhere.stream.write_all(&other).await.unwrap();
    elsewhere.let_go().await;

    // A message two gibibytes long, of which nothing is waited for.
    let mut huge = Stranger::shake(port, swarm).await;
    huge.stream.write_all(&[0x7F, 0xFF, 0xFF, 0xFF, 7]).await.unwrap();
    huge.let_go().await;
    // A message that cannot be as long as it says: a choke with something in it.
    let mut odd = Stranger::shake(port, swarm).await;
    odd.stream.write_all(&[0, 0, 0, 3, 0, 1, 2]).await.unwrap();
    odd.let_go().await;
    // What the torrent itself will not have: pieces it has none of.
    let mut liar = Stranger::shake(port, swarm).await;
    liar.say(Message::Bitfield(&[0xFF; 40])).await;
    liar.let_go().await;
    until(&mut seed, |stats| stats.peers == 0).await;

    // One that asks as the protocol has it is given what it asks for, to the byte.
    let mut polite = Stranger::shake(port, swarm).await;
    polite.say(Message::HaveNone).await;
    polite.say(Message::Interested).await;
    let wanted = BlockRequest { piece: 15, begin: 0, length: 500_000 - 15 * 32 * 1024 };
    let decoder = Decoder::default();
    let mut asked = false;
    let given = loop {
        let frame = polite.hear().await.expect("an answer");
        match decoder.decode(&frame).unwrap().unwrap().0 {
            Message::Unchoke if !asked => {
                asked = true;
                polite.say(Message::Request(wanted)).await;
            }
            Message::Piece { piece: 15, begin: 0, data } => break data.to_vec(),
            Message::Piece { .. } | Message::RejectRequest(_) => panic!("not what was asked for"),
            _ => {}
        }
    };
    assert!(given == content[15 * 32 * 1024..], "the last piece, which is a short one");
    // And one that asks for more than a block, or past the end, is told no.
    polite.say(Message::Request(BlockRequest { piece: 0, begin: 0, length: 32 * 1024 })).await;
    polite.say(Message::Request(BlockRequest { piece: 15, begin: 16 * 1024, length: 16 * 1024 })).await;
    for _ in 0..2 {
        let frame = polite.hear().await.expect("a refusal");
        assert!(matches!(decoder.decode(&frame).unwrap().unwrap().0, Message::RejectRequest(_)));
    }

    // None of which was anything to a client that came for the torrent.
    let leeching = client().await;
    let mut leech = leeching
        .add(Add { peers: vec![([127, 0, 0, 1], port).into()], ..adding(&torrent, &leech_dir, Start::Journal) })
        .await
        .unwrap();
    whole(&mut leech).await;
    assert_eq!(leech.stats().wasted, 0);
    leech.stop().await;
    seed.stop().await;
    same(&seed_dir.join("files/one"), &leech_dir.join("files/one"), &files);
    fs::remove_dir_all(seed_dir).unwrap();
    fs::remove_dir_all(leech_dir).unwrap();
}

/// Somewhere that passes on to `to` whatever comes, and counts how many came.
async fn passing_on(to: u16) -> (SocketAddr, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (at, came) = (listener.local_addr().unwrap(), Arc::new(Mutex::new(0)));
    let counted = came.clone();
    tokio::spawn(async move {
        loop {
            let (mut from, _) = listener.accept().await.unwrap();
            *counted.lock().unwrap() += 1;
            tokio::spawn(async move {
                let Ok(mut there) = TcpStream::connect(("127.0.0.1", to)).await else { return };
                let _ = tokio::io::copy_bidirectional(&mut from, &mut there).await;
            });
        }
    });
    (at, came)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_of_the_second_version_only_is_fetched_and_given_by_the_hashes_of_its_blocks() {
    let (seed_dir, leech_dir, link_dir) = (scratch("v2-seed"), scratch("v2-leech"), scratch("v2-link"));
    let (tracker, swarms) = http_tracker().await;
    // Pieces of two blocks. A file of three pieces and a block of a fourth; one of
    // a block and some, which is a piece by itself; one of nothing; one of a hundred
    // bytes; one of a piece to the byte, and one of two.
    let files: Vec<(&[&str], Vec<u8>)> = vec![
        (&["a.bin"], bytes(100_000, 91)),
        (&["b.bin"], bytes(20_000, 92)),
        (&["c nothing"], Vec::new()),
        (&["d.bin"], bytes(100, 93)),
        (&["e.bin"], bytes(32_768, 94)),
        (&["f.bin"], bytes(65_536, 95)),
    ];
    let torrent = make_v2(&seed_dir.join("files"), "second", &files, 32 * 1024, &[&[tracker]]);
    let parsed = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
    let InfoHash::V2(long) = parsed.info_hash else { panic!("{:?}", parsed.info_hash) };
    assert_eq!((parsed.info.piece_count(), parsed.info.v1_pieces.is_none()), (9, true));
    // One made of the same files is the same torrent.
    let making = Making { second_version: true, piece_length: 32 * 1024, ..Making::default() };
    let (_, made) = torrent_drive::make(&seed_dir.join("files/second"), making, |_, _| true).unwrap();
    assert_eq!((made.info_hash, &made.info.v2_pieces), (parsed.info_hash, &parsed.info.v2_pieces));

    // The one that has the files reads them and finds them whole, by the hashes of
    // their blocks; the other fetches them, and has them as they are.
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    assert_eq!((seed.stats().have, seed.stats().pieces), (9, 9));
    let leeching = client().await;
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    whole(&mut leech).await;
    assert_eq!(leech.stats().wasted, 0);
    // Among peers and at a tracker it goes by the first twenty bytes of its hash.
    assert!(swarms.lock().unwrap().peers.contains_key(&long.0[..20]));
    leech.stop().await;
    drop(leeching);
    same(&seed_dir.join("files/second"), &leech_dir.join("files/second"), &files);

    // One that has no more than its description asks what the pieces of the file
    // that is more than a few are to hash to, and is told, with nothing more wanted
    // to prove it: four pieces of two blocks, a tree three layers high. What the
    // blocks of a piece hash to is not kept: the piece is read for it, and the
    // hashes of its two blocks come with what proves them to the root. Of a piece
    // the file has not, it is told no.
    let root = parsed.info.files[0].pieces_root.unwrap();
    let mut stranger = Stranger::shake(seeding.port(), long.truncated()).await;
    let pieces = HashRequest { pieces_root: root.0, base_layer: 1, index: 0, length: 4, proof_layers: 0 };
    let blocks = HashRequest { base_layer: 0, index: 2, length: 2, proof_layers: 2, ..pieces };
    let past = HashRequest { index: 8, ..blocks };
    let of_blocks = merkle::leaves_of(&files[0].1);
    for (request, given) in [(pieces, true), (blocks, true), (past, false)] {
        stranger.say(Message::HashRequest(request)).await;
        loop {
            let frame = stranger.hear().await.expect("an answer");
            match Decoder::default().decode(&frame).unwrap().unwrap().0 {
                Message::Hashes { request: answered, hashes } => {
                    let hashes: Vec<_> = hashes.as_chunks::<32>().0.iter().map(|hash| Sha256Digest(*hash)).collect();
                    assert!(given && answered == request);
                    match request.base_layer {
                        1 => {
                            assert_eq!(hashes, parsed.piece_layers[&root]);
                            assert!(merkle::verify_hashes(&root, 3, 1, 0, &hashes, &[]));
                        }
                        _ => {
                            assert_eq!((&hashes[..2], hashes.len()), (&of_blocks[2..4], 4));
                            assert!(merkle::verify_hashes(&root, 3, 0, 2, &hashes[..2], &hashes[2..]));
                        }
                    }
                    break;
                }
                Message::HashReject(answered) => {
                    assert!(!given && answered == request);
                    break;
                }
                _ => {}
            }
        }
    }
    drop(stranger);

    // One byte of it another, and its files read again: the piece that byte is in is
    // found wrong and no other, and is fetched again.
    let spoilt = leech_dir.join("files/second/a.bin");
    let mut content = fs::read(&spoilt).unwrap();
    content[40_000] ^= 1;
    fs::write(&spoilt, content).unwrap();
    let again = client().await;
    let mut leech = again.add(adding(&torrent, &leech_dir, Start::Check)).await.unwrap();
    let found = leech.stats().check.clone().expect("the files were read");
    assert_eq!(leech.stats().pieces, 9);
    whole(&mut leech).await;
    assert_eq!((leech.stats().downloaded, found.good), (32_768, 8));
    leech.stop().await;
    same(&seed_dir.join("files/second"), &leech_dir.join("files/second"), &files);

    // Known by no more than its description, what its pieces are to hash to is not
    // known: it is asked of its peers, as for one known by a link, and the torrent
    // is fetched.
    let alone_dir = scratch("v2-alone");
    let alone = Info::from_bytes(&parsed.info.raw, &Limits::default()).unwrap().0;
    let bare = Add { info: Some(Arc::new(alone)), ..adding(&torrent, &alone_dir, Start::Journal) };
    let describing = client().await;
    // Not under a hash that is not its own.
    let other = InfoHash::V2(Sha256Digest([7; 32]));
    let not_it =
        Add { info_hash: other, ..Add { info: bare.info.clone(), ..adding(&torrent, &alone_dir, Start::Journal) } };
    assert!(matches!(describing.add(not_it).await, Err(torrent_drive::Error::NotItsHash)));
    let mut described =
        describing.add(Add { peers: vec![([127, 0, 0, 1], seeding.port()).into()], ..bare }).await.unwrap();
    whole(&mut described).await;
    assert_eq!((described.stats().pieces, described.stats().wasted), (9, 0));
    described.stop().await;
    drop(describing);
    same(&seed_dir.join("files/second"), &alone_dir.join("files/second"), &files);
    let _ = fs::remove_dir_all(alone_dir);
    // One whose files are each no more than a piece has all there is in its
    // description: given by that alone it is as one given whole, and its files are
    // read before it is said to be here.
    let small_dir = scratch("v2-small");
    let small: Vec<(&[&str], Vec<u8>)> = vec![(&["x.bin"], bytes(20_000, 96)), (&["y.bin"], bytes(32_768, 97))];
    let of_small = make_v2(&small_dir.join("files"), "small", &small, 32 * 1024, &[]);
    let alone =
        Info::from_bytes(&Metainfo::from_bytes(&of_small, &Limits::default()).unwrap().info.raw, &Limits::default());
    let alone = alone.unwrap().0;
    assert!(alone.v2_pieces.is_none());
    let bare = Add { info: Some(Arc::new(alone)), ..adding(&of_small, &small_dir, Start::Check) };
    let having = client().await;
    let here = having.add(bare).await.unwrap();
    let found = here.stats().check.clone().expect("the files were read");
    assert_eq!((found.good, here.stats().have, here.stats().pieces), (2, 2, 2));
    here.stop().await;
    drop(having);
    let _ = fs::remove_dir_all(small_dir);
    // One of both versions is not taken by its description under the longer hash
    // alone. Known by a link, its description is asked of its
    // peers and then what the pieces of its files are to hash to, of those of more
    // than a piece: and it is fetched like any other.
    let linking = client().await;
    let hex = torrent_core::ids::to_hex(&long.0);
    let magnet = Magnet::parse(&format!("magnet:?xt=urn:btmh:1220{hex}")).unwrap();
    assert_eq!(magnet.info_hash, parsed.info_hash);
    let link = Add::magnet(&magnet, link_dir.join("files"), link_dir.join("state"));
    let mut linked = linking.add(Add { peers: vec![([127, 0, 0, 1], seeding.port()).into()], ..link }).await.unwrap();
    whole(&mut linked).await;
    assert_eq!((linked.stats().pieces, linked.stats().wasted, linked.stats().error.clone()), (9, 0, None));
    linked.stop().await;
    drop(linking);
    // A byte of a file of the one that has them is made another, under it: asked
    // for the hashes of the blocks of that piece, it gives none, which would prove
    // nothing by the root the file has. Of a piece that is as it was, as before.
    let spoilt = seed_dir.join("files/second/a.bin");
    let mut content = fs::read(&spoilt).unwrap();
    content[40_000] ^= 1;
    fs::write(&spoilt, &content).unwrap();
    let mut stranger = Stranger::shake(seeding.port(), long.truncated()).await;
    for (request, given) in [(blocks, false), (HashRequest { index: 0, ..blocks }, true)] {
        stranger.say(Message::HashRequest(request)).await;
        loop {
            let frame = stranger.hear().await.expect("an answer");
            match Decoder::default().decode(&frame).unwrap().unwrap().0 {
                Message::HashReject(answered) => break assert!(!given && answered == request),
                Message::Hashes { request: answered, .. } => break assert!(given && answered == request),
                _ => {}
            }
        }
        // No oftener than one such in a second, for one peer.
        if !given {
            tokio::time::sleep(Duration::from_millis(1100)).await;
        }
    }
    drop(stranger);
    content[40_000] ^= 1;
    fs::write(&spoilt, &content).unwrap();
    seed.stop().await;
    same(&seed_dir.join("files/second"), &link_dir.join("files/second"), &files);
    // What its pieces are to hash to was kept with its description, as the torrent's
    // file has it: another time it is known with nobody to ask, and is here whole.
    let kept =
        fs::read(link_dir.join("state").join(format!("{}.torrent", torrent_core::ids::to_hex(&long.truncated()))));
    let kept = Metainfo::from_bytes(&kept.unwrap(), &Limits::default()).unwrap();
    assert_eq!((kept.info_hash, kept.piece_layers.len()), (parsed.info_hash, 2));
    let later = client().await;
    let link = Add::magnet(&magnet, link_dir.join("files"), link_dir.join("state"));
    let mut linked = later.add(link).await.unwrap();
    whole(&mut linked).await;
    assert_eq!((linked.stats().have, linked.stats().downloaded), (9, 0));
    linked.stop().await;
    for dir in [seed_dir, leech_dir, link_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn of_a_piece_found_wrong_the_block_that_is_wrong_is_fetched_again_and_whoever_sent_it_is_let_go() {
    let (seed_dir, leech_dir) = (scratch("v2-liar-seed"), scratch("v2-liar-leech"));
    // Pieces of four blocks, and a file of four of them.
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(4 * 65_536, 71))];
    let torrent = make_v2(&seed_dir.join("files"), "liar", &files, 65_536, &[]);
    let parsed = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
    let InfoHash::V2(long) = parsed.info_hash else { panic!("{:?}", parsed.info_hash) };
    let root = parsed.info.files[0].pieces_root.unwrap();
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let leeching = client().await;
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();

    // One that has the first piece, by its own word, gives one block of it, which is
    // not what it is to be, and no other. Then, and no sooner, there is one that has
    // it all as it is: the rest of the piece comes from that one, and the piece is
    // found wrong. What its blocks are to hash to is asked of the one that came
    // first, which will not say; and of the other, which reads the piece and says.
    let mut liar = Stranger::shake(leeching.port(), long.truncated()).await;
    liar.say(Message::HaveNone).await;
    liar.say(Message::Have(0)).await;
    liar.say(Message::Unchoke).await;
    let all_of_it = HashRequest { pieces_root: root.0, base_layer: 0, index: 0, length: 4, proof_layers: 0 };
    let (mut gave, mut asked) = (false, false);
    while let Some(frame) = liar.hear().await {
        match Decoder::default().decode(&frame).unwrap().unwrap().0 {
            Message::Request(request) if !gave => {
                gave = true;
                assert_eq!((request.piece, request.length), (0, 16_384));
                let rubbish = vec![9; request.length as usize];
                liar.say(Message::Piece { piece: 0, begin: request.begin, data: &rubbish }).await;
                leech.add_peers(vec![([127, 0, 0, 1], seeding.port()).into()]);
            }
            Message::Request(request) => liar.say(Message::RejectRequest(request)).await,
            Message::HashRequest(request) => {
                asked = true;
                assert_eq!(request, all_of_it);
                liar.say(Message::HashReject(request)).await;
            }
            _ => {}
        }
    }
    // It was let go, for the one block: which is all that came twice, the rest of the
    // piece being kept while it did.
    assert!(gave && asked);
    whole(&mut leech).await;
    assert_eq!((leech.stats().wasted, leech.stats().error.clone()), (16_384, None));
    leech.stop().await;
    seed.stop().await;
    same(&seed_dir.join("files/liar"), &leech_dir.join("files/liar"), &files);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_said_what_a_torrent_is_is_its_peer_from_then_and_is_not_gone_to_again() {
    let (seed_dir, leech_dir, checked_dir) = (scratch("kept-seed"), scratch("kept-leech"), scratch("kept-checked"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["big.bin"], bytes(4 * 1024 * 1024 + 5, 17))];
    let torrent = make(&seed_dir.join("files"), "kept", &files, 16 * 1024, &[]);
    let parsed = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
    let hex = torrent_core::ids::to_hex(&parsed.info_hash.v1().unwrap().0);
    let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{hex}")).unwrap();
    let seeding = client_hiding(Encryption::Off).await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;

    // The one with everything is gone to by way of somewhere that counts who comes:
    // once, to be asked what the torrent is, and for all of it after.
    let (through, came) = passing_on(seeding.port()).await;
    let leeching = client_hiding(Encryption::Off).await;
    let link = Add::magnet(&magnet, leech_dir.join("files"), leech_dir.join("state"));
    let mut leech = leeching.add(Add { peers: vec![through], ..link }).await.unwrap();
    whole(&mut leech).await;
    assert_eq!(*came.lock().unwrap(), 1);
    leech.stop().await;
    same(&seed_dir.join("files/kept"), &leech_dir.join("files/kept"), &files);

    // Where the files are to be read first, nobody is kept waiting while they are:
    // it is let go, and gone back to.
    let (through, came) = passing_on(seeding.port()).await;
    let checking = client_hiding(Encryption::Off).await;
    let link = Add::magnet(&magnet, checked_dir.join("files"), checked_dir.join("state"));
    let mut checked = checking.add(Add { peers: vec![through], start: Start::Check, ..link }).await.unwrap();
    whole(&mut checked).await;
    assert_eq!(*came.lock().unwrap(), 2);
    checked.stop().await;
    same(&seed_dir.join("files/kept"), &checked_dir.join("files/kept"), &files);
    seed.stop().await;
    for dir in [seed_dir, leech_dir, checked_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_known_only_by_its_hash_is_asked_of_peers_and_then_fetched() {
    let (seed_dir, leech_dir) = (scratch("magnet-seed"), scratch("magnet-leech"));
    let (tracker, _) = http_tracker().await;
    // Pieces enough that what the torrent is does not fit in one piece of saying so.
    let files: Vec<(&[&str], Vec<u8>)> =
        vec![(&["big.bin"], bytes(16 * 1024 * 1024 + 5, 7)), (&["small.txt"], b"small".to_vec())];
    let torrent = make(&seed_dir.join("files"), "linked", &files, 16 * 1024, &[]);
    let parsed = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
    assert!(parsed.info.raw.len() > 16 * 1024);
    let hex = torrent_core::ids::to_hex(&parsed.info_hash.v1().unwrap().0);
    let seeding = client().await;
    let with_tracker = Add { trackers: vec![vec![tracker.clone()]], ..adding(&torrent, &seed_dir, Start::Check) };
    let mut seed = seeding.add(with_tracker).await.unwrap();
    whole(&mut seed).await;
    until(&mut seed, |stats| matches!(stats.trackers[0].state, TrackerState::Answered { .. })).await;

    // All the other has is the link: the hash, a name to go by meanwhile, and a tracker.
    let link = format!("magnet:?xt=urn:btih:{hex}&dn=what+the+link+calls+it&tr={tracker}");
    let magnet = Magnet::parse(&link).unwrap();
    let leeching = client().await;
    let mut leech = leeching.add(Add::magnet(&magnet, leech_dir.join("files"), leech_dir.join("state"))).await.unwrap();
    let first = leech.stats();
    assert_eq!((first.described, first.pieces, first.finished), (false, 0, false));
    assert_eq!(first.name.as_deref(), Some("what the link calls it"));
    timeout(LONG, leech.described()).await.expect("in a minute").expect("no stop");
    assert_eq!((leech.stats().name.as_deref(), leech.stats().pieces), (Some("linked"), parsed.info.piece_count()));
    whole(&mut leech).await;
    assert_eq!(leech.stats().wasted, 0);
    // What it is was kept, as the peers gave it and as the torrent's file has it.
    let kept = leech_dir.join("state").join(format!("{hex}.info"));
    assert!(fs::read(&kept).unwrap() == parsed.info.raw);
    leech.stop().await;
    seed.stop().await;
    same(&seed_dir.join("files/linked"), &leech_dir.join("files/linked"), &files);
    drop((leeching, seeding));

    // Taken up again by the hash alone, with nobody to ask: it is known what it is, and
    // that all of it is here.
    let again = client().await;
    let bare = Magnet::parse(&format!("magnet:?xt=urn:btih:{hex}")).unwrap();
    let back = again.add(Add::magnet(&bare, leech_dir.join("files"), leech_dir.join("state"))).await.unwrap();
    let stats = back.stats();
    assert_eq!((stats.described, stats.finished, stats.name.as_deref()), (true, true, Some("linked")));
    // And it is one to give what it is to another that has only the link.
    let third_dir = scratch("magnet-third");
    let third = client().await;
    let from = Add {
        peers: vec![([127, 0, 0, 1], again.port()).into()],
        ..Add::magnet(&bare, third_dir.join("files"), third_dir.join("state"))
    };
    let mut last = third.add(from).await.unwrap();
    whole(&mut last).await;
    last.stop().await;
    same(&leech_dir.join("files/linked"), &third_dir.join("files/linked"), &files);
    // What is kept and is not the torrent's is not believed: it is asked for again.
    fs::write(third_dir.join("state").join(format!("{hex}.info")), b"d4:name5:wronge").unwrap();
    let asked_again = third.add(Add::magnet(&bare, third_dir.join("files"), third_dir.join("state"))).await.unwrap();
    assert!(!asked_again.stats().described);
    asked_again.stop().await;
    back.stop().await;
    for dir in [seed_dir, leech_dir, third_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_a_link_names_by_a_name_is_looked_up_and_gone_to_and_not_where_a_proxy_is_to_look_names_up() {
    let (seed_dir, leech_dir, far_dir) = (scratch("named-seed"), scratch("named-leech"), scratch("named-far"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(200_000, 3))];
    let torrent = make(&seed_dir.join("files"), "named", &files, 32 * 1024, &[]);
    let parsed = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
    let hex = torrent_core::ids::to_hex(&parsed.info_hash.v1().unwrap().0);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;

    // All the other has is a link: the hash, and where somebody that has it is, by
    // the name this machine has for itself and by a number where nobody is.
    let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let link = format!("magnet:?xt=urn:btih:{hex}&x.pe=localhost:{}&x.pe={nobody}", seeding.port());
    let magnet = Magnet::parse(&link).unwrap();
    let from = Add::magnet(&magnet, leech_dir.join("files"), leech_dir.join("state"));
    assert_eq!((&from.peers, &from.named_peers), (&vec![nobody], &vec![format!("localhost:{}", seeding.port())]));
    let leeching = client().await;
    let mut leech = leeching.add(from).await.unwrap();
    whole(&mut leech).await;
    leech.stop().await;
    same(&seed_dir.join("files/named"), &leech_dir.join("files/named"), &files);

    // One that goes through a proxy that looks names up asks nobody here whose the
    // name is, and the proxy is not asked to go there either: it hears of nobody.
    let (port, asked) = socks_proxy(None).await;
    let far = client_through(&format!("socks5h://127.0.0.1:{port}"), false).await;
    let alone = Add { peers: Vec::new(), ..Add::magnet(&magnet, far_dir.join("files"), far_dir.join("state")) };
    let far_off = far.add(alone).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!((far_off.stats().peers, far_off.stats().known, asked.lock().unwrap().len()), (0, 0, 0));
    far_off.stop().await;
    seed.stop().await;
    for dir in [seed_dir, leech_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
    let _ = fs::remove_dir_all(far_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_with_no_tracker_is_found_through_the_dht() {
    let (seed_dir, leech_dir) = (scratch("dht-seed"), scratch("dht-leech"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(700_001, 5)), (&["b.bin"], bytes(90_000, 6))];
    let torrent = make(&seed_dir.join("files"), "found", &files, 32 * 1024, &[]);
    let parsed = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
    let hex = torrent_core::ids::to_hex(&parsed.info_hash.v1().unwrap().0);

    // Four nodes, all on this machine: the first is the one the others begin from, and
    // keeps what it comes to know in a file. Nothing outside is asked.
    let on_this_machine =
        |routers: Vec<String>, state| DhtConfig { routers, state, one_per_address: false, ..DhtConfig::default() };
    let kept = seed_dir.join("state").join("dht.nodes");
    let seeding = client_with(Some(on_this_machine(Vec::new(), Some(kept.clone())))).await;
    assert_eq!((seeding.dht_nodes(), client().await.dht_nodes()), (Some(0), None));
    let router = vec![format!("127.0.0.1:{}", seeding.port())];
    let bystanders = [
        client_with(Some(on_this_machine(router.clone(), None))).await,
        client_with(Some(on_this_machine(router.clone(), None))).await,
    ];
    let leeching = client_with(Some(on_this_machine(router.clone(), None))).await;

    // One has the torrent, and says so to the nodes it knows, once it knows any.
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let told = until(&mut seed, |stats| stats.dht.is_some_and(|(_, told)| told > 0)).await;
    assert!(told.trackers.is_empty() && told.peers == 0);

    // Another has its hash and nothing else: no tracker, no peer. It is found all the same.
    let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{hex}")).unwrap();
    let mut leech = leeching.add(Add::magnet(&magnet, leech_dir.join("files"), leech_dir.join("state"))).await.unwrap();
    whole(&mut leech).await;
    assert!(leech.stats().dht.is_some());
    leech.stop().await;
    seed.stop().await;
    same(&seed_dir.join("files/found"), &leech_dir.join("files/found"), &files);

    // The nodes known are written down when a client is closed, for another time.
    let known = async {
        while seeding.dht_nodes().unwrap() < 3 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(LONG, known).await.expect("the three that asked it are nodes it knows");
    assert!(!kept.exists());
    seeding.close().await;
    assert!(fs::metadata(&kept).unwrap().len() > 30);
    drop((bystanders, leeching));

    // A torrent that is its tracker's affair alone is not looked for there, nor said to be had.
    let private_dir = scratch("dht-private");
    let private = make_as(&private_dir.join("files"), "kept-close", &files, 32 * 1024, &[], true);
    let alone = client_with(Some(on_this_machine(router, None))).await;
    let mut quiet = alone.add(adding(&private, &private_dir, Start::Check)).await.unwrap();
    whole(&mut quiet).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(quiet.stats().dht, None);
    quiet.stop().await;

    // And one that tells our node it has such a torrent is not gone to, as one that says
    // so of any other torrent is. Here nothing of either torrent is on the disk yet.
    let says = async |node: u16, swarm: [u8; 20], port: u16| {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let node = ("127.0.0.1", node);
        let ask = |query: Query| krpc::question(b"tt", &[7; 20], &query, true);
        socket.send_to(&ask(Query::GetPeers { info_hash: swarm }), node).await.unwrap();
        let mut packet = [0; 1500];
        let (length, _) = timeout(LONG, socket.recv_from(&mut packet)).await.unwrap().unwrap();
        let Body::Reply(reply) = krpc::decode(&packet[..length]).unwrap().body else { panic!("no answer") };
        let having = Query::AnnouncePeer { info_hash: swarm, port, implied_port: false, token: reply.token.unwrap() };
        socket.send_to(&ask(having), node).await.unwrap();
        let (length, _) = timeout(LONG, socket.recv_from(&mut packet)).await.unwrap().unwrap();
        assert!(matches!(krpc::decode(&packet[..length]).unwrap().body, Body::Reply(_)), "it is heard");
    };
    let empty_dir = scratch("dht-empty");
    let hash_of = |torrent: &[u8]| Metainfo::from_bytes(torrent, &Limits::default()).unwrap().info_hash.v1().unwrap().0;
    let door = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let open = alone.add(adding(&torrent, &empty_dir.join("open"), Start::Check)).await.unwrap();
    says(alone.port(), hash_of(&torrent), door.local_addr().unwrap().port()).await;
    timeout(LONG, door.accept()).await.expect("one that says it has a torrent is gone to").unwrap();
    open.stop().await;
    let door = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let close = alone.add(adding(&private, &empty_dir.join("private"), Start::Check)).await.unwrap();
    says(alone.port(), hash_of(&private), door.local_addr().unwrap().port()).await;
    assert!(timeout(Duration::from_secs(3), door.accept()).await.is_err(), "nobody is gone to on a stranger's word");
    assert_eq!(close.stats().dht, None);
    close.stop().await;
    for dir in [seed_dir, leech_dir, private_dir, empty_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peers_are_told_of_one_another_and_not_of_a_private_torrent() {
    let (seed_dir, leech_dir, private_dir) = (scratch("pex-seed"), scratch("pex-leech"), scratch("pex-private"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], bytes(200_000, 5))];
    let torrent = make(&seed_dir.join("files"), "open", &files, 32 * 1024, &[]);
    let parsed = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
    let swarm = parsed.info_hash.v1().unwrap().0;
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;

    // What a client says of itself first: that it gives the description and takes lists
    // of peers, and where it is reached.
    let takes = |listens: Option<u16>| {
        let hello = ExtendedHandshake { m: vec![(UT_PEX.to_owned(), 3)], listen_port: listens, ..Default::default() };
        hello.encode()
    };
    let mut first = Stranger::shake_as(seeding.port(), swarm, b'a').await;
    let theirs = ExtendedHandshake::decode(&first.hear_extended(0).await).unwrap();
    assert_eq!(theirs.id_of(UT_PEX), Some(exchange::OUR_ID));
    assert!(theirs.id_of(UT_METADATA).is_some());
    assert_eq!((theirs.metadata_size, theirs.listen_port), (Some(parsed.info.raw.len() as u32), Some(seeding.port())));
    first.say(Message::Extended { id: 0, payload: &takes(Some(40_001)) }).await;
    first.say(Message::HaveNone).await;
    until(&mut seed, |stats| stats.peers == 1).await;
    // A second one is told of the first, where the first says it listens; the first is
    // told of nobody, the second not having said where it is.
    let mut second = Stranger::shake_as(seeding.port(), swarm, b'b').await;
    second.say(Message::Extended { id: 0, payload: &takes(None) }).await;
    second.say(Message::HaveNone).await;
    let told = PexMessage::decode(&second.hear_extended(3).await).unwrap();
    assert_eq!(told.added, [(([127, 0, 0, 1], 40_001).into(), PexFlags(0))]);

    // A client that is told of a peer goes to it.
    let somebody = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let leeching = client().await;
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    let mut teller = Stranger::shake_as(leeching.port(), swarm, b'c').await;
    teller.say(Message::Extended { id: 0, payload: &takes(None) }).await;
    teller.say(Message::HaveNone).await;
    let list = PexMessage { added: vec![(somebody.local_addr().unwrap(), PexFlags(0))], dropped: vec![] };
    teller.say(Message::Extended { id: exchange::OUR_ID, payload: &list.encode() }).await;
    // Hidden first: a key, which is no handshake. Let go, it comes again in the open.
    let (mut gone_to, _) = timeout(LONG, somebody.accept()).await.expect("somebody comes").unwrap();
    let mut greeting = [0; 68];
    timeout(LONG, gone_to.read_exact(&mut greeting)).await.expect("the beginning of a key").unwrap();
    assert!(Handshake::decode(&greeting).is_err());
    drop(gone_to);
    let (mut gone_to, _) = timeout(LONG, somebody.accept()).await.expect("it comes again").unwrap();
    timeout(LONG, gone_to.read_exact(&mut greeting)).await.expect("a handshake").unwrap();
    assert_eq!(Handshake::decode(&greeting).unwrap().unwrap().info_hash, swarm);
    // And is told of the seed by nobody but a peer: it goes there, and has the torrent.
    let seed_at = PexMessage { added: vec![(([127, 0, 0, 1], seeding.port()).into(), PexFlags(0))], dropped: vec![] };
    let mut other = Stranger::shake_as(leeching.port(), swarm, b'd').await;
    other.say(Message::Extended { id: exchange::OUR_ID, payload: &seed_at.encode() }).await;
    whole(&mut leech).await;
    leech.stop().await;
    seed.stop().await;
    same(&seed_dir.join("files/open"), &leech_dir.join("files/open"), &files);

    // A private torrent is its tracker's affair: no lists, and no description for the asking.
    let torrent = make_as(&private_dir.join("files"), "closed", &files, 32 * 1024, &[], true);
    let swarm = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info_hash.v1().unwrap().0;
    let mut closed = seeding.add(adding(&torrent, &private_dir, Start::Check)).await.unwrap();
    whole(&mut closed).await;
    let mut asker = Stranger::shake_as(seeding.port(), swarm, b'e').await;
    let theirs = ExtendedHandshake::decode(&asker.hear_extended(0).await).unwrap();
    assert_eq!((theirs.id_of(UT_PEX), theirs.id_of(UT_METADATA), theirs.metadata_size), (None, None, None));
    closed.stop().await;
    for dir in [seed_dir, leech_dir, private_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_goes_between_two_clients_is_hidden_where_both_will_and_in_the_open_where_one_will_not() {
    let seed_dir = scratch("hidden-seed");
    let content = bytes(300_000, 9);
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], content.clone())];
    let torrent = make(&seed_dir.join("files"), "hidden", &files, 32 * 1024, &[]);
    let swarm = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info_hash.v1().unwrap().0;
    let found = |within: &[u8], what: &[u8]| within.windows(what.len()).any(|window| window == what);

    // One client has the torrent and another fetches it, each as it is set up, through
    // one that stands between them and keeps what it sees: the protocol, and what the
    // torrent is, or neither.
    let mut dirs = vec![seed_dir.clone()];
    let mut goes = async |has: Encryption, fetches: Encryption, hidden: bool, name: &str| {
        let seeding = client_hiding(has).await;
        let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
        whole(&mut seed).await;
        let (through, seen) = between(seeding.port()).await;
        let leech_dir = scratch(name);
        let leeching = client_hiding(fetches).await;
        let add = Add { peers: vec![through], ..adding(&torrent, &leech_dir, Start::Journal) };
        let mut leech = leeching.add(add).await.unwrap();
        whole(&mut leech).await;
        leech.stop().await;
        seed.stop().await;
        same(&seed_dir.join("files/hidden"), &leech_dir.join("files/hidden"), &files);
        dirs.push(leech_dir);
        let seen = seen.lock().unwrap();
        assert!(seen.iter().map(Vec::len).sum::<usize>() > content.len(), "{name}: it all went through");
        let protocol = seen.iter().any(|said| found(said, b"BitTorrent protocol"));
        let what_it_is = seen.iter().any(|said| found(said, &content[70_000..70_064]));
        assert_eq!((protocol, what_it_is), (!hidden, !hidden), "{name}: what the one between saw");
    };
    goes(Encryption::Preferred, Encryption::Preferred, true, "hidden-both").await;
    goes(Encryption::Required, Encryption::Required, true, "hidden-only").await;
    goes(Encryption::Required, Encryption::Preferred, true, "hidden-for-one").await;
    // One that will not hide is gone to in the open, by one that would as soon have hidden.
    goes(Encryption::Off, Encryption::Preferred, false, "open-for-one").await;
    goes(Encryption::Preferred, Encryption::Off, false, "open-for-the-other").await;
    goes(Encryption::Off, Encryption::Off, false, "open-both").await;

    // Two with nothing of the torrent yet stay with each other, and each says of its one
    // peer whether what goes between them is hidden. Two that have no way in common
    // are no peers at all.
    let empty_dir = scratch("hidden-empty");
    let meet = async |one: Encryption, other: Encryption| {
        let (come_to, coming) = (client_hiding(one).await, client_hiding(other).await);
        let mut there = come_to.add(adding(&torrent, &empty_dir.join("there"), Start::Journal)).await.unwrap();
        let peers = vec![([127, 0, 0, 1], come_to.port()).into()];
        let add = Add { peers, ..adding(&torrent, &empty_dir.join("here"), Start::Journal) };
        let mut here = coming.add(add).await.unwrap();
        let met = async {
            let stats =
                (until(&mut here, |stats| stats.peers == 1).await, until(&mut there, |stats| stats.peers == 1).await);
            (stats.0.hidden, stats.1.hidden)
        };
        let hidden = timeout(Duration::from_secs(2), met).await.ok();
        here.stop().await;
        there.stop().await;
        hidden
    };
    assert_eq!(meet(Encryption::Preferred, Encryption::Preferred).await, Some((1, 1)));
    assert_eq!(meet(Encryption::Required, Encryption::Preferred).await, Some((1, 1)));
    assert_eq!(meet(Encryption::Off, Encryption::Preferred).await, Some((0, 0)));
    assert_eq!(meet(Encryption::Preferred, Encryption::Off).await, Some((0, 0)));
    assert_eq!(meet(Encryption::Required, Encryption::Off).await, None);
    assert_eq!(meet(Encryption::Off, Encryption::Required).await, None);
    dirs.push(empty_dir);

    // One that will have nothing in the open takes nobody who comes so; and one that
    // will have nothing hidden, nobody who begins with what is no handshake.
    let only = client_hiding(Encryption::Required).await;
    let mut seed = only.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let mut ours = Vec::new();
    Handshake { reserved: Reserved::ours(false, false), info_hash: swarm, peer_id: PeerId([b'x'; 20]) }
        .encode(&mut ours);
    let mut plain = Stranger::come(only.port()).await;
    plain.stream.write_all(&ours).await.unwrap();
    plain.let_go().await;
    seed.stop().await;
    let never = client_hiding(Encryption::Off).await;
    let mut seed = never.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let mut hidden = Stranger::come(never.port()).await;
    hidden.stream.write_all(&[7; 200]).await.unwrap();
    hidden.let_go().await;
    assert_eq!(seed.stats().peers, 0);
    seed.stop().await;
    for dir in dirs {
        fs::remove_dir_all(dir).unwrap();
    }
}

/// How a web server of these tests gives a file.
#[derive(Clone, Copy, PartialEq)]
enum Gives {
    /// The part asked for, said to be so.
    Parts,
    /// The part asked for, in chunks.
    Chunks,
    /// The whole file, whatever part was asked for, after a word that is not the answer.
    Whole,
    /// The same, in chunks.
    WholeInChunks,
    /// The part asked for, and not as the file has it.
    Lies,
    /// Nothing: the file is at another server, at this port.
    Elsewhere(u16),
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_would_not_hide_is_gone_to_in_the_open_from_the_first_by_the_next_torrent() {
    let dir = scratch("in-the-open");
    let made = |name: &str, seed: u64| {
        let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(100_000, seed))];
        make(&dir.join(name), name, &files, 32 * 1024, &[])
    };
    let (first, second) = (made("first", 1), made("second", 2));

    // A peer that knows nothing of hiding: one that comes with anything but the
    // protocol's own first words is let go, and one that comes with them is greeted,
    // for whatever torrent it names. It keeps how each began.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let there = listener.local_addr().unwrap();
    let began: Arc<Mutex<Vec<bool>>> = Arc::default();
    let kept = began.clone();
    tokio::spawn(async move {
        let mut here = Vec::new();
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut greeting = [0; 68];
            if stream.read_exact(&mut greeting[..20]).await.is_err() {
                continue;
            }
            let in_the_open = greeting[0] == 19 && &greeting[1..20] == b"BitTorrent protocol";
            kept.lock().unwrap().push(in_the_open);
            if in_the_open && stream.read_exact(&mut greeting[20..]).await.is_ok() {
                let theirs = Handshake::decode(&greeting).unwrap().unwrap();
                let mut ours = Vec::new();
                Handshake { reserved: Reserved::ours(false, false), peer_id: PeerId([b'q'; 20]), ..theirs }
                    .encode(&mut ours);
                stream.write_all(&ours).await.unwrap();
                here.push(stream);
            }
        }
    });
    let how_each_began = async |so_many: usize| {
        let all = async {
            while began.lock().unwrap().len() < so_many {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(LONG, all).await.expect("in a minute");
        tokio::time::sleep(Duration::from_millis(200)).await;
        began.lock().unwrap().clone()
    };

    // It is asked to hide, will not, and is gone to in the open: twice gone to.
    let client = client().await;
    let from =
        |torrent: &[u8], name: &str| Add { peers: vec![there], ..adding(torrent, &dir.join(name), Start::Journal) };
    let mut one = client.add(from(&first, "one")).await.unwrap();
    until(&mut one, |stats| stats.peers == 1).await;
    assert_eq!(how_each_began(2).await, [false, true]);
    // The next torrent that is told of it does not ask: it goes in the open at once.
    let mut other = client.add(from(&second, "other")).await.unwrap();
    until(&mut other, |stats| stats.peers == 1).await;
    assert_eq!(how_each_began(3).await, [false, true, true]);
    one.stop().await;
    other.stop().await;
    fs::remove_dir_all(dir).unwrap();
}

/// The DHT over IPv6 is another than the one over IPv4 (BEP 32), with a node of its
/// own at the socket peers come to over IPv6: a torrent with no tracker is found
/// through it by one that knows of no node over IPv4 at all, and is had from the
/// address of IPv6 that it was told of there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_with_no_tracker_is_found_through_the_dht_there_is_over_ipv6() {
    if std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
        eprintln!("this machine has no IPv6 to come to itself by: not tried");
        return;
    }
    let (seed_dir, leech_dir) = (scratch("dht6-seed"), scratch("dht6-leech"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(300_001, 15))];
    let torrent = make(&seed_dir.join("files"), "found-newer", &files, 32 * 1024, &[]);
    let parsed = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
    let hex = torrent_core::ids::to_hex(&parsed.info_hash.v1().unwrap().0);
    // Each at a port that is free over both kinds of address, with a node of each DHT.
    let with_nodes = async |routers: Vec<String>| {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        let dht = Some(DhtConfig { routers, one_per_address: false, ..DhtConfig::default() });
        for _ in 0..20 {
            let listen6 = Some(Ipv6Addr::LOCALHOST);
            let config = Config { listen, listen6, torrent: torrent.clone(), dht: dht.clone(), ..Config::default() };
            let client = started(config).await;
            if client.ipv6() && client.utp() {
                return client;
            }
            client.close().await;
        }
        panic!("no port over IPv6, this machine having it")
    };
    // Four nodes on this machine, the first the one the others begin from: and they
    // are told of it over IPv6 alone, so that over IPv4 nobody knows anybody.
    let seeding = with_nodes(Vec::new()).await;
    let router = vec![format!("[::1]:{}", seeding.port())];
    let bystanders = [with_nodes(router.clone()).await, with_nodes(router.clone()).await];
    let leeching = with_nodes(router).await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    until(&mut seed, |stats| stats.dht.is_some_and(|(_, told)| told > 0)).await;
    let magnet = Magnet::parse(&format!("magnet:?xt=urn:btih:{hex}")).unwrap();
    let mut leech = leeching.add(Add::magnet(&magnet, leech_dir.join("files"), leech_dir.join("state"))).await.unwrap();
    // Slowly, so that whoever it comes from is still there to be looked at.
    leech.set_limits(SpeedLimits::of(64 * 1024, 0));
    until(&mut leech, |stats| stats.downloaded > 0).await;
    // It came from where the node over IPv6 said it is.
    let from: Vec<SocketAddr> = leech.peers().await.unwrap().iter().map(|peer| peer.addr).collect();
    assert!(!from.is_empty() && from.iter().all(SocketAddr::is_ipv6), "{from:?}");
    leech.set_limits(SpeedLimits::default());
    whole(&mut leech).await;
    leech.stop().await;
    seed.stop().await;
    same(&seed_dir.join("files/found-newer"), &leech_dir.join("files/found-newer"), &files);
    drop((bystanders, leeching, seeding));
    for dir in [seed_dir, leech_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peers_come_over_ipv6_at_the_port_they_come_to_over_ipv4_by_tcp_and_by_utp() {
    let seed_dir = scratch("ipv6-seed");
    let content = bytes(1_000_000, 23);
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], content.clone())];
    let torrent = make(&seed_dir.join("files"), "six", &files, 64 * 1024, &[]);
    let going = async |transport: Transport| {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        // The port is free over IPv4, and may be somebody else's over IPv6 or over
        // UDP: then another is tried. On a machine with no IPv6 there is none to find.
        for _ in 0..20 {
            let listen6 = Some(Ipv6Addr::LOCALHOST);
            let client = started(Config { listen, listen6, torrent: torrent.clone(), transport, ..Config::default() });
            let client = client.await;
            if client.ipv6() && client.utp() == (transport != Transport::Tcp) {
                return Some(client);
            }
            client.close().await;
        }
        None
    };
    // A machine with no IPv6 to come to itself by has nothing to show here; one that
    // has it and no port over it for a client has something wrong with it.
    if std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
        eprintln!("this machine has no IPv6 to come to itself by: not tried");
        return;
    }
    let seeding = going(Transport::Both).await.expect("a port over IPv6, this machine having it");
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    // One that has TCP and nothing else, and one that has uTP and nothing else, are
    // told of the seed at its address of IPv6 and no other: each has it all from there.
    let mut dirs = vec![seed_dir.clone()];
    for (transport, name) in [(Transport::Tcp, "ipv6-tcp"), (Transport::Utp, "ipv6-utp")] {
        let leech_dir = scratch(name);
        let leeching = going(transport).await.expect("a port over IPv6, there being one for the seed");
        let peers = vec![(Ipv6Addr::LOCALHOST, seeding.port()).into()];
        let mut leech = leeching.add(Add { peers, ..adding(&torrent, &leech_dir, Start::Journal) }).await.unwrap();
        whole(&mut leech).await;
        assert_eq!(leech.stats().downloaded, content.len() as u64, "{name}");
        leech.stop().await;
        same(&seed_dir.join("files/six"), &leech_dir.join("files/six"), &files);
        leeching.close().await;
        dirs.push(leech_dir);
    }
    seed.stop().await;
    seeding.close().await;
    // One that has peers come at one address over IPv4, and says none over IPv6, has
    // none come over IPv6.
    let at_one = client_with(None).await;
    assert!(!at_one.ipv6());
    at_one.close().await;
    for dir in dirs {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_goes_over_utp_where_that_is_the_way_and_over_tcp_where_either_end_has_nothing_else() {
    let seed_dir = scratch("utp-seed");
    let content = bytes(3_000_000, 21);
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], content.clone())];
    let torrent = make(&seed_dir.join("files"), "utp", &files, 64 * 1024, &[]);
    let going = async |transport: Transport, encryption: Encryption| {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        // The port is free for TCP, and may be somebody else's for UDP: then there is
        // no uTP there, and another port is tried.
        loop {
            let client =
                started(Config { listen, torrent: torrent.clone(), transport, encryption, ..Config::default() });
            let client = client.await;
            if client.utp() == (transport != Transport::Tcp) {
                break client;
            }
            client.close().await;
        }
    };

    // One client has the torrent and another fetches it, with nothing but uTP to go
    // by: in the open, and hidden from whoever is between.
    let mut dirs = vec![seed_dir.clone()];
    for (has, encryption, name) in
        [(Transport::Utp, Encryption::Off, "utp-open"), (Transport::Both, Encryption::Required, "utp-hidden")]
    {
        let seeding = going(has, encryption).await;
        let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
        whole(&mut seed).await;
        let leech_dir = scratch(name);
        let leeching = going(Transport::Utp, encryption).await;
        let peers = vec![([127, 0, 0, 1], seeding.port()).into()];
        let mut leech = leeching.add(Add { peers, ..adding(&torrent, &leech_dir, Start::Journal) }).await.unwrap();
        whole(&mut leech).await;
        assert_eq!(leech.stats().downloaded, content.len() as u64, "{name}");
        leech.stop().await;
        seed.stop().await;
        same(&seed_dir.join("files/utp"), &leech_dir.join("files/utp"), &files);
        leeching.close().await;
        seeding.close().await;
        dirs.push(leech_dir);
    }

    // Two with nothing of the torrent yet stay with each other, and each says of its
    // one peer whether the connection is over uTP. One that comes is taken either way;
    // two with no way in common are no peers at all.
    let empty_dir = scratch("utp-empty");
    let meet = async |come_to: Transport, coming: Transport| {
        let (come_to, coming) =
            (going(come_to, Encryption::Preferred).await, going(coming, Encryption::Preferred).await);
        let mut there = come_to.add(adding(&torrent, &empty_dir.join("there"), Start::Journal)).await.unwrap();
        let peers = vec![([127, 0, 0, 1], come_to.port()).into()];
        let add = Add { peers, ..adding(&torrent, &empty_dir.join("here"), Start::Journal) };
        let mut here = coming.add(add).await.unwrap();
        let met = async {
            let stats =
                (until(&mut here, |stats| stats.peers == 1).await, until(&mut there, |stats| stats.peers == 1).await);
            (stats.0.utp, stats.1.utp)
        };
        let over_utp = timeout(Duration::from_secs(3), met).await.ok();
        here.stop().await;
        there.stop().await;
        coming.close().await;
        come_to.close().await;
        over_utp
    };
    assert_eq!(meet(Transport::Utp, Transport::Utp).await, Some((1, 1)));
    assert_eq!(meet(Transport::Both, Transport::Utp).await, Some((1, 1)));
    // Where TCP gets there, and on one machine it does at once, it is the way.
    assert_eq!(meet(Transport::Both, Transport::Both).await, Some((0, 0)));
    assert_eq!(meet(Transport::Tcp, Transport::Both).await, Some((0, 0)));
    assert_eq!(meet(Transport::Utp, Transport::Tcp).await, Some((0, 0)));
    assert_eq!(meet(Transport::Tcp, Transport::Utp).await, None);
    for dir in dirs.into_iter().chain([empty_dir]) {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_cannot_be_reached_is_asked_for_of_the_peer_that_told_of_it_and_gone_to_when_that_one_says() {
    let dir = scratch("punch");
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], bytes(100_000, 31))];
    let torrent = described("punch", &files, 32 * 1024, &[], false);
    let swarm = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info_hash.v1().unwrap().0;
    // What a peer of these says of itself: where it listens, and that it knows how
    // peers are brought together, under a number of its own.
    let knows = |port: Option<u16>| {
        let m = vec![(UT_PEX.to_owned(), 3), (UT_HOLEPUNCH.to_owned(), 7)];
        ExtendedHandshake { m, listen_port: port, ..ExtendedHandshake::default() }.encode()
    };
    let word = |message: HolepunchMessage| message.encode();
    // Somewhere on this machine that hears what comes over UDP and answers nothing,
    // and where nobody listens over TCP: one behind a router that lets nothing in.
    let behind_a_router = async || loop {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let at = socket.local_addr().unwrap();
        if TcpListener::bind(at).await.is_ok() {
            break (socket, at);
        }
    };
    // The number of the next connection over uTP that is asked for there.
    let asked_for = async |socket: &UdpSocket| {
        let mut packet = [0; 2048];
        loop {
            let (length, _) = timeout(LONG, socket.recv_from(&mut packet)).await.expect("something").unwrap();
            if let Some(packet) = utp::Packet::read(&packet[..length]).filter(|packet| packet.kind == utp::Kind::Syn) {
                break packet.conn;
            }
        }
    };

    // The port is free for TCP, and may be somebody else's for UDP: then there is no
    // uTP there, nothing to make a hole with, and another port is tried.
    let client = loop {
        let client = client().await;
        if client.utp() {
            break client;
        }
        client.close().await;
    };
    let mut leech = client.add(adding(&torrent, &dir, Start::Journal)).await.unwrap();
    let mut between = Stranger::shake_as(client.port(), swarm, b'm').await;
    let theirs = ExtendedHandshake::decode(&between.hear_extended(0).await).unwrap();
    assert_eq!(theirs.id_of(UT_HOLEPUNCH), Some(punch::OUR_ID));
    between.say(Message::Extended { id: 0, payload: &knows(None) }).await;
    between.say(Message::HaveNone).await;

    // The peer between tells of one that knows how, and that one cannot be reached:
    // over TCP nobody is there, and over uTP nobody answers. So the peer that told of
    // it is asked to bring us together.
    let (unreached, there) = behind_a_router().await;
    let both = PexFlags(PexFlags::SUPPORTS_HOLEPUNCH | PexFlags::SUPPORTS_UTP);
    let list = PexMessage { added: vec![(there, both)], dropped: vec![] };
    between.say(Message::Extended { id: exchange::OUR_ID, payload: &list.encode() }).await;
    asked_for(&unreached).await;
    let asked = HolepunchMessage::decode(&between.hear_extended(7).await).unwrap();
    assert_eq!(asked, HolepunchMessage::Rendezvous(there));
    // That is asked once the client has given up going there: what it sent while it
    // was trying is all here by now, and is let go of.
    let mut packet = [0; 2048];
    while unreached.try_recv_from(&mut packet).is_ok() {}
    // It says to go now, and the client goes: over uTP, anew.
    let go = word(HolepunchMessage::Connect(there));
    between.say(Message::Extended { id: punch::OUR_ID, payload: &go }).await;
    asked_for(&unreached).await;

    // The client did not ask for this one: it is the one that could not be reached,
    // and goes where the peer between says, so that whoever is there gets through.
    let (asks_for_us, asking_at) = behind_a_router().await;
    let go = word(HolepunchMessage::Connect(asking_at));
    between.say(Message::Extended { id: punch::OUR_ID, payload: &go }).await;
    asked_for(&asks_for_us).await;

    // And between two of its own peers that both know how, each of which says where it
    // listens, the client is the one that tells them to go to one another.
    let (one_at, other_at) = (SocketAddr::from(([127, 0, 0, 1], 40_011)), SocketAddr::from(([127, 0, 0, 1], 40_012)));
    let mut one = Stranger::shake_as(client.port(), swarm, b'o').await;
    one.say(Message::Extended { id: 0, payload: &knows(Some(one_at.port())) }).await;
    one.say(Message::HaveNone).await;
    let mut other = Stranger::shake_as(client.port(), swarm, b'p').await;
    other.say(Message::Extended { id: 0, payload: &knows(Some(other_at.port())) }).await;
    other.say(Message::HaveNone).await;
    until(&mut leech, |stats| stats.peers == 3).await;
    // What the other said of itself went by another connection than this asking, and
    // may not have been read yet: then the client says the other cannot, or is not
    // there where it listens, and is asked again.
    let ask = word(HolepunchMessage::Rendezvous(other_at));
    let brought = async {
        loop {
            one.say(Message::Extended { id: punch::OUR_ID, payload: &ask }).await;
            match HolepunchMessage::decode(&one.hear_extended(7).await).unwrap() {
                HolepunchMessage::Error { .. } => tokio::time::sleep(Duration::from_millis(200)).await,
                told => break told,
            }
        }
    };
    let told = timeout(LONG, brought).await.expect("brought together");
    assert_eq!(told, HolepunchMessage::Connect(other_at));
    let told = HolepunchMessage::decode(&other.hear_extended(7).await).unwrap();
    assert_eq!(told, HolepunchMessage::Connect(one_at));
    // One that is not here cannot be brought to anybody, and that is said.
    let nobody = SocketAddr::from(([127, 0, 0, 1], 40_013));
    let ask = word(HolepunchMessage::Rendezvous(nobody));
    one.say(Message::Extended { id: punch::OUR_ID, payload: &ask }).await;
    let told = HolepunchMessage::decode(&one.hear_extended(7).await).unwrap();
    assert_eq!(told, HolepunchMessage::Error { addr: nobody, code: HolepunchMessage::NOT_CONNECTED });

    leech.stop().await;
    client.close().await;
    let _ = fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_comes_and_what_goes_is_held_to_the_speed_that_is_said_and_to_another_when_that_is_said() {
    let seed_dir = scratch("limit-seed");
    let content = bytes(800_000, 41);
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], content.clone())];
    let torrent = make(&seed_dir.join("files"), "limit", &files, 32 * 1024, &[]);
    let with = async |limits: SpeedLimits| {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        started(Config { listen, torrent, limits, ..Config::default() }).await
    };
    let none = SpeedLimits::default();
    // One client has the torrent and another fetches it. Who is held to what: the
    // client that has it, its torrent, the client that fetches, its torrent. And what
    // is done once it has been coming for a second and a half, if anything.
    let fetch = async |name: &'static str, held: [SpeedLimits; 4], then: Option<SpeedLimits>| {
        let [seeding, seeds, leeching_at, leeches] = held;
        let (seeding, leeching) = (with(seeding).await, with(leeching_at).await);
        assert_eq!(leeching.limits(), leeching_at);
        let meta = || Metainfo::from_bytes(&torrent, &Limits::default()).unwrap();
        let state = scratch(&format!("{name}-seed-state"));
        let add = Add { start: Start::Check, limits: seeds, ..Add::new(meta(), seed_dir.join("files"), &state) };
        let mut seed = seeding.add(add).await.unwrap();
        whole(&mut seed).await;
        let leech_dir = scratch(name);
        let peers = vec![([127, 0, 0, 1], seeding.port()).into()];
        let add = Add { peers, limits: leeches, ..adding(&torrent, &leech_dir, Start::Journal) };
        let began = std::time::Instant::now();
        let mut leech = leeching.add(add).await.unwrap();
        let mut left_then = None;
        if let Some(limits) = then {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            left_then = Some(leech.stats().left);
            leech.set_limits(limits);
            assert_eq!(leech.limits(), limits);
        }
        whole(&mut leech).await;
        let took = began.elapsed();
        // Nothing came twice: what is kept waiting by us is not asked of another.
        let stats = leech.stats();
        assert_eq!((stats.downloaded, stats.wasted), (content.len() as u64, 0), "{name}");
        leech.stop().await;
        seed.stop().await;
        same(&seed_dir.join("files/limit"), &leech_dir.join("files/limit"), &files);
        leeching.close().await;
        seeding.close().await;
        let _ = fs::remove_dir_all(leech_dir);
        let _ = fs::remove_dir_all(state);
        (took, left_then)
    };
    // Eight hundred thousand bytes at two hundred thousand a second are four seconds,
    // less what goes before anything is waited for: by whichever end is held to it,
    // the client or the torrent. And at ten thousand a second it would be more than a
    // minute: until that is taken off, and then it is no time.
    let slow = SpeedLimits::of(200_000, 200_000);
    let (coming, going, changed) = tokio::join!(
        fetch("limit-coming", [none, none, SpeedLimits::of(200_000, 0), none], None),
        fetch("limit-going", [none, SpeedLimits::of(0, 200_000), none, none], None),
        fetch("limit-changed", [slow, none, none, SpeedLimits::of(10_000, 0)], Some(none)),
    );
    for (name, (took, _)) in [("coming", coming), ("going", going)] {
        assert!(took > Duration::from_millis(3300) && took < Duration::from_secs(12), "{name}: {took:?}");
    }
    let (took, left_then) = changed;
    assert!(left_then.is_some_and(|left| left > 700_000), "{left_then:?}");
    assert!(took > Duration::from_millis(4800) && took < Duration::from_secs(14), "{took:?}");
    let _ = fs::remove_dir_all(seed_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_is_read_from_anywhere_in_it_while_the_torrent_comes_and_what_is_read_comes_first() {
    use tokio::io::AsyncSeekExt;

    let seed_dir = scratch("stream-seed");
    let (first, film) = (bytes(300_000, 51), bytes(3_000_000, 52));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], first.clone()), (&["film.bin"], film.clone())];
    let torrent = make(&seed_dir.join("files"), "stream", &files, 32 * 1024, &[]);
    let with = async |limits: SpeedLimits| {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        started(Config { listen, torrent, limits, ..Config::default() }).await
    };
    let seeding = with(SpeedLimits::default()).await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;

    // It comes at a hundred and fifty thousand bytes a second: twenty seconds and more
    // for all of it. Whatever plays the film wants the end of it first, as such things
    // do, and then somewhere in the middle; and has each in a few seconds.
    let leech_dir = scratch("stream-leech");
    let leeching = with(SpeedLimits::of(150_000, 0)).await;
    let peers = vec![([127, 0, 0, 1], seeding.port()).into()];
    let mut leech = leeching.add(Add { peers, ..adding(&torrent, &leech_dir, Start::Journal) }).await.unwrap();
    assert!(leech.stream(2).await.is_err());
    let mut stream = leech.stream(1).await.unwrap();
    assert_eq!((stream.len(), stream.position()), (film.len() as u64, 0));
    let began = std::time::Instant::now();
    for (from, length) in [(2_900_000usize, 100_000usize), (1_400_000, 150_000)] {
        assert_eq!(stream.seek(std::io::SeekFrom::Start(from as u64)).await.unwrap(), from as u64);
        let mut read = vec![0; length];
        timeout(LONG, stream.read_exact(&mut read)).await.expect("in a minute").unwrap();
        assert!(read == film[from..from + length], "from {from}");
        assert_eq!(stream.position(), (from + length) as u64);
    }
    let (took, left) = (began.elapsed(), leech.stats().left);
    assert!(took < Duration::from_secs(8) && left > 2_000_000, "{took:?}, {left} left");
    // Past the end there is nothing; before the beginning is nowhere.
    stream.seek(std::io::SeekFrom::End(0)).await.unwrap();
    assert_eq!(stream.read(&mut [0; 16]).await.unwrap(), 0);
    assert!(stream.seek(std::io::SeekFrom::Current(-(film.len() as i64) - 1)).await.is_err());

    // Two read at once, one of them the other file; and held to no speed, the rest
    // comes. What is all here is read from the beginning to the end as any file is.
    let mut other = leech.stream(0).await.unwrap();
    let mut read = Vec::new();
    timeout(LONG, other.read_to_end(&mut read)).await.expect("in a minute").unwrap();
    assert!(read == first);
    // One reads the film through as fast as it comes, piece upon piece the moment each
    // is found right: and reads what was found right, not what was in its place.
    let mut through = leech.stream(1).await.unwrap();
    let through = tokio::spawn(async move {
        let mut read = Vec::new();
        through.read_to_end(&mut read).await.map(|_| read)
    });
    leech.set_limits(SpeedLimits::default());
    leeching.set_limits(SpeedLimits::default());
    whole(&mut leech).await;
    assert!(timeout(LONG, through).await.expect("in a minute").unwrap().unwrap() == film);
    stream.rewind().await.unwrap();
    let mut read = Vec::new();
    stream.read_to_end(&mut read).await.unwrap();
    assert!(read == film);
    assert_eq!(leech.stats().wasted, 0);

    // The torrent stopped, there is nothing more to read, and it is said: by one that
    // holds what it had read already as by one that holds nothing.
    stream.rewind().await.unwrap();
    assert_eq!(stream.read(&mut [0; 1]).await.unwrap(), 1);
    let mut late = leech.stream(1).await.unwrap();
    leech.stop().await;
    assert!(stream.read(&mut [0; 1]).await.is_err());
    assert!(late.read(&mut [0; 16]).await.is_err());
    seed.stop().await;
    leeching.close().await;
    seeding.close().await;
    for dir in [seed_dir, leech_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_is_not_wanted_is_not_fetched_nor_made_and_one_wanted_after_all_is_whole() {
    let seed_dir = scratch("choice-seed");
    let contents = [bytes(100_000, 61), bytes(150_000, 62), bytes(120_000, 63)];
    let files: Vec<(&[&str], Vec<u8>)> = vec![
        (&["a.bin"], contents[0].clone()),
        (&["sub", "b.bin"], contents[1].clone()),
        (&["c.bin"], contents[2].clone()),
    ];
    let torrent = make(&seed_dir.join("files"), "choice", &files, 32 * 1024, &[]);
    let with = async || {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        started(Config { listen, torrent, ..Config::default() }).await
    };
    let seeding = with().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    assert_eq!((seed.stats().wanted, seed.stats().left), (370_000, 0));

    // The middle file alone is wanted: its pieces come, the first and last of which
    // have the end of the file before and the beginning of the one after.
    let only_b = vec![SKIP, NORMAL, SKIP];
    let leech_dir = scratch("choice-leech");
    let leeching = with().await;
    let from_seed = vec![([127, 0, 0, 1], seeding.port()).into()];
    let add = |start| Add {
        peers: from_seed.clone(),
        files: Wanted::Each(only_b.clone()),
        ..adding(&torrent, &leech_dir, start)
    };
    let mut leech = leeching.add(add(Start::Journal)).await.unwrap();
    whole(&mut leech).await;
    let at = |dir: &Path, file: usize| files[file].0.iter().fold(dir.join("files/choice"), |at, part| at.join(part));
    let kept_apart = |dir: &Path| {
        let state = fs::read_dir(dir.join("state")).unwrap().flatten();
        let parts = state.map(|entry| entry.path()).find(|path| path.extension().is_some_and(|is| is == "parts"));
        parts.map_or(0, |parts| fs::read_dir(parts).unwrap().count())
    };
    let stands = |dir: &Path| {
        (0..3).map(|file| fs::read(at(dir, file)).ok().map(|read| read == contents[file])).collect::<Vec<_>>()
    };
    // Five pieces of the twelve, and nothing left of them.
    let stats = leech.stats();
    assert_eq!((stats.have, stats.wanted, stats.left, stats.size), (5, 5 * 32_768, 0, 370_000));
    let how = leech.files().await.unwrap();
    assert_eq!(how.iter().map(|file| file.priority).collect::<Vec<_>>(), only_b);
    assert_eq!(how.iter().map(|file| file.here).collect::<Vec<_>>(), [1696, 150_000, 12_144]);
    assert_eq!(leech.info().await.unwrap().files.len(), 3);
    // A file that is not wanted is not read as it comes, for it does not come; and
    // what is said of the files is said of all of them.
    assert!(leech.stream(0).await.is_err() && leech.stream(1).await.is_ok());
    assert!(leech.set_files(vec![NORMAL; 2]).await.is_err());

    // Stopped, what it has is on the disk: the file is whole, the others are not there
    // at all, and what the two pieces at its ends have of them is kept beside the
    // journal. Taken up again, by the journal and by reading it all, it is as it was.
    for start in [Start::Journal, Start::Check] {
        leech.stop().await;
        assert_eq!((stands(&leech_dir), kept_apart(&leech_dir)), (vec![None, Some(true), None], 2), "{start:?}");
        leech = leeching.add(add(start)).await.unwrap();
        whole(&mut leech).await;
        let stats = leech.stats();
        assert_eq!((stats.have, stats.left, stats.downloaded), (5, 0, 0), "{start:?}");
    }

    // Another has the file of it, and of nobody else: the pieces at its ends are given
    // from where they are kept.
    let third_dir = scratch("choice-third");
    let third = with().await;
    let peers = vec![([127, 0, 0, 1], leeching.port()).into()];
    let add = Add { peers, files: Wanted::Each(only_b.clone()), ..adding(&torrent, &third_dir, Start::Journal) };
    let mut other = third.add(add).await.unwrap();
    whole(&mut other).await;
    other.stop().await;
    assert_eq!(stands(&third_dir), [None, Some(true), None]);
    third.close().await;

    // The others are wanted after all, and the one that was is not: what was kept of
    // them is put in them, the rest of them comes, and what is here of the one that
    // is wanted no more stays.
    leech.set_order(Order::InOrder).await.unwrap();
    leech.set_files(vec![NORMAL, SKIP, HIGHEST]).await.unwrap();
    // When that is said to be done, what was kept apart is where it belongs.
    assert_eq!(kept_apart(&leech_dir), 0);
    // Three whole pieces of the first, three of the last, and the short one at its end:
    // or fewer by now, the one that has them being a moment away.
    let stats = leech.stats();
    assert_eq!(stats.wanted, 8 * 32_768 + 9_552);
    assert!(stats.left <= 6 * 32_768 + 9_552, "{}", stats.left);
    whole(&mut leech).await;
    let stats = leech.stats();
    assert_eq!((stats.have, stats.left, stats.wasted), (12, 0, 0));
    leech.stop().await;
    assert_eq!((stands(&leech_dir), kept_apart(&leech_dir)), (vec![Some(true); 3], 0));

    // Chosen by number, as a link has it, a number of no file choosing nothing. It
    // has what it wants and parts from the seed, having nothing to ask of it; when it
    // wants the rest, in the same run, it goes back to the seed and has all of it.
    let late_dir = scratch("choice-late");
    let late = with().await;
    let add = Add {
        peers: from_seed.clone(),
        files: Wanted::Only(vec![1, 9]),
        ..adding(&torrent, &late_dir, Start::Journal)
    };
    let mut later = late.add(add).await.unwrap();
    whole(&mut later).await;
    assert_eq!((later.stats().have, later.stats().wanted), (5, 5 * 32_768));
    until(&mut later, |stats| stats.peers == 0).await;
    later.set_files(vec![NORMAL; 3]).await.unwrap();
    whole(&mut later).await;
    assert_eq!((later.stats().have, later.stats().left), (12, 0));
    later.stop().await;
    assert_eq!((stands(&late_dir), kept_apart(&late_dir)), (vec![Some(true); 3], 0));
    // And numbers of no file at all: nothing is wanted, and nothing comes.
    let none_dir = scratch("choice-none");
    let add =
        Add { peers: from_seed.clone(), files: Wanted::Only(vec![9]), ..adding(&torrent, &none_dir, Start::Journal) };
    let mut nothing = late.add(add).await.unwrap();
    whole(&mut nothing).await;
    assert_eq!((nothing.stats().have, nothing.stats().wanted, nothing.stats().left), (0, 0, 0));
    nothing.stop().await;
    // One that reads a file and waits for what is not here is told when the file is
    // wanted no more, and does not wait for what will not come; nor does it after.
    let lonely_dir = scratch("choice-lonely");
    let lonely = late.add(adding(&torrent, &lonely_dir, Start::Journal)).await.unwrap();
    // Well into the file: its first piece is the last of the file before it, which
    // is wanted still, and that piece would be waited for as before.
    use tokio::io::AsyncSeekExt;
    let mut film = lonely.stream(2).await.unwrap();
    film.seek(std::io::SeekFrom::Start(50_000)).await.unwrap();
    let mut byte = [0u8; 1];
    assert!(timeout(Duration::from_millis(200), film.read(&mut byte)).await.is_err(), "there is nobody to have it of");
    lonely.set_files(vec![NORMAL, NORMAL, SKIP]).await.unwrap();
    for _ in 0..2 {
        let told = timeout(LONG, film.read(&mut byte)).await.expect("told, and not left waiting");
        assert!(told.unwrap_err().to_string().contains("not one of those that are wanted"));
    }
    lonely.stop().await;
    late.close().await;

    seed.stop().await;
    leeching.close().await;
    seeding.close().await;
    for dir in [seed_dir, leech_dir, third_dir, late_dir, none_dir, lonely_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_of_both_versions_made_of_a_folder_is_fetched_and_its_filler_is_nowhere_on_the_disk() {
    let seed_dir = scratch("both-seed");
    let folder = seed_dir.join("files/both ways");
    // Pieces of two blocks: a file that ends within one, one of nothing, one of two
    // pieces and some, and five bytes.
    let contents =
        [("a.bin", bytes(50_000, 81)), ("b none", Vec::new()), ("sub/c.bin", bytes(70_000, 82)), ("z", bytes(5, 83))];
    for (name, content) in &contents {
        fs::create_dir_all(folder.join(name).parent().unwrap()).unwrap();
        fs::write(folder.join(name), content).unwrap();
    }
    let making = Making { piece_length: 32_768, both_versions: true, ..Making::default() };
    let made = {
        let folder = folder.clone();
        tokio::task::spawn_blocking(move || torrent_drive::make(&folder, making, |_, _| true)).await.unwrap()
    };
    let (file, torrent) = made.unwrap();
    assert!(matches!(torrent.info_hash, InfoHash::Hybrid { .. }));
    // Six entries in its list, two of them filler; two pieces, three, and one.
    let filler = torrent.info.files.iter().filter(|file| file.padding).count();
    assert_eq!((torrent.info.files.len(), filler, torrent.info.piece_count()), (6, 2, 6));

    let seeding = client().await;
    let mut seed = seeding.add(adding(&file, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    assert_eq!((seed.stats().have, seed.stats().downloaded), (6, 0));
    let leech_dir = scratch("both-leech");
    let leeching = client().await;
    let peers = vec![([127, 0, 0, 1], seeding.port()).into()];
    let mut leech = leeching.add(Add { peers, ..adding(&file, &leech_dir, Start::Journal) }).await.unwrap();
    whole(&mut leech).await;
    assert_eq!((leech.stats().have, leech.stats().wasted), (6, 0));
    leech.stop().await;
    seed.stop().await;
    for (name, content) in &contents {
        assert_eq!(&fs::read(leech_dir.join("files/both ways").join(name)).unwrap(), content, "{name}");
    }
    assert!(!leech_dir.join("files/both ways/.pad").exists() && !folder.join(".pad").exists());
    let _ = fs::remove_dir_all(seed_dir);
    let _ = fs::remove_dir_all(leech_dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_made_of_a_folder_is_given_to_another_who_has_only_its_file() {
    let seed_dir = scratch("made-seed");
    let folder = seed_dir.join("files/made of this");
    let contents = [("b.bin", bytes(70_000, 71)), ("sub/a.bin", bytes(130_000, 72)), ("sub/none", Vec::new())];
    for (name, content) in &contents {
        fs::create_dir_all(folder.join(name).parent().unwrap()).unwrap();
        fs::write(folder.join(name), content).unwrap();
    }
    fs::write(folder.join(".left about"), b"not of it").unwrap();
    let making = Making { piece_length: 32_768, comment: Some("made here".to_owned()), ..Making::default() };
    let made = {
        let folder = folder.clone();
        tokio::task::spawn_blocking(move || torrent_drive::make(&folder, making, |_, _| true)).await.unwrap()
    };
    let (file, torrent) = made.unwrap();
    assert_eq!(
        (torrent.info.name.as_str(), torrent.info.files.len(), torrent.info.piece_count()),
        ("made of this", 3, 7)
    );

    // Whoever made it has all of it, by reading it; another has it of them, with
    // nothing but the file of the torrent to go by.
    let with = async || {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        started(Config { listen, torrent, ..Config::default() }).await
    };
    let seeding = with().await;
    let mut seed = seeding.add(adding(&file, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    assert_eq!((seed.stats().have, seed.stats().downloaded), (7, 0));
    let leech_dir = scratch("made-leech");
    let leeching = with().await;
    let peers = vec![([127, 0, 0, 1], seeding.port()).into()];
    let mut leech = leeching.add(Add { peers, ..adding(&file, &leech_dir, Start::Journal) }).await.unwrap();
    whole(&mut leech).await;
    leech.stop().await;
    for (name, content) in &contents {
        assert_eq!(&fs::read(leech_dir.join("files/made of this").join(name)).unwrap(), content, "{name}");
    }
    assert!(!leech_dir.join("files/made of this/.left about").exists());
    seed.stop().await;
    leeching.close().await;
    seeding.close().await;
    for dir in [seed_dir, leech_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

/// A proxy on this machine (SOCKS5) that takes whoever comes to where they ask, if
/// they come with this name and password where it wants one. Where it was asked to
/// go is kept, as it was asked: by an address, or by a name.
async fn socks_proxy(login: Option<(&'static str, &'static str)>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = asked.clone();
    tokio::spawn(async move {
        loop {
            let (mut from, _) = listener.accept().await.unwrap();
            let asked = kept.clone();
            tokio::spawn(async move {
                let mut head = [0; 2];
                from.read_exact(&mut head).await.ok()?;
                assert_eq!(head[0], 5, "not SOCKS5");
                let mut ways = vec![0; usize::from(head[1])];
                from.read_exact(&mut ways).await.ok()?;
                let way = if login.is_some() { 2 } else { 0 };
                if !ways.contains(&way) {
                    from.write_all(&[5, 0xff]).await.ok()?;
                    return None;
                }
                from.write_all(&[5, way]).await.ok()?;
                if let Some((name, password)) = login {
                    let counted = async |from: &mut TcpStream| {
                        let mut bytes = vec![0; usize::from(from.read_u8().await.ok()?)];
                        from.read_exact(&mut bytes).await.ok()?;
                        Some(bytes)
                    };
                    assert_eq!(from.read_u8().await.ok()?, 1);
                    let (theirs, word) = (counted(&mut from).await?, counted(&mut from).await?);
                    let right = theirs == name.as_bytes() && word == password.as_bytes();
                    from.write_all(&[1, u8::from(!right)]).await.ok()?;
                    if !right {
                        return None;
                    }
                }
                let mut request = [0; 4];
                from.read_exact(&mut request).await.ok()?;
                assert_eq!(request[..3], [5, 1, 0], "asked for something other than to be taken somewhere");
                let host = match request[3] {
                    1 => Ipv4Addr::from(from.read_u32().await.ok()?).to_string(),
                    3 => {
                        let mut name = vec![0; usize::from(from.read_u8().await.ok()?)];
                        from.read_exact(&mut name).await.ok()?;
                        String::from_utf8(name).unwrap()
                    }
                    4 => {
                        let mut v6 = [0; 16];
                        from.read_exact(&mut v6).await.ok()?;
                        format!("[{}]", std::net::Ipv6Addr::from(v6))
                    }
                    other => panic!("an address of kind {other}"),
                };
                let to = format!("{host}:{}", from.read_u16().await.ok()?);
                asked.lock().unwrap().push(to.clone());
                let Ok(mut there) = TcpStream::connect(&to).await else {
                    from.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await.ok()?;
                    return None;
                };
                // Where it went from, said as a name, which is the longest way to say it.
                from.write_all(&[&[5, 0, 0, 3, 5][..], b"proxy", &[0, 0]].concat()).await.ok()?;
                let _ = tokio::io::copy_bidirectional(&mut from, &mut there).await;
                Some(())
            });
        }
    });
    (port, asked)
}

async fn client_through(proxy: &str, nearby_web_seeds: bool) -> Client {
    let listen = "127.0.0.1:0".parse().unwrap();
    let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
    let proxy = Some(Proxy::parse(proxy).unwrap());
    started(Config { listen, torrent, proxy, nearby_web_seeds, ..Config::default() }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn through_a_proxy_everything_gone_to_is_gone_to_through_it_and_what_cannot_be_is_not_gone_to() {
    let (seed_dir, leech_dir, out_dir) = (scratch("proxy-seed"), scratch("proxy-leech"), scratch("proxy-out"));
    let (over_http, swarms) = http_tracker().await;
    let (over_udp, others) = udp_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(500_001, 61))];
    // The third is the first by a name that is this machine's: a proxy that looks
    // names up is not given such a one, where it leads being the proxy's to say.
    let by_name = over_http.replace("127.0.0.1", "localhost");
    let tiers = [&over_http, &over_udp, &by_name].map(std::slice::from_ref);
    let torrent = make(&seed_dir.join("files"), "through", &files, 32 * 1024, &tiers);
    // The one that has it tells no tracker: nobody hears of the other from one, and
    // nobody goes to it but through what it goes through.
    let seeding = client().await;
    let alone = Add { trackers: Vec::new(), ..adding(&torrent, &seed_dir, Start::Check) };
    let mut seed = seeding.add(alone).await.unwrap();
    whole(&mut seed).await;
    let where_it_is: SocketAddr = ([127, 0, 0, 1], seeding.port()).into();

    // The other goes through a proxy that wants a name and a password, and has them.
    let (port, asked) = socks_proxy(Some(("name", "p@ss:word"))).await;
    let leeching = client_through(&format!("socks5h://name:p%40ss%3Aword@127.0.0.1:{port}"), false).await;
    let from = Add { peers: vec![where_it_is], ..adding(&torrent, &leech_dir, Start::Journal) };
    let mut leech = leeching.add(from).await.unwrap();
    whole(&mut leech).await;
    let failed = |tracker: &Tracker| matches!(tracker.state, TrackerState::Failed(..));
    let stats = until(&mut leech, |stats| {
        matches!(stats.trackers[0].state, TrackerState::Answered { .. }) && stats.trackers[1..].iter().all(failed)
    })
    .await;
    let TrackerState::Failed(how, why) = &stats.trackers[2].state else { unreachable!() };
    assert!(*how == Failure::NotAsked && why.contains("where a torrent may send nobody"), "{how:?}: {why}");
    assert!(asked.lock().unwrap().iter().all(|to| !to.starts_with("localhost")));
    // The proxy was asked to go to the peer and to the tracker over HTTP, and the
    // tracker saw what came from it; the tracker over UDP was not asked at all, there
    // being no way to it through the proxy.
    let tracker_at = over_http.strip_prefix("http://").unwrap().split('/').next().unwrap().to_owned();
    let went: Vec<String> = asked.lock().unwrap().clone();
    assert!(went.contains(&where_it_is.to_string()) && went.contains(&tracker_at), "{went:?}");
    assert!(swarms.lock().unwrap().told.iter().any(|told| told.port == leeching.port() && told.event == "started"));
    let why = "a tracker over UDP is not asked through a proxy".to_owned();
    let why = TrackerState::Failed(Failure::NotAsked, why);
    assert_eq!(stats.trackers[1].state, why);
    assert!(others.lock().unwrap().told.is_empty());
    leech.stop().await;
    same(&seed_dir.join("files/through"), &leech_dir.join("files/through"), &files);

    // One that has not the password goes nowhere: not round the proxy either.
    let so_far = asked.lock().unwrap().len();
    let shut_out = client_through(&format!("socks5://name:another@127.0.0.1:{port}"), false).await;
    let from = Add { peers: vec![where_it_is], ..adding(&torrent, &out_dir, Start::Journal) };
    let mut outside = shut_out.add(from).await.unwrap();
    let stats = until(&mut outside, |stats| failed(&stats.trackers[0])).await;
    let TrackerState::Failed(how, why) = &stats.trackers[0].state else { unreachable!() };
    assert!(*how == Failure::Unreached && why.contains("would not let us in"), "{how:?}: {why}");
    // Long enough for the peer it was told of to have been gone to, had it been.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let stats = outside.stats();
    assert_eq!((stats.have, stats.peers, stats.downloaded), (0, 0, 0));
    assert_eq!(asked.lock().unwrap().len(), so_far);
    assert!(others.lock().unwrap().told.is_empty());
    outside.stop().await;
    seed.stop().await;
    // Over uTP alone and through a proxy there would be nobody to go to: said at once.
    let proxy = Some(Proxy::parse(&format!("socks5://127.0.0.1:{port}")).unwrap());
    let neither =
        Config { listen: "127.0.0.1:0".parse().unwrap(), proxy, transport: Transport::Utp, ..Config::default() };
    assert_eq!(Client::start(neither).await.err().map(|error| error.kind()), Some(std::io::ErrorKind::InvalidInput));
    for dir in [seed_dir, leech_dir, out_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

/// With one turn to be uploaded to for all its torrents together, a client gives of
/// one of two that are wanted and not of the other, and of the other once nobody
/// wants the first any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn of_two_torrents_wanted_one_is_given_of_at_a_time_where_there_is_one_turn_for_them_all() {
    let dir = scratch("one-turn");
    let torrents: Vec<Vec<u8>> = (0..2u64)
        .map(|n| {
            let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(1024 * 1024, 90 + n))];
            make(&dir.join("seed").join("files"), &format!("turn-{n}"), &files, 16 * 1024, &[])
        })
        .collect();
    let listen = "127.0.0.1:0".parse().unwrap();
    let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
    let seeding = started(Config { listen, torrent, upload_slots_in_all: Some(1), ..Config::default() }).await;
    let leeching = client().await;
    let (mut seeds, mut leeches) = (Vec::new(), Vec::new());
    for torrent in &torrents {
        let mut seed = seeding.add(adding(torrent, &dir.join("seed"), Start::Check)).await.unwrap();
        whole(&mut seed).await;
        seeds.push(seed);
    }
    for torrent in &torrents {
        let leech = leeching.add(adding(torrent, &dir.join("leech"), Start::Journal)).await.unwrap();
        // Slowly, so that the one is long in coming and the other is seen to wait.
        leech.set_limits(SpeedLimits::of(128 * 1024, 0));
        leech.add_peers(vec![([127, 0, 0, 1], seeding.port()).into()]);
        leeches.push(leech);
    }
    let coming = |leeches: &[Handle]| leeches.iter().map(|leech| leech.stats().downloaded).collect::<Vec<_>>();
    let begun = async {
        while coming(&leeches).iter().all(|downloaded| *downloaded == 0) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(LONG, begun).await.expect("in a minute");
    // For as long as the one is wanted, nothing of the other comes.
    for _ in 0..25 {
        let coming = coming(&leeches);
        assert!(coming.contains(&0), "{coming:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for leech in &mut leeches {
        leech.set_limits(SpeedLimits::default());
    }
    for leech in &mut leeches {
        whole(leech).await;
    }
    for handle in seeds.into_iter().chain(leeches) {
        handle.stop().await;
    }
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tracker_that_answered_is_asked_how_the_swarm_stands_and_what_it_says_is_kept_beside_it() {
    let dir = scratch("counted");
    let (over_http, _swarms) = http_tracker().await;
    let (over_udp, _others) = udp_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(50_000, 71))];
    let tiers = [&over_http, &over_udp].map(std::slice::from_ref);
    let torrent = make(&dir.join("files"), "counted", &files, 16 * 1024, &tiers);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    // Each knows of the one that told it of itself, and says what it says of how
    // often the torrent was fetched: over HTTP where its address says, over UDP as
    // one more thing asked under the number it gave.
    let said = Some(torrent_core::tracker::Scrape { seeders: 0, leechers: 1, downloaded: 9 });
    let stats = until(&mut seed, |stats| stats.trackers.iter().all(|tracker| tracker.scraped == said)).await;
    assert_eq!(stats.trackers.len(), 2);
    assert!(stats.trackers.iter().all(|tracker| matches!(tracker.state, TrackerState::Answered { .. })));
    seed.stop().await;
    fs::remove_dir_all(dir).unwrap();
}

/// Trackers may be asked another way than peers are gone to: through a proxy of
/// their own while peers are gone to from here, or from here while peers are gone
/// to through a proxy. Each goes the way that is its own and no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trackers_are_asked_through_a_proxy_of_their_own_or_from_here_whatever_peers_are_gone_to_through() {
    let (seed_dir, one_dir, other_dir) = (scratch("apart-seed"), scratch("apart-one"), scratch("apart-other"));
    let (over_http, swarms) = http_tracker().await;
    let (over_udp, others) = udp_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(300_001, 67))];
    let tiers = [&over_http, &over_udp].map(std::slice::from_ref);
    let torrent = make(&seed_dir.join("files"), "apart", &files, 32 * 1024, &tiers);
    // The one that has it tells no tracker: it is gone to because it is said where it is.
    let seeding = client().await;
    let alone = Add { trackers: Vec::new(), ..adding(&torrent, &seed_dir, Start::Check) };
    let mut seed = seeding.add(alone).await.unwrap();
    whole(&mut seed).await;
    let where_it_is: SocketAddr = ([127, 0, 0, 1], seeding.port()).into();
    let tracker_at = over_http.strip_prefix("http://").unwrap().split('/').next().unwrap().to_owned();
    let (port, asked) = socks_proxy(None).await;
    let proxy = || Proxy::parse(&format!("socks5://127.0.0.1:{port}")).unwrap();
    let going = async |proxy: Option<Proxy>, trackers_by: TrackersBy| {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        started(Config { listen, torrent, proxy, trackers_by, ..Config::default() }).await
    };
    let answered = |tracker: &Tracker| matches!(tracker.state, TrackerState::Answered { .. });
    let failed = |tracker: &Tracker| matches!(tracker.state, TrackerState::Failed(..));

    // Trackers through a proxy, peers from here: the proxy is asked to go to the
    // tracker and to nobody else, and the tracker over UDP is not asked at all.
    let leeching = going(None, TrackersBy::Proxy(proxy())).await;
    let from = Add { peers: vec![where_it_is], ..adding(&torrent, &one_dir, Start::Journal) };
    let mut leech = leeching.add(from).await.unwrap();
    whole(&mut leech).await;
    let stats = until(&mut leech, |stats| answered(&stats.trackers[0]) && failed(&stats.trackers[1])).await;
    let why = TrackerState::Failed(Failure::NotAsked, "a tracker over UDP is not asked through a proxy".to_owned());
    assert_eq!(stats.trackers[1].state, why);
    let went: Vec<String> = std::mem::take(&mut *asked.lock().unwrap());
    assert!(!went.is_empty() && went.iter().all(|to| *to == tracker_at), "{went:?}");
    assert!(others.lock().unwrap().told.is_empty());
    leech.stop().await;
    same(&seed_dir.join("files/apart"), &one_dir.join("files/apart"), &files);
    leeching.close().await;

    // Peers through a proxy, trackers from here: the proxy is asked to go to the peer
    // and to nobody else, and both trackers are asked, the one over UDP as well.
    asked.lock().unwrap().clear();
    let leeching = going(Some(proxy()), TrackersBy::Directly).await;
    let from = Add { peers: vec![where_it_is], ..adding(&torrent, &other_dir, Start::Journal) };
    let mut leech = leeching.add(from).await.unwrap();
    whole(&mut leech).await;
    until(&mut leech, |stats| stats.trackers.iter().all(answered)).await;
    let went: Vec<String> = asked.lock().unwrap().clone();
    assert!(!went.is_empty() && went.iter().all(|to| *to == where_it_is.to_string()), "{went:?}");
    assert!(swarms.lock().unwrap().told.iter().any(|told| told.port == leeching.port()));
    assert!(others.lock().unwrap().told.iter().any(|told| told.port == leeching.port()));
    leech.stop().await;
    same(&seed_dir.join("files/apart"), &other_dir.join("files/apart"), &files);
    seed.stop().await;
    for dir in [seed_dir, one_dir, other_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

/// A proxy of the web on this machine that takes whoever asks it to `CONNECT` to
/// where they ask, if they come with this name and password where it wants one.
/// Where it was asked to go is kept, as it was asked.
async fn web_proxy(login: Option<&'static str>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = asked.clone();
    tokio::spawn(async move {
        loop {
            let (mut from, _) = listener.accept().await.unwrap();
            let asked = kept.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(from.read_u8().await.ok()?);
                }
                let head = String::from_utf8(head).unwrap();
                let mut lines = head.split("\r\n");
                let mut first = lines.next().unwrap().split(' ');
                assert_eq!(first.next(), Some("CONNECT"), "asked for something other than to be taken somewhere");
                let to = first.next().unwrap().to_owned();
                let let_in = lines.find_map(|line| line.strip_prefix("Proxy-Authorization: Basic "));
                if login.is_some() && let_in != login {
                    from.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n")
                        .await
                        .ok()?;
                    return None;
                }
                asked.lock().unwrap().push(to.clone());
                let Ok(mut there) = TcpStream::connect(&to).await else {
                    from.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n").await.ok()?;
                    return None;
                };
                from.write_all(b"HTTP/1.1 200 Connection established\r\nVia: 1.1 here\r\n\r\n").await.ok()?;
                let _ = tokio::io::copy_bidirectional(&mut from, &mut there).await;
                Some(())
            });
        }
    });
    (port, asked)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn through_a_proxy_of_the_web_a_peer_and_a_tracker_are_gone_to_and_not_by_one_it_will_not_let_in() {
    let (seed_dir, leech_dir, out_dir) =
        (scratch("web-proxy-seed"), scratch("web-proxy-leech"), scratch("web-proxy-out"));
    let (over_http, swarms) = http_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(300_001, 67))];
    let torrent = make(&seed_dir.join("files"), "by the web", &files, 32 * 1024, &[std::slice::from_ref(&over_http)]);
    let seeding = client().await;
    let alone = Add { trackers: Vec::new(), ..adding(&torrent, &seed_dir, Start::Check) };
    let mut seed = seeding.add(alone).await.unwrap();
    whole(&mut seed).await;
    let where_it_is: SocketAddr = ([127, 0, 0, 1], seeding.port()).into();

    // "name:p@ss:word", in the letters it is said in.
    let (port, asked) = web_proxy(Some("bmFtZTpwQHNzOndvcmQ=")).await;
    let leeching = client_through(&format!("http://name:p%40ss%3Aword@127.0.0.1:{port}"), false).await;
    let from = Add { peers: vec![where_it_is], ..adding(&torrent, &leech_dir, Start::Journal) };
    let mut leech = leeching.add(from).await.unwrap();
    whole(&mut leech).await;
    until(&mut leech, |stats| matches!(stats.trackers[0].state, TrackerState::Answered { .. })).await;
    let tracker_at = over_http.strip_prefix("http://").unwrap().split('/').next().unwrap().to_owned();
    let went: Vec<String> = asked.lock().unwrap().clone();
    assert!(went.contains(&where_it_is.to_string()) && went.contains(&tracker_at), "{went:?}");
    assert!(swarms.lock().unwrap().told.iter().any(|told| told.port == leeching.port() && told.event == "started"));
    leech.stop().await;
    same(&seed_dir.join("files/by the web"), &leech_dir.join("files/by the web"), &files);

    // One that has not the password goes nowhere: not round the proxy either.
    let so_far = asked.lock().unwrap().len();
    let shut_out = client_through(&format!("http://name:another@127.0.0.1:{port}"), false).await;
    let from = Add { peers: vec![where_it_is], ..adding(&torrent, &out_dir, Start::Journal) };
    let mut outside = shut_out.add(from).await.unwrap();
    let failed = |tracker: &Tracker| matches!(tracker.state, TrackerState::Failed(..));
    let stats = until(&mut outside, |stats| failed(&stats.trackers[0])).await;
    let TrackerState::Failed(how, why) = &stats.trackers[0].state else { unreachable!() };
    assert!(*how == Failure::Unreached && why.contains("would not let us in"), "{how:?}: {why}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let stats = outside.stats();
    assert_eq!((stats.have, stats.peers, stats.downloaded), (0, 0, 0));
    assert_eq!(asked.lock().unwrap().len(), so_far);
    outside.stop().await;
    seed.stop().await;
    for dir in [seed_dir, leech_dir, out_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn of_the_tiers_of_trackers_what_is_said_to_be_asked_is_and_a_tracker_is_put_in_another_tier() {
    let (all_dir, one_dir) = (scratch("tiers-all"), scratch("tiers-one"));
    let (first, firsts) = http_tracker().await;
    let (second, seconds) = http_tracker().await;
    let (third, thirds) = udp_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(40_000, 64))];
    let torrent = described("tiers", &files, 16 * 1024, &[], false);
    let with = async |tracker_tiers: Tiers| {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        started(Config { listen, torrent, tracker_tiers, ..Config::default() }).await
    };
    let answered = |tracker: &Tracker| matches!(tracker.state, TrackerState::Answered { .. });
    let told = |swarms: &Arc<Mutex<Swarms>>| -> Vec<String> {
        swarms.lock().unwrap().told.iter().map(|told| told.event.clone()).collect()
    };

    // Every tracker of a tier, where that is said: both of the one tier answer, where
    // otherwise the second would be the first's stand-in and not be asked.
    let every = with(Tiers { every_tracker: true, every_tier: true }).await;
    let trackers = vec![vec![first.clone(), second.clone()]];
    let mut leech = every.add(Add { trackers, ..adding(&torrent, &all_dir, Start::Journal) }).await.unwrap();
    let stats = until(&mut leech, |stats| stats.trackers.iter().all(answered)).await;
    assert_eq!((stats.trackers.len(), stats.trackers[0].tier, stats.trackers[1].tier), (2, 0, 0));
    // One of them asked for by hand, by its name: it is asked when it may be, which
    // is a minute after it was last, and the other when it was to be anyway, which
    // is in half an hour. One that is none of the torrent's is not asked for.
    let in_seconds = |tracker: &Tracker| {
        tracker.next.map(|next| next.saturating_duration_since(std::time::Instant::now()).as_secs())
    };
    until(&mut leech, |stats| stats.trackers.iter().all(|tracker| tracker.next.is_some())).await;
    assert_eq!(leech.announce_to(second.clone()).await, Ok(1));
    let stats = until(&mut leech, |stats| in_seconds(&stats.trackers[1]).is_some_and(|seconds| seconds <= 60)).await;
    assert!(matches!(in_seconds(&stats.trackers[0]), Some(1700..=1800)), "{:?}", stats.trackers);
    let nobodys = leech.announce_to("http://127.0.0.1:1/announce".to_owned()).await;
    assert!(nobodys.unwrap_err().ends_with("is none of the torrent's trackers"));
    // One of them put in a tier of its own, and back: each time whoever asked it tells
    // it we are leaving before whoever asks it next tells it we have started, so that
    // the last it hears is that we are there.
    for (to, tier) in [(1, 1), (0, 0)] {
        leech.set_tracker_tier(first.clone(), to).await.unwrap();
        let moved = |stats: &Stats| {
            let first = stats.trackers.iter().find(|tracker| tracker.url == first).unwrap();
            (first.tier == 0) == (tier == 0) && answered(first) && told(&firsts).len() == 3 + 2 * to.abs_diff(1)
        };
        until(&mut leech, moved).await;
    }
    leech.stop().await;
    let coming_and_going = ["started", "stopped", "started", "stopped", "started", "stopped"];
    assert_eq!(told(&firsts), coming_and_going);
    assert_eq!(told(&seconds), ["started", "stopped"]);
    for swarms in [&firsts, &seconds] {
        swarms.lock().unwrap().told.clear();
    }

    // Only the first tier that answers, where that is said: the first tier is nobody
    // (a port nothing listens on), so the second is asked; and the third is kept in
    // reserve, and hears nothing.
    let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let gone = format!("http://{nobody}/announce");
    let one = with(Tiers { every_tracker: false, every_tier: false }).await;
    let trackers = vec![vec![gone.clone()], vec![second.clone()], vec![third.clone()]];
    let mut leech = one.add(Add { trackers, ..adding(&torrent, &one_dir, Start::Journal) }).await.unwrap();
    let failed = |tracker: &Tracker| matches!(tracker.state, TrackerState::Failed(..));
    let stats = until(&mut leech, |stats| failed(&stats.trackers[0]) && answered(&stats.trackers[1])).await;
    assert_eq!(stats.trackers[2].state, TrackerState::NotAsked);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(told(&thirds).is_empty() && leech.stats().trackers[2].state == TrackerState::NotAsked);

    // What is none of its trackers is put nowhere, and none of them in a tier there
    // is not.
    assert!(leech.set_tracker_tier("http://another.example/announce".to_owned(), 0).await.is_err());
    assert!(leech.set_tracker_tier(third.clone(), 4).await.is_err());
    // The third is put in the first tier, a stand-in for the one that is not there:
    // it is asked at once, nobody answering there, and answers. So the first tier is
    // the one asked, and the second stands back: it is told we are leaving it.
    leech.set_tracker_tier(third.clone(), 0).await.unwrap();
    let stats = until(&mut leech, |stats| {
        let third = stats.trackers.iter().find(|tracker| tracker.url == third).unwrap();
        let second = stats.trackers.iter().find(|tracker| tracker.url == second).unwrap();
        answered(third) && second.state == TrackerState::NotAsked
    })
    .await;
    let order: Vec<(&str, usize)> = stats.trackers.iter().map(|tracker| (tracker.url.as_str(), tracker.tier)).collect();
    assert_eq!(order, [(gone.as_str(), 0), (third.as_str(), 0), (second.as_str(), 1)]);
    assert_eq!(
        (told(&thirds), told(&seconds)),
        (vec!["started".to_owned()], vec!["started".to_owned(), "stopped".to_owned()])
    );
    // And the second in a tier of its own after the last, which is where it stays in
    // reserve.
    leech.set_tracker_tier(second.clone(), 2).await.unwrap();
    let stats = leech.stats();
    assert_eq!(
        (stats.trackers[2].url.as_str(), stats.trackers[2].state.clone()),
        (second.as_str(), TrackerState::NotAsked)
    );
    assert!(stats.trackers[2].tier > 1);
    leech.stop().await;
    assert_eq!(told(&thirds), ["started", "stopped"]);
    assert_eq!(told(&seconds), ["started", "stopped"]);
    for dir in [all_dir, one_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

/// Takes over two minutes: a tracker is asked again no sooner than a minute after it
/// was asked, for anything but what it waits to hear. Run by its name:
/// `cargo test -p torrent-drive --test loopback -- --ignored one_that_wants_more`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "takes over two minutes"]
async fn one_that_wants_more_after_all_says_so_to_a_tracker_as_soon_as_it_may_be_asked() {
    let (seed_dir, leech_dir) = (scratch("more-seed"), scratch("more-leech"));
    let (tracker, swarms) = http_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(100_000, 81)), (&["b.bin"], bytes(150_000, 82))];
    let torrent = make(&seed_dir.join("files"), "more", &files, 32 * 1024, &[&[tracker]]);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let leeching = client().await;
    let said = || -> Vec<(String, bool)> {
        let told = swarms.lock().unwrap();
        let ours = told.told.iter().filter(|told| told.port == leeching.port());
        ours.map(|told| (told.event.clone(), told.left > 0)).collect()
    };
    let words = |words: &[&str]| -> Vec<(String, bool)> { words.iter().map(|word| (word.to_string(), true)).collect() };
    let add = Add { files: Wanted::Each(vec![SKIP, NORMAL]), ..adding(&torrent, &leech_dir, Start::Journal) };
    let mut leech = leeching.add(add).await.unwrap();
    until(&mut leech, |stats| stats.finished).await;
    let told_paused = async {
        while said() != words(&["started", "paused"]) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(LONG, told_paused).await.expect("in a minute");
    let asked = std::time::Instant::now();
    // Nobody has the rest any more: wanted, it is fetched from nobody, for as long
    // as it is wanted.
    seed.stop().await;
    let (more, no_more) = (vec![NORMAL, NORMAL], vec![SKIP, NORMAL]);
    // Wanted, and in a moment wanted no more: the tracker hears nothing of it, not
    // at once and not when a minute has gone since it was asked.
    leech.set_files(more.clone()).await.unwrap();
    until(&mut leech, |stats| !stats.finished).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    leech.set_files(no_more.clone()).await.unwrap();
    until(&mut leech, |stats| stats.finished).await;
    tokio::time::sleep(Duration::from_secs(65).saturating_sub(asked.elapsed())).await;
    assert_eq!(said(), words(&["started", "paused"]));
    // Wanted now, it is told at once, having been asked over a minute ago: without
    // waiting for the half hour it said.
    leech.set_files(more).await.unwrap();
    until(&mut leech, |stats| !stats.finished).await;
    let told = async |so_many: usize| {
        while said().len() < so_many {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(Duration::from_secs(10), told(3)).await.expect("at once");
    assert_eq!(said(), words(&["started", "paused", ""]));
    let asked = std::time::Instant::now();
    // Wanted no more, it is told so when it may be asked again, which is a minute
    // from then and no sooner.
    leech.set_files(no_more).await.unwrap();
    until(&mut leech, |stats| stats.finished).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(said(), words(&["started", "paused", ""]));
    timeout(Duration::from_secs(90), told(4)).await.expect("in a minute and a half");
    assert_eq!(said(), words(&["started", "paused", "", "paused"]));
    assert!(asked.elapsed() >= Duration::from_secs(59), "{:?}", asked.elapsed());
    leech.stop().await;
    for dir in [seed_dir, leech_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn where_we_are_seen_is_known_and_a_peer_that_is_ourselves_is_not_gone_to() {
    let (seed_dir, leech_dir, own_dir) = (scratch("own-seed"), scratch("own-leech"), scratch("own-itself"));
    let (tracker, _swarms) = http_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(100_000, 66))];
    let tiers = [&tracker].map(std::slice::from_ref);
    let torrent = make(&seed_dir.join("files"), "seen", &files, 16 * 1024, &tiers);
    // The tracker says where it saw each of them, and each tells the other where it
    // sees it: the one is taken at its word, and the other is one peer's, which is
    // counted, and would be believed with a second's. Both are for showing: nobody
    // is passed over on the word of either.
    let (seeding, leeching) = (client().await, client().await);
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    // The tracker knows of the one before the other asks it who there is.
    until(&mut seed, |stats| matches!(stats.trackers[0].state, TrackerState::Answered { .. })).await;
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    whole(&mut leech).await;
    let here: IpAddr = [127, 0, 0, 1].into();
    let known = async |client: &Client, so: &dyn Fn(&[OwnAddress]) -> bool| {
        let wait = async {
            while !so(&client.own_addresses()) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(LONG, wait).await.expect("in a minute");
        client.own_addresses()
    };
    for client in [&seeding, &leeching] {
        let own = known(client, &|own| own.iter().any(|own| own.tracker && own.peers == 1)).await;
        assert_eq!(own.len(), 1, "{own:?}");
        let own = own[0];
        // Not an address of the internet: nobody out there could come to it.
        assert_eq!((own.ip, own.router, own.itself, own.outer()), (here, false, false, false));
        assert_eq!(client.peers_passed_over(), 0);
        assert!(!client.router_hides_its_address());
    }

    // One told that a peer is where it is itself goes there once and finds itself
    // there, the side that was come to saying who it is before it lets go; and it
    // does not go again, whoever tells of that place.
    let alone = client().await;
    let itself: SocketAddr = ([127, 0, 0, 1], alone.port()).into();
    let add = Add { trackers: Vec::new(), peers: vec![itself], ..adding(&torrent, &own_dir, Start::Journal) };
    let mut lone = alone.add(add).await.unwrap();
    let own = known(&alone, &|own| own.iter().any(|own| own.itself)).await;
    assert_eq!((own.len(), own[0].ip, own[0].tracker, own[0].peers), (1, here, false, 0));
    assert_eq!((alone.peers_passed_over(), lone.stats().peers), (0, 0));
    lone.add_peers(vec![itself, itself]);
    known(&alone, &|_| alone.peers_passed_over() == 2).await;
    assert_eq!(lone.stats().peers, 0);
    // At another port of the same address there is another, and that one is gone to.
    lone.add_peers(vec![([127, 0, 0, 1], seeding.port()).into()]);
    whole(&mut lone).await;
    assert_eq!(alone.peers_passed_over(), 2);
    for handle in [seed, leech, lone] {
        handle.stop().await;
    }
    // Stopped, what it has is on the disk.
    same(&seed_dir.join("files/seen"), &own_dir.join("files/seen"), &files);
    for dir in [seed_dir, leech_dir, own_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_has_all_it_wants_and_not_all_there_is_says_so_to_a_tracker_at_once_and_from_the_first() {
    // Over HTTP and over UDP; and of a tracker that knows the word, and of one that
    // says no to it, which is told the regular one in its place.
    for (over_udp, known) in [(false, true), (true, true), (false, false), (true, false)] {
        let (seed_dir, leech_dir, kept_dir) = (scratch("paused-seed"), scratch("paused-leech"), scratch("paused-kept"));
        let (tracker, swarms) = if over_udp { udp_tracker().await } else { http_tracker().await };
        swarms.lock().unwrap().no_paused = !known;
        let paused = if known { "paused" } else { "" };
        let files: Vec<(&[&str], Vec<u8>)> =
            vec![(&["a.bin"], bytes(100_000, 71)), (&["b.bin"], bytes(150_000, 72)), (&["c.bin"], bytes(120_000, 73))];
        let torrent = make(&seed_dir.join("files"), "some", &files, 32 * 1024, &[&[tracker]]);
        let seeding = client().await;
        let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
        whole(&mut seed).await;

        // The middle file alone is wanted. When it is here, a tracker is told that
        // no more is fetched, with what is left of all of it: and is not told that
        // the torrent is complete, which it is not.
        let leeching = client().await;
        let said = |port: u16| {
            let told = swarms.lock().unwrap();
            told.told.iter().filter(|told| told.port == port).map(|told| (told.event.clone(), told.left > 0)).collect()
        };
        let said_by = async |port: u16, words: &[(&str, bool)]| {
            let words: Vec<(String, bool)> = words.iter().map(|(word, left)| (word.to_string(), *left)).collect();
            for _ in 0..500 {
                let said: Vec<(String, bool)> = said(port);
                if said == words {
                    return;
                }
                assert!(said.len() <= words.len() && words.starts_with(&said), "{said:?}, not {words:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("{:?}, not {words:?}", said(port) as Vec<(String, bool)>);
        };
        let only_b = Wanted::Each(vec![SKIP, NORMAL, SKIP]);
        let add = Add { files: only_b.clone(), ..adding(&torrent, &leech_dir, Start::Journal) };
        let mut leech = leeching.add(add).await.unwrap();
        until(&mut leech, |stats| stats.finished).await;
        said_by(leeching.port(), &[("started", true), (paused, true)]).await;
        leech.stop().await;
        said_by(leeching.port(), &[("started", true), (paused, true), ("stopped", true)]).await;
        drop(leeching);

        // Started again with as much, that is its first word: it has not started
        // anything a tracker counts.
        let again = client().await;
        let add = Add { files: only_b, ..adding(&torrent, &leech_dir, Start::Journal) };
        let leech = again.add(add).await.unwrap();
        said_by(again.port(), &[(paused, true)]).await;
        leech.stop().await;
        said_by(again.port(), &[(paused, true), ("stopped", true)]).await;

        // One that was whole when it started, of whose files the last is not wanted
        // and then is gone: its files read again, it has all it wants and not all
        // there is, and says so.
        fs::create_dir_all(kept_dir.join("files/some")).unwrap();
        for (path, _) in &files {
            fs::copy(seed_dir.join("files/some").join(path[0]), kept_dir.join("files/some").join(path[0])).unwrap();
        }
        let keeping = client().await;
        let all_but_c = Wanted::Each(vec![NORMAL, NORMAL, SKIP]);
        let mut kept =
            keeping.add(Add { files: all_but_c, ..adding(&torrent, &kept_dir, Start::Check) }).await.unwrap();
        until(&mut kept, |stats| stats.pieces > 0 && stats.have == stats.pieces && stats.checking.is_none()).await;
        said_by(keeping.port(), &[("started", false)]).await;
        fs::remove_file(kept_dir.join("files/some/c.bin")).unwrap();
        kept.recheck().await.unwrap();
        until(&mut kept, |stats| stats.have < stats.pieces && stats.checking.is_none()).await;
        said_by(keeping.port(), &[("started", false), (paused, true)]).await;
        kept.stop().await;
        said_by(keeping.port(), &[("started", false), (paused, true), ("stopped", true)]).await;
        seed.stop().await;
        fs::remove_dir_all(seed_dir).unwrap();
        fs::remove_dir_all(leech_dir).unwrap();
        fs::remove_dir_all(kept_dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn when_a_tracker_is_asked_next_is_said_of_one_that_answered_and_of_one_that_did_not() {
    let dir = scratch("asked-next");
    let (answers, _) = http_tracker().await;
    // Nobody listens where either of the first tier's trackers is said to be.
    let mut gone = Vec::new();
    for _ in 0..2 {
        let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        gone.push(format!("http://{nobody}/announce"));
    }
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(50_000, 5))];
    let torrent = make(&dir.join("files"), "asked", &files, 32 * 1024, &[&gone, std::slice::from_ref(&answers)]);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &dir, Start::Check)).await.unwrap();
    let in_seconds = |tracker: &Tracker| {
        tracker.next.map(|next| next.saturating_duration_since(std::time::Instant::now()).as_secs())
    };
    // Of the two that are not there, the one that is tried first the next time is
    // tried in half a minute; when the other is, if it is, is as that one answers,
    // and nothing is said of it. The one that answers said half an hour, and that is
    // when. Until each has been asked, nothing is said of any.
    let failed = |tracker: &Tracker| matches!(tracker.state, TrackerState::Failed(..));
    let stats = until(&mut seed, |stats| match &stats.trackers[..] {
        [first, second, third] => {
            let tried_again = first.next.is_some() || second.next.is_some();
            let answered = matches!(third.state, TrackerState::Answered { .. }) && third.next.is_some();
            failed(first) && failed(second) && tried_again && answered
        }
        _ => false,
    })
    .await;
    let [first, second, third] = &stats.trackers[..] else { panic!("{:?}", stats.trackers) };
    let (tried_first, stands_in) = if first.next.is_some() { (first, second) } else { (second, first) };
    assert!(matches!(in_seconds(tried_first), Some(20..=30)), "{tried_first:?}");
    assert_eq!(stands_in.next, None);
    assert!(matches!(in_seconds(third), Some(1700..=1800)), "{third:?}");
    // Asked for by hand, the one that answers is asked no sooner than a minute after
    // it was last asked, its having said no less: and that is when it is, now.
    assert_eq!(seed.announce().await, Ok(3));
    let stats = until(&mut seed, |stats| in_seconds(&stats.trackers[2]).is_some_and(|seconds| seconds <= 60)).await;
    assert!(matches!(stats.trackers[2].state, TrackerState::Answered { .. }), "{:?}", stats.trackers);
    seed.stop().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tracker_on_this_machine_is_asked_only_where_it_is_said_that_such_may_be() {
    let (dir, local_dir) = (scratch("local-trackers"), scratch("local-trackers-said"));
    let (over_http, swarms) = http_tracker().await;
    let (over_udp, others) = udp_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(40_000, 63))];
    let tiers = [&over_http, &over_udp].map(std::slice::from_ref);
    let torrent = described("local", &files, 16 * 1024, &tiers, false);
    // A client as anybody has it, which believes nothing of this machine: a torrent
    // is anybody's to write, and what it names as its trackers, at this machine, is
    // not asked over HTTP or UDP, by an address or by a name.
    let listen: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let strict = started(Config { listen, ..Config::default() }).await;
    let by_name = over_http.replace("127.0.0.1", "localhost");
    let trackers = vec![vec![over_http.clone()], vec![over_udp.clone()], vec![by_name]];
    let mut leech = strict.add(Add { trackers, ..adding(&torrent, &dir, Start::Journal) }).await.unwrap();
    let not_for_us = "where a torrent may send nobody";
    let failed = |tracker: &Tracker| matches!(&tracker.state, TrackerState::Failed(_, why) if why.contains(not_for_us));
    until(&mut leech, |stats| stats.trackers.len() == 3 && stats.trackers.iter().all(failed)).await;
    assert!(swarms.lock().unwrap().told.is_empty() && others.lock().unwrap().told.is_empty());
    leech.stop().await;

    // Where it is said that trackers on this machine and its networks are asked,
    // they are, as any other.
    let saying = started(Config { listen, local_trackers: true, ..Config::default() }).await;
    let mut leech = saying.add(adding(&torrent, &local_dir, Start::Journal)).await.unwrap();
    let answered = |tracker: &Tracker| matches!(tracker.state, TrackerState::Answered { .. });
    until(&mut leech, |stats| stats.trackers.iter().all(answered)).await;
    assert!(swarms.lock().unwrap().told.iter().any(|told| told.port == saying.port()));
    assert!(others.lock().unwrap().told.iter().any(|told| told.port == saying.port()));
    leech.stop().await;
    for dir in [dir, local_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_web_seed_is_asked_through_the_proxy_and_by_its_name_only_where_it_is_said_it_may_be() {
    let (dir, here_dir) = (scratch("proxy-web"), scratch("proxy-web-here"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(300_000, 62))];
    let torrent = described("proxied", &files, 32 * 1024, &[], false);
    let (web, asked_of_it) = web_server(served("proxied", &files), Gives::Parts).await;
    let (port, asked) = socks_proxy(None).await;
    let no_use = |stats: &Stats| stats.seeds.iter().all(|(_, state)| matches!(state, WebSeedState::NoUse { .. }));
    // A proxy that looks names up is given them, and where a name leads is its to
    // know: so no server is asked by its name, of this machine or anybody's; nor by
    // one that the proxy might read as an address, written as we do not read one.
    // Not though servers on a network of somebody's own may be asked, and this
    // machine: by an address they may, which is looked at.
    let leeching = client_through(&format!("socks5h://127.0.0.1:{port}"), true).await;
    let names = ["localhost", "seeds.example", "127.1", "0x7f.0.0.1"].map(|name| format!("http://{name}:{web}/"));
    let by_name = Add { web_seeds: names.to_vec(), ..adding(&torrent, &dir, Start::Check) };
    let mut leech = leeching.add(by_name).await.unwrap();
    let stats = until(&mut leech, |stats| stats.seeds.len() == 4 && no_use(stats)).await;
    assert_eq!((stats.have, asked.lock().unwrap().len(), asked_of_it.lock().unwrap().len()), (0, 0, 0));
    // By its address, it is this machine, which is believed about itself here: asked
    // through the proxy, and all of the torrent comes from it.
    assert_eq!(leech.add_web_seeds(vec![format!("http://127.0.0.1:{web}/")]).await, Ok(1));
    whole(&mut leech).await;
    assert_eq!(asked.lock().unwrap().first(), Some(&format!("127.0.0.1:{web}")));
    assert!(!asked_of_it.lock().unwrap().is_empty());
    leech.stop().await;
    assert!(fs::read(dir.join("files/proxied/a.bin")).unwrap() == files[0].1);

    // A proxy that looks no names up is given addresses, each looked at here as ever;
    // and the next of them where it could not get to the first: a tracker and a web
    // server by a name that is this machine's in more ways than they listen in.
    asked.lock().unwrap().clear();
    let (tracker, swarms) = http_tracker().await;
    let tracker = tracker.replace("127.0.0.1", "localhost");
    let here = client_through(&format!("socks5://127.0.0.1:{port}"), false).await;
    let by_names = Add {
        trackers: vec![vec![tracker]],
        web_seeds: vec![format!("http://localhost:{web}/")],
        ..adding(&torrent, &here_dir, Start::Check)
    };
    let mut leech = here.add(by_names).await.unwrap();
    whole(&mut leech).await;
    until(&mut leech, |stats| matches!(stats.trackers[0].state, TrackerState::Answered { .. })).await;
    assert!(swarms.lock().unwrap().told.iter().any(|told| told.port == here.port()));
    let went: Vec<String> = asked.lock().unwrap().clone();
    assert!(went.iter().all(|to| to.starts_with("127.0.0.1:") || to.starts_with("[::1]:")), "{went:?}");
    leech.stop().await;
    for dir in [dir, here_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn how_it_stands_with_each_peer_is_said_while_a_torrent_comes() {
    let (seed_dir, leech_dir) = (scratch("peers-seed"), scratch("peers-leech"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(2 * 1024 * 1024, 9))];
    let torrent = make(&seed_dir.join("files"), "shown", &files, 32 * 1024, &[]);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    assert_eq!(seed.peers().await, Ok(Vec::new()));

    // The other is told where the first is, and takes it slowly enough to be looked at.
    let leeching = client().await;
    let from = Add {
        peers: vec![([127, 0, 0, 1], seeding.port()).into()],
        limits: SpeedLimits::of(128 * 1024, 0),
        ..adding(&torrent, &leech_dir, Start::Journal)
    };
    let mut leech = leeching.add(from).await.unwrap();
    let stats = until(&mut leech, |stats| stats.downloaded > 0 && stats.peers == 1).await;

    // The one it is taken from: gone to, called what it calls itself, with all of it.
    let peers = leech.peers().await.unwrap();
    let [peer] = &peers[..] else { panic!("{peers:?}") };
    assert_eq!((peer.addr.port(), peer.we_went, peer.id), (seeding.port(), true, seeding.peer_id()));
    assert!(peer.client.as_deref().is_some_and(|client| client.starts_with("BitSpring")), "{:?}", peer.client);
    let view = peer.view.as_ref().unwrap();
    assert_eq!((view.has, view.seed, view.uploaded), (stats.pieces, true, 0));
    assert!(view.downloaded > 0 && view.interesting && !view.choking_us, "{view:?}");
    // The one that came for it, to the other: with less than all, and given some.
    let given = async {
        loop {
            let peers = seed.peers().await.unwrap();
            let [peer] = &peers[..] else { panic!("{peers:?}") };
            assert_eq!((peer.we_went, peer.id), (false, leeching.peer_id()));
            let view = peer.view.as_ref().unwrap();
            assert!(!view.seed && view.has < stats.pieces && view.downloaded == 0, "{view:?}");
            if view.uploaded > 0 && view.interested_in_us && !view.choked_by_us {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(LONG, given).await.expect("in a minute");

    // As fast as it will go, it is all here; and two that have it all have nothing
    // to say to each other, and are peers no more.
    leech.set_limits(SpeedLimits::default());
    whole(&mut leech).await;
    until(&mut leech, |stats| stats.peers == 0).await;
    assert_eq!(leech.peers().await, Ok(Vec::new()));
    leech.stop().await;
    same(&seed_dir.join("files/shown"), &leech_dir.join("files/shown"), &files);
    seed.stop().await;
    for dir in [seed_dir, leech_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_more_peers_of_a_torrent_are_at_one_address_than_may_be_that_came_or_were_gone_to() {
    let (seed_dir, leech_dir) = (scratch("crowd-seed"), scratch("crowd-leech"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], bytes(100_000, 12))];
    let torrent = make(&seed_dir.join("files"), "crowded", &files, 32 * 1024, &[]);
    let swarm = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info_hash.v1().unwrap().0;
    let two_from_one = async || {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        // In the open: one gone to hidden that says nothing is gone to again in the open.
        let encryption = Encryption::Off;
        started(Config { listen, torrent, encryption, peers_from_one_address: 2, ..Config::default() }).await
    };
    let seeding = two_from_one().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let port = seeding.port();

    // Two come from this machine, each somebody else by its name and its port, and
    // are peers. A third from here is let go without a word, whoever it says it is.
    let mut first = Stranger::shake_as(port, swarm, b'a').await;
    first.say(Message::HaveNone).await;
    let mut second = Stranger::shake_as(port, swarm, b'b').await;
    second.say(Message::HaveNone).await;
    until(&mut seed, |stats| stats.peers == 2).await;
    let greeting = |who: u8| {
        let mut ours = Vec::new();
        Handshake { reserved: Reserved::ours(false, false), info_hash: swarm, peer_id: PeerId([who; 20]) }
            .encode(&mut ours);
        ours
    };
    let mut third = Stranger::come(port).await;
    third.stream.write_all(&greeting(b'c')).await.unwrap();
    let mut said = Vec::new();
    timeout(LONG, third.stream.read_to_end(&mut said)).await.expect("the end").ok();
    assert_eq!((said, seed.stats().peers), (Vec::new(), 2));
    // One of the two goes, and there is a place for one from here again.
    drop(first);
    until(&mut seed, |stats| stats.peers == 1).await;
    let mut fourth = Stranger::shake_as(port, swarm, b'd').await;
    fourth.say(Message::HaveNone).await;
    until(&mut seed, |stats| stats.peers == 2).await;
    drop((second, fourth));
    seed.stop().await;

    // And of five at one address that it is told of, one that fetches goes to two:
    // the third is not gone to while those two are, though they say nothing yet. It
    // is when they turn out to be nobody, and the fourth with it: they waited, and
    // were not forgotten. The fifth was: no more wait for a place than may be there.
    let mut there = Vec::new();
    for _ in 0..5 {
        there.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
    }
    let peers = there.iter().map(|listener| listener.local_addr().unwrap()).collect();
    let leeching = two_from_one().await;
    let mut leech = leeching.add(Add { peers, ..adding(&torrent, &leech_dir, Start::Journal) }).await.unwrap();
    let mut came = Vec::new();
    for listener in &there[..2] {
        came.push(timeout(LONG, listener.accept()).await.expect("one that goes to it").unwrap());
    }
    assert!(timeout(Duration::from_millis(300), there[2].accept()).await.is_err());
    assert_eq!((leech.stats().peers, leech.stats().known), (0, 2));
    came.clear();
    for listener in &there[2..4] {
        came.push(timeout(LONG, listener.accept()).await.expect("one that goes to it").unwrap());
    }
    assert!(timeout(Duration::from_millis(300), there[4].accept()).await.is_err());
    until(&mut leech, |stats| stats.known == 0).await;
    leech.stop().await;
    for dir in [seed_dir, leech_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_that_has_everything_goes_to_those_it_hears_of_who_have_not_heard_of_it() {
    let (seed_dir, leech_dir) = (scratch("goes-seed"), scratch("goes-leech"));
    let (tracker, swarms) = http_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(2 * 1024 * 1024, 31))];
    let torrent = make(&seed_dir.join("files"), "gone-to", &files, 32 * 1024, &[&[tracker]]);

    // The one that wants it is there first, and its tracker knows of nobody to tell it
    // of: nor will it ask again for half an hour. It takes it slowly enough, when it
    // comes, to be looked at.
    let leeching = client().await;
    let slowly = Add { limits: SpeedLimits::of(128 * 1024, 0), ..adding(&torrent, &leech_dir, Start::Journal) };
    let mut leech = leeching.add(slowly).await.unwrap();
    until(&mut leech, |stats| {
        matches!(stats.trackers[..], [Tracker { state: TrackerState::Answered { peers: 0, .. }, .. }])
    })
    .await;
    assert_eq!(leech.stats().peers, 0);

    // The one that has it all asks who is there as well, is told of the first, and goes
    // to it: which is how it comes, where the first could not have been come to.
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    let stats = until(&mut leech, |stats| stats.downloaded > 0 && stats.peers == 1).await;
    assert!(stats.left > 0);
    let peers = leech.peers().await.unwrap();
    let [peer] = &peers[..] else { panic!("{peers:?}") };
    assert_eq!((peer.we_went, peer.id), (false, seeding.peer_id()));
    let peers = seed.peers().await.unwrap();
    let [peer] = &peers[..] else { panic!("{peers:?}") };
    assert_eq!((peer.addr.port(), peer.we_went, peer.id), (leeching.port(), true, leeching.peer_id()));

    // All of it is here; and the two, wanting nothing of each other, part. Told of the
    // other again, by whoever likes, the one that had it all does not go back to it.
    leech.set_limits(SpeedLimits::default());
    whole(&mut leech).await;
    until(&mut leech, |stats| stats.peers == 0).await;
    until(&mut seed, |stats| stats.peers == 0).await;
    seed.add_peers(vec![([127, 0, 0, 1], leeching.port()).into()]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((seed.stats().peers, seed.stats().known, leech.stats().peers), (0, 0, 0));
    // Of the two it was the one with nothing left that asked its tracker for fewer.
    let asked: Vec<(u16, u64)> = swarms.lock().unwrap().told.iter().map(|told| (told.port, told.left)).collect();
    assert!(asked.contains(&(seeding.port(), 0)) && asked.contains(&(leeching.port(), 2 * 1024 * 1024)), "{asked:?}");
    leech.stop().await;
    same(&seed_dir.join("files/gone-to"), &leech_dir.join("files/gone-to"), &files);
    seed.stop().await;
    for dir in [seed_dir, leech_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_that_finds_nobody_is_given_a_tracker_while_it_runs_and_finds_them_through_it() {
    let (seed_dir, leech_dir) = (scratch("trackers-seed"), scratch("trackers-leech"));
    let (first, swarms) = http_tracker().await;
    let (second, others) = udp_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(300_001, 7))];
    // The torrent names no tracker: the one that has it says itself to one all the same.
    let torrent = make(&seed_dir.join("files"), "found", &files, 32 * 1024, &[]);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    assert_eq!(seed.announce().await, Err("the torrent has no trackers".to_owned()));
    assert_eq!(seed.add_trackers(vec![vec![first.clone()]]).await, Ok(1));
    until(&mut seed, |stats| {
        matches!(stats.trackers[..], [Tracker { tier: 0, state: TrackerState::Answered { .. }, .. }])
    })
    .await;

    // The other knows of nobody, and nothing comes of it.
    let leeching = client().await;
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    assert!(leech.stats().trackers.is_empty());
    // What is no address of a tracker is not taken, nor anything named with it.
    let not_one = leech.add_trackers(vec![vec![second.clone()], vec!["tracker.example".to_owned()]]).await;
    assert_eq!(not_one, Err("tracker.example is not the address of a tracker".to_owned()));
    assert!(leech.stats().trackers.is_empty());
    // Given one that knows of nobody, it says itself to it; given the other, in a tier
    // of its own, it finds the first client through it and takes it all. One it has
    // already is not taken twice.
    assert_eq!(leech.add_trackers(vec![vec![second.clone()]]).await, Ok(1));
    until(&mut leech, |stats| matches!(stats.trackers[0].state, TrackerState::Answered { peers: 0, .. })).await;
    assert_eq!(leech.add_trackers(vec![vec![second.clone()], vec![first.clone()]]).await, Ok(1));
    assert_eq!(leech.add_trackers(vec![vec![first.clone(), second.clone()]]).await, Ok(0));
    whole(&mut leech).await;
    let answered = |tracker: &Tracker| matches!(tracker.state, TrackerState::Answered { .. });
    let stats = until(&mut leech, |stats| stats.trackers.iter().all(answered)).await;
    let tiers: Vec<(&str, usize)> = stats.trackers.iter().map(|tracker| (tracker.url.as_str(), tracker.tier)).collect();
    assert_eq!(tiers, [(second.as_str(), 0), (first.as_str(), 1)]);
    // Asked by hand, they are asked when they may be, which is not yet: nothing more
    // is said to either for it.
    let said = |swarms: &Arc<Mutex<Swarms>>, port: u16| -> Vec<String> {
        let told = swarms.lock().unwrap().told.clone();
        told.into_iter().filter(|told| told.port == port).map(|told| told.event).collect()
    };
    // Both were told it started, and that it was whole when it became so.
    let both_know = async {
        let whole = ["started".to_owned(), "completed".to_owned()];
        while said(&swarms, leeching.port()) != whole || said(&others, leeching.port()) != whole {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(LONG, both_know).await.expect("in a minute");
    let before = (said(&swarms, leeching.port()), said(&others, leeching.port()));
    assert_eq!(leech.announce().await, Ok(2));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((said(&swarms, leeching.port()), said(&others, leeching.port())), before);

    // One taken away is told the torrent is leaving it, and is asked no more; the
    // other is not told so until the torrent stops.
    assert_eq!(leech.remove_trackers(vec![first.clone(), "http://nobody.example/".to_owned()]).await, Ok(1));
    let stats = leech.stats();
    assert_eq!(stats.trackers.iter().map(|tracker| tracker.url.as_str()).collect::<Vec<_>>(), [second.as_str()]);
    let gone = async {
        while said(&swarms, leeching.port()).last().map(String::as_str) != Some("stopped") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(LONG, gone).await.expect("in a minute");
    assert_ne!(said(&others, leeching.port()).last().map(String::as_str), Some("stopped"));
    let port = leeching.port();
    leech.stop().await;
    assert_eq!(said(&others, port).last().map(String::as_str), Some("stopped"));
    assert_eq!(said(&swarms, port).iter().filter(|event| *event == "stopped").count(), 1);
    // What was written is all in the files once the torrent has stopped.
    same(&seed_dir.join("files/found"), &leech_dir.join("files/found"), &files);
    seed.stop().await;
    for dir in [seed_dir, leech_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_are_read_again_when_that_is_asked_and_what_something_else_spoiled_is_fetched_again() {
    let (seed_dir, leech_dir) = (scratch("again-seed"), scratch("again-leech"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(300_000, 81)), (&["two.bin"], bytes(200_001, 82))];
    let size = 500_001;
    let torrent = make(&seed_dir.join("files"), "again", &files, 32_768, &[]);
    let with = async || {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        started(Config { listen, torrent, ..Config::default() }).await
    };
    let seeding = with().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let leeching = with().await;
    let peers = vec![([127, 0, 0, 1], seeding.port()).into()];
    let mut leech = leeching.add(Add { peers, ..adding(&torrent, &leech_dir, Start::Journal) }).await.unwrap();
    whole(&mut leech).await;
    let pieces = leech.stats().pieces;
    assert_eq!((pieces, leech.stats().downloaded), (16, size));
    // The one that had the files had them read when it was added, by nobody's asking,
    // and all of them were found; the other was begun from what was written down, and
    // has had no reading.
    let found = seed.stats().check.expect("its files were read");
    assert_eq!(
        (found.asked, found.pieces, found.good, found.found, found.lost, found.hashed),
        (false, 16, 16, 16, 0, size)
    );
    assert_eq!(leech.stats().check, None);

    // Read again with nothing amiss: it is all here still, and what it is, is known
    // all the while. What it had fetched, it has fetched still.
    leech.recheck().await.unwrap();
    assert!(leech.stats().described);
    timeout(LONG, leech.checked()).await.expect("in a minute").expect("no stop");
    let stats = until(&mut leech, |stats| stats.finished).await;
    assert_eq!((stats.have, stats.left, stats.downloaded, stats.peers), (pieces, 0, size, 0));
    let nothing = stats.check.expect("its files were read");
    assert_eq!((nothing.asked, nothing.good, nothing.lost, nothing.found), (true, 16, 0, 0));
    assert!(nothing.lost_files.is_empty());
    assert!(leech.files().await.unwrap().iter().all(|file| file.here > 0));

    // Something else has had its hands on the files: some bytes in the middle of the
    // first are others, and the second is gone. Nothing says so until it is asked.
    let at = |name: &str| leech_dir.join("files/again").join(name);
    let mut spoiled = fs::read(at("one.bin")).unwrap();
    spoiled[100_000..100_010].iter_mut().for_each(|byte| *byte = !*byte);
    fs::write(at("one.bin"), &spoiled).unwrap();
    fs::remove_file(at("two.bin")).unwrap();
    assert!(leech.stats().finished);
    // Asked, it finds the piece those bytes are in not to be here, nor any piece the
    // second file has a byte of; and goes back for them to the one it had them from.
    leech.recheck().await.unwrap();
    timeout(LONG, leech.checked()).await.expect("in a minute").expect("no stop");
    whole(&mut leech).await;
    let again = 32_768 + (size - 9 * 32_768);
    let stats = leech.stats();
    // What the reading came to is said, and said still when all is here again: the
    // pieces that were lost, and how much of each file is in them. The piece the two
    // files share is lost to both.
    let lost = stats.check.clone().expect("its files were read");
    assert_eq!((lost.asked, lost.good, lost.lost, lost.lost_bytes, lost.found), (true, 8, 8, again, 0));
    assert_eq!(lost.lost_files, [(0, 32_768 + (300_000 - 9 * 32_768)), (1, 200_001)]);
    assert_eq!((stats.have, stats.left, stats.downloaded, stats.wasted), (pieces, 0, size + again, 0));
    until(&mut seed, |stats| stats.uploaded == size + again).await;
    leech.stop().await;
    same(&seed_dir.join("files/again"), &leech_dir.join("files/again"), &files);

    // Taken up again, it is as the last reading left it, and that is believed.
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    whole(&mut leech).await;
    assert_eq!((leech.stats().have, leech.stats().downloaded), (pieces, 0));
    leech.stop().await;
    seed.stop().await;
    leeching.close().await;
    seeding.close().await;
    for dir in [seed_dir, leech_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_files_of_a_torrent_are_taken_to_another_folder_and_given_and_read_again_from_there() {
    let (seed_dir, leech_dir) = (scratch("move-seed"), scratch("move-leech"));
    let files: Vec<(&[&str], Vec<u8>)> =
        vec![(&["one.bin"], bytes(300_000, 91)), (&["sub", "two.bin"], bytes(200_001, 92))];
    let torrent = make(&seed_dir.join("files"), "moved", &files, 32_768, &[]);
    let with = async || {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        started(Config { listen, torrent, ..Config::default() }).await
    };
    let seeding = with().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let pieces = seed.stats().pieces;

    // Not to where something is in the way, which is not written over; nor to where
    // its journal would be among its files. It stays where it is, all of it.
    let (was, other) = (seed_dir.join("files/moved"), seed_dir.join("other"));
    fs::create_dir_all(other.join("moved/sub")).unwrap();
    fs::write(other.join("moved/sub/two.bin"), b"somebody's").unwrap();
    let in_the_way = seed.move_to(&other).await.unwrap_err();
    assert!(in_the_way.contains("in the way"), "{in_the_way}");
    assert!(seed.move_to(&seed_dir).await.unwrap_err().contains("journals"));
    assert!(was.join("one.bin").exists() && !other.join("moved/one.bin").exists());
    assert_eq!(fs::read(other.join("moved/sub/two.bin")).unwrap(), b"somebody's");
    fs::remove_dir_all(&other).unwrap();

    // To where nothing is: they are there, and not where they were. With no move
    // under way there was none to give up, and the one asked for after is not.
    seed.give_up_move().await;
    assert_eq!(seed.move_to(&other).await, Ok(Vec::new()));
    assert!(!was.exists() && seed_dir.join("files").exists());
    // And once they are, no move is said to be under way.
    until(&mut seed, |stats| stats.moved.is_none()).await;
    // And to where they are, by another name for it, is nothing to do.
    assert_eq!(seed.move_to(other.join("../other")).await, Ok(Vec::new()));
    assert!(other.join("moved/one.bin").exists());
    same(&other.join("moved"), &other.join("moved"), &files);

    // It is given from where it is now, and read again from there when that is asked.
    let leeching = with().await;
    let peers = vec![([127, 0, 0, 1], seeding.port()).into()];
    let mut leech = leeching.add(Add { peers, ..adding(&torrent, &leech_dir, Start::Journal) }).await.unwrap();
    whole(&mut leech).await;
    seed.recheck().await.unwrap();
    timeout(LONG, seed.checked()).await.expect("in a minute").expect("no stop");
    let stats = until(&mut seed, |stats| stats.finished).await;
    assert_eq!((stats.have, stats.error), (pieces, None));
    assert!(!was.exists());

    // One that is coming is moved as well, and what comes after is written there.
    leech.stop().await;
    seed.stop().await;
    same(&other.join("moved"), &leech_dir.join("files/moved"), &files);
    leeching.close().await;
    seeding.close().await;
    for dir in [seed_dir, leech_dir] {
        let _ = fs::remove_dir_all(dir);
    }
}

/// The files of a torrent as a web server has them: each by where it is asked for.
fn served(name: &str, files: &[(&[&str], Vec<u8>)]) -> Vec<(String, Vec<u8>)> {
    files.iter().map(|(path, content)| (format!("/{name}/{}", path.join("/")), content.clone())).collect()
}

fn in_chunks(body: &[u8]) -> Vec<u8> {
    let mut chunks = Vec::new();
    for chunk in body.chunks(1000) {
        chunks.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        chunks.extend_from_slice(chunk);
        chunks.extend_from_slice(b"\r\n");
    }
    chunks.extend_from_slice(b"0\r\n\r\n");
    chunks
}

/// A web server on this machine that has these files, in memory: their names need not
/// be ones this machine can write. What it was asked is kept: the path as it was asked,
/// and the bytes, the first and the last.
async fn web_server(files: Vec<(String, Vec<u8>)>, gives: Gives) -> (u16, Arc<Mutex<Vec<(String, u64, u64)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = asked.clone();
    let files = Arc::new(files);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (files, asked) = (files.clone(), asked.clone());
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                // One asking after another on the one connection, for as long as it is kept.
                loop {
                    let end = loop {
                        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                            break end + 4;
                        }
                        let mut some = [0; 4096];
                        match stream.read(&mut some).await {
                            Ok(read) if read > 0 => bytes.extend_from_slice(&some[..read]),
                            _ => return,
                        }
                    };
                    let request = String::from_utf8(bytes.drain(..end).collect()).unwrap();
                    let path = request.split(' ').nth(1).unwrap().to_owned();
                    let range = request.lines().find_map(|line| line.strip_prefix("Range: bytes=")).unwrap();
                    let (first, last) = range.split_once('-').unwrap();
                    let (first, last): (u64, u64) = (first.parse().unwrap(), last.parse().unwrap());
                    asked.lock().unwrap().push((path.clone(), first, last));
                    let at = unpercent(path.split('?').next().unwrap());
                    let Some((_, file)) = files.iter().find(|(name, _)| name.as_bytes() == at) else {
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                        continue;
                    };
                    let mut part = file[first as usize..=last as usize].to_vec();
                    let said = format!("Content-Range: bytes {first}-{last}/{}\r\n", file.len());
                    let answer = match gives {
                        // Not the whole of where it is, but what is not the same as
                        // where it was asked: the server, and the path from the top.
                        Gives::Elsewhere(port) => format!(
                            "HTTP/1.1 302 Found\r\nLocation: //127.0.0.1:{port}{path}\r\nContent-Length: 0\r\n\r\n"
                        )
                        .into_bytes(),
                        Gives::Whole => {
                            let early = "HTTP/1.1 103 Early Hints\r\nLink: </style.css>; rel=preload\r\n\r\n";
                            let head = format!("{early}HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", file.len());
                            [head.into_bytes(), file.clone()].concat()
                        }
                        Gives::WholeInChunks => {
                            let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
                            [head, in_chunks(file)].concat()
                        }
                        Gives::Chunks => {
                            let head =
                                format!("HTTP/1.1 206 Partial Content\r\n{said}Transfer-Encoding: chunked\r\n\r\n");
                            [head.into_bytes(), in_chunks(&part)].concat()
                        }
                        Gives::Parts | Gives::Lies => {
                            if gives == Gives::Lies {
                                part.iter_mut().for_each(|byte| *byte ^= 0x55);
                            }
                            let head =
                                format!("HTTP/1.1 206 Partial Content\r\n{said}Content-Length: {}\r\n\r\n", part.len());
                            [head.into_bytes(), part].concat()
                        }
                    };
                    if stream.write_all(&answer).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, kept)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_nobody_has_comes_from_a_web_server_that_has_its_files() {
    // One of the files is called what not every machine can call a file: the server has
    // it by that name all the same, and it is written here by one that is safe.
    let files: Vec<(&[&str], Vec<u8>)> = vec![
        (&["disc 1", "01 – a&b?.bin"], bytes(700_001, 31)),
        (&["nothing.txt"], Vec::new()),
        (&["читай меня.txt"], bytes(90_000, 32)),
    ];
    let torrent = described("Тихий час", &files, 32 * 1024, &[], false);
    let blocks = (790_001 / 16_384) + 1;

    // A server that gives parts, one that gives them in chunks, and one that says the
    // files are at another: the torrent is all there each time, from nobody else, with
    // nothing asked for twice, and in fewer askings than blocks.
    let (parts, _) = web_server(served("Тихий час", &files), Gives::Parts).await;
    for (gives, name) in
        [(Gives::Parts, "web-parts"), (Gives::Chunks, "web-chunks"), (Gives::Elsewhere(parts), "web-moved")]
    {
        let dir = scratch(name);
        let (port, asked) = web_server(served("Тихий час", &files), gives).await;
        let leeching = client().await;
        let from = Add { web_seeds: vec![format!("http://127.0.0.1:{port}")], ..adding(&torrent, &dir, Start::Check) };
        let mut leech = leeching.add(from).await.unwrap();
        whole(&mut leech).await;
        let stats = until(&mut leech, |stats| stats.web_seeds == 0).await;
        assert_eq!((stats.wasted, stats.peers, stats.left), (0, 0, 0), "{name}");
        let asked = asked.lock().unwrap().clone();
        assert!(!asked.is_empty() && asked.len() < blocks, "{name}: {}", asked.len());
        // By the names the torrent has, written as an address has them; and never for
        // the file there is nothing of.
        let folder = "/%D0%A2%D0%B8%D1%85%D0%B8%D0%B9%20%D1%87%D0%B0%D1%81";
        let first = format!("{folder}/disc%201/01%20%E2%80%93%20a%26b%3F.bin");
        let last = format!("{folder}/%D1%87%D0%B8%D1%82%D0%B0%D0%B9%20%D0%BC%D0%B5%D0%BD%D1%8F.txt");
        assert!(asked.iter().all(|(path, ..)| *path == first || *path == last), "{name}: {asked:?}");
        assert!(asked.iter().any(|(path, ..)| *path == last), "{name}");
        leech.stop().await;
        // Each file is here as the torrent has it, under a name that is safe to write:
        // which for one of them is not the name the server knows it by.
        for (path, content) in &files {
            let here = path.iter().fold(dir.join("files/Тихий час"), |at, part| at.join(sanitise(part)));
            assert!(fs::read(&here).unwrap() == *content, "{name}: {here:?}");
        }
        assert!(dir.join("files/Тихий час/disc 1/01 – a&b_.bin").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    // A server that gives the whole of what it has whatever is asked, which is of use
    // for what is asked for from the start: and what it has goes on past the torrent's
    // file, so that the start is all that is taken of it. Its seed is one that asks with
    // a word of its own, which is asked with after the file's address.
    let small: Vec<(&[&str], Vec<u8>)> = vec![(&["small.bin"], bytes(10_000, 33))];
    let torrent = described("small", &small, 32 * 1024, &[], false);
    let longer = vec![("/small/small.bin".to_owned(), [small[0].1.clone(), bytes(9_000, 34)].concat())];
    for (gives, name) in [(Gives::Whole, "web-whole"), (Gives::WholeInChunks, "web-whole-chunks")] {
        let dir = scratch(name);
        let (port, asked) = web_server(longer.clone(), gives).await;
        let leeching = client().await;
        let seed = format!("http://127.0.0.1:{port}/?key=1");
        let mut leech =
            leeching.add(Add { web_seeds: vec![seed], ..adding(&torrent, &dir, Start::Check) }).await.unwrap();
        whole(&mut leech).await;
        leech.stop().await;
        assert!(fs::read(dir.join("files/small/small.bin")).unwrap() == small[0].1, "{name}");
        assert_eq!(asked.lock().unwrap().as_slice(), [("/small/small.bin?key=1".to_owned(), 0, 9_999)], "{name}");
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_nobody_has_is_given_a_web_server_while_it_runs_and_one_taken_away_is_asked_no_more() {
    let dir = scratch("web-given");
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(400_000, 51))];
    let torrent = described("given", &files, 32 * 1024, &[], false);
    let (lying, asked_of_the_liar) = web_server(served("given", &files), Gives::Lies).await;
    let (true_one, asked) = web_server(served("given", &files), Gives::Parts).await;
    let (liar, good) = (format!("http://127.0.0.1:{lying}/"), format!("http://127.0.0.1:{true_one}/"));

    // It names no server and knows of nobody: nothing comes of it.
    let leeching = client().await;
    let mut leech = leeching.add(adding(&torrent, &dir, Start::Check)).await.unwrap();
    assert!(leech.stats().seeds.is_empty());
    // What no web seed is asked at is not taken, nor what was named with it.
    let not_one = leech.add_web_seeds(vec![good.clone(), "ftp://127.0.0.1/".to_owned()]).await;
    assert_eq!(not_one, Err("ftp://127.0.0.1/ is not an address a web seed is asked at".to_owned()));
    assert!(leech.stats().seeds.is_empty());

    // Given one that lies, it finds that out, and has nothing.
    assert_eq!(leech.add_web_seeds(vec![liar.clone()]).await, Ok(1));
    let stats = until(&mut leech, |stats| stats.seeds == [(liar.clone(), WebSeedState::Lied)]).await;
    assert_eq!((stats.have, stats.web_seeds), (0, 0));
    // Taken away, it is not among them; given again, it is the one it was, and one
    // that lied is not asked again for having been given twice.
    assert_eq!(leech.remove_web_seeds(vec![liar.clone(), good.clone()]).await, Ok(1));
    assert!(leech.stats().seeds.is_empty());
    assert_eq!(leech.remove_web_seeds(vec![liar.clone()]).await, Ok(0));
    // What it was asked before it was found out, it may hear a moment after: how
    // many times it was asked is counted when that is all. It is no torrent's now,
    // and is asked no more by any: the count comes to rest, or that is what is wrong.
    let mut rounds = 0;
    let so_far = loop {
        let so_far = asked_of_the_liar.lock().unwrap().len();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let asked = asked_of_the_liar.lock().unwrap();
        if asked.len() == so_far {
            break so_far;
        }
        rounds += 1;
        assert!(rounds < 25, "one that was taken away is asked still: {asked:?}");
    };
    assert!(so_far > 0);
    assert_eq!(leech.add_web_seeds(vec![liar.clone(), liar.clone()]).await, Ok(1));
    assert_eq!(leech.stats().seeds, [(liar.clone(), WebSeedState::Lied)]);

    // Given one that has the files, it takes them all from it.
    assert_eq!(leech.add_web_seeds(vec![good.clone(), liar.clone()]).await, Ok(1));
    assert_eq!(leech.stats().seeds.iter().map(|(url, _)| url.as_str()).collect::<Vec<_>>(), [&liar, &good]);
    whole(&mut leech).await;
    assert_eq!(asked_of_the_liar.lock().unwrap().len(), so_far);
    assert!(!asked.lock().unwrap().is_empty());
    leech.stop().await;
    assert!(fs::read(dir.join("files/given/a.bin")).unwrap() == files[0].1);
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_web_server_is_believed_no_more_than_a_peer_and_asked_only_where_a_torrent_may_send_us() {
    let (seed_dir, leech_dir, far_dir, open_dir) =
        (scratch("web-true"), scratch("web-lied-to"), scratch("web-far"), scratch("web-open"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(600_000, 41))];
    let torrent = make(&seed_dir.join("files"), "told", &files, 32 * 1024, &[]);
    // What the lying server has is the files; what it gives is not what they are.
    let (port, asked) = web_server(served("told", &files), Gives::Lies).await;
    let seed = format!("http://127.0.0.1:{port}/");

    // With nobody else to ask, nothing of the torrent is had: what the server gives has
    // not the hashes the torrent says, and it is not asked again.
    let leeching = client().await;
    let from = Add { web_seeds: vec![seed.clone()], ..adding(&torrent, &leech_dir, Start::Check) };
    let mut leech = leeching.add(from).await.unwrap();
    let stats = until(&mut leech, |stats| stats.wasted > 0 && stats.web_seeds == 0).await;
    // What was wrong is let go of, and does not wait for the disk for ever.
    until(&mut leech, |stats| stats.disk_waiting == 0).await;
    assert_eq!(stats.have, 0);
    let so_far = asked.lock().unwrap().len();
    assert!(so_far > 0);
    // A peer that has the torrent gives it, all of it, and the server is left alone.
    let seeding = client().await;
    let mut true_seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut true_seed).await;
    leech.add_peers(vec![([127, 0, 0, 1], seeding.port()).into()]);
    whole(&mut leech).await;
    assert_eq!(asked.lock().unwrap().len(), so_far);
    leech.stop().await;
    true_seed.stop().await;
    same(&seed_dir.join("files/told"), &leech_dir.join("files/told"), &files);

    // A client that does not believe this machine about itself asks no server on it,
    // whatever a torrent says: the server hears nothing.
    let (port, asked) = web_server(served("told", &files), Gives::Parts).await;
    let listen = "127.0.0.1:0".parse().unwrap();
    let wary = started(Config { listen, ..Config::default() }).await;
    let from = Add { web_seeds: vec![format!("http://127.0.0.1:{port}/")], ..adding(&torrent, &far_dir, Start::Check) };
    let mut kept_out = wary.add(from).await.unwrap();
    let stats = until(&mut kept_out, |stats| stats.last_parting.is_some() && stats.web_seeds == 0).await;
    assert_eq!(stats.last_parting.as_deref(), Some("it is not where a torrent may send us"));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!((kept_out.stats().have, asked.lock().unwrap().len()), (0, 0));
    kept_out.stop().await;

    // And one that hides everything between peers and itself asks no server in the
    // open: what is asked of a server says which torrent this is as well as a peer does.
    let hiding = client_hiding(Encryption::Required).await;
    let from =
        Add { web_seeds: vec![format!("http://127.0.0.1:{port}/")], ..adding(&torrent, &open_dir, Start::Check) };
    let in_the_open = hiding.add(from).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let stats = in_the_open.stats();
    assert_eq!((stats.have, stats.web_seeds, asked.lock().unwrap().len()), (0, 0, 0));
    in_the_open.stop().await;

    for dir in [seed_dir, leech_dir, far_dir, open_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_of_the_second_version_only_comes_from_a_web_server_and_not_from_one_that_lies() {
    let (made_dir, dir, lied_to_dir) = (scratch("web-v2-made"), scratch("web-v2"), scratch("web-v2-lied-to"));
    // Pieces of two blocks. A file that ends in the middle of a piece, after which
    // nothing of the torrent is until the next piece begins; one of two pieces to
    // the byte, which the next follows on; one of nothing; and one less than a piece.
    let files: Vec<(&[&str], Vec<u8>)> = vec![
        (&["a.bin"], bytes(100_000, 61)),
        (&["b.bin"], bytes(65_536, 62)),
        (&["c nothing"], Vec::new()),
        (&["d.bin"], bytes(20_000, 63)),
    ];
    let torrent = make_v2(&made_dir.join("files"), "second web", &files, 32 * 1024, &[]);
    assert!(Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info.v1_pieces.is_none());

    // All of it comes from a server that has its files, with nobody else to ask:
    // each file asked for by its name and for no more than there is of it, the one
    // of nothing not at all.
    let (port, asked) = web_server(served("second web", &files), Gives::Parts).await;
    let leeching = client().await;
    let from = Add { web_seeds: vec![format!("http://127.0.0.1:{port}/")], ..adding(&torrent, &dir, Start::Check) };
    let mut leech = leeching.add(from).await.unwrap();
    whole(&mut leech).await;
    let stats = until(&mut leech, |stats| stats.web_seeds == 0).await;
    assert_eq!((stats.wasted, stats.peers, stats.left), (0, 0, 0));
    let asked = asked.lock().unwrap().clone();
    let of = |name: &str| -> Vec<(u64, u64)> {
        asked.iter().filter(|(path, ..)| path == name).map(|(_, first, last)| (*first, *last)).collect()
    };
    // All of each, once, in however many askings: the blocks of a run are asked for
    // as they come to be wanted, and a run may be begun on before all of it is.
    for (name, length) in
        [("/second%20web/a.bin", 100_000), ("/second%20web/b.bin", 65_536), ("/second%20web/d.bin", 20_000)]
    {
        let mut ranges = of(name);
        ranges.sort();
        let end =
            ranges.iter().try_fold(0, |next, (first, last)| (*first == next && first <= last).then_some(last + 1));
        assert_eq!(end, Some(length), "{name}: {ranges:?}");
    }
    assert_eq!(asked.iter().filter(|(path, ..)| path.ends_with("nothing")).count(), 0);
    leech.stop().await;
    same(&made_dir.join("files/second web"), &dir.join("files/second web"), &files);

    // One that is given a server while it runs asks it: and what that server gives
    // is not what the files are, by the hashes of their blocks. It is asked no more,
    // nothing of it is kept, and it is not asked what any block is to hash to.
    let (port, asked) = web_server(served("second web", &files), Gives::Lies).await;
    let mut leech = leeching.add(adding(&torrent, &lied_to_dir, Start::Check)).await.unwrap();
    assert_eq!(leech.add_web_seeds(vec![format!("http://127.0.0.1:{port}/")]).await, Ok(1));
    let stats = until(&mut leech, |stats| stats.wasted > 0 && stats.web_seeds == 0).await;
    until(&mut leech, |stats| stats.disk_waiting == 0).await;
    assert_eq!((stats.have, stats.error), (0, None));
    assert!(!asked.lock().unwrap().is_empty());
    leech.stop().await;

    for dir in [made_dir, dir, lied_to_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_written_down_is_kept_when_none_of_a_torrents_files_is_there() {
    let dir = scratch("gone");
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(120_000, 81)), (&["b.bin"], bytes(30_000, 82))];
    let torrent = make(&dir.join("files"), "gone", &files, 32 * 1024, &[]);
    let one = client().await;
    let mut here = one.add(adding(&torrent, &dir, Start::Check)).await.unwrap();
    whole(&mut here).await;
    here.stop().await;
    // Its files are somewhere else, as on a disk that is not there: it is not added
    // by what was written down, nothing is made where they were, and what was
    // written down is not written over with nothing.
    let (kept, away) = (dir.join("files/gone"), dir.join("away"));
    fs::rename(&kept, &away).unwrap();
    let refused = one.add(adding(&torrent, &dir, Start::Journal)).await.err().unwrap();
    assert!(refused.to_string().contains("none of its files"), "{refused}");
    assert!(!kept.exists());
    // Nor with a link to nowhere by a file's name, as one to a disk that is not there.
    #[cfg(unix)]
    {
        fs::create_dir_all(&kept).unwrap();
        std::os::unix::fs::symlink(dir.join("nowhere"), kept.join("a.bin")).unwrap();
        let refused = one.add(adding(&torrent, &dir, Start::Journal)).await.err().unwrap();
        assert!(refused.to_string().contains("none of its files"), "{refused}");
        fs::remove_dir_all(&kept).unwrap();
    }
    // Put back, it has all of it by what was written down, with nothing read.
    fs::rename(&away, &kept).unwrap();
    let mut here = one.add(adding(&torrent, &dir, Start::Journal)).await.unwrap();
    whole(&mut here).await;
    assert!(here.stats().check.is_none() && here.stats().downloaded == 0);
    here.stop().await;
    // One of them gone, with the other there, is what it has not: as it was.
    fs::remove_file(kept.join("b.bin")).unwrap();
    let here = one.add(adding(&torrent, &dir, Start::Journal)).await.unwrap();
    let stats = here.stats();
    assert!(stats.have > 0 && stats.left > 0 && !stats.finished, "{stats:?}");
    here.stop().await;
    // Gone again, and to be read by one who says it had files there: it is not, in
    // its turn or behind it, and nothing is made where they were. A torrent of one
    // file has none either, in a folder that is there: as where a disk was.
    fs::rename(&kept, &away).unwrap();
    let had = |start| Add { had: true, ..adding(&torrent, &dir, start) };
    let refused = one.add(had(Start::Check)).await.err().unwrap();
    assert!(refused.to_string().contains("had files"), "{refused}");
    let mut here = one.add(had(Start::CheckInBackground)).await.unwrap();
    let stats = until(&mut here, |stats| stats.error.is_some()).await;
    assert!(stats.error.unwrap().contains("had files") && stats.check.is_none());
    here.stop().await;
    assert!(!kept.exists());
    let content = bytes(70_000, 83);
    let pieces: Vec<u8> = content.chunks(32 * 1024).flat_map(|piece| hash::sha1(piece).0).collect();
    let info = Item::dict([
        ("length", Item::from(content.len() as i64)),
        ("name", Item::from("alone.bin")),
        ("piece length", Item::from(32 * 1024i64)),
        ("pieces", Item::from(pieces)),
    ]);
    let alone = Item::dict([("info", info)]).encode();
    fs::write(dir.join("alone.away"), &content).unwrap();
    let refused = one.add(Add { had: true, ..adding(&alone, &dir, Start::Check) }).await.err().unwrap();
    assert!(refused.to_string().contains("had files") && !dir.join("files/alone.bin").exists(), "{refused}");
    // Each with something of it there is read as any other.
    fs::rename(dir.join("alone.away"), dir.join("files/alone.bin")).unwrap();
    let mut here = one.add(Add { had: true, ..adding(&alone, &dir, Start::CheckInBackground) }).await.unwrap();
    whole(&mut here).await;
    here.stop().await;
    // And gone for good, its files are read when that is asked: there is nothing.
    let here = one.add(adding(&torrent, &dir, Start::Check)).await.unwrap();
    assert_eq!((here.stats().have, here.stats().left), (0, 150_000));
    here.stop().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_that_has_to_do_with_nobody_is_looked_at_all_the_same() {
    let (dir, leech_dir) = (scratch("quiet"), scratch("quiet-leech"));
    let (tracker, swarms) = http_tracker().await;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(200_000, 71)), (&["b.bin"], bytes(90_000, 72))];
    let torrent = make(&dir.join("files"), "quiet", &files, 32 * 1024, &[std::slice::from_ref(&tracker)]);
    // It is here with all of it, found by reading its files, and says how each stands.
    let seeding = client().await;
    let mut seed = seeding.add(Add { quiet: true, ..adding(&torrent, &dir, Start::Check) }).await.unwrap();
    let stats = seed.stats();
    assert!(stats.finished && stats.left == 0 && stats.trackers.is_empty(), "{stats:?}");
    let here: Vec<u64> = seed.files().await.unwrap().iter().map(|file| file.here).collect();
    assert_eq!(here, vec![200_000, 90_000]);
    // One that goes to it is not answered, and its tracker has heard nothing of it;
    // nor is anything done with its trackers but to say so.
    let leeching = client().await;
    let from: Vec<SocketAddr> = vec![([127, 0, 0, 1], seeding.port()).into()];
    let alone = || Add { peers: from.clone(), trackers: Vec::new(), ..adding(&torrent, &leech_dir, Start::Journal) };
    let leech = leeching.add(alone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!((leech.stats().have, seed.stats().peers, seed.stats().uploaded), (0, 0, 0));
    assert_eq!((seed.stats().known, swarms.lock().unwrap().told.len()), (0, 0));
    // Whoever reads a file of one that has none of it is told that no more comes,
    // and is not left waiting; of one that has it, it is read.
    leech.stop().await;
    let leech = leeching.add(Add { quiet: true, ..alone() }).await.unwrap();
    let mut nothing = leech.stream(0).await.unwrap();
    let unread = timeout(LONG, nothing.read(&mut [0; 16])).await.expect("in a minute").unwrap_err();
    assert!(unread.to_string().contains("no more of it comes"), "{unread}");
    let (mut all, mut read) = (seed.stream(1).await.unwrap(), Vec::new());
    timeout(LONG, all.read_to_end(&mut read)).await.expect("in a minute").unwrap();
    assert!(read == files[1].1);
    assert!(seed.announce().await.unwrap_err().contains("nobody"));
    assert!(seed.add_trackers(vec![vec![tracker]]).await.unwrap_err().contains("nobody"));
    // Its files are read again, and taken to another folder, as any torrent's are.
    seed.recheck().await.unwrap();
    timeout(LONG, seed.checked()).await.unwrap().unwrap();
    assert!(seed.stats().finished && seed.stats().check.is_some());
    let other = dir.join("other");
    assert_eq!(seed.move_to(&other).await, Ok(Vec::new()));
    assert!(fs::read(other.join("quiet/a.bin")).unwrap() == files[0].1);
    assert!(swarms.lock().unwrap().told.is_empty() && seed.stats().peers == 0);
    // Stopped, and added to go on, it is a torrent like any other: its tracker
    // hears of it, and the other has it from this one.
    seed.stop().await;
    let going = Add { dir: other, ..adding(&torrent, &dir, Start::Journal) };
    let mut seed = seeding.add(going).await.unwrap();
    assert!(seed.stats().finished && seed.stats().trackers.len() == 1);
    // The other goes to it anew: one that was not answered is not gone to again soon.
    leech.stop().await;
    let mut leech = leeching.add(alone()).await.unwrap();
    whole(&mut leech).await;
    // And its tracker has heard of it, when it has answered.
    let answered = |stats: &Stats| matches!(stats.trackers[0].state, TrackerState::Answered { .. });
    until(&mut seed, |stats| stats.uploaded == 290_000 && answered(stats)).await;
    assert!(!swarms.lock().unwrap().told.is_empty());
    for dir in [dir, leech_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrents_files_are_read_behind_it_if_it_is_added_so() {
    let dir = scratch("check-behind");
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(300_000, 91)), (&["b.bin"], bytes(50_000, 92))];
    let torrent = make(&dir.join("files"), "behind", &files, 32 * 1024, &[]);
    // It is added, and has what is in its files when they have been read: which is
    // said as any reading of them is, with what it came to.
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &dir, Start::CheckInBackground)).await.unwrap();
    // What it is, is known from the first, and is asked without waiting for them.
    timeout(LONG, seed.described()).await.unwrap().unwrap();
    let stats = seed.stats();
    assert_eq!((stats.name.as_deref(), stats.described, stats.size), (Some("behind"), true, 350_000));
    whole(&mut seed).await;
    let stats = seed.stats();
    assert!(stats.check.is_some() && stats.checking.is_none() && stats.downloaded == 0, "{stats:?}");
    // Which of its pieces are here is said of every one of them.
    let have = seed.have().await.unwrap();
    assert!(have.all() && have.len() == stats.pieces);
    // And another has it from this one, which is a torrent like any other after.
    let leech_dir = scratch("check-behind-leech");
    let leeching = client().await;
    let from = vec![([127, 0, 0, 1], seeding.port()).into()];
    let mut leech = leeching.add(Add { peers: from, ..adding(&torrent, &leech_dir, Start::Journal) }).await.unwrap();
    whole(&mut leech).await;

    // Files that cannot be opened: of one that waits for them to be read, the
    // adding says so; of one that does not, the torrent does, and stands still.
    let other = client().await;
    let inside = |start| Add { state: dir.join("files/behind/kept"), ..adding(&torrent, &dir, start) };
    assert!(other.add(inside(Start::Check)).await.is_err());
    let mut refused = other.add(inside(Start::CheckInBackground)).await.unwrap();
    let stats = until(&mut refused, |stats| stats.error.is_some()).await;
    assert!(stats.checking.is_none() && !stats.finished, "{stats:?}");
    for dir in [dir, leech_dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_of_many_files_has_them_straight_in_the_folder_given_if_that_is_asked() {
    let (seed_dir, dir) = (scratch("own-folder-seed"), scratch("own-folder"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one", "a.bin"], bytes(100_000, 81)), (&["b.bin"], bytes(70_000, 82))];
    let torrent = make(&seed_dir.join("files"), "named", &files, 32 * 1024, &[]);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let from = vec![([127, 0, 0, 1], seeding.port()).into()];

    // The folder is the torrent's own, by a name that is not the torrent's: its
    // files are in it as the torrent has them, and no folder of its name is.
    let own = dir.join("files/as somebody calls it");
    let straight = |start| Add { dir: own.clone(), folder: Folder::Own, ..adding(&torrent, &dir, start) };
    let leeching = client().await;
    let mut leech = leeching.add(Add { peers: from, ..straight(Start::Journal) }).await.unwrap();
    whole(&mut leech).await;
    until(&mut leech, |stats| stats.disk_waiting == 0).await;
    assert!(
        fs::read(own.join("one/a.bin")).unwrap() == files[0].1 && fs::read(own.join("b.bin")).unwrap() == files[1].1
    );
    assert!(!own.join("named").exists() && !dir.join("files/named").exists());
    leech.stop().await;

    // So they are found when they are read again, with nobody to fetch them from.
    let mut leech = leeching.add(straight(Start::Check)).await.unwrap();
    whole(&mut leech).await;
    assert_eq!(leech.stats().downloaded, 0);
    // Taken to another folder they are straight in that one; and taken away, they
    // are gone from it, and the folder, which was given and not made, is not.
    let moved = dir.join("moved");
    assert_eq!(leech.move_to(&moved).await, Ok(Vec::new()));
    assert!(fs::read(moved.join("one/a.bin")).unwrap() == files[0].1 && !own.join("b.bin").exists());
    assert_eq!(leech.remove(true).await, Ok(Vec::new()));
    assert!(moved.is_dir() && fs::read_dir(&moved).unwrap().next().is_none());
    for dir in [seed_dir, dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_is_taken_away_with_what_was_kept_of_it_and_with_its_files_if_that_is_asked() {
    let (seed_dir, dir) = (scratch("remove-seed"), scratch("remove"));
    // The piece the first file ends in holds the beginning of the second, which is
    // not wanted: that much of it is kept apart, beside the journal.
    let files: Vec<(&[&str], Vec<u8>)> = vec![
        (&["one", "a.bin"], bytes(100_000, 71)),
        (&["one", "deep", "b.bin"], bytes(70_000, 72)),
        (&["c.bin"], bytes(50_000, 73)),
    ];
    let torrent = make(&seed_dir.join("files"), "taken", &files, 32 * 1024, &[]);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let from = vec![([127, 0, 0, 1], seeding.port()).into()];
    let kept = |dir: &Path| fs::read_dir(dir.join("state")).map(|kept| kept.count()).unwrap_or(0);
    let at = |name: &str| dir.join("files/taken").join(name);

    let leeching = client().await;
    let wanted = Add { files: Wanted::Only(vec![0, 2]), peers: from.clone(), ..adding(&torrent, &dir, Start::Check) };
    let mut leech = leeching.add(wanted.clone()).await.unwrap();
    whole(&mut leech).await;
    until(&mut leech, |stats| stats.disk_waiting == 0).await;
    assert!(at("one/a.bin").exists() && at("c.bin").exists() && !at("one/deep/b.bin").exists());
    assert!(kept(&dir) >= 2, "a journal, and what is kept apart");
    // Something of somebody's is beside its files, and beside its folder.
    fs::write(at("one/theirs"), b"somebody's").unwrap();
    fs::write(dir.join("files/beside"), b"somebody's").unwrap();

    // Without its files: they stay as they are, and nothing else is kept. It is one
    // never seen when it is added again, and is here all the same once its files
    // are read: what was kept apart is fetched again.
    assert_eq!(leech.remove(false).await, Ok(Vec::new()));
    assert_eq!(kept(&dir), 0);
    assert!(fs::read(at("one/a.bin")).unwrap() == files[0].1 && fs::read(at("c.bin")).unwrap() == files[2].1);
    let mut leech = leeching.add(wanted.clone()).await.unwrap();
    whole(&mut leech).await;
    // The two pieces that have something of the file that is not wanted in them.
    assert_eq!(leech.stats().downloaded, 2 * 32 * 1024);

    // With its files: they are gone, and the folders they left empty; what is
    // somebody's is where it was, and so is the folder torrents are added to. So is
    // what is there by the name of the file that was not wanted, of which the
    // torrent has nothing but what it kept apart: it is said to be there still.
    fs::create_dir_all(at("one/deep")).unwrap();
    fs::write(at("one/deep/b.bin"), b"somebody's, from before").unwrap();
    assert_eq!(leech.remove(true).await, Ok(vec![at("one/deep/b.bin")]));
    assert_eq!(kept(&dir), 0);
    assert!(!at("one/a.bin").exists() && !at("c.bin").exists());
    assert_eq!(fs::read(at("one/deep/b.bin")).unwrap(), b"somebody's, from before");
    fs::remove_dir_all(at("one/deep")).unwrap();
    assert_eq!(fs::read(at("one/theirs")).unwrap(), b"somebody's");
    assert_eq!(fs::read(dir.join("files/beside")).unwrap(), b"somebody's");

    // Added once more it has nothing, and fetches all that is wanted of it.
    let mut leech = leeching.add(wanted).await.unwrap();
    whole(&mut leech).await;
    until(&mut leech, |stats| stats.disk_waiting == 0).await;
    assert!(leech.stats().downloaded >= 150_000, "{}", leech.stats().downloaded);
    assert!(fs::read(at("one/a.bin")).unwrap() == files[0].1);
    fs::remove_file(at("one/theirs")).unwrap();
    // Its files are being taken to another folder when it is taken away, by somebody
    // who did not wait to hear of it: they are taken away from where they went.
    let moved = dir.join("moved");
    let _ = timeout(Duration::ZERO, leech.move_to(&moved)).await;
    assert_eq!(leech.remove(true).await, Ok(Vec::new()));
    assert!(!dir.join("files/taken").exists() && dir.join("files/beside").exists());
    assert!(!moved.join("taken").exists());

    // One that is not known yet has no files, and is taken away as readily.
    let hash = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info_hash;
    let link = Magnet::parse(&format!("magnet:?xt=urn:btih:{}", torrent_core::ids::to_hex(&hash.id()))).unwrap();
    let unknown = leeching.add(Add::magnet(&link, dir.join("files"), dir.join("state"))).await.unwrap();
    assert_eq!(unknown.remove(true).await, Ok(Vec::new()));
    assert!(dir.join("files/beside").exists());

    seed.stop().await;
    for dir in [seed_dir, dir] {
        fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn of_two_connections_that_cross_the_one_kept_is_the_one_the_other_side_keeps_too() {
    let (made_dir, dir) = (scratch("cross-made"), scratch("cross"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(100_000, 21))];
    let torrent = make(&made_dir.join("files"), "crossed", &files, 32 * 1024, &[]);
    let swarm = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info_hash.v1().unwrap().0;
    let shaking = |who: u8| {
        let mut ours = Vec::new();
        Handshake { reserved: Reserved::ours(false, false), info_hash: swarm, peer_id: PeerId([who; 20]) }
            .encode(&mut ours);
        ours
    };
    // A name that comes after any of ours, and one that comes before: ours begin with a dash.
    for who in *b"z!" {
        let listening = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = client_hiding(Encryption::Off).await;
        let to = Add { peers: vec![listening.local_addr().unwrap()], ..adding(&torrent, &dir, Start::Check) };
        let mut handle = client.add(to).await.unwrap();
        // The client goes to the peer, and they shake hands...
        let (stream, _) = timeout(LONG, listening.accept()).await.expect("in a minute").unwrap();
        let mut gone_to = Stranger { stream };
        let mut theirs = [0; 68];
        gone_to.stream.read_exact(&mut theirs).await.unwrap();
        gone_to.stream.write_all(&shaking(who)).await.unwrap();
        until(&mut handle, |stats| stats.peers == 1).await;
        // ...while the peer, it turns out, was coming to the client. One of the two is
        // let go by the client: the one that a peer doing as the client does lets go
        // as well, which is the one gone on by whichever has the lesser name.
        let mut came = Stranger::come(client.port()).await;
        came.stream.write_all(&shaking(who)).await.unwrap();
        let (kept, let_go) = if who == b'z' { (came, gone_to) } else { (gone_to, came) };
        timeout(LONG, let_go.let_go()).await.expect("in a minute");
        let mut kept = kept;
        if who == b'z' {
            timeout(LONG, kept.stream.read_exact(&mut theirs)).await.expect("a handshake back").unwrap();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(handle.stats().peers, 1, "{}", who as char);
        // And it is a connection still: what is said over it is heard.
        kept.say(Message::HaveNone).await;
        kept.say(Message::Choke).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(handle.stats().peers, 1, "{}", who as char);
        handle.stop().await;
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::remove_dir_all(made_dir).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn those_on_one_network_find_one_another_by_saying_what_they_have_and_say_nothing_of_a_private_torrent() {
    let dirs = ["lsd-seed", "lsd-leech", "lsd-link", "lsd-private"].map(scratch);
    let [seed_dir, leech_dir, link_dir, private_dir] = &dirs;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["a.bin"], bytes(300_001, 11))];
    let torrent = make(&seed_dir.join("files"), "near", &files, 32 * 1024, &[]);
    let open = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info_hash.v1().unwrap().0;
    let kept: Vec<(&[&str], Vec<u8>)> = vec![(&["b.bin"], bytes(100_000, 12))];
    let private = make_as(&seed_dir.join("files"), "close", &kept, 32 * 1024, &[], true);
    let close = Metainfo::from_bytes(&private, &Limits::default()).unwrap().info_hash.v1().unwrap().0;

    // The network is this machine alone.
    // All that is said on it is kept: which port said it has which torrent.
    let (network, listening) = a_network_of_this_machine().await;
    let said = Arc::new(Mutex::new(Vec::<(u16, [u8; 20])>::new()));
    tokio::spawn({
        let said = said.clone();
        async move {
            let mut packet = [0u8; 2048];
            while let Ok((length, _)) = listening.recv_from(&mut packet).await {
                if let Some(heard) = lsd::hear(&packet[..length]) {
                    said.lock().unwrap().extend(heard.hashes.iter().map(|hash| (heard.port, *hash)));
                }
            }
        }
    });
    let said_by = |port: u16| -> Vec<[u8; 20]> {
        said.lock().unwrap().iter().filter(|(by, _)| *by == port).map(|(_, hash)| *hash).collect()
    };

    // One that has only the link listens, and says nothing: it has nothing, and does
    // not know yet whether the torrent is anybody's to hear of.
    let linked = client_on(network).await;
    let bare = Magnet::parse(&format!("magnet:?xt=urn:btih:{}", torrent_core::ids::to_hex(&open))).unwrap();
    let mut link = linked.add(Add::magnet(&bare, link_dir.join("files"), link_dir.join("state"))).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(said_by(linked.port()), Vec::<[u8; 20]>::new());
    assert!(!link.stats().described);

    // One that has all of it says so; and the one with the link, hearing, goes to it,
    // asks what the torrent is, and fetches it. With no tracker and nobody told of anybody.
    let seeding = client_on(network).await;
    let mut seed = seeding.add(adding(&torrent, seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    whole(&mut link).await;
    assert_eq!(said_by(seeding.port()), [open]);

    // One that comes later says what it has come for, and the one that has all of it
    // goes to it: having everything, it could not otherwise know anybody wanted any.
    let leeching = client_on(network).await;
    let mut leech = leeching.add(adding(&torrent, leech_dir, Start::Check)).await.unwrap();
    whole(&mut leech).await;
    assert_eq!(said_by(leeching.port()), [open]);
    // All of it is had before the last of it is written: so it is waited for.
    for dir in [&leech_dir, &link_dir] {
        let written = async {
            while !files.iter().all(|(path, content)| {
                let at = path.iter().fold(dir.join("files/near"), |at, part| at.join(part));
                fs::read(at).is_ok_and(|here| here == *content)
            }) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(LONG, written).await.expect("in a minute");
    }
    same(&seed_dir.join("files/near"), &leech_dir.join("files/near"), &files);
    same(&seed_dir.join("files/near"), &link_dir.join("files/near"), &files);

    // Whoever says it has a torrent is gone to by each that has it, all of it though
    // each has...
    let stranger = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = stranger.local_addr().unwrap().port();
    let telling = on_the_network(&network);
    let tell = |hash: [u8; 20], at: u16| lsd::say(network.group, at, &[hash], "a stranger");
    telling.send_to(&tell(open, at), network.group).await.unwrap();
    let mut came = Vec::new();
    while came.len() < 3 {
        let (mut stream, _) = timeout(LONG, stranger.accept()).await.expect("in a minute").unwrap();
        let mut greeting = [0; 68];
        timeout(LONG, stream.read_exact(&mut greeting)).await.expect("a greeting").unwrap();
        let who = Handshake::decode(&greeting).unwrap().unwrap().peer_id;
        if !came.contains(&who) {
            came.push(who);
        }
    }
    for client in [&seeding, &linked, &leeching] {
        assert!(came.contains(&client.peer_id()));
    }

    // ...and not for a torrent that is its tracker's affair alone: of that one nothing
    // is said by those that have it, and nothing that is said of it is heard.
    let mut own = seeding.add(adding(&private, seed_dir, Start::Check)).await.unwrap();
    whole(&mut own).await;
    let wanting = client_on(network).await;
    let wanted = wanting.add(adding(&private, private_dir, Start::Check)).await.unwrap();
    let another = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = another.local_addr().unwrap().port();
    telling.send_to(&tell(close, at), network.group).await.unwrap();
    assert!(timeout(Duration::from_secs(3), another.accept()).await.is_err());
    assert_eq!((own.stats().peers, wanted.stats().peers, wanted.stats().have), (0, 0, 0));
    assert!(!said.lock().unwrap().iter().any(|(by, hash)| *hash == close && *by != at));

    for handle in [seed, leech, link, own, wanted] {
        handle.stop().await;
    }
    for dir in dirs {
        fs::remove_dir_all(dir).unwrap();
    }
}

/// How fast a torrent goes between two clients on one machine, where the network is no
/// limit: what is measured is the clients themselves and the disk.
/// `cargo test -p torrent-drive --release --test loopback -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "half a gibibyte written twice"]
async fn half_a_gibibyte_between_two_clients() {
    let seed_dir = scratch("fast-seed");
    let size = 512 * 1024 * 1024;
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["big.bin"], bytes(size, 5))];
    let torrent = make(&seed_dir.join("files"), "big", &files, 1024 * 1024, &[]);
    let mib = (size / (1024 * 1024)) as f64;
    // In the open, and then hidden: what the cipher costs is the difference.
    for (encryption, how) in [(Encryption::Off, "in the open"), (Encryption::Required, "hidden")] {
        let leech_dir = scratch("fast-leech");
        let seeding = client_hiding(encryption).await;
        let checking = std::time::Instant::now();
        let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
        whole(&mut seed).await;
        let checked = checking.elapsed().as_secs_f64();
        let leeching = client_hiding(encryption).await;
        let began = std::time::Instant::now();
        let mut leech = leeching
            .add(Add {
                peers: vec![([127, 0, 0, 1], seeding.port()).into()],
                ..adding(&torrent, &leech_dir, Start::Journal)
            })
            .await
            .unwrap();
        whole(&mut leech).await;
        let arrived = began.elapsed().as_secs_f64();
        leech.stop().await;
        let safe = began.elapsed().as_secs_f64();
        seed.stop().await;
        println!(
            "{how}: checked at {:.0} MiB/s; arrived at {:.0} MiB/s; safe on the disk at {:.0} MiB/s",
            mib / checked,
            mib / arrived,
            mib / safe
        );
        same(&seed_dir.join("files/big"), &leech_dir.join("files/big"), &files);
        fs::remove_dir_all(leech_dir).unwrap();
    }
    fs::remove_dir_all(seed_dir).unwrap();
}

/// The network this machine speaks to itself by, as the system calls it.
const ITSELF: &str = if cfg!(windows) {
    "Loopback Pseudo-Interface 1"
} else if cfg!(target_vendor = "apple") {
    "lo0"
} else {
    "lo"
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn where_everything_goes_by_one_network_it_does_and_while_that_is_not_there_nothing_goes_at_all() {
    // A system that will not have a socket held to a network (an old Linux, for one
    // who is nobody there) has no such rule to try.
    // Asked of the system itself, and not of what is tried: anything else that is
    // wrong with the rule is for the trying to find.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Ok(socket) = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)
        && let Err(error) = socket.bind_device(Some(ITSELF.as_bytes()))
        && error.kind() == std::io::ErrorKind::PermissionDenied
    {
        return;
    }
    assert!(torrent_drive::network(ITSELF).is_some());
    let seed_dir = scratch("one-network-seed");
    let content = bytes(2_000_000, 77);
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["only.bin"], content.clone())];
    let (tracker, swarms) = http_tracker().await;
    let torrent = make(&seed_dir.join("files"), "one-network", &files, 64 * 1024, &[&[tracker]]);
    let by = async |network: &str, transport: Transport| {
        let listen = "127.0.0.1:0".parse().unwrap();
        let torrent = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
        let only_by = Some(network.to_owned());
        let local_trackers = true;
        loop {
            let config = Config {
                listen,
                torrent: torrent.clone(),
                transport,
                only_by: only_by.clone(),
                local_trackers,
                ..Config::default()
            };
            let client = started(config).await;
            // The port may be somebody else's over UDP: then another is tried.
            if client.only_by_there() != Some(true) || transport == Transport::Tcp || client.utp() {
                break client;
            }
            client.close().await;
        }
    };
    let seeding = by(ITSELF, Transport::Both).await;
    assert_eq!(seeding.only_by_there(), Some(true));
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let mut dirs = vec![seed_dir.clone()];
    // By the one network, over TCP and over uTP: found through the tracker, which is
    // asked by that network too, and fetched whole.
    for (transport, name) in [(Transport::Tcp, "one-network-tcp"), (Transport::Utp, "one-network-utp")] {
        let leech_dir = scratch(name);
        let leeching = by(ITSELF, transport).await;
        let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
        whole(&mut leech).await;
        assert_eq!(leech.stats().downloaded, content.len() as u64, "{name}");
        leech.stop().await;
        same(&seed_dir.join("files/one-network"), &leech_dir.join("files/one-network"), &files);
        leeching.close().await;
        dirs.push(leech_dir);
    }
    // By a network that is not there: a client all the same, that goes to nobody,
    // asks no tracker, and has no port for anybody to come to.
    let told = swarms.lock().unwrap().told.len();
    let away_dir = scratch("one-network-away");
    let away = by("bs-none0", Transport::Both).await;
    assert_eq!(away.only_by_there(), Some(false));
    let peers = vec![([127, 0, 0, 1], seeding.port()).into()];
    let waiting = away.add(Add { peers, ..adding(&torrent, &away_dir, Start::Journal) }).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let stats = waiting.stats();
    assert_eq!((stats.peers, stats.downloaded, stats.have), (0, 0, 0));
    assert_eq!(swarms.lock().unwrap().told.len(), told, "no tracker is asked while the network is away");
    assert!(TcpStream::connect(("127.0.0.1", away.port())).await.is_err(), "nobody can come");
    waiting.stop().await;
    seed.stop().await;
    away.close().await;
    seeding.close().await;
    for dir in dirs.into_iter().chain([away_dir]) {
        let _ = fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_another_torrent_has_whole_is_not_fetched_and_one_as_long_that_is_other_bytes_is_not_taken_for_it() {
    let dirs = ["here-first", "here-decoy", "here-second", "here-seed", "here-link", "here-off", "here-cut", "here-in"]
        .map(scratch);
    let [first_dir, decoy_dir, second_dir, seed_dir, link_dir, off_dir, cut_dir, in_dir] = &dirs;
    let film = bytes(3 * 1024 * 1024 + 77, 501);
    // One release of it, whole; and another torrent with a file as long that is not it.
    let first_files: Vec<(&[&str], Vec<u8>)> = vec![(&["film.bin"], film.clone()), (&["notes.txt"], b"notes".to_vec())];
    let first = make(&first_dir.join("files"), "first", &first_files, 32 * 1024, &[]);
    let decoy_files: Vec<(&[&str], Vec<u8>)> = vec![(&["decoy.bin"], bytes(film.len(), 502))];
    let decoy = make(&decoy_dir.join("files"), "decoy", &decoy_files, 32 * 1024, &[]);
    // Another release of the same film: by another name, among other files, cut into
    // pieces of another length that do not begin where the file does.
    let readme = bytes(5000, 503);
    let second_files: Vec<(&[&str], Vec<u8>)> = vec![
        (&["extras", "readme.txt"], readme.clone()),
        (&["the film.bin"], film.clone()),
        (&["other.bin"], bytes(1024 * 1024, 504)),
    ];
    let piece = 16 * 1024;
    let second = described("second", &second_files, piece, &[], false);
    let pieces_all_in_the_film = (0..)
        .take_while(|nth| (nth + 1) * piece <= readme.len() + film.len())
        .filter(|nth| nth * piece >= readme.len());
    let in_the_film = pieces_all_in_the_film.count() as u32;

    let ours = client().await;
    let mut has_first = ours.add(adding(&first, first_dir, Start::Check)).await.unwrap();
    let mut has_decoy = ours.add(adding(&decoy, decoy_dir, Start::Check)).await.unwrap();
    whole(&mut has_first).await;
    whole(&mut has_decoy).await;

    // Added with nobody to ask anything of: what it has, it has from here.
    let mut has_second = ours.add(adding(&second, second_dir, Start::Journal)).await.unwrap();
    let stats = until(&mut has_second, |stats| stats.check.is_some() && stats.checking.is_none()).await;
    assert_eq!((stats.have, stats.downloaded, stats.finished), (in_the_film, 0, false));
    assert_eq!(stats.check.as_ref().map(|check| check.found), Some(in_the_film));
    let (was, is) = (first_dir.join("files/first/film.bin"), second_dir.join("files/second/the film.bin"));
    assert!(fs::read(&is).unwrap() == film && fs::read(&was).unwrap() == film);
    // Its own file, by its own name: not the other's by a second one.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_ne!(fs::metadata(&was).unwrap().ino(), fs::metadata(&is).unwrap().ino());
    }
    assert!(!second_dir.join("files/second/other.bin").exists());

    // Nothing is put where a torrent's files may not be: one whose journal would be
    // kept among them stands still for that, with nothing there for having been tried.
    let third_files: Vec<(&[&str], Vec<u8>)> =
        vec![(&["a film.bin"], film.clone()), (&["else.bin"], bytes(70_000, 505))];
    let third = described("third", &third_files, piece, &[], false);
    let among = Add { state: in_dir.join("files/state"), ..adding(&third, in_dir, Start::Journal) };
    let mut misplaced = ours.add(among).await.unwrap();
    let stats = until(&mut misplaced, |stats| stats.error.is_some()).await;
    assert!(stats.error.as_deref().is_some_and(|why| why.contains("journals are kept inside")), "{:?}", stats.error);
    assert!(!in_dir.join("files/third").exists());
    misplaced.stop().await;

    // A run that ended when the file had been put there and not read yet left that
    // written down: the next reads it, behind the torrent, and does not fetch over it.
    let state = cut_dir.join("state");
    fs::create_dir_all(cut_dir.join("files/second")).unwrap();
    fs::create_dir_all(&state).unwrap();
    fs::write(cut_dir.join("files/second/the film.bin"), &film).unwrap();
    let hash = Metainfo::from_bytes(&second, &Limits::default()).unwrap().info_hash;
    let mark = state.join(format!("{}.unread", torrent_core::ids::to_hex(&hash.v1().unwrap().0)));
    fs::write(&mark, b"").unwrap();
    let cut_short = client().await;
    let mut read_again = cut_short.add(adding(&second, cut_dir, Start::Journal)).await.unwrap();
    let stats = until(&mut read_again, |stats| stats.check.is_some() && stats.checking.is_none()).await;
    assert_eq!((stats.have, stats.downloaded), (in_the_film, 0));
    assert!(!mark.exists());
    read_again.stop().await;
    drop(cut_short);

    // The rest of it comes from one who has it, and what was here is not asked for.
    make(&seed_dir.join("files"), "second", &second_files, piece, &[]);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&second, seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    has_second.add_peers(vec![([127, 0, 0, 1], seeding.port()).into()]);
    whole(&mut has_second).await;
    let fetched = has_second.stats().downloaded;
    assert!(fetched > 0 && fetched < (film.len() / 2) as u64, "{fetched} bytes were fetched");
    // (Stopped, all it was given is in its files.)
    has_second.stop().await;
    same(&seed_dir.join("files/second"), &second_dir.join("files/second"), &second_files);
    // What the one it was taken from has is as it was: the two went their own ways.
    assert!(fs::read(&was).unwrap() == film && has_first.stats().finished);

    // One known by a link, of which it is not known what it is until a peer says: the
    // same is found when it is, before anything of it is fetched.
    let parsed = Metainfo::from_bytes(&second, &Limits::default()).unwrap();
    let hex = torrent_core::ids::to_hex(&parsed.info_hash.v1().unwrap().0);
    let link = Magnet::parse(&format!("magnet:?xt=urn:btih:{hex}")).unwrap();
    let linked = client().await;
    // (Another client has the first already: this one reads the same files, as its own.)
    let mut has_first_again = linked.add(adding(&first, first_dir, Start::Check)).await.unwrap();
    whole(&mut has_first_again).await;
    let by_link = Add {
        peers: vec![([127, 0, 0, 1], seeding.port()).into()],
        ..Add::magnet(&link, link_dir.join("files"), link_dir.join("state"))
    };
    let mut from_link = linked.add(by_link).await.unwrap();
    whole(&mut from_link).await;
    let stats = from_link.stats();
    assert_eq!(stats.check.as_ref().map(|check| check.found), Some(in_the_film));
    assert!(stats.downloaded < (film.len() / 2) as u64, "{} bytes were fetched", stats.downloaded);
    from_link.stop().await;
    same(&seed_dir.join("files/second"), &link_dir.join("files/second"), &second_files);

    // Where that is not wanted, nothing is looked for and nothing is taken.
    let listen = "127.0.0.1:0".parse().unwrap();
    let plain = started(Config { listen, here_already: false, ..Config::default() }).await;
    let mut has_first_plain = plain.add(adding(&first, first_dir, Start::Check)).await.unwrap();
    whole(&mut has_first_plain).await;
    let alone = plain.add(adding(&second, off_dir, Start::Journal)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stats = alone.stats();
    assert_eq!((stats.have, stats.check.is_none(), stats.checking), (0, true, None));
    assert!(!off_dir.join("files/second/the film.bin").exists());

    for handle in [has_first, has_decoy, seed, has_first_again, has_first_plain, alone] {
        handle.stop().await;
    }
    drop((ours, seeding, linked, plain));
    for dir in dirs {
        let _ = fs::remove_dir_all(dir);
    }
}

/// Whoever has the client keeps addresses out (`Client::keep_out`): one at such an
/// address is not gone to though the torrent is told of it, is not heard when it
/// comes, and is parted from if it is a peer already; let in again, it is a peer as
/// any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_kept_out_is_gone_to_or_heard_and_one_that_is_a_peer_is_parted_from() {
    use torrent_core::kept_out::{self, KeptOut};
    let (seed_dir, leech_dir) = (scratch("out-seed"), scratch("out-leech"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(2 * 1024 * 1024, 5))];
    let torrent = make(&seed_dir.join("files"), "stuff", &files, 64 * 1024, &[]);
    let seeding = client().await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;

    let leeching = client().await;
    let this_machine = || KeptOut::of(kept_out::range("127.0.0.0/8"));
    let (at_seed, at_leech) = (SocketAddr::from(([127, 0, 0, 1], seeding.port())), ([127, 0, 0, 1], leeching.port()));
    leeching.keep_out(this_machine());
    assert_eq!(leeching.kept_out().ranges(), 1);
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    // Each is told of the other: the one goes nowhere, and does not hear the other come.
    leech.add_peers(vec![at_seed]);
    seed.add_peers(vec![at_leech.into()]);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!((leech.stats().downloaded, leech.stats().peers, leech.stats().have), (0, 0, 0));

    // Let in, the same one is gone to; and kept out again while it gives, it is parted
    // from within the second, and nothing more comes of it.
    leech.set_limits(SpeedLimits::of(256 * 1024, 0));
    leeching.keep_out(KeptOut::default());
    leech.add_peers(vec![at_seed]);
    until(&mut leech, |stats| stats.downloaded > 0 && stats.peers == 1).await;
    leeching.keep_out(this_machine());
    let parted = until(&mut leech, |stats| stats.peers == 0).await;
    assert!(!parted.finished);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let later = leech.stats();
    assert_eq!((later.have, later.peers, later.finished), (leech.stats().have, 0, false));
    seed.add_peers(vec![at_leech.into()]);
    leech.add_peers(vec![at_seed]);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(leech.stats().peers, 0);

    leeching.keep_out(KeptOut::default());
    leech.set_limits(SpeedLimits::default());
    leech.add_peers(vec![at_seed]);
    whole(&mut leech).await;
    leech.stop().await;
    seed.stop().await;
    same(&seed_dir.join("files/stuff"), &leech_dir.join("files/stuff"), &files);
    let _ = fs::remove_dir_all(seed_dir);
    let _ = fs::remove_dir_all(leech_dir);
}

/// With a most to the peers of all the torrents together, a torrent that finds every
/// place taken goes to nobody; and one that has more peers than it, and one to spare,
/// makes room for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_places_among_the_peers_of_all_the_torrents_are_evened_out_between_those_that_want_them() {
    let dirs: Vec<PathBuf> = (0..3).map(|n| scratch(&format!("places-seed-{n}"))).collect();
    let leech_dir = scratch("places-leech");
    let first: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(4 * 1024 * 1024, 11))];
    let second: Vec<(&[&str], Vec<u8>)> = vec![(&["two.bin"], bytes(1024 * 1024, 12))];
    let mut seeds = Vec::new();
    let (mut one, mut two) = (Vec::new(), Vec::new());
    for dir in &dirs {
        one = make(&dir.join("files"), "first", &first, 64 * 1024, &[]);
        two = make(&dir.join("other").join("files"), "second", &second, 64 * 1024, &[]);
        let seeding = client().await;
        let mut seed = seeding.add(adding(&one, dir, Start::Check)).await.unwrap();
        whole(&mut seed).await;
        let mut other = seeding.add(adding(&two, &dir.join("other"), Start::Check)).await.unwrap();
        whole(&mut other).await;
        seeds.push((seeding, seed, other));
    }
    let at: Vec<SocketAddr> = seeds.iter().map(|(client, ..)| ([127, 0, 0, 1], client.port()).into()).collect();

    let trust = Trust { this_machine: true };
    let torrent = torrent_core::torrent::Config { trust, ..Default::default() };
    let listen = "127.0.0.1:0".parse().unwrap();
    let leeching = started(Config { listen, torrent, most_peers_in_all: Some(3), ..Config::default() }).await;
    // The first has every place there is, and is slow about what it fetches.
    let mut leech = leeching.add(adding(&one, &leech_dir, Start::Journal)).await.unwrap();
    leech.set_limits(SpeedLimits::of(64 * 1024, 0));
    leech.add_peers(at.clone());
    until(&mut leech, |stats| stats.peers == 3).await;
    // The second is told of two, and has a place of the first's: one, with which the
    // first has one more than it and none to spare.
    let mut other = leeching.add(adding(&two, &leech_dir.join("other"), Start::Journal)).await.unwrap();
    other.set_limits(SpeedLimits::of(64 * 1024, 0));
    other.add_peers(at[..2].to_vec());
    until(&mut other, |stats| stats.peers == 1).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!((leech.stats().peers, other.stats().peers), (2, 1));
    assert!(!leech.stats().finished && !other.stats().finished);

    other.set_limits(SpeedLimits::default());
    leech.set_limits(SpeedLimits::default());
    whole(&mut other).await;
    whole(&mut leech).await;
    leech.stop().await;
    other.stop().await;
    for (_, seed, other) in seeds {
        seed.stop().await;
        other.stop().await;
    }
    same(&dirs[0].join("files/first"), &leech_dir.join("files/first"), &first);
    same(&dirs[0].join("other/files/second"), &leech_dir.join("other/files/second"), &second);
    for dir in dirs.into_iter().chain([leech_dir]) {
        let _ = fs::remove_dir_all(dir);
    }
}

/// A client that does not say what it is: a peer knows it by no client's mark and is
/// not told what it is called, and a tracker is not told what asks it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_does_not_say_what_it_is_is_known_to_a_peer_and_a_tracker_by_no_name() {
    let (seed_dir, leech_dir) = (scratch("nameless-seed"), scratch("nameless-leech"));
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(2 * 1024 * 1024, 21))];
    // A tracker that keeps what it was asked, as it was asked.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tracker = format!("http://127.0.0.1:{}/announce", listener.local_addr().unwrap().port());
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let kept = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = vec![0; 4096];
            let length = stream.read(&mut request).await.unwrap_or(0);
            kept.lock().unwrap().push(String::from_utf8_lossy(&request[..length]).into_owned());
            let body = b"d8:intervali1800e5:peers0:e";
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(&[head.as_bytes(), body].concat()).await;
        }
    });
    let torrent = make(&seed_dir.join("files"), "stuff", &files, 64 * 1024, &[&[tracker]]);
    let trust = Trust { this_machine: true };
    let config = || Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        torrent: torrent_core::torrent::Config { trust, ..Default::default() },
        local_trackers: true,
        ..Config::default()
    };
    let seeding = started(config()).await;
    let mut seed = seeding.add(adding(&torrent, &seed_dir, Start::Check)).await.unwrap();
    whole(&mut seed).await;
    let leeching = started(Config { nameless: true, ..config() }).await;
    assert!(leeching.peer_id().client().is_none() && leeching.peer_id().0.iter().all(u8::is_ascii_alphanumeric));
    let mut leech = leeching.add(adding(&torrent, &leech_dir, Start::Journal)).await.unwrap();
    leech.set_limits(SpeedLimits::of(512 * 1024, 0));
    leech.add_peers(vec![([127, 0, 0, 1], seeding.port()).into()]);
    until(&mut leech, |stats| stats.downloaded > 0).await;
    // Each as the other sees it: the one by its name, the other by none.
    let theirs = seed.peers().await.unwrap();
    assert_eq!(theirs.len(), 1);
    assert_eq!((theirs[0].client.as_deref(), theirs[0].id), (None, leeching.peer_id()));
    let ours = leech.peers().await.unwrap();
    assert!(ours[0].client.as_deref().is_some_and(|called| called.starts_with("BitSpring")), "{:?}", ours[0].client);
    leech.set_limits(SpeedLimits::default());
    whole(&mut leech).await;
    leech.stop().await;
    seed.stop().await;
    let asked = asked.lock().unwrap().clone();
    let (named, unnamed): (Vec<&String>, Vec<&String>) =
        asked.iter().partition(|request| request.contains("User-Agent:"));
    assert!(!named.is_empty() && !unnamed.is_empty(), "{asked:?}");
    // (Asked how the swarm stands, neither says who it is at all.)
    let says_who = |request: &&&String| request.contains("peer_id=");
    assert!(named.iter().filter(says_who).all(|request| request.contains("peer_id=-BS")), "{named:?}");
    assert!(unnamed.iter().all(|request| !request.contains("peer_id=-BS") && !request.contains("BitSpring")));
    let _ = fs::remove_dir_all(seed_dir);
    let _ = fs::remove_dir_all(leech_dir);
}

/// One that has everything and shows it a piece at a time (BEP 16): a peer takes it
/// for one that is getting the torrent itself, and gets all of it all the same; and
/// told that this is over, a peer is told of everything at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_shown_a_piece_at_a_time_comes_whole_and_its_giver_is_taken_for_no_seed() {
    let (seed_dir, dirs) = (scratch("piecewise-seed"), [scratch("piecewise-a"), scratch("piecewise-b")]);
    let files: Vec<(&[&str], Vec<u8>)> = vec![(&["one.bin"], bytes(2 * 1024 * 1024, 31))];
    let torrent = make(&seed_dir.join("files"), "stuff", &files, 64 * 1024, &[]);
    let seeding = client().await;
    let adding_it = Add { super_seed: true, ..adding(&torrent, &seed_dir, Start::Check) };
    let mut seed = seeding.add(adding_it).await.unwrap();
    whole(&mut seed).await;
    let at_seed: SocketAddr = ([127, 0, 0, 1], seeding.port()).into();

    // The second sets all its file will be long aside from the first of it that comes.
    let torrent_config = torrent_core::torrent::Config { trust: Trust { this_machine: true }, ..Default::default() };
    let setting_aside = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        torrent: torrent_config,
        preallocate: true,
        ..Config::default()
    };
    let (first, second) = (client().await, started(setting_aside).await);
    let mut one = first.add(adding(&torrent, &dirs[0], Start::Journal)).await.unwrap();
    one.set_limits(SpeedLimits::of(256 * 1024, 0));
    one.add_peers(vec![at_seed]);
    until(&mut one, |stats| stats.have >= 3).await;
    // It has some pieces, of one that by its word has no more than it was shown.
    let giver = one.peers().await.unwrap().into_iter().find(|peer| peer.addr == at_seed).unwrap().view.unwrap();
    assert!(!giver.seed && !giver.upload_only && giver.has < 32, "{giver:?}");
    one.set_limits(SpeedLimits::default());
    whole(&mut one).await;

    // Over: the next that comes, slow as it is, knows at once that all of it is there.
    let mut two = second.add(adding(&torrent, &dirs[1], Start::Journal)).await.unwrap();
    two.set_limits(SpeedLimits::of(128 * 1024, 0));
    one.stop().await;
    two.add_peers(vec![at_seed]);
    until(&mut two, |stats| stats.have >= 1).await;
    assert_eq!(std::fs::metadata(dirs[1].join("files/stuff/one.bin")).unwrap().len(), 2 * 1024 * 1024);
    seed.set_super_seed(false).await.unwrap();
    let wait = async {
        loop {
            let peers = two.peers().await.unwrap();
            if peers.iter().any(|peer| peer.addr == at_seed && peer.view.as_ref().is_some_and(|view| view.has == 32)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    timeout(LONG, wait).await.expect("in a minute");
    assert!(!two.stats().finished);
    two.set_limits(SpeedLimits::default());
    whole(&mut two).await;
    two.stop().await;
    seed.stop().await;
    for dir in &dirs {
        same(&seed_dir.join("files/stuff"), &dir.join("files/stuff"), &files);
    }
    for dir in dirs.into_iter().chain([seed_dir]) {
        let _ = fs::remove_dir_all(dir);
    }
}
