//! A node of the DHT: it looks for who has a torrent, says that we have it, and answers
//! what other nodes ask.
//!
//! Looking is asking the nodes known nearest a number who they know nearer, three at a
//! time, until the eight nearest that answer at all have all answered. Each of them has
//! said, on the way, who it was told has the torrent, and given a token; with the token
//! it is told that we have the torrent too.
//!
//! Everything a node says may be a lie, and where a packet says it is from may be one.
//! So: an answer is taken only from the address that was asked, and only if it says back
//! a transaction that could not have been guessed. A node is counted among those known
//! only when it has answered. That we have a torrent is believed of whoever shows a token
//! that was given to the address it speaks from, a while ago and no longer. What is
//! told of where nodes and peers are is weighed as any stranger's word is
//! ([`Trust`]). And no more is sent in answers than so many bytes a second, whoever asks.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    time::Duration,
};

use super::{
    krpc::{self, Body, NodeId, Query, Reply},
    table::{K, Table, distance},
};
use crate::{hash, reach::Trust, time::Time, wire::normalised};

/// The nodes asked at once in one search.
const AT_ONCE: usize = 3;
/// How long an answer is waited for.
const WITHIN: Duration = Duration::from_secs(5);
/// How long before a node that has not answered is passed over, and the next asked
/// meanwhile. It may answer yet.
const SLOW: Duration = Duration::from_millis(1500);
/// The nodes kept in mind in one search, the nodes heard of in one, the nodes asked in
/// one, and the peers taken from one: a search among liars ends too.
const MOST_IN_MIND: usize = 128;
const MOST_HEARD_OF: usize = 1024;
const MOST_ASKED_IN_ONE: usize = 200;
const MOST_FOUND: usize = 2000;
/// How long a search goes on at the longest.
const LONGEST_SEARCH: Duration = Duration::from_secs(60);
/// The searches going on at once, and the questions out at once.
const MOST_SEARCHES: usize = 64;
const MOST_ASKED: usize = 1024;
/// The routers remembered: nodes to begin from, that are asked only when few others are known.
const MOST_ROUTERS: usize = 16;
/// How long a token is good for is between this and twice this.
const SECRET_FOR: Duration = Duration::from_secs(5 * 60);
/// How long it is believed that somebody has a torrent, having said so once.
const KEPT_FOR: Duration = Duration::from_secs(30 * 60);
/// The torrents peers are kept of, the peers of one, and the peers in all.
const MOST_TORRENTS: usize = 2000;
const MOST_OF_ONE: usize = 100;
const MOST_KEPT: usize = 20_000;
/// The peers told of in one answer.
const MOST_TOLD: usize = 50;
/// The bytes of answers sent in a second, and the most that may be sent at once.
const ANSWERED_A_SECOND: u64 = 16_000;
const ANSWERED_AT_ONCE: u64 = 32_000;
/// Those that asked us something and wait to be asked back, to see whether they are
/// nodes; and how many of them are asked each time the time is told.
const MOST_TO_MEET: usize = 32;
const MET_AT_ONCE: usize = 2;

#[derive(Debug, Clone)]
pub struct Config {
    /// Whose word is taken for where nodes and peers are.
    pub trust: Trust,
    /// One node to an address, among those known and in each search. Off only where
    /// everything is on one machine.
    pub one_per_address: bool,
    /// Ask, and answer nothing: for one that cannot be reached from outside, or that is
    /// to spend little (BEP 43).
    pub read_only: bool,
    /// What tokens and transactions are made from. Nobody is to know it or guess it:
    /// who knows it can say that anybody has anything.
    pub secret: [u8; 20],
}

