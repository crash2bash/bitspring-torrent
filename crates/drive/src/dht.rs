//! The node of the DHT a client has: the UDP socket at the port peers come to, and one
//! task that owns a `torrent_core::dht::Dht` and is the only one to touch it.
//!
//! Where the client has a socket over IPv6 as well there are two nodes in that task,
//! one of each DHT (BEP 32): they know nothing of one another, a torrent is looked for
//! in both, and what both found is the torrent's.
//!
//! The socket is shared with uTP (`crate::utp`), whose task reads it and hands on
//! here whatever is not uTP's. The task gives the node the packets that come and the
//! time, sends the packets the node says to send, and hands the peers it finds to the
//! torrents they are of. Nothing
//! is waited for but the socket, and that for a moment: a packet it will not take is not
//! sent, as one lost on the way would not have arrived.
//!
//! The nodes known are kept in a file between runs, with the number this node goes by:
//! begun from them, it need not ask the routers everybody asks.

use std::{
    collections::HashMap,
    fs, io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::MissedTickBehavior,
};
use torrent_core::{
    bencode::{self, Item, Limits},
    dht::{self, Dht, NodeId, Output},
    reach::Trust,
    time::Time,
};

use crate::{
    announce::{chance, unguessable},
    beat::Beat,
    net::{Net, Udp},
};

/// The nodes most begin from, when they know no others.
pub const ROUTERS: [&str; 4] = [
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "router.utorrent.com:6881",
    "dht.libtorrent.org:25401",
];

/// How a client's node of the DHT is set up.
#[derive(Debug, Clone)]
pub struct DhtConfig {
    /// Nodes to begin from, each as `host:port`. They are asked when few others are known.
    pub routers: Vec<String>,
    /// The file the nodes known are kept in between runs. Not inside a folder torrents
    /// write in.
    pub state: Option<PathBuf>,
    /// One node to an address. Off only where everything is on one machine.
    pub one_per_address: bool,
    /// Ask, and answer nothing.
    pub read_only: bool,
    /// What client the node is of is not said in what it sends: so of a client that
    /// does not say what it is ([`crate::Config::nameless`]), whatever is said here.
    pub nameless: bool,
}

impl Default for DhtConfig {
    fn default() -> DhtConfig {
        DhtConfig { routers: Vec::new(), state: None, one_per_address: true, read_only: false, nameless: false }
    }
}

pub(crate) enum Command {
    /// Look for the peers of a torrent, and with a port say we are one, there.
    Search {
        swarm: [u8; 20],
        port: Option<u16>,
    },
    /// A torrent is here no more: it is not looked for, nor is anybody told we have it.
    Forget([u8; 20]),
    /// A peer says it has a node, there.
    Node(SocketAddr),
    /// Where the routers are, their names having been looked up.
    Routers(Vec<SocketAddr>),
    /// We are seen there from outside, by one who is believed: the number the node
    /// goes by is one of that address (BEP 42).
    SeenAt(Ipv4Addr),
    Stop,
}

/// What the node found out, for a torrent.
pub(crate) enum Found {
    Peers(Vec<SocketAddr>),
    /// A search ended: so many nodes asked, so many told that we have the torrent and
    /// heard to say so.
    Searched {
        asked: usize,
        told: usize,
    },
}

/// How often the node is told the time.
const TICK: Duration = Duration::from_millis(250);
/// How often the nodes known are written down.
const SAVED_EVERY: Duration = Duration::from_secs(10 * 60);
/// For how long from each beat the node asks who is still there and who else there
/// is, where what can wait is done together ([`Beat`]): long enough to have asked
/// all it knows of, a few at a time as ever.
const KEPT_UP_FOR: Duration = Duration::from_secs(20);
/// The most nodes written down, and the most taken up from what was.
const MOST_SAVED: usize = 300;
/// The searches that may wait for the first node to be known.
const MOST_WAITING: usize = 1000;
/// How long a packet is waited with for the socket to take it.
const SENT_WITHIN: Duration = Duration::from_millis(50);
/// How long the name of a router is looked up for; and how long after none could be
/// looked up they are again, at first and at most.
const LOOKED_UP_WITHIN: Duration = Duration::from_secs(20);
const LOOKED_UP_AGAIN: Duration = Duration::from_secs(5);
const LOOKED_UP_SELDOM: Duration = Duration::from_secs(5 * 60);

