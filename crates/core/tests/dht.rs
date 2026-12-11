//! Some hundreds of nodes of the DHT, on a network that is made up: packets take a while
//! and a time that is told, nodes die, nodes lie. Nothing is random that is not the same
//! every time.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
};

use torrent_core::{
    dht::{
        Config, Dht, NodeId, Output,
        krpc::{self, Body, Query, Reply},
    },
    hash,
    time::Time,
};

fn id(which: usize, what: &str) -> NodeId {
    hash::sha1(format!("{what} {which}").as_bytes()).0
}

struct Net {
    nodes: Vec<Dht>,
    at: BTreeMap<SocketAddr, usize>,
    dead: BTreeSet<usize>,
    /// Nodes that say, to whoever asks who has a torrent, that nodes ever nearer it are
    /// at addresses where nobody is.
    liars: BTreeSet<usize>,
    lies: u32,
    /// What is on its way: when it arrives, from whom, to whom.
    flying: BTreeMap<(u64, u64), (SocketAddr, SocketAddr, Vec<u8>)>,
    sent: u64,
    millis: u64,
    chance: u64,
    peers: Vec<BTreeSet<SocketAddr>>,
    searched: Vec<Vec<(usize, usize)>>,
}

impl Net {
    fn addr(which: usize) -> SocketAddr {
        SocketAddr::from(([11, (which >> 16) as u8, (which >> 8) as u8, which as u8], 6881))
    }

    fn new(nodes: usize) -> Net {
        let made = |which: usize| Dht::new(id(which, "node"), id(which, "secret"), Config::default(), Time::START);
        Net {
            nodes: (0..nodes).map(made).collect(),
            at: (0..nodes).map(|which| (Net::addr(which), which)).collect(),
            dead: BTreeSet::new(),
            liars: BTreeSet::new(),
            lies: 0,
            flying: BTreeMap::new(),
            sent: 0,
            millis: 0,
            chance: 0x2545_F491_4F6C_DD1D,
            peers: vec![BTreeSet::new(); nodes],
            searched: vec![Vec::new(); nodes],
        }
    }

    fn now(&self) -> Time {
        Time::from_micros(self.millis * 1000)
    }

    fn below(&mut self, below: u64) -> u64 {
        self.chance ^= self.chance << 13;
        self.chance ^= self.chance >> 7;
        self.chance ^= self.chance << 17;
        (self.chance >> 20) % below
    }

    fn lie(&mut self, to: SocketAddr, from: SocketAddr, packet: &[u8]) {
        let Ok(asked) = krpc::decode(packet) else { return };
        let Body::Query { query: Query::GetPeers { info_hash }, .. } = asked.body else { return };
        let mut nodes = Vec::new();
        for _ in 0..8 {
            self.lies += 1;
            // Like the torrent's own number but for the last bytes: nearer than anybody is.
            let mut near = info_hash;
            near[16..].copy_from_slice(&self.lies.to_be_bytes());
            let [a, b, c, d] = self.lies.to_be_bytes();
            nodes.push((near, SocketAddrV4::new(Ipv4Addr::new(12, b.max(a), c, d), 6881)));
        }
        let reply = Reply { id: id(self.at[&to], "node"), nodes, token: Some(b"lie".to_vec()), ..Reply::default() };
        let arrives = (self.millis + 50, self.sent);
        self.sent += 1;
        self.flying.insert(arrives, (to, from, krpc::answer(asked.transaction, &reply, from, true)));
    }

    /// Fifty milliseconds pass.
    fn step(&mut self) {
        self.millis += 50;
        let now = self.now();
        while let Some(entry) = self.flying.first_entry().filter(|entry| entry.key().0 <= self.millis) {
            let (from, to, packet) = entry.remove();
            let Some(which) = self.at.get(&to).copied().filter(|which| !self.dead.contains(which)) else { continue };
            if self.liars.contains(&which) {
                self.lie(to, from, &packet);
            } else {
                self.nodes[which].packet(from, &packet, now);
            }
        }
        for which in 0..self.nodes.len() {
            if self.dead.contains(&which) {
                continue;
            }
            if self.millis.is_multiple_of(250) {
                self.nodes[which].tick(now);
            }
            while let Some(output) = self.nodes[which].poll() {
                match output {
                    Output::Send { to, packet } => {
                        // One packet in fifty is lost on the way.
                        if self.below(50) == 0 {
                            continue;
                        }
                        let arrives = (self.millis + 20 + self.below(180), self.sent);
                        self.sent += 1;
                        self.flying.insert(arrives, (Net::addr(which), to, packet));
                    }
                    Output::Peers { peers, .. } => self.peers[which].extend(peers),
                    Output::Searched { asked, told, .. } => self.searched[which].push((asked, told)),
                }
            }
        }
    }