impl Default for Config {
    fn default() -> Config {
        Config { trust: Trust::default(), one_per_address: true, read_only: false, secret: [0; 20] }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Send this packet there.
    Send { to: SocketAddr, packet: Vec<u8> },
    /// These have the torrent, by what nodes say, or by what they said to us as a node
    /// among the others. None of them is told twice in one search.
    Peers { info_hash: NodeId, peers: Vec<SocketAddr> },
    /// A search has ended: so many nodes were asked, and so many told that we have the
    /// torrent.
    Searched { info_hash: NodeId, asked: usize, told: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// To see whether it is there.
    Ping,
    /// For a search.
    Search(u32),
    /// To tell it we have a torrent.
    Announce,
}

/// A question that is out.
#[derive(Debug)]
struct Asked {
    to: SocketAddrV4,
    /// Who we think is there.
    id: Option<NodeId>,
    at: Time,
    /// The part of the transaction that is not its number.
    check: [u8; 2],
    why: Why,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// For nodes near a number: to come to know them.
    Nodes,
    /// For the peers of a torrent; and with a port, to say we are one, there.
    Peers { announce: Option<u16> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    New,
    Asked(Time),
    Answered(Option<Vec<u8>>),
    Failed,
}

#[derive(Debug)]
struct Candidate {
    /// Nobody knows the number of a router before it answers.
    id: Option<NodeId>,
    addr: SocketAddrV4,
    state: State,
}

#[derive(Debug)]
struct Search {
    target: NodeId,
    kind: Kind,
    /// Nearest first; those whose number is not known, last.
    candidates: Vec<Candidate>,
    heard_of: BTreeSet<SocketAddrV4>,
    found: BTreeSet<SocketAddr>,
    asked: usize,
    began: Time,
}

impl Search {
    fn sort(&mut self) {
        let target = self.target;
        self.candidates.sort_by_key(|candidate| candidate.id.map_or([0xFF; 20], |id| distance(&id, &target)));
        self.candidates.truncate(MOST_IN_MIND);
    }
}

#[derive(Debug)]
pub struct Dht {
    config: Config,
    table: Table,
    out: VecDeque<Output>,
    drawn: u64,
    asked: BTreeMap<u16, Asked>,
    next: u16,
    searches: BTreeMap<u32, Search>,
    next_search: u32,
    routers: Vec<SocketAddrV4>,
    /// When to begin again with few nodes known, and how long was waited the last time.
    again_at: Time,
    again_after: Duration,
    /// What tokens are made with: the one in use, and the one before it.
    secrets: [[u8; 20]; 2],
    secret_since: Time,
    /// Who has said they have what, and when.
    kept: BTreeMap<NodeId, Vec<(SocketAddr, Time)>>,
    kept_in_all: usize,
    swept: Time,
    /// The bytes that may be sent in answers now.
    allowance: u64,
    allowed_at: Time,
    /// Those that asked us something, and may be nodes worth knowing.
    to_meet: VecDeque<(NodeId, SocketAddrV4)>,
}

const FIRST_AGAIN: Duration = Duration::from_secs(5);

impl Dht {
    pub fn new(id: NodeId, config: Config, now: Time) -> Dht {
        let mut dht = Dht {
            table: Table::new(id, config.one_per_address, now),
            config,
            out: VecDeque::new(),
            drawn: 0,
            asked: BTreeMap::new(),
            next: 0,
            searches: BTreeMap::new(),
            next_search: 0,
            routers: Vec::new(),
            again_at: now,
            again_after: FIRST_AGAIN,
            secrets: [[0; 20]; 2],
            secret_since: now,
            kept: BTreeMap::new(),
            kept_in_all: 0,
            swept: now,
            allowance: ANSWERED_AT_ONCE,
            allowed_at: now,
            to_meet: VecDeque::new(),
        };
        dht.secrets = [dht.draw(), dht.draw()];
        dht
    }

    pub fn id(&self) -> &NodeId {
        self.table.own()
    }

    /// The nodes known.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// The nodes known, to be kept for another time.
    pub fn nodes(&self) -> Vec<(NodeId, SocketAddrV4)> {
        self.table.nodes().map(|node| (node.id, node.addr)).collect()
    }

    /// Whether there is anybody to ask: a node known, or a router to begin from.
    pub fn has_whom_to_ask(&self) -> bool {
        !self.table.is_empty() || !self.routers.is_empty()
    }

    /// Whether the peers of a torrent are being looked for now.
    pub fn is_searching(&self, info_hash: &NodeId) -> bool {
        self.searches.values().any(|search| search.target == *info_hash && search.kind != Kind::Nodes)
    }

    pub fn poll(&mut self) -> Option<Output> {
        self.out.pop_front()
    }

    /// Twenty bytes nobody could guess who does not know the secret.
    fn draw(&mut self) -> NodeId {
        self.drawn += 1;
        let mut from = [0; 28];
        from[..20].copy_from_slice(&self.config.secret);
        from[20..].copy_from_slice(&self.drawn.to_le_bytes());
        hash::sha1(&from).0
    }

    /// What one at `ip` is given when it asks who has a torrent, and shows when it says
    /// that it has: nobody at another address could have been given it.
    fn token(secret: &[u8; 20], ip: Ipv4Addr, info_hash: &NodeId) -> [u8; 8] {
        let mut from = [0; 44];
        from[..20].copy_from_slice(secret);
        from[20..24].copy_from_slice(&ip.octets());
        from[24..].copy_from_slice(info_hash);
        let digest = hash::sha1(&from).0;
        [digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]]
    }

    /// Asks a node something. Not if too much has been asked and not answered already.
    fn ask(&mut self, to: SocketAddrV4, id: Option<NodeId>, query: &Query, why: Why, now: Time) -> bool {
        if self.asked.len() >= MOST_ASKED {
            return false;
        }
        while self.asked.contains_key(&self.next) {
            self.next = self.next.wrapping_add(1);
        }
        let number = self.next;
        self.next = self.next.wrapping_add(1);
        let drawn = self.draw();
        let check = [drawn[0], drawn[1]];
        let [high, low] = number.to_be_bytes();
        self.asked.insert(number, Asked { to, id, at: now, check, why });
        if let Some(id) = id {
            self.table.asked(&id, now);
        }
        let packet = krpc::question(&[high, low, check[0], check[1]], self.table.own(), query, self.config.read_only);
        self.out.push_back(Output::Send { to: SocketAddr::V4(to), packet });
        true
    }

    /// Nodes to begin from. They are asked when few others are known, and are not
    /// themselves counted among the nodes known: everybody begins from them.
    pub fn bootstrap(&mut self, routers: impl IntoIterator<Item = SocketAddr>, now: Time) {
        for router in routers {
            if let SocketAddr::V4(router) = normalised(router)
                && self.routers.len() < MOST_ROUTERS
                && !self.routers.contains(&router)
            {
                self.routers.push(router);
            }
        }
        self.begin(now);
    }

    /// Looks for the nodes nearest ourselves: that is how a node comes to know its
    /// neighbours, and they it.
    fn begin(&mut self, now: Time) {
        let own = *self.table.own();
        self.look(own, Kind::Nodes, now);
        self.again_at = now + self.again_after;
        self.again_after = (self.again_after * 2).min(Duration::from_secs(600));
    }

    /// There may be a node there: a peer said it has one, or one was there another time.
    /// It is asked, and counted among the nodes known if it answers.
    pub fn add_node(&mut self, addr: SocketAddr, now: Time) {
        let SocketAddr::V4(addr) = normalised(addr) else { return };
        let known = self.routers.contains(&addr) || self.table.nodes().any(|node| node.addr == addr);
        if !known && !self.asked.values().any(|asked| asked.to == addr) {
            self.ask(addr, None, &Query::Ping, Why::Ping, now);
        }
    }

    /// Looks for the peers of a torrent, and with a port says that we are one, there.
    /// What is found comes out as [`Output::Peers`], and [`Output::Searched`] at the end.
    /// `false` if it is being looked for already, or too much is.
    pub fn search(&mut self, info_hash: NodeId, announce: Option<u16>, now: Time) -> bool {
        !self.is_searching(&info_hash) && self.look(info_hash, Kind::Peers { announce }, now)
    }

    fn look(&mut self, target: NodeId, kind: Kind, now: Time) -> bool {
        let same = |search: &Search| search.target == target && (search.kind == Kind::Nodes) == (kind == Kind::Nodes);
        if self.searches.len() >= MOST_SEARCHES || self.searches.values().any(same) {
            return false;
        }
        let mut candidates: Vec<Candidate> = self
            .table
            .nearest(&target, 2 * K)
            .into_iter()
            .map(|(id, addr)| Candidate { id: Some(id), addr, state: State::New })
            .collect();
        if candidates.len() < K {
            let routers = self.routers.iter().filter(|router| candidates.iter().all(|known| known.addr != **router));
            let routers: Vec<Candidate> =
                routers.map(|router| Candidate { id: None, addr: *router, state: State::New }).collect();
            candidates.extend(routers);
        }
        let one_per_address = self.config.one_per_address;
        let heard_of = candidates.iter().map(|candidate| place(candidate.addr, one_per_address)).collect();
        self.table.looked(&target, now);
        while self.searches.contains_key(&self.next_search) {
            self.next_search = self.next_search.wrapping_add(1);
        }
        let number = self.next_search;
        self.next_search = self.next_search.wrapping_add(1);
        let mut search = Search { target, kind, candidates, heard_of, found: BTreeSet::new(), asked: 0, began: now };
        // We are a node as any other, and may be one of those that were told who has it.
        if kind != Kind::Nodes
            && let Some(kept) = self.kept.get(&target)
        {
            search.found.extend(kept.iter().filter(|(_, at)| now.since(*at) <= KEPT_FOR).map(|(peer, _)| *peer));
            if !search.found.is_empty() {
                let peers = search.found.iter().copied().collect();
                self.out.push_back(Output::Peers { info_hash: target, peers });
            }
        }
        self.go_on(number, search, now);
        true
    }

    /// Asks whoever is next to be asked in a search, or ends it if nobody is.
    fn go_on(&mut self, number: u32, mut search: Search, now: Time) {
        loop {
            let waited_for = |state: &State| matches!(state, State::Asked(at) if now.since(*at) < SLOW);
            let out = search.candidates.iter().filter(|candidate| waited_for(&candidate.state)).count();
            // The eight nearest of those that may answer yet are the ones it is about.
            let (mut among, mut next, mut waiting) = (0, None, false);
            for (at, candidate) in search.candidates.iter().enumerate() {
                match &candidate.state {
                    State::Failed => continue,
                    State::Asked(_) if !waited_for(&candidate.state) => continue,
                    State::Asked(_) => waiting = true,
                    State::Answered(_) => {}
                    State::New => next = next.or(Some(at)),
                }
                among += 1;
                if among == K {
                    break;
                }
            }
            let next = next.filter(|_| search.asked < MOST_ASKED_IN_ONE && now.since(search.began) < LONGEST_SEARCH);
            let Some(next) = next else {
                if waiting {
                    self.searches.insert(number, search);
                } else {
                    self.ended(search, now);
                }
                return;
            };
            if out >= AT_ONCE {
                self.searches.insert(number, search);
                return;
            }
            let candidate = &mut search.candidates[next];
            let query = match search.kind {
                Kind::Nodes => Query::FindNode { target: search.target },
                Kind::Peers { .. } => Query::GetPeers { info_hash: search.target },
            };
            if !self.ask(candidate.addr, candidate.id, &query, Why::Search(number), now) {
                // Too much is out already: it is gone on with when some of that is back.
                self.searches.insert(number, search);
                return;
            }
            candidate.state = State::Asked(now);
            search.asked += 1;
        }
    }

    /// A search is over. The nearest that answered are told we have the torrent, if we
    /// are to say so.
    fn ended(&mut self, search: Search, now: Time) {
        let Kind::Peers { announce } = search.kind else { return };
        let mut told = 0;
        if let Some(port) = announce {
            let nearest = search.candidates.iter().filter_map(|candidate| match &candidate.state {
                State::Answered(Some(token)) => Some((candidate.addr, candidate.id, token.clone())),
                _ => None,
            });
            for (addr, id, token) in nearest.take(K) {
                let query = Query::AnnouncePeer { info_hash: search.target, port, implied_port: false, token };
                told += usize::from(self.ask(addr, id, &query, Why::Announce, now));
            }
        }
        self.out.push_back(Output::Searched { info_hash: search.target, asked: search.asked, told });
    }

    /// A packet came.
    pub fn packet(&mut self, from: SocketAddr, bytes: &[u8], now: Time) {
        let SocketAddr::V4(from) = normalised(from) else { return };
        let Ok(packet) = krpc::decode(bytes) else { return };
        match packet.body {
            Body::Query { id, query, read_only } => {
                self.asked_of_us(from, packet.transaction, id, query, read_only, now)
            }
            Body::Reply(reply) => {
                if let Some(asked) = self.take(packet.transaction, from) {
                    self.answered(asked, reply, now);
                }
            }
            Body::Error { .. } => {
                // It is there, and of no use for this.
                if let Some(Asked { to, why: Why::Search(number), .. }) = self.take(packet.transaction, from)
                    && let Some(mut search) = self.searches.remove(&number)
                {
                    for candidate in search.candidates.iter_mut().filter(|candidate| candidate.addr == to) {
                        candidate.state = State::Failed;
                    }
                    self.go_on(number, search, now);
                }
            }
        }
    }

    /// The question a packet answers, if it is from where that was asked and says back
    /// all of the transaction.
    fn take(&mut self, transaction: &[u8], from: SocketAddrV4) -> Option<Asked> {
        let &[high, low, first, second] = transaction else { return None };
        let number = u16::from_be_bytes([high, low]);
        let asked = self.asked.get(&number)?;
        if asked.to != from || asked.check != [first, second] {
            return None;
        }
        self.asked.remove(&number)
    }

    fn answered(&mut self, asked: Asked, reply: Reply, now: Time) {
        let from = asked.to;
        if reply.id == *self.table.own() {
            return;
        }
        // Somebody else is there now than was.
        if let Some(expected) = asked.id.filter(|expected| *expected != reply.id) {
            self.table.put_out(&expected, from);
        }
        if !self.routers.contains(&from) {
            self.table.answered(reply.id, from, now);
        }
        let Why::Search(number) = asked.why else { return };
        let Some(mut search) = self.searches.remove(&number) else { return };
        let Some(candidate) = search.candidates.iter_mut().find(|candidate| candidate.addr == from) else {
            self.go_on(number, search, now);
            return;
        };
        candidate.id = Some(reply.id);
        candidate.state = State::Answered(reply.token);
        let (trust, teller) = (self.config.trust, Some(IpAddr::V4(*from.ip())));
        for (id, addr) in reply.nodes {
            let somewhere = trust.worth_going(SocketAddr::V4(addr), teller);
            if id != *self.table.own()
                && somewhere
                && search.heard_of.len() < MOST_HEARD_OF
                && search.heard_of.insert(place(addr, self.config.one_per_address))
            {
                search.candidates.push(Candidate { id: Some(id), addr, state: State::New });
            }
        }
        search.sort();
        if search.kind != Kind::Nodes {
            let mut peers = Vec::new();
            for peer in reply.values {
                if trust.worth_going(peer, teller) && search.found.len() < MOST_FOUND && search.found.insert(peer) {
                    peers.push(peer);
                }
            }
            if !peers.is_empty() {
                self.out.push_back(Output::Peers { info_hash: search.target, peers });
            }
        }
        self.go_on(number, search, now);
    }

    /// The nodes known nearest a number that one at `to` may be told of.
    fn near(&self, target: &NodeId, to: SocketAddrV4) -> Vec<(NodeId, SocketAddrV4)> {
        let telling = |addr: &SocketAddrV4| {
            *addr != to && self.config.trust.worth_telling(SocketAddr::V4(*addr), Some(IpAddr::V4(*to.ip())))
        };
        self.table.nearest(target, 2 * K).into_iter().filter(|(_, addr)| telling(addr)).take(K).collect()
    }

    fn asked_of_us(
        &mut self,
        from: SocketAddrV4,
        transaction: &[u8],
        id: NodeId,
        query: Query,
        read_only: bool,
        now: Time,
    ) {
        if self.config.read_only {
            return;
        }
        self.allow(now);
        let own = *self.table.own();
        let (to, ip) = (SocketAddr::V4(from), IpAddr::V4(*from.ip()));
        let trust = self.config.trust;
        let packet = match query {
            Query::Ping => krpc::answer(transaction, &Reply { id: own, ..Reply::default() }, to),
            Query::FindNode { target } => {
                let reply = Reply { id: own, nodes: self.near(&target, from), ..Reply::default() };
                krpc::answer(transaction, &reply, to)
            }
            Query::GetPeers { info_hash } => {
                let chance = self.draw();
                let mut values = Vec::new();
                if let Some(kept) = self.kept.get(&info_hash) {
                    // Not the same fifty every time, where there are more.
                    let from_where = usize::from(chance[0]) << 8 | usize::from(chance[1]);
                    let fresh = |(addr, at): &&(SocketAddr, Time)| {
                        now.since(*at) <= KEPT_FOR && trust.worth_telling(*addr, Some(ip))
                    };
                    let around = kept.iter().cycle().skip(from_where % kept.len().max(1)).take(kept.len());
                    values.extend(around.filter(fresh).take(MOST_TOLD).map(|(addr, _)| *addr));
                }
                let token = Self::token(&self.secrets[0], *from.ip(), &info_hash).to_vec();
                let reply = Reply { id: own, nodes: self.near(&info_hash, from), values, token: Some(token) };
                krpc::answer(transaction, &reply, to)
            }
            Query::AnnouncePeer { info_hash, port, implied_port, token } => {
                let given = self.secrets.iter().any(|secret| token == Self::token(secret, *from.ip(), &info_hash));
                if given {
                    let peer = SocketAddr::new(ip, if implied_port { from.port() } else { port });
                    if trust.worth_going(peer, Some(ip)) {
                        self.keep(info_hash, peer, now);
                        // If the torrent is one of ours, here is a peer of it; whoever
                        // drives this knows whether it is.
                        self.out.push_back(Output::Peers { info_hash, peers: vec![peer] });
                    }
                    krpc::answer(transaction, &Reply { id: own, ..Reply::default() }, to)
                } else {
                    krpc::error(transaction, krpc::PROTOCOL, "that token was not given to you, or was long ago")
                }
            }
            Query::Unknown(_) => krpc::error(transaction, krpc::METHOD_UNKNOWN, "no such question is known here"),
        };
        // More is not said in a second than so much, whoever asks: an answer is longer
        // than its question, and may be asked for in the name of somebody else.
        let Some(left) = self.allowance.checked_sub(packet.len() as u64) else { return };
        self.allowance = left;
        self.out.push_back(Output::Send { to, packet });
        // The asker may be a node worth knowing. Its word for that is not taken: it is
        // asked in its turn, a few at a time, and counted among the nodes known if it
        // answers from where it says it is.
        if !read_only
            && self.to_meet.len() < MOST_TO_MEET
            && trust.worth_going(to, Some(ip))
            && self.table.has_room_for(&id, from)
            && !self.routers.contains(&from)
            && self.to_meet.iter().all(|(_, waiting)| *waiting != from)
        {
            self.to_meet.push_back((id, from));
        }
    }

    /// One says it has a torrent, and has shown that it is where it says.
    fn keep(&mut self, info_hash: NodeId, peer: SocketAddr, now: Time) {
        if !self.kept.contains_key(&info_hash) && self.kept.len() >= MOST_TORRENTS {
            return;
        }
        if let Some(known) =
            self.kept.get_mut(&info_hash).and_then(|kept| kept.iter_mut().find(|(addr, _)| *addr == peer))
        {
            known.1 = now;
            return;
        }
        if self.kept_in_all >= MOST_KEPT {
            return;
        }
        let kept = self.kept.entry(info_hash).or_default();
        if kept.len() >= MOST_OF_ONE {
            // The one that said so longest ago gives way.
            if let Some(oldest) = kept.iter_mut().min_by_key(|(_, at)| *at) {
                *oldest = (peer, now);
            }
            return;
        }
        kept.push((peer, now));
        self.kept_in_all += 1;
    }

    fn allow(&mut self, now: Time) {
        let passed = now.since(self.allowed_at).as_micros() as u64;
        let more = passed.saturating_mul(ANSWERED_A_SECOND) / 1_000_000;
        if more > 0 {
            self.allowance = (self.allowance + more).min(ANSWERED_AT_ONCE);
            self.allowed_at = now;
        }
    }

    /// Time has passed. To be called a few times a second.
    pub fn tick(&mut self, now: Time) {
        self.allow(now);
        // What was asked and not answered.
        let late: Vec<u16> =
            self.asked.iter().filter(|(_, asked)| now.since(asked.at) > WITHIN).map(|(number, _)| *number).collect();
        for number in late {
            let Some(asked) = self.asked.remove(&number) else { continue };
            if let Some(id) = asked.id {
                self.table.failed(&id, asked.to);
            }
            if let Why::Search(number) = asked.why
                && let Some(search) = self.searches.get_mut(&number)
            {
                let unanswered = |candidate: &&mut Candidate| {
                    candidate.addr == asked.to && matches!(candidate.state, State::Asked(_))
                };
                for candidate in search.candidates.iter_mut().filter(unanswered) {
                    candidate.state = State::Failed;
                }
            }
        }
        for number in self.searches.keys().copied().collect::<Vec<_>>() {
            if let Some(search) = self.searches.remove(&number) {
                self.go_on(number, search, now);
            }
        }

        if now.since(self.secret_since) >= SECRET_FOR {
            self.secrets = [self.draw(), self.secrets[0]];
            self.secret_since = now;
        }
        if now.since(self.swept) >= Duration::from_secs(60) {
            self.swept = now;
            self.kept.retain(|_, kept| {
                kept.retain(|(_, at)| now.since(*at) <= KEPT_FOR);
                !kept.is_empty()
            });
            self.kept_in_all = self.kept.values().map(Vec::len).sum();
        }

        // With few nodes known, it is begun again from whoever is known and the routers,
        // and each time less soon.
        if self.table.len() >= K {
            self.again_after = FIRST_AGAIN;
        } else if now >= self.again_at && (!self.table.is_empty() || !self.routers.is_empty()) {
            self.begin(now);
        }
        for _ in 0..MET_AT_ONCE {
            let Some((id, addr)) = self.to_meet.pop_front() else { break };
            if self.table.has_room_for(&id, addr) && !self.asked.values().any(|asked| asked.to == addr) {
                self.ask(addr, None, &Query::Ping, Why::Ping, now);
            }
        }
        // Those that have been quiet are asked whether they are still there, and where
        // nobody has been looked for in a long time, somebody is.
        for _ in 0..2 {
            let Some((id, addr)) = self.table.quiet(now) else { break };
            if !self.ask(addr, Some(id), &Query::Ping, Why::Ping, now) {
                break;
            }
        }
        if self.searches.len() < MOST_SEARCHES / 4 && !self.table.is_empty() {
            let chance = self.draw();
            if let Some(target) = self.table.unlooked(chance, now) {
                self.look(target, Kind::Nodes, now);
            }
        }
    }
}

/// What a node is told from others by in a search: where it is, or with one node to an
/// address, the address alone.
fn place(addr: SocketAddrV4, one_per_address: bool) -> SocketAddrV4 {
    if one_per_address { SocketAddrV4::new(*addr.ip(), 0) } else { addr }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dht::krpc::Packet;

    fn at(millis: u64) -> Time {
        Time::from_micros(millis * 1000)
    }

    fn addr(which: u8) -> SocketAddr {
        SocketAddr::from(([11, 0, 0, which], 6881))
    }

    fn v4(which: u8) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::new(11, 0, 0, which), 6881)
    }

