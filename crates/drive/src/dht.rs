//! The node of the DHT a client has: one UDP socket, at the port peers come to, and one
//! task that owns a `torrent_core::dht::Dht` and is the only one to touch it.
//!
//! The task gives the node the packets that come and the time, sends the packets the
//! node says to send, and hands the peers it finds to the torrents they are of. Nothing
//! is waited for but the socket, and that for a moment: a packet it will not take is not
//! sent, as one lost on the way would not have arrived.
//!
//! The nodes known are kept in a file between runs, with the number this node goes by:
//! begun from them, it need not ask the routers everybody asks.

use std::{
    fs, io,
    net::{SocketAddr, SocketAddrV4},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use tokio::{
    net::UdpSocket,
    sync::{mpsc, watch},
    task::JoinHandle,
    time::MissedTickBehavior,
};
use torrent_core::{
    bencode::{self, Item, Limits},
    dht::{self, Dht, NodeId, Output, krpc::LONGEST_PACKET},
    reach::Trust,
    time::Time,
};

use crate::announce::chance;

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
}

impl Default for DhtConfig {
    fn default() -> DhtConfig {
        DhtConfig { routers: Vec::new(), state: None, one_per_address: true, read_only: false }
    }
}

pub(crate) enum Command {
    /// Look for the peers of a torrent, and with a port say we are one, there.
    Search {
        swarm: [u8; 20],
        port: Option<u16>,
    },
    /// A peer says it has a node, there.
    Node(SocketAddr),
    /// Where the routers are, their names having been looked up.
    Routers(Vec<SocketAddr>),
    Stop,
}

/// What the node found out, for a torrent.
pub(crate) enum Found {
    Peers(Vec<SocketAddr>),
    /// A search ended: so many nodes asked, so many told that we have the torrent.
    Searched {
        asked: usize,
        told: usize,
    },
}

/// How often the node is told the time.
const TICK: Duration = Duration::from_millis(250);
/// How often the nodes known are written down.
const SAVED_EVERY: Duration = Duration::from_secs(10 * 60);
/// The most nodes written down, and the most taken up from what was.
const MOST_SAVED: usize = 300;
/// The searches that may wait for the first node to be known.
const MOST_WAITING: usize = 1000;
/// How long a packet is waited with for the socket to take it.
const SENT_WITHIN: Duration = Duration::from_millis(50);
/// How long the name of a router is looked up for.
const LOOKED_UP_WITHIN: Duration = Duration::from_secs(20);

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
    Some((id, nodes.iter().take(MOST_SAVED).map(at).collect()))
}

/// Writes down who is known, whole or not at all.
fn keep(path: &Path, id: &NodeId, nodes: &[(NodeId, SocketAddrV4)]) -> io::Result<()> {
    use std::io::Write;
    let mut compact = Vec::with_capacity(nodes.len().min(MOST_SAVED) * 6);
    for (_, addr) in nodes.iter().take(MOST_SAVED) {
        compact.extend_from_slice(&addr.ip().octets());
        compact.extend_from_slice(&addr.port().to_be_bytes());
    }
    let bytes = Item::dict([("id", Item::from(&id[..])), ("nodes", Item::from(compact))]).encode();
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let fresh = path.with_extension("new");
    let _ = fs::remove_file(&fresh);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&fresh)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&fresh, path)
}

fn made_up() -> [u8; 20] {
    let mut out = [0; 20];
    for part in out.chunks_mut(8) {
        part.copy_from_slice(&chance().to_le_bytes()[..part.len()]);
    }
    out
}

/// A client's node, as the client holds it.
pub(crate) struct Node {
    pub commands: mpsc::Sender<Command>,
    pub known: watch::Receiver<usize>,
    pub task: JoinHandle<()>,
}

/// Starts a node at `listen`. `found` is given what it finds out, for the torrent it is of.
pub(crate) async fn start(
    listen: SocketAddr,
    config: DhtConfig,
    trust: Trust,
    found: impl Fn([u8; 20], Found) + Send + 'static,
) -> io::Result<Node> {
    let socket = UdpSocket::bind(listen).await?;
    let (commands, coming) = mpsc::channel(1024);
    let (known_out, known) = watch::channel(0);
    // The names of the routers are looked up meanwhile: it may take long, or never end.
    let routers = config.routers.clone();
    let to_node = commands.clone();
    tokio::spawn(async move {
        let mut addrs = Vec::new();
        for router in routers {
            if let Ok(Ok(found)) = tokio::time::timeout(LOOKED_UP_WITHIN, tokio::net::lookup_host(router)).await {
                addrs.extend(found.filter(SocketAddr::is_ipv4).take(2));
            }
        }
        if !addrs.is_empty() {
            let _ = to_node.send(Command::Routers(addrs)).await;
        }
    });
    let task = tokio::spawn(run(socket, config, trust, coming, known_out, found));
    Ok(Node { commands, known, task })
}