/// The number this node went by another time and the nodes it knew, if they were kept.
fn kept(path: &Path) -> Option<(NodeId, Vec<SocketAddr>)> {
    if fs::metadata(path).ok()?.len() > 64 * 1024 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let document = bencode::decode(&bytes, Limits { depth: 2, items: 8 }).ok()?;
    let id = NodeId::try_from(document.root.bytes("id")?).ok()?;
    let (nodes, _) = document.root.bytes("nodes").unwrap_or_default().as_chunks::<6>();
    let at = |node: &[u8; 6]| {
        SocketAddr::from(([node[0], node[1], node[2], node[3]], u16::from_be_bytes([node[4], node[5]])))
    };
    // Those of the DHT over IPv6, of which as many again.
    let (nodes6, _) = document.root.bytes("nodes6").unwrap_or_default().as_chunks::<18>();
    let at6 = |node: &[u8; 18]| {
        let ip = <[u8; 16]>::try_from(&node[..16]).unwrap_or_default();
        SocketAddr::new(IpAddr::from(ip), u16::from_be_bytes([node[16], node[17]]))
    };
    let older = nodes.iter().take(MOST_SAVED).map(at);
    Some((id, older.chain(nodes6.iter().take(MOST_SAVED).map(at6)).collect()))
}

/// Writes down who is known, whole or not at all.
fn keep(path: &Path, id: &NodeId, nodes: &[(NodeId, SocketAddr)]) -> io::Result<()> {
    use std::io::Write;
    // So many of each kind, each kind under its own name.
    let (mut compact, mut compact6) = (Vec::new(), Vec::new());
    for (_, addr) in nodes {
        let of_its_kind = match addr.ip() {
            IpAddr::V4(ip) if compact.len() < MOST_SAVED * 6 => {
                compact.extend_from_slice(&ip.octets());
                &mut compact
            }
            IpAddr::V6(ip) if compact6.len() < MOST_SAVED * 18 => {
                compact6.extend_from_slice(&ip.octets());
                &mut compact6
            }
            _ => continue,
        };
        of_its_kind.extend_from_slice(&addr.port().to_be_bytes());
    }
    let mut kept = Item::dict([("id", Item::from(&id[..])), ("nodes", Item::from(compact))]);
    if !compact6.is_empty() {
        kept.insert("nodes6", compact6);
    }
    let bytes = kept.encode();
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    // Beside it, under a name nothing else has: no file of anybody's is in the way, or
    // is taken out of it, and two that write at once do not write the one file.
    let mut name =
        path.file_name().ok_or_else(|| io::Error::other("no file is named to keep the nodes in"))?.to_owned();
    name.push(format!(".{}-{:016x}.new", std::process::id(), chance()));
    let fresh = path.with_file_name(name);
    // Made here, or not at all: only a file this made is this one's to take away again.
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&fresh)?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all()).and_then(|()| fs::rename(&fresh, path));
    if written.is_err() {
        let _ = fs::remove_file(&fresh);
    }
    written
}

/// A client's node, as the client holds it.
pub(crate) struct Node {
    pub commands: mpsc::Sender<Command>,
    pub known: watch::Receiver<usize>,
    /// The number it goes by.
    pub id: watch::Receiver<NodeId>,
    pub task: JoinHandle<()>,
}