    fn node(which: u8) -> Dht {
        let config = Config { secret: [which; 20], ..Config::default() };
        Dht::new([which; 20], config, at(0))
    }

    fn sent(dht: &mut Dht) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut sent = Vec::new();
        while let Some(output) = dht.poll() {
            if let Output::Send { to, packet } = output {
                sent.push((to, packet));
            }
        }
        sent
    }

    /// Asks a node something as one at `from` would, and gives back what it says.
    fn ask(dht: &mut Dht, from: u8, query: &Query, now: Time) -> Option<Body> {
        dht.packet(addr(from), &krpc::question(b"tx", &[from; 20], query, true), now);
        let mut sent = sent(dht);
        assert!(sent.len() <= 1);
        let (to, packet) = sent.pop()?;
        let Packet { transaction, body } = krpc::decode(&packet).unwrap();
        assert_eq!((to, transaction), (addr(from), &b"tx"[..]));
        Some(body)
    }

    fn reply(body: Option<Body>) -> Reply {
        match body {
            Some(Body::Reply(reply)) => reply,
            other => panic!("{other:?}"),
        }
    }

    /// Has a node come to know another, by asking it and being answered.
    fn introduce(dht: &mut Dht, which: u8, now: Time) {
        dht.add_node(addr(which), now);
        let (to, packet) = sent(dht).pop().unwrap();
        assert_eq!(to, addr(which));
        let transaction = krpc::decode(&packet).unwrap().transaction.to_vec();
        let answer = krpc::answer(&transaction, &Reply { id: [which; 20], ..Reply::default() }, to);
        dht.packet(addr(which), &answer, now);
    }

    #[test]
    fn a_node_answers_what_it_is_asked() {
        let mut dht = node(1);
        for which in 2..12 {
            introduce(&mut dht, which, at(0));
        }
        assert_eq!(dht.len(), 10);
        let hash = [0x33; 20];

        assert_eq!(reply(ask(&mut dht, 50, &Query::Ping, at(1))), Reply { id: [1; 20], ..Reply::default() });
        // Who is nearest: eight of them, nearest first, and never the asker itself.
        let nearest = reply(ask(&mut dht, 50, &Query::FindNode { target: [5; 20] }, at(1)));
        assert_eq!((nearest.nodes.len(), nearest.nodes[0]), (8, ([5; 20], v4(5))));
        let nearest = reply(ask(&mut dht, 5, &Query::FindNode { target: [5; 20] }, at(1)));
        assert!(nearest.nodes.iter().all(|(_, addr)| *addr != v4(5)));

        // Who has a torrent: nobody yet. A token comes with the answer.
        let nobody = reply(ask(&mut dht, 50, &Query::GetPeers { info_hash: hash }, at(1)));
        assert_eq!((nobody.values.len(), nobody.nodes.len()), (0, 8));
        let token = nobody.token.unwrap();
        // With it, the one it was given to says it has the torrent, and is believed;
        // another that shows it is not, nor is one that shows something else.
        let having = |token: &[u8]| Query::AnnouncePeer {
            info_hash: hash,
            port: 7000,
            implied_port: false,
            token: token.to_vec(),
        };
        assert!(matches!(ask(&mut dht, 51, &having(&token), at(2)), Some(Body::Error { code: 203, .. })));
        assert!(matches!(ask(&mut dht, 50, &having(b"12345678"), at(2)), Some(Body::Error { code: 203, .. })));
        let other =
            Query::AnnouncePeer { info_hash: [0x34; 20], port: 7000, implied_port: false, token: token.clone() };
        assert!(matches!(ask(&mut dht, 50, &other, at(2)), Some(Body::Error { code: 203, .. })));
        dht.packet(addr(50), &krpc::question(b"tx", &[50; 20], &having(&token), true), at(2));
        // (Whoever drives this is told at once, in case the torrent is one of ours.)
        let has = SocketAddr::from(([11, 0, 0, 50], 7000));
        assert_eq!(dht.poll(), Some(Output::Peers { info_hash: hash, peers: vec![has] }));
        assert_eq!(sent(&mut dht).len(), 1);
        let somebody = reply(ask(&mut dht, 60, &Query::GetPeers { info_hash: hash }, at(3)));
        assert_eq!(somebody.values, [SocketAddr::from(([11, 0, 0, 50], 7000))]);
        // The port may be the one the packet came from; and a port no peer listens on is
        // answered and not kept.
        let token = somebody.token.unwrap();
        let implied = Query::AnnouncePeer { info_hash: hash, port: 1, implied_port: true, token: token.clone() };
        reply(ask(&mut dht, 60, &implied, at(3)));
        let low = Query::AnnouncePeer { info_hash: [0x35; 20], port: 80, implied_port: false, token: vec![] };
        assert!(matches!(ask(&mut dht, 60, &low, at(3)), Some(Body::Error { .. })));
        let both = reply(ask(&mut dht, 61, &Query::GetPeers { info_hash: hash }, at(4)));
        assert_eq!(both.values.len(), 2);
        assert!(both.values.contains(&addr(60)));

        // What is not known to be a question is said to be none.
        let strange = Query::Unknown("sample_infohashes".to_owned());
        assert!(matches!(ask(&mut dht, 50, &strange, at(5)), Some(Body::Error { code: 204, .. })));
        // And what is no message at all is said nothing to.
        dht.packet(addr(50), b"d1:y1:qe", at(5));
        dht.packet(addr(50), b"hello", at(5));
        dht.packet("[2001:db8::1]:6881".parse().unwrap(), &krpc::question(b"tx", &[9; 20], &Query::Ping, false), at(5));
        assert_eq!(sent(&mut dht), []);

        // One that only asks answers nothing.
        let mut quiet = Dht::new([1; 20], Config { read_only: true, ..Config::default() }, at(0));
        assert_eq!(ask(&mut quiet, 50, &Query::Ping, at(1)), None);
    }

    #[test]
    fn a_token_is_good_for_a_while_and_what_is_kept_is_kept_for_a_while() {
        let mut dht = node(1);
        let hash = [0x33; 20];
        let minutes = |minutes: u64| at(minutes * 60_000);
        let token = reply(ask(&mut dht, 50, &Query::GetPeers { info_hash: hash }, minutes(0))).token.unwrap();
        let having = Query::AnnouncePeer { info_hash: hash, port: 7000, implied_port: false, token };
        // Good after one change of secret, and not after two.
        dht.tick(minutes(5));
        reply(ask(&mut dht, 50, &having, minutes(6)));
        dht.tick(minutes(10));
        assert!(matches!(ask(&mut dht, 50, &having, minutes(11)), Some(Body::Error { code: 203, .. })));
        // What was said at six minutes is told until thirty-six.
        let told =
            |dht: &mut Dht, when: Time| reply(ask(dht, 51, &Query::GetPeers { info_hash: hash }, when)).values.len();
        assert_eq!(told(&mut dht, minutes(36)), 1);
        assert_eq!(told(&mut dht, minutes(37)), 0);
        dht.tick(minutes(37));
        assert!(dht.kept.is_empty() && dht.kept_in_all == 0);
    }

    #[test]
    fn no_more_is_kept_or_said_than_so_much() {
        let mut dht = node(1);
        for which in 2..12 {
            introduce(&mut dht, which, at(0));
        }
        // A thousand questions at once: what is answered is as much as may be sent at once.
        let mut bytes = 0;
        for _ in 0..1000 {
            dht.packet(addr(50), &krpc::question(b"tx", &[50; 20], &Query::FindNode { target: [5; 20] }, true), at(1));
            bytes += sent(&mut dht).iter().map(|(_, packet)| packet.len() as u64).sum::<u64>();
        }
        assert!(bytes > ANSWERED_AT_ONCE / 2 && bytes <= ANSWERED_AT_ONCE, "{bytes}");
        // A second later, a second's worth more.
        let mut more = 0;
        for _ in 0..1000 {
            dht.packet(
                addr(50),
                &krpc::question(b"tx", &[50; 20], &Query::FindNode { target: [5; 20] }, true),
                at(1001),
            );
            more += sent(&mut dht).iter().map(|(_, packet)| packet.len() as u64).sum::<u64>();
        }
        // (And what was left of before, which was less than one answer.)
        assert!(more > ANSWERED_A_SECOND / 2 && more <= ANSWERED_A_SECOND + 300, "{more}");

        // One address says it has the torrent at port after port: a hundred are kept.
        let mut dht = node(1);
        let hash = [0x33; 20];
        let mut now = 0;
        for port in 2000..2300 {
            now += 100;
            let token = Dht::token(&dht.secrets[0], Ipv4Addr::new(11, 0, 0, 50), &hash).to_vec();
            let having = Query::AnnouncePeer { info_hash: hash, port, implied_port: false, token };
            reply(ask(&mut dht, 50, &having, at(now)));
        }
        assert_eq!((dht.kept[&hash].len(), dht.kept_in_all), (MOST_OF_ONE, MOST_OF_ONE));
        // And of them fifty are told at a time, the newest among them sooner or later.
        let told = reply(ask(&mut dht, 51, &Query::GetPeers { info_hash: hash }, at(now + 100)));
        assert_eq!(told.values.len(), MOST_TOLD);
        assert!(dht.kept[&hash].iter().all(|(peer, _)| peer.port() >= 2200));
    }

    #[test]
    fn an_answer_is_taken_only_from_whom_it_was_asked_and_only_the_answer_to_what_was() {
        let mut dht = node(1);
        dht.add_node(addr(2), at(0));
        dht.add_node(addr(2), at(0));
        let mut asked = sent(&mut dht);
        assert_eq!(asked.len(), 1, "asked once, though told of twice");
        let (_, packet) = asked.pop().unwrap();
        let transaction = krpc::decode(&packet).unwrap().transaction.to_vec();
        assert_eq!(transaction.len(), 4);
        let answer = |transaction: &[u8], id: u8| {
            krpc::answer(transaction, &Reply { id: [id; 20], ..Reply::default() }, addr(1))
        };
        // From somewhere else; with a transaction that is nearly it; saying it is us.
        dht.packet(addr(3), &answer(&transaction, 2), at(1));
        let mut nearly = transaction.clone();
        nearly[3] ^= 1;
        dht.packet(addr(2), &answer(&nearly, 2), at(1));
        dht.packet(addr(2), &answer(&transaction[..2], 2), at(1));
        assert_eq!(dht.len(), 0);
        dht.packet(addr(2), &answer(&transaction, 2), at(1));
        assert_eq!(dht.nodes(), [([2; 20], v4(2))]);
        // And once: the same answer again is an answer to nothing.
        dht.packet(addr(2), &answer(&transaction, 9), at(1));
        assert_eq!(dht.nodes(), [([2; 20], v4(2))]);

        // One that asks us something is not thereby a node: it is asked back, and is one
        // when it answers. One that says it only asks is left alone.
        ask(&mut dht, 7, &Query::Ping, at(600));
        assert_eq!(sent(&mut dht), []);
        dht.packet(addr(8), &krpc::question(b"tx", &[8; 20], &Query::Ping, false), at(1200));
        dht.packet(addr(8), &krpc::question(b"tx", &[8; 20], &Query::Ping, false), at(1200));
        assert_eq!(sent(&mut dht).len(), 2, "answered, and not asked back before its turn");
        dht.tick(at(1250));
        let back = sent(&mut dht);
        let to =
            |which: u8| back.iter().filter(|(to, _)| *to == addr(which)).map(|(_, packet)| packet).collect::<Vec<_>>();
        assert_eq!((to(7).len(), to(8).len()), (0, 1), "asked back once, though it asked twice");
        let Body::Query { query: Query::Ping, .. } = krpc::decode(to(8)[0]).unwrap().body else { panic!() };
        assert_eq!(dht.len(), 1);
        // (The one node known is asked who is near us, there being so few; and answers.)
        let transaction = krpc::decode(to(2)[0]).unwrap().transaction.to_vec();
        dht.packet(addr(2), &answer(&transaction, 2), at(1300));
        let transaction = krpc::decode(to(8)[0]).unwrap().transaction.to_vec();
        dht.packet(addr(8), &answer(&transaction, 8), at(1300));
        assert_eq!(dht.len(), 2);

        // A node that stops answering is asked after when it has been quiet, twice, and
        // then is known no more.
        let quarter = 15 * 60 * 1000;
        dht.tick(at(quarter + 2000));
        assert_eq!(sent(&mut dht).iter().filter(|(to, _)| *to == addr(2) || *to == addr(8)).count(), 2);
        dht.tick(at(quarter + 8000));
        assert_eq!(dht.len(), 2, "once is forgiven");
        dht.tick(at(quarter + 40_000));
        assert_eq!(sent(&mut dht).iter().filter(|(to, _)| *to == addr(2) || *to == addr(8)).count(), 2);
        dht.tick(at(quarter + 46_000));
        assert_eq!(dht.len(), 0);
    }

    #[test]
    fn nodes_and_peers_a_node_tells_of_are_weighed() {
        let mut dht = node(1);
        introduce(&mut dht, 2, at(0));
        let hash = [0x33; 20];
        assert!(dht.search(hash, Some(7000), at(1)));
        assert!(!dht.search(hash, None, at(1)), "it is being looked for already");
        let (to, packet) = sent(&mut dht).pop().unwrap();
        assert_eq!(to, addr(2));
        let Packet { transaction, body } = krpc::decode(&packet).unwrap();
        assert!(matches!(body, Body::Query { query: Query::GetPeers { info_hash }, .. } if info_hash == hash));
        // It tells of nodes on this machine, on a network of somebody's own and at a
        // port of the system's, and of peers likewise; and of one of each that may be gone to.
        let at_port = |ip: [u8; 4], port: u16| SocketAddrV4::new(Ipv4Addr::from(ip), port);
        let told = Reply {
            id: [2; 20],
            nodes: vec![
                ([3; 20], at_port([127, 0, 0, 1], 6881)),
                ([4; 20], at_port([192, 168, 1, 1], 6881)),
                ([5; 20], at_port([11, 0, 0, 5], 53)),
                ([1; 20], at_port([11, 0, 0, 9], 6881)),
                ([6; 20], at_port([11, 0, 0, 6], 6881)),
                ([7; 20], at_port([11, 0, 0, 6], 6882)),
            ],
            values: vec![
                "127.0.0.1:8080".parse().unwrap(),
                "10.0.0.1:8080".parse().unwrap(),
                "11.0.0.20:22".parse().unwrap(),
                "11.0.0.20:7000".parse().unwrap(),
                "11.0.0.20:7000".parse().unwrap(),
            ],
            token: Some(b"token".to_vec()),
        };
        dht.packet(addr(2), &krpc::answer(transaction, &told, addr(1)), at(2));
        assert_eq!(dht.poll(), Some(Output::Peers { info_hash: hash, peers: vec!["11.0.0.20:7000".parse().unwrap()] }));
        // Only the one node is asked next: and when it does not answer, the search ends
        // with the first told that we have the torrent.
        let asked = sent(&mut dht);
        assert_eq!(asked.iter().map(|(to, _)| *to).collect::<Vec<_>>(), [addr(6)]);
        dht.tick(at(7100));
        let Some(Output::Send { to, packet }) = dht.poll() else { panic!() };
        let Body::Query { query, .. } = krpc::decode(&packet).unwrap().body else { panic!() };
        let expected =
            Query::AnnouncePeer { info_hash: hash, port: 7000, implied_port: false, token: b"token".to_vec() };
        assert_eq!((to, query), (addr(2), expected));
        assert_eq!(dht.poll(), Some(Output::Searched { info_hash: hash, asked: 2, told: 1 }));
        assert!(!dht.is_searching(&hash));

        // With nobody known and nowhere to begin, a search is over as it starts. What we
        // were told ourselves, as a node, is found all the same.
        let mut alone = node(9);
        assert!(alone.search(hash, None, at(0)));
        assert_eq!(alone.poll(), Some(Output::Searched { info_hash: hash, asked: 0, told: 0 }));
        let token = reply(ask(&mut alone, 50, &Query::GetPeers { info_hash: hash }, at(1))).token.unwrap();
        let having = Query::AnnouncePeer { info_hash: hash, port: 7000, implied_port: false, token };
        reply(ask(&mut alone, 50, &having, at(1)));
        assert!(alone.search(hash, None, at(2)));
        let peers = vec![SocketAddr::from(([11, 0, 0, 50], 7000))];
        assert_eq!(alone.poll(), Some(Output::Peers { info_hash: hash, peers }));
    }
}