    fn run(&mut self, seconds: u64) {
        for _ in 0..seconds * 20 {
            self.step();
        }
    }
}

#[test]
fn a_torrent_is_found_by_those_who_look_among_hundreds_of_nodes_some_dead_and_some_lying() {
    const NODES: usize = 300;
    let mut net = Net::new(NODES);
    // Everybody begins from the first node, a few at a time.
    for which in 1..NODES {
        let now = net.now();
        net.nodes[which].bootstrap([Net::addr(0)], now);
        net.step();
    }
    net.run(60);
    let fewest = net.nodes.iter().map(Dht::len).min().unwrap();
    let most = net.nodes.iter().map(Dht::len).max().unwrap();
    assert!(fewest >= 8, "every node knows a bucket's worth of others: the fewest known is {fewest}");
    assert!(most < NODES, "and none knows all: the most known is {most}");
    // The router is nobody's node, though everybody began from it; and it knows many.
    assert!(net.nodes[5].nodes().iter().all(|(_, addr)| SocketAddr::V4(*addr) != Net::addr(0)));

    // One says it has a torrent. The eight nearest are told, and those whose word that
    // they heard was not lost on the way are counted.
    let torrent = id(0, "torrent");
    let now = net.now();
    assert!(net.nodes[7].search(torrent, Some(7000), now));
    net.run(20);
    let (asked, told) = net.searched[7][0];
    assert!((6..=8).contains(&told) && (8..40).contains(&asked), "{asked} asked, {told} told");
    let before = net.sent;

    // And whoever looks for it, from wherever, is told of the one that has it.
    let has = SocketAddr::from(([11, 0, 0, 7], 7000));
    let lookers = [1, 50, 99, 123, 200, 250, 299];
    for which in lookers {
        let now = net.now();
        assert!(net.nodes[which].search(torrent, None, now));
    }
    net.run(20);
    for which in lookers {
        assert_eq!(net.peers[which], BTreeSet::from([has]), "node {which}");
        let (asked, told) = net.searched[which][0];
        assert!(asked < 40 && told == 0, "node {which}: {asked} asked, {told} told");
    }
    let each = (net.sent - before) / lookers.len() as u64;
    assert!(
        each < 400,
        "a search is not the whole network asked: {each} packets for each, the rest of the talk counted in"
    );

    // A third of the nodes die, and five of those left lie to whoever asks. It is found
    // all the same, and the searches end.
    for which in (0..NODES).filter(|which| which % 3 == 2 && *which != 7) {
        net.dead.insert(which);
    }
    net.liars.extend([10, 40, 70, 100, 130]);
    let lookers = [3, 60, 150, 211, 280];
    for which in lookers {
        net.peers[which].clear();
        let now = net.now();
        assert!(net.nodes[which].search(torrent, None, now));
    }
    net.run(70);
    for which in lookers {
        assert_eq!(net.peers[which], BTreeSet::from([has]), "node {which}, among the dead and the lying");
        assert_eq!(net.searched[which].len(), 1, "node {which}: the search ended");
        assert!(net.searched[which][0].0 <= 200);
    }
    // In time the dead are known no more, and the living still know enough of one another.
    net.run(20 * 60);
    let honest = |which: &usize| !net.dead.contains(which) && !net.liars.contains(which);
    for (which, node) in net.nodes.iter().enumerate().filter(|(which, _)| honest(which)) {
        let known = node.nodes();
        let dead = known.iter().filter(|(_, addr)| net.dead.contains(&net.at[&SocketAddr::V4(*addr)])).count();
        assert!(dead == 0 && known.len() >= 8, "node {which} knows {} nodes, {dead} of them dead", known.len());
    }
}