/// Starts a node that speaks by `socket` and is given what comes to it in `packets`.
/// `found` is given what it finds out, for the torrent it is of. With a socket over
/// IPv6 as well (`socket6`) there is a node of that DHT beside it, which is given
/// what comes to that socket in the same `packets`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn start(
    socket: Arc<Udp>,
    socket6: Option<Arc<Udp>>,
    net: Net,
    packets: mpsc::Receiver<(Vec<u8>, SocketAddr)>,
    config: DhtConfig,
    trust: Trust,
    beat: Beat,
    found: impl Fn([u8; 20], Found) + Send + 'static,
) -> io::Result<Node> {
    // The number the node goes by if it has none from another time, and what its tokens
    // and transactions are made from: with no chance to be had, there is no node.
    let made = (unguessable()?, unguessable()?);
    let (commands, coming) = mpsc::channel(1024);
    let (known_out, known) = watch::channel(0);
    // The number it went by another time, if that was kept, and the nodes it knew:
    // read before anybody is told what it goes by, so that nobody is told another.
    let was = {
        let path = config.state.clone();
        tokio::task::spawn_blocking(move || path.as_deref().and_then(kept)).await.ok().flatten()
    };
    let (goes_by, nodes) = was.unwrap_or_else(|| (made.0, Vec::new()));
    let (id_out, id) = watch::channel(goes_by);
    let made = (goes_by, made.1, nodes);
    // The names of the routers are looked up meanwhile: it may take long, or never end.
    let routers = config.routers.clone();
    let to_node = commands.clone();
    let both = socket6.is_some();
    tokio::spawn(async move {
        // Until some are found, and seldomer each time: begun with no network, there is
        // one later. And no longer than there is a node to tell.
        let mut again = LOOKED_UP_AGAIN;
        while !routers.is_empty() {
            let mut addrs = Vec::new();
            for router in &routers {
                if let Ok(Ok(found)) = tokio::time::timeout(LOOKED_UP_WITHIN, net.names(router.clone())).await {
                    // Two of each kind, where there is a node of each.
                    let (older, newer): (Vec<SocketAddr>, Vec<SocketAddr>) =
                        found.into_iter().partition(SocketAddr::is_ipv4);
                    addrs.extend(older.into_iter().take(2));
                    addrs.extend(newer.into_iter().filter(|_| both).take(2));
                }
            }
            if !addrs.is_empty() {
                let _ = to_node.send(Command::Routers(addrs)).await;
                return;
            }
            tokio::select! {
                () = to_node.closed() => return,
                () = tokio::time::sleep(again) => again = (again * 2).min(LOOKED_UP_SELDOM),
            }
        }
    });
    let sockets = (socket, socket6);
    let task = tokio::spawn(run(sockets, packets, config, (trust, beat), made, coming, (known_out, id_out), found));
    Ok(Node { commands, known, id, task })
}

/// One of the two DHTs as the task has it: its node, the socket it speaks by, and the
/// searches that wait for it to know somebody.
struct Side {
    dht: Dht,
    socket: Arc<Udp>,
    waiting: Vec<([u8; 20], Option<u16>)>,
}