async fn run(
    socket: UdpSocket,
    config: DhtConfig,
    trust: Trust,
    mut coming: mpsc::Receiver<Command>,
    known: watch::Sender<usize>,
    found: impl Fn([u8; 20], Found),
) {
    let began = Instant::now();
    let now = || Time::from_micros(began.elapsed().as_micros() as u64);
    let was = {
        let path = config.state.clone();
        tokio::task::spawn_blocking(move || path.as_deref().and_then(kept)).await.ok().flatten()
    };
    let (id, nodes) = was.unwrap_or_else(|| (made_up(), Vec::new()));
    let core =
        dht::Config { trust, one_per_address: config.one_per_address, read_only: config.read_only, secret: made_up() };
    let mut dht = Dht::new(id, core, now());
    // A file may say anything: where it says nodes were is weighed as a stranger's word.
    for node in nodes.into_iter().filter(|node| trust.worth_going(*node, Some(node.ip()))) {
        dht.add_node(node, now());
    }

    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut packet = vec![0u8; LONGEST_PACKET + 1];
    let mut waiting: Vec<([u8; 20], Option<u16>)> = Vec::new();
    let mut saved = Instant::now();
    let save = async |dht: &Dht| {
        if let Some(path) = config.state.clone() {
            let (id, nodes) = (*dht.id(), dht.nodes());
            // Not to lose what was known for a moment of knowing nobody.
            if !nodes.is_empty() {
                let _ = tokio::task::spawn_blocking(move || keep(&path, &id, &nodes)).await;
            }
        }
    };
    loop {
        tokio::select! {
            received = socket.recv_from(&mut packet) => match received {
                Ok((length, from)) if length <= LONGEST_PACKET => dht.packet(from, &packet[..length], now()),
                Ok(_) => {}
                // Some systems tell here of a packet of ours that nobody took. It is
                // nothing; but it is not asked about again at once, a thousand times.
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            },
            _ = tick.tick() => {
                dht.tick(now());
                if dht.has_whom_to_ask() {
                    for (swarm, port) in waiting.drain(..) {
                        dht.search(swarm, port, now());
                    }
                }
                if saved.elapsed() >= SAVED_EVERY {
                    saved = Instant::now();
                    save(&dht).await;
                }
                known.send_if_modified(|known| std::mem::replace(known, dht.len()) != dht.len());
            }
            command = coming.recv() => match command {
                None | Some(Command::Stop) => break,
                Some(Command::Search { swarm, port }) => {
                    if dht.has_whom_to_ask() {
                        if !dht.search(swarm, port, now()) && !dht.is_searching(&swarm) {
                            found(swarm, Found::Searched { asked: 0, told: 0 });
                        }
                    } else if waiting.len() < MOST_WAITING && waiting.iter().all(|(known, _)| *known != swarm) {
                        waiting.push((swarm, port));
                    }
                }
                Some(Command::Node(addr)) => dht.add_node(addr, now()),
                Some(Command::Routers(routers)) => dht.bootstrap(routers, now()),
            },
        }
        while let Some(output) = dht.poll() {
            match output {
                // A socket takes a packet at once, or all but: it is waited on a moment
                // and no longer. (Not tried and given up on: one just made says it is not
                // ready until it has first been asked, and the first packet would be lost.)
                Output::Send { to, packet } => {
                    drop(tokio::time::timeout(SENT_WITHIN, socket.send_to(&packet, to)).await)
                }
                Output::Peers { info_hash, peers } => found(info_hash, Found::Peers(peers)),
                Output::Searched { info_hash, asked, told } => found(info_hash, Found::Searched { asked, told }),
            }
        }
    }
    save(&dht).await;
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
        let nodes: Vec<(NodeId, SocketAddrV4)> = (0..400u16)
            .map(|which| ([7; 20], SocketAddrV4::new([11, 0, (which >> 8) as u8, which as u8].into(), 6881 + which)))
            .collect();
        keep(&path, &[9; 20], &nodes).unwrap();
        keep(&path, &[9; 20], &nodes).unwrap();
        let (id, was) = kept(&path).unwrap();
        assert_eq!((id, was.len()), ([9; 20], MOST_SAVED));
        assert_eq!(was[299], SocketAddr::from(([11, 0, 1, 43], 6881 + 299)));
        // What is no such file is nothing: begun from nobody, by another number.
        for rubbish in [&b""[..], b"hello", b"d2:id3:abce", b"le"] {
            fs::write(&path, rubbish).unwrap();
            assert_eq!(kept(&path), None);
        }
        fs::write(&path, vec![b'x'; 70_000]).unwrap();
        assert_eq!(kept(&path), None);
        assert_ne!(made_up(), made_up());
        fs::remove_dir_all(dir).unwrap();
    }
}