impl Side {
    /// Begins looking for a torrent, or has it wait until there is somebody to ask or
    /// fewer are looked for at once. Says whether it is looked for or waits.
    fn search(&mut self, swarm: [u8; 20], port: Option<u16>, now: Time) -> bool {
        let dht = &mut self.dht;
        let begun = dht.has_whom_to_ask() && (dht.search(swarm, port, now) || dht.is_searching(&swarm));
        if let Some(known) = self.waiting.iter_mut().find(|(known, _)| *known == swarm) {
            // What was last said of it is what holds.
            known.1 = port;
        } else if !begun && self.waiting.len() < MOST_WAITING {
            self.waiting.push((swarm, port));
        } else if !begun {
            return false;
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
async fn run(
    (socket, socket6): (Arc<Udp>, Option<Arc<Udp>>),
    mut packets: mpsc::Receiver<(Vec<u8>, SocketAddr)>,
    config: DhtConfig,
    (trust, beat): (Trust, Beat),
    (id, secret, nodes): (NodeId, [u8; 20], Vec<SocketAddr>),
    mut coming: mpsc::Receiver<Command>,
    (known, goes_by): (watch::Sender<usize>, watch::Sender<NodeId>),
    found: impl Fn([u8; 20], Found),
) {
    let began = Instant::now();
    let now = || Time::from_micros(began.elapsed().as_micros() as u64);
    let (one_per_address, read_only, nameless) = (config.one_per_address, config.read_only, config.nameless);
    let side = |socket: Arc<Udp>, newer: bool| {
        let core = dht::Config { trust, one_per_address, read_only, nameless, newer };
        Side { dht: Dht::new(id, secret, core, now()), socket, waiting: Vec::new() }
    };
    // The one over IPv4 first, and the one over IPv6 where there is a socket for it:
    // by the same number, until the first is seen from outside and goes by another.
    let mut sides = vec![side(socket, false)];
    sides.extend(socket6.map(|socket| side(socket, true)));
    // A file may say anything: where it says nodes were is weighed as a stranger's word.
    for node in nodes.into_iter().filter(|node| trust.worth_going(*node, Some(node.ip()))) {
        // (Each takes those of its own kind of address and no others.)
        sides.iter_mut().for_each(|side| side.dht.add_node(node, now()));
    }

    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // What each of the two found out of a torrent the last time it was looked for:
    // how many were asked and told is said of both together.
    let mut searched: HashMap<[u8; 20], [Option<(usize, usize)>; 2]> = HashMap::new();
    let mut saved = Instant::now();
    let save = async |sides: &[Side]| {
        if let Some(path) = config.state.clone() {
            let id = *sides[0].dht.id();
            let nodes: Vec<(NodeId, SocketAddr)> = sides.iter().flat_map(|side| side.dht.nodes()).collect();
            // Not to lose what was known for a moment of knowing nobody.
            if !nodes.is_empty() {
                let _ = tokio::task::spawn_blocking(move || keep(&path, &id, &nodes)).await;
            }
        }
    };
    loop {
        tokio::select! {
            received = packets.recv() => match received {
                // Each hears what is of its own kind of address, and lets the rest lie.
                Some((packet, from)) => sides.iter_mut().for_each(|side| side.dht.packet(from, &packet, now())),
                // Nobody reads the socket any more: there is no node without it.
                None => break,
            },
            _ = tick.tick() => {
                // What it does for the sake of what it knows alone can wait, where
                // what can wait is done together: for a while from each beat.
                let resting = !beat.is_on(Instant::now(), KEPT_UP_FOR);
                for Side { dht, waiting, .. } in &mut sides {
                    dht.rest(resting);
                    dht.tick(now());
                    // Those that waited for somebody to ask, or for fewer searches at once: each
                    // waits on until it is being looked for.
                    if dht.has_whom_to_ask() {
                        waiting.retain(|(swarm, port)| !dht.search(*swarm, *port, now()) && !dht.is_searching(swarm));
                    }
                }
                if saved.elapsed() >= SAVED_EVERY {
                    saved = Instant::now();
                    save(&sides).await;
                }
                let knows: usize = sides.iter().map(|side| side.dht.len()).sum();
                known.send_if_modified(|known| std::mem::replace(known, knows) != knows);
            }
            command = coming.recv() => match command {
                None | Some(Command::Stop) => break,
                Some(Command::Search { swarm, port }) => {
                    // Looked for anew: what was found out the last time is no more.
                    searched.remove(&swarm);
                    let mut any = false;
                    for side in &mut sides {
                        any |= side.search(swarm, port, now());
                    }
                    if !any {
                        found(swarm, Found::Searched { asked: 0, told: 0 });
                    }
                }
                Some(Command::Forget(swarm)) => {
                    searched.remove(&swarm);
                    for side in &mut sides {
                        side.waiting.retain(|(known, _)| *known != swarm);
                        side.dht.give_up(&swarm);
                    }
                }
                Some(Command::Node(addr)) => sides.iter_mut().for_each(|side| side.dht.add_node(addr, now())),
                Some(Command::Routers(routers)) => {
                    for side in &mut sides {
                        side.dht.bootstrap(routers.iter().copied(), now());
                    }
                }
                // Where we are seen over IPv4, which is the first one's to go by.
                Some(Command::SeenAt(ip)) => {
                    if sides[0].dht.seen_at(ip, now()) {
                        goes_by.send_replace(*sides[0].dht.id());
                    }
                }
            },
        }
        for (which, Side { dht, socket, .. }) in sides.iter_mut().enumerate() {
            while let Some(output) = dht.poll() {
                match output {
                    // A socket takes a packet at once, or all but: it is waited on a moment
                    // and no longer. (Not tried and given up on: one just made says it is not
                    // ready until it has first been asked, and the first packet would be lost.)
                    Output::Send { to, packet } => {
                        drop(tokio::time::timeout(SENT_WITHIN, socket.send_to(&packet, to)).await)
                    }
                    Output::Peers { info_hash, peers } => found(info_hash, Found::Peers(peers)),
                    // Each says when it is done: what is said on is of both together,
                    // as far as both have come.
                    Output::Searched { info_hash, asked, told } => {
                        let both = searched.entry(info_hash).or_default();
                        both[which] = Some((asked, told));
                        let (asked, told) =
                            both.iter().flatten().fold((0, 0), |sum, one| (sum.0 + one.0, sum.1 + one.1));
                        found(info_hash, Found::Searched { asked, told });
                    }
                }
            }
        }
    }
    save(&sides).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nodes_known_are_written_down_and_taken_up_again() {
        let dir = std::env::temp_dir().join(format!("torrent-drive-test-{}-dht", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("kept").join("dht.nodes");
        assert_eq!(kept(&path), None);
        let mut nodes: Vec<(NodeId, SocketAddr)> = (0..400u16)
            .map(|which| ([7; 20], SocketAddr::from(([11, 0, (which >> 8) as u8, which as u8], 6881 + which))))
            .collect();
        // And two of the DHT over IPv6, which are kept beside them.
        let newer = |which: u16| SocketAddr::from(([0x2a00, 0x1450, 0x4001, which, 0, 0, 0, 1], 6881));
        nodes.extend([([8; 20], newer(1)), ([8; 20], newer(2))]);
        // A file that happens to be beside it is nothing to this, and is left as it is.
        let beside = path.with_extension("new");
        fs::create_dir_all(beside.parent().unwrap()).unwrap();
        fs::write(&beside, b"somebody's").unwrap();
        keep(&path, &[9; 20], &nodes).unwrap();
        keep(&path, &[9; 20], &nodes).unwrap();
        assert_eq!(fs::read(&beside).unwrap(), b"somebody's");
        assert_eq!(fs::read_dir(beside.parent().unwrap()).unwrap().count(), 2, "nothing is left lying about");
        let (id, was) = kept(&path).unwrap();
        assert_eq!((id, was.len()), ([9; 20], MOST_SAVED + 2));
        assert_eq!(was[299], SocketAddr::from(([11, 0, 1, 43], 6881 + 299)));
        assert_eq!(was[300..], [newer(1), newer(2)]);
        // What is no such file is nothing: begun from nobody, by another number.
        for rubbish in [&b""[..], b"hello", b"d2:id3:abce", b"le"] {
            fs::write(&path, rubbish).unwrap();
            assert_eq!(kept(&path), None);
        }
        fs::write(&path, vec![b'x'; 70_000]).unwrap();
        assert_eq!(kept(&path), None);
        assert_ne!(unguessable().unwrap(), unguessable().unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_node_says_what_it_goes_by_from_the_first_and_goes_by_a_number_of_where_it_is_seen() {
        use torrent_core::dht::number::goes_by;
        let dir = std::env::temp_dir().join(format!("torrent-drive-test-{}-dht-number", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let state = dir.join("dht.nodes");
        // It went by a number another time, and knew nobody: nothing is sent anywhere.
        fs::create_dir_all(&dir).unwrap();
        keep(&state, &[9; 20], &[]).unwrap();
        let seen = Ipv4Addr::new(84, 124, 73, 14);
        assert!(!goes_by(&[9; 20], seen.into()));
        let socket = Arc::new(Udp::of(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap()));
        let (_packets, coming) = mpsc::channel(8);
        let config = DhtConfig { state: Some(state), ..DhtConfig::default() };
        let mut node =
            start(socket, None, Net::default(), coming, config, Trust::default(), Beat::default(), |_, _| {})
                .await
                .unwrap();
        // The number that was kept, and not one made by chance meanwhile.
        assert_eq!(*node.id.borrow_and_update(), [9; 20]);
        // On this machine it is seen by nobody outside; at an address of the
        // internet it is, and goes by a number of that address from then.
        node.commands.send(Command::SeenAt(Ipv4Addr::LOCALHOST)).await.unwrap();
        node.commands.send(Command::SeenAt(seen)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(60), node.id.changed()).await.expect("in a minute").unwrap();
        let id = *node.id.borrow_and_update();
        assert!(goes_by(&id, seen.into()), "{id:?}");
        // Told again, it is who it is.
        node.commands.send(Command::SeenAt(seen)).await.unwrap();
        node.commands.send(Command::Stop).await.unwrap();
        (&mut node.task).await.unwrap();
        assert_eq!(*node.id.borrow(), id);
        fs::remove_dir_all(dir).unwrap();
    }
}
