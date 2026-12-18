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
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use super::{
    krpc::{self, Body, NodeId, Query, Reply},
    number,
    table::{K, Table, distance, home},
};
use crate::{
    hash,
    reach::{Reach, Trust, reach},
    time::Time,
    wire::normalised,
};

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
/// The torrents peers are kept of, the peers of one, the peers in all, and the torrents
/// one address may be kept as a peer of: no one address is let be most of what is kept.
const MOST_TORRENTS: usize = 2000;
const MOST_OF_ONE: usize = 100;
const MOST_KEPT: usize = 20_000;
const MOST_FROM_ONE: u32 = 500;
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
    /// What client the node is of is not said in what it sends.
    pub nameless: bool,
    /// It is a node of the DHT there is over IPv6 (BEP 32), which is another than the
    /// one over IPv4 and knows nothing of it: it hears those that come over IPv6,
    /// knows nodes at such addresses and no others, and says where they are as
    /// `nodes6`. A client has one of each, where it has both kinds of address.
    pub newer: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config { trust: Trust::default(), one_per_address: true, read_only: false, nameless: false, newer: false }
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
    /// torrent, each of which has said that it heard.
    Searched { info_hash: NodeId, asked: usize, told: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// To see whether it is there.
    Ping,
    /// For a search.
    Search(u32),
    /// To tell it we have a torrent: one of the nodes told at the end of a search.
    Announce(u32),
}

/// A question that is out.
#[derive(Debug)]
struct Asked {
    to: SocketAddr,
    /// Who we think is there.
    id: Option<NodeId>,
    at: Time,
    /// The part of the transaction that is not its number.
    check: [u8; 6],
    why: Why,
}

/// The nodes nearest a torrent are being told that we have it.
#[derive(Debug)]
struct Telling {
    info_hash: NodeId,
    /// The nodes the search asked.
    asked: usize,
    /// Those told that have not said they heard, and those that have.
    out: usize,
    heard: usize,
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
    addr: SocketAddr,
    state: State,
}

#[derive(Debug)]
struct Search {
    target: NodeId,
    kind: Kind,
    /// Nearest first; those whose number is not known, last.
    candidates: Vec<Candidate>,
    heard_of: BTreeSet<SocketAddr>,
    found: BTreeSet<SocketAddr>,
    asked: usize,
    began: Time,
    /// It is for the sake of what is known alone, and asks nobody while the node
    /// rests ([`Dht::rest`]).
    upkeep: bool,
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
    /// What tokens and transactions are made from.
    secret: [u8; 20],
    table: Table,
    out: VecDeque<Output>,
    drawn: u64,
    asked: BTreeMap<u16, Asked>,
    next: u16,
    searches: BTreeMap<u32, Search>,
    next_search: u32,
    tellings: BTreeMap<u32, Telling>,
    routers: Vec<SocketAddr>,
    /// When to begin again with few nodes known, and how long was waited the last time.
    again_at: Time,
    again_after: Duration,
    /// What tokens are made with: the one in use, and the one before it.
    secrets: [[u8; 20]; 2],
    secret_since: Time,
    /// Who has said they have what, and when.
    kept: BTreeMap<NodeId, Vec<(SocketAddr, Time)>>,
    kept_in_all: usize,
    /// The torrents each address is kept as a peer of.
    kept_from: BTreeMap<IpAddr, u32>,
    swept: Time,
    /// The bytes that may be sent in answers now.
    allowance: u64,
    allowed_at: Time,
    /// Those that asked us something, and may be nodes worth knowing.
    to_meet: VecDeque<(NodeId, SocketAddr)>,
    /// When the number we go by was last made anew from an address, and how long
    /// from then it is not made anew.
    renumbered: Option<(Time, Duration)>,
    /// We go by a number, and those nearest it have yet to be looked for.
    unlooked_for: bool,
    /// Nobody is asked for the sake of what is known alone ([`Dht::rest`]).
    resting: bool,
}

/// A number is made anew from an address no sooner than this after the first time,
/// and twice as long after each time as after the one before, a day at the most: a
/// node that is one and then another is none that anybody knows, and of two
/// addresses we are said to be seen at by turns, one is gone by for that long.
/// Whoever could have us told of one address after another has so many numbers of
/// us in a day and no more.
const RENUMBERED_NO_SOONER: Duration = Duration::from_secs(10 * 60);
const RENUMBERED_SELDOM: Duration = Duration::from_secs(24 * 60 * 60);

const FIRST_AGAIN: Duration = Duration::from_secs(5);

impl Dht {
    /// `secret` is what tokens and transactions are made from: twenty bytes that nobody
    /// knows or could guess. Who knows them can say that anybody has anything.
    pub fn new(id: NodeId, secret: [u8; 20], config: Config, now: Time) -> Dht {
        let mut dht = Dht {
            table: Table::new(id, config.one_per_address, now),
            config,
            secret,
            out: VecDeque::new(),
            drawn: 0,
            asked: BTreeMap::new(),
            next: 0,
            searches: BTreeMap::new(),
            next_search: 0,
            tellings: BTreeMap::new(),
            routers: Vec::new(),
            again_at: now,
            again_after: FIRST_AGAIN,
            secrets: [[0; 20]; 2],
            secret_since: now,
            kept: BTreeMap::new(),
            kept_in_all: 0,
            kept_from: BTreeMap::new(),
            swept: now,
            allowance: ANSWERED_AT_ONCE,
            allowed_at: now,
            to_meet: VecDeque::new(),
            renumbered: None,
            unlooked_for: false,
            resting: false,
        };
        dht.secrets = [dht.draw(), dht.draw()];
        dht
    }

    pub fn id(&self) -> &NodeId {
        self.table.own()
    }

    /// We are seen at `ip` from outside, by the word of one who is believed. If it is
    /// an address of the internet and the number we go by is not one that address may
    /// go by (BEP 42), we go by one that is from now on, and say so: the nodes known
    /// are known still, as many as there is room for by the new number, and those
    /// nearest it are looked for. Whoever knew us by the old one finds nobody of
    /// that number here, and comes to know us again as anybody does.
    pub fn seen_at(&mut self, ip: impl Into<IpAddr>, now: Time) -> bool {
        let ip = ip.into();
        let too_soon = self.renumbered.is_some_and(|(at, wait)| now.since(at) < wait);
        if ip.is_ipv6() != self.config.newer
            || reach(ip) != Reach::World
            || number::goes_by(self.table.own(), ip)
            || too_soon
        {
            return false;
        }
        let id = number::number_for(ip, self.draw());
        self.table.go_by(id, now);
        let wait = self.renumbered.map_or(RENUMBERED_NO_SOONER, |(_, wait)| (wait * 2).min(RENUMBERED_SELDOM));
        self.renumbered = Some((now, wait));
        // Now, or when there is room for one more search (`Dht::tick`).
        self.unlooked_for = !self.look(id, Kind::Nodes, now);
        true
    }

    /// Where a node or whoever sent a packet is, if that is an address of the kind
    /// this node is of: the other kind is another node's.
    fn of_ours(&self, addr: SocketAddr) -> Option<SocketAddr> {
        let addr = normalised(addr);
        (addr.is_ipv6() == self.config.newer).then_some(addr)
    }

    /// The nodes known.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// The nodes known, to be kept for another time.
    pub fn nodes(&self) -> Vec<(NodeId, SocketAddr)> {
        self.table.nodes().map(|node| (node.id, node.addr)).collect()
    }

    /// While it rests, nobody is asked for the sake of what is known alone: whether
    /// those that have been quiet are still there, who else there is where nobody
    /// has been looked for in long, and who those are that asked us something. All
    /// of that can wait, for whoever has it done at times of its choosing; none of
    /// it is lost, and it is done when the node rests no more. What is looked for
    /// is looked for all the same, and one that knows few rests from nothing: it
    /// has a table to fill.
    pub fn rest(&mut self, resting: bool) {
        self.resting = resting;
    }

    fn rests(&self) -> bool {
        self.resting && self.table.len() >= K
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
        from[..20].copy_from_slice(&self.secret);
        from[20..].copy_from_slice(&self.drawn.to_le_bytes());
        hash::sha1(&from).0
    }

    /// What one at `ip` is given when it asks who has a torrent, and shows when it says
    /// that it has: nobody at another address could have been given it.
    fn token(secret: &[u8; 20], ip: IpAddr, info_hash: &NodeId) -> [u8; 8] {
        let mut from = Vec::with_capacity(56);
        from.extend_from_slice(secret);
        match ip {
            IpAddr::V4(ip) => from.extend_from_slice(&ip.octets()),
            IpAddr::V6(ip) => from.extend_from_slice(&ip.octets()),
        }
        from.extend_from_slice(info_hash);
        let digest = hash::sha1(&from).0;
        [digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]]
    }

    /// Asks a node something. Not if too much has been asked and not answered already.
    fn ask(&mut self, to: SocketAddr, id: Option<NodeId>, query: &Query, why: Why, now: Time) -> bool {
        if self.asked.len() >= MOST_ASKED {
            return false;
        }
        while self.asked.contains_key(&self.next) {
            self.next = self.next.wrapping_add(1);
        }
        let number = self.next;
        self.next = self.next.wrapping_add(1);
        // The number is for finding the question again; the rest is so that nobody who
        // did not see the question can answer it, though they say they are who was asked.
        let drawn = self.draw();
        let check = [drawn[0], drawn[1], drawn[2], drawn[3], drawn[4], drawn[5]];
        let [high, low] = number.to_be_bytes();
        self.asked.insert(number, Asked { to, id, at: now, check, why });
        if let Some(id) = id {
            self.table.asked(&id, now);
        }
        let mut transaction = [high, low, 0, 0, 0, 0, 0, 0];
        transaction[2..].copy_from_slice(&check);
        let packet = krpc::question(&transaction, self.table.own(), query, self.config.read_only);
        let packet = if self.config.nameless { krpc::unnamed(packet) } else { packet };
        self.out.push_back(Output::Send { to, packet });
        true
    }

    /// Nodes to begin from. They are asked when few others are known, and are not
    /// themselves counted among the nodes known: everybody begins from them.
    pub fn bootstrap(&mut self, routers: impl IntoIterator<Item = SocketAddr>, now: Time) {
        for router in routers {
            if let Some(router) = self.of_ours(router)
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
        let Some(addr) = self.of_ours(addr) else { return };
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

    /// A torrent is not looked for any more, nor is anybody told that we have it: what
    /// is not said yet is not said. Nothing comes out for it.
    pub fn give_up(&mut self, info_hash: &NodeId) {
        self.searches.retain(|_, search| search.target != *info_hash || search.kind == Kind::Nodes);
        // Those told already and not heard from yet are waited for no longer: what they
        // say is nothing to a torrent that is gone, or to one that has come again since.
        self.tellings.retain(|_, telling| telling.info_hash != *info_hash);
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
        let found = BTreeSet::new();
        let mut search = Search { target, kind, candidates, heard_of, found, asked: 0, began: now, upkeep: false };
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
            // One that is slow is passed over for the next to be asked, and still it may
            // answer: the search does not end while anything it asked is out.
            let waiting = search.candidates.iter().any(|candidate| matches!(candidate.state, State::Asked(_)));
            let (mut among, mut next) = (0, None);
            for (at, candidate) in search.candidates.iter().enumerate() {
                match &candidate.state {
                    State::Failed => continue,
                    State::Asked(_) if !waited_for(&candidate.state) => continue,
                    State::Asked(_) | State::Answered(_) => {}
                    State::New => next = next.or(Some(at)),
                }
                among += 1;
                if among == K {
                    break;
                }
            }
            let next = next.filter(|_| search.asked < MOST_ASKED_IN_ONE && now.since(search.began) < LONGEST_SEARCH);
            // What is looked for for the sake of what is known alone asks nobody
            // else while the node rests: it is over when those it asked have said.
            let next = next.filter(|_| !(search.upkeep && self.rests()));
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
    /// are to say so; and the search is said to be over when they have said they heard,
    /// or have had their time to.
    fn ended(&mut self, search: Search, now: Time) {
        let Kind::Peers { announce } = search.kind else { return };
        let mut number = self.next_search;
        while self.tellings.contains_key(&number) {
            number = number.wrapping_add(1);
        }
        let mut out = 0;
        if let Some(port) = announce {
            let nearest = search.candidates.iter().filter_map(|candidate| match &candidate.state {
                State::Answered(Some(token)) => Some((candidate.addr, candidate.id, token.clone())),
                _ => None,
            });
            for (addr, id, token) in nearest.take(K) {
                let query = Query::AnnouncePeer { info_hash: search.target, port, implied_port: false, token };
                out += usize::from(self.ask(addr, id, &query, Why::Announce(number), now));
            }
        }
        if out == 0 {
            self.out.push_back(Output::Searched { info_hash: search.target, asked: search.asked, told: 0 });
        } else {
            self.tellings.insert(number, Telling { info_hash: search.target, asked: search.asked, out, heard: 0 });
        }
    }

    /// A node that was told we have a torrent has said it heard, or has not.
    fn told(&mut self, number: u32, heard: bool) {
        let Some(telling) = self.tellings.get_mut(&number) else { return };
        telling.out = telling.out.saturating_sub(1);
        telling.heard += usize::from(heard);
        if telling.out == 0
            && let Some(Telling { info_hash, asked, heard, .. }) = self.tellings.remove(&number)
        {
            self.out.push_back(Output::Searched { info_hash, asked, told: heard });
        }
    }

    /// A packet came.
    pub fn packet(&mut self, from: SocketAddr, bytes: &[u8], now: Time) {
        let Some(from) = self.of_ours(from) else { return };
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
                match self.take(packet.transaction, from) {
                    Some(Asked { to, why: Why::Search(number), .. }) => {
                        if let Some(mut search) = self.searches.remove(&number) {
                            for candidate in search.candidates.iter_mut().filter(|candidate| candidate.addr == to) {
                                candidate.state = State::Failed;
                            }
                            self.go_on(number, search, now);
                        }
                    }
                    Some(Asked { why: Why::Announce(number), .. }) => self.told(number, false),
                    _ => {}
                }
            }
        }
    }

    /// The question a packet answers, if it is from where that was asked and says back
    /// all of the transaction.
    fn take(&mut self, transaction: &[u8], from: SocketAddr) -> Option<Asked> {
        let (&[high, low], check) = transaction.split_first_chunk::<2>()?;
        let number = u16::from_be_bytes([high, low]);
        let asked = self.asked.get(&number)?;
        if asked.to != from || asked.check != check {
            return None;
        }
        self.asked.remove(&number)
    }

    fn answered(&mut self, asked: Asked, reply: Reply, now: Time) {
        let from = asked.to;
        // One that says it is us is no node to know, and what it says is not heard: not
        // of others, and not that it heard us.
        if let Why::Announce(number) = asked.why {
            self.told(number, reply.id != *self.table.own());
        }
        if reply.id == *self.table.own() {
            if let Why::Search(number) = asked.why
                && let Some(mut search) = self.searches.remove(&number)
            {
                for candidate in search.candidates.iter_mut().filter(|candidate| candidate.addr == from) {
                    candidate.state = State::Failed;
                }
                self.go_on(number, search, now);
            }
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
        let (trust, teller) = (self.config.trust, Some(from.ip()));
        for (id, addr) in reply.nodes {
            // Those of the other kind of address are the other node's to hear of.
            let Some(addr) = self.of_ours(addr) else { continue };
            let somewhere = trust.worth_going(addr, teller);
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
    fn near(&self, target: &NodeId, to: SocketAddr) -> Vec<(NodeId, SocketAddr)> {
        let telling = |addr: &SocketAddr| *addr != to && self.config.trust.worth_telling(*addr, Some(to.ip()));
        self.table.nearest(target, 2 * K).into_iter().filter(|(_, addr)| telling(addr)).take(K).collect()
    }

    fn asked_of_us(
        &mut self,
        from: SocketAddr,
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
        self.change_secrets(now);
        let own = *self.table.own();
        let (to, ip) = (from, from.ip());
        let trust = self.config.trust;
        let packet = match query {
            Query::Ping => krpc::answer(transaction, &Reply { id: own, ..Reply::default() }, to, false),
            Query::FindNode { target } => {
                let reply = Reply { id: own, nodes: self.near(&target, from), ..Reply::default() };
                krpc::answer(transaction, &reply, to, true)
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
                let token = Self::token(&self.secrets[0], from.ip(), &info_hash).to_vec();
                let reply = Reply { id: own, nodes: self.near(&info_hash, from), values, token: Some(token) };
                krpc::answer(transaction, &reply, to, true)
            }
            Query::AnnouncePeer { info_hash, port, implied_port, token } => {
                let given = self.secrets.iter().any(|secret| token == Self::token(secret, from.ip(), &info_hash));
                if given {
                    let peer = SocketAddr::new(ip, if implied_port { from.port() } else { port });
                    if trust.worth_going(peer, Some(ip)) {
                        self.keep(info_hash, peer, now);
                        // If the torrent is one of ours, here is a peer of it; whoever
                        // drives this knows whether it is.
                        self.out.push_back(Output::Peers { info_hash, peers: vec![peer] });
                    }
                    krpc::answer(transaction, &Reply { id: own, ..Reply::default() }, to, false)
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
        let packet = if self.config.nameless { krpc::unnamed(packet) } else { packet };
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

    /// One says it has a torrent, and has shown that it is where it says. One address is
    /// one peer of a torrent, whatever ports it names one after another, and a peer of
    /// no more torrents than so many: nobody fills what is kept by itself.
    fn keep(&mut self, info_hash: NodeId, peer: SocketAddr, now: Time) {
        if !self.kept.contains_key(&info_hash) && self.kept.len() >= MOST_TORRENTS {
            return;
        }
        let known =
            self.kept.get_mut(&info_hash).and_then(|kept| kept.iter_mut().find(|(addr, _)| addr.ip() == peer.ip()));
        if let Some(known) = known {
            *known = (peer, now);
            return;
        }
        let from_it = self.kept_from.get(&peer.ip()).copied().unwrap_or(0);
        if self.kept_in_all >= MOST_KEPT || from_it >= MOST_FROM_ONE {
            return;
        }
        let kept = self.kept.entry(info_hash).or_default();
        if kept.len() >= MOST_OF_ONE {
            // The one that said so longest ago gives way.
            if let Some(oldest) = kept.iter_mut().min_by_key(|(_, at)| *at) {
                if let Some(count) = self.kept_from.get_mut(&oldest.0.ip()) {
                    *count = count.saturating_sub(1);
                }
                *oldest = (peer, now);
                *self.kept_from.entry(peer.ip()).or_default() += 1;
            }
            return;
        }
        kept.push((peer, now));
        self.kept_in_all += 1;
        *self.kept_from.entry(peer.ip()).or_default() += 1;
    }

    /// The secret tokens are made with is changed for another when it has been in use
    /// long enough; the one before it is good a while yet, and after a long time with no
    /// time told, neither is.
    fn change_secrets(&mut self, now: Time) {
        let since = now.since(self.secret_since);
        if since >= SECRET_FOR {
            let before = if since >= SECRET_FOR * 2 { self.draw() } else { self.secrets[0] };
            self.secrets = [self.draw(), before];
            self.secret_since = now;
        }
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
            if let Why::Announce(number) = asked.why {
                self.told(number, false);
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

        self.change_secrets(now);
        if now.since(self.swept) >= Duration::from_secs(60) {
            self.swept = now;
            self.kept.retain(|_, kept| {
                kept.retain(|(_, at)| now.since(*at) <= KEPT_FOR);
                !kept.is_empty()
            });
            self.kept_in_all = self.kept.values().map(Vec::len).sum();
            self.kept_from.clear();
            for (peer, _) in self.kept.values().flatten() {
                *self.kept_from.entry(peer.ip()).or_default() += 1;
            }
        }

        if self.unlooked_for {
            let own = *self.table.own();
            self.unlooked_for = !self.look(own, Kind::Nodes, now);
        }
        // With few nodes known, it is begun again from whoever is known and the routers,
        // and each time less soon.
        if self.table.len() >= K {
            self.again_after = FIRST_AGAIN;
        } else if now >= self.again_at && (!self.table.is_empty() || !self.routers.is_empty()) {
            self.begin(now);
        }
        if self.rests() {
            return;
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
            if let Some(target) = self.table.unlooked(chance, now)
                && self.look(target, Kind::Nodes, now)
            {
                // (Wherever it was numbered: it is the one looking for this.)
                let its = |search: &&mut Search| search.target == target && search.kind == Kind::Nodes;
                self.searches.values_mut().find(its).into_iter().for_each(|search| search.upkeep = true);
            }
        }
    }
}

/// What a node is told from others by in a search: where it is, or with one node to an
/// address, the address alone.
fn place(addr: SocketAddr, one_per_address: bool) -> SocketAddr {
    if one_per_address { SocketAddr::new(home(addr.ip()), 0) } else { addr }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::dht::krpc::Packet;

    fn at(millis: u64) -> Time {
        Time::from_micros(millis * 1000)
    }

    fn addr(which: u8) -> SocketAddr {
        SocketAddr::from(([11, 0, 0, which], 6881))
    }

    fn v4(which: u8) -> SocketAddr {
        SocketAddr::new(Ipv4Addr::new(11, 0, 0, which).into(), 6881)
    }

    fn at_port(which: u8, port: u16) -> SocketAddr {
        SocketAddr::from(([11, 0, 0, which], port))
    }

    fn node(which: u8) -> Dht {
        Dht::new([which; 20], [which; 20], Config::default(), at(0))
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

    /// The DHT over IPv6 is another than the one over IPv4 (BEP 32): a node of it hears
    /// those that come over IPv6 and no others, begins from and comes to know nodes at
    /// such addresses alone, says where they are under a name of their own, and keeps
    /// the peers that say over IPv6 that they have a torrent.
    #[test]
    fn a_node_over_ipv6_knows_and_tells_of_those_over_ipv6_and_of_no_others() {
        let v6 = |which: u16, port: u16| SocketAddr::from(([0x2a00, 0x1450, 0x4001, which, 0, 0, 0, 1], port));
        let mut dht = Dht::new([1; 20], [1; 20], Config { newer: true, ..Config::default() }, at(0));
        let question = |from: u8, query: &Query| krpc::question(b"tx", &[from; 20], query, true);
        // One over IPv4 is not heard at all; one over IPv6 is answered, and told of
        // no nodes under the name of those over IPv6.
        dht.packet(addr(50), &question(50, &Query::Ping), at(1));
        assert!(sent(&mut dht).is_empty());
        dht.packet(v6(50, 6881), &question(50, &Query::FindNode { target: [5; 20] }), at(2));
        let (to, packet) = sent(&mut dht).pop().unwrap();
        assert_eq!(to, v6(50, 6881));
        let said = crate::bencode::decode(&packet, crate::bencode::Limits::MESSAGE).unwrap();
        let said = said.root.get("r").unwrap();
        assert!(said.bytes("nodes6") == Some(&[][..]) && said.get("nodes").is_none());
        // Begun from a router of each kind, it asks the one over IPv6; and of the
        // nodes that one tells it of, the one over IPv6.
        dht.bootstrap([addr(9), v6(9, 6881)], at(10));
        let asked = sent(&mut dht);
        assert!(!asked.is_empty() && asked.iter().all(|(to, _)| *to == v6(9, 6881)), "{asked:?}");
        let heard = Reply { id: [9; 20], nodes: vec![([3; 20], v4(3)), ([4; 20], v6(4, 6881))], ..Reply::default() };
        for (to, packet) in asked {
            let transaction = krpc::decode(&packet).unwrap().transaction.to_vec();
            dht.packet(to, &krpc::answer(&transaction, &heard, v6(1, 6881), true), at(11));
        }
        let asked = sent(&mut dht);
        assert!(!asked.is_empty() && asked.iter().all(|(to, _)| *to == v6(4, 6881)), "{asked:?}");
        for (to, packet) in asked {
            let transaction = krpc::decode(&packet).unwrap().transaction.to_vec();
            let nobody = Reply { id: [4; 20], ..Reply::default() };
            dht.packet(to, &krpc::answer(&transaction, &nobody, v6(1, 6881), true), at(12));
        }
        assert_eq!(dht.nodes(), [([4; 20], v6(4, 6881))]);
        // One that says over IPv6 that it has a torrent is kept as a peer of it, and
        // told of with the node that is known: by an address of sixteen bytes.
        let hash = [0x33; 20];
        let token = Dht::token(&dht.secrets[0], v6(60, 1).ip(), &hash).to_vec();
        let having = Query::AnnouncePeer { info_hash: hash, port: 7000, implied_port: false, token };
        dht.packet(v6(60, 1), &question(60, &having), at(100));
        dht.packet(v6(61, 1), &question(61, &Query::GetPeers { info_hash: hash }), at(200));
        let told: Vec<_> = sent(&mut dht).into_iter().filter(|(to, _)| *to == v6(61, 1)).collect();
        let Body::Reply(told) = krpc::decode(&told[0].1).unwrap().body else { panic!("no answer") };
        assert_eq!((told.values, told.nodes), (vec![v6(60, 7000)], vec![([4; 20], v6(4, 6881))]));
        // And a token is for the address it was given to: another has not got it.
        let token = Dht::token(&dht.secrets[0], v6(60, 1).ip(), &hash).to_vec();
        let having = Query::AnnouncePeer { info_hash: hash, port: 7001, implied_port: false, token };
        dht.packet(v6(62, 1), &question(62, &having), at(300));
        assert_eq!(dht.kept[&hash].len(), 1);
        // Where one node to an address is the rule, one network of somebody's is one.
        let beside = SocketAddr::from(([0x2a00, 0x1450, 0x4001, 4, 9, 9, 9, 9], 7));
        assert_eq!(place(beside, true), place(v6(4, 6881), true));
        assert_ne!(place(v6(5, 6881), true), place(v6(4, 6881), true));
        assert_ne!(place(beside, false), place(v6(4, 6881), false));
    }

    /// Whether all a node has to say is packets to send: nothing found, nothing ended.
    fn sent_or_nothing(dht: &mut Dht) -> bool {
        std::iter::from_fn(|| dht.poll()).all(|output| matches!(output, Output::Send { .. }))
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
        let answer = krpc::answer(&transaction, &Reply { id: [which; 20], ..Reply::default() }, to, false);
        dht.packet(addr(which), &answer, now);
    }

    #[test]
    fn a_node_goes_by_a_number_made_from_the_address_it_is_seen_at_and_knows_whom_it_knew() {
        // As many as there is room for wherever they are, by whatever number.
        let mut dht = node(1);
        for which in 2..10 {
            introduce(&mut dht, which, at(0));
        }
        let knew = dht.nodes();
        let seen: Ipv4Addr = [84, 124, 73, 14].into();
        // An address nobody outside sees us at makes no number; nor does one the
        // number we go by is a number of already.
        for local in [[192, 168, 1, 7], [10, 0, 0, 1], [127, 0, 0, 1], [169, 254, 1, 1], [0, 0, 0, 0]] {
            assert!(!dht.seen_at(Ipv4Addr::from(local), at(1)), "{local:?}");
        }
        assert_eq!((*dht.id(), sent(&mut dht).len()), ([1; 20], 0));

        assert!(dht.seen_at(seen, at(1)));
        let id = *dht.id();
        assert!(number::goes_by(&id, seen.into()) && !number::goes_by(&[1; 20], seen.into()));
        // Those it knew it knows, and it asks them who is nearest what it goes by now.
        let mut knows = dht.nodes();
        knows.sort_unstable();
        assert_eq!(knows, { knew.iter().copied().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>() });
        let asked = sent(&mut dht);
        assert!(!asked.is_empty());
        for (_, packet) in &asked {
            let Body::Query { id: as_whom, query, .. } = krpc::decode(packet).unwrap().body else { panic!() };
            assert_eq!((as_whom, query), (id, Query::FindNode { target: id }));
        }
        // It answers by that number, and is not one that knows itself by the old.
        assert_eq!(reply(ask(&mut dht, 50, &Query::Ping, at(2))).id, id);
        // Seen there again, it is who it is; seen elsewhere a moment later, likewise,
        // and when ten minutes have gone it goes by a number of that address.
        let elsewhere: Ipv4Addr = [43, 213, 53, 83].into();
        assert!(!dht.seen_at(seen, at(3)) && !dht.seen_at(elsewhere, at(3)));
        assert!(!dht.seen_at(elsewhere, at(1 + 599_000)));
        assert_eq!(*dht.id(), id);
        assert!(dht.seen_at(elsewhere, at(1 + 600_000)));
        assert!(number::goes_by(dht.id(), elsewhere.into()) && *dht.id() != id && dht.len() == 8);
        // Back where it was seen first: in twenty minutes from then and no sooner, and
        // after that in forty; and however often, never later than a day after.
        let second = 1 + 600_000;
        assert!(!dht.seen_at(seen, at(second + 1_199_000)) && dht.seen_at(seen, at(second + 1_200_000)));
        let third = second + 1_200_000;
        assert!(!dht.seen_at(elsewhere, at(third + 2_399_000)) && dht.seen_at(elsewhere, at(third + 2_400_000)));
        let (mut last, day) = (third + 2_400_000, 24 * 60 * 60 * 1000);
        for turn in 0..12 {
            let (to, back) = if turn % 2 == 0 { (seen, elsewhere) } else { (elsewhere, seen) };
            assert!(dht.seen_at(to, at(last + day)), "{turn}");
            last += day;
            assert!(!dht.seen_at(back, at(last + 4_799_000)), "{turn}");
        }
    }

    #[test]
    fn one_that_goes_by_a_new_number_looks_for_who_is_near_it_when_there_is_room_to_look() {
        let mut dht = node(1);
        for which in 2..10 {
            introduce(&mut dht, which, at(0));
        }
        // As many torrents are looked for as may be at once.
        let mut looked_for = 0u32;
        while dht.search(hash::sha1(&looked_for.to_le_bytes()).0, None, at(0)) {
            looked_for += 1;
        }
        assert_eq!(looked_for as usize, MOST_SEARCHES);
        sent(&mut dht);
        let seen: Ipv4Addr = [84, 124, 73, 14].into();
        assert!(dht.seen_at(seen, at(1)));
        let id = *dht.id();
        let for_itself = |sent: &[(SocketAddr, Vec<u8>)]| {
            let asks = |packet: &Vec<u8>| match krpc::decode(packet).unwrap().body {
                Body::Query { query: Query::FindNode { target }, .. } => target == id,
                _ => false,
            };
            sent.iter().filter(|(_, packet)| asks(packet)).count()
        };
        // Nobody is asked who is near it while there is no room to ask; told the time,
        // nor then; one torrent given up, and it is asked the next time.
        assert_eq!(for_itself(&sent(&mut dht)), 0);
        dht.tick(at(2));
        assert_eq!(for_itself(&sent(&mut dht)), 0);
        dht.give_up(&hash::sha1(&0u32.to_le_bytes()).0);
        dht.tick(at(3));
        assert!(for_itself(&sent(&mut dht)) > 0);
        // Once: not each time the time is told.
        dht.tick(at(4));
        assert_eq!(for_itself(&sent(&mut dht)), 0);
    }

    #[test]
    fn a_node_that_rests_asks_nobody_for_the_sake_of_what_it_knows_until_it_rests_no_more() {
        let mut dht = node(1);
        for which in 2..=40 {
            introduce(&mut dht, which, at(0));
        }
        assert!(dht.len() >= K);
        // Long after, they have all been quiet for long, and nobody was looked for
        // anywhere: resting, it asks none of them, and looks for nobody.
        let long_after = 16 * 60 * 1000;
        dht.rest(true);
        dht.tick(at(long_after));
        assert!(sent(&mut dht).is_empty());
        // What it is asked, it answers all the same; and what is looked for is
        // looked for.
        assert!(ask(&mut dht, 50, &Query::Ping, at(long_after + 1)).is_some());
        assert!(dht.search([7; 20], None, at(long_after + 2)));
        assert!(!sent(&mut dht).is_empty());
        dht.give_up(&[7; 20]);
        // Resting no more, it asks them: and what it looks for then for the sake of
        // what it knows goes no further once it rests again, whoever answers it.
        dht.rest(false);
        dht.tick(at(long_after + 250));
        let asked = sent(&mut dht);
        let ping = |(_, packet): &(SocketAddr, Vec<u8>)| {
            matches!(krpc::decode(packet).unwrap().body, Body::Query { query: Query::Ping, .. })
        };
        assert!(asked.iter().any(ping), "{}", asked.len());
        let looked = |(_, packet): &(SocketAddr, Vec<u8>)| {
            matches!(krpc::decode(packet).unwrap().body, Body::Query { query: Query::FindNode { .. }, .. })
        };
        let (to, packet) = asked.iter().find(|sent| looked(sent)).expect("somebody looked for").clone();
        dht.rest(true);
        let transaction = krpc::decode(&packet).unwrap().transaction.to_vec();
        let SocketAddr::V4(whom) = to else { panic!() };
        let knows = Reply { id: [whom.ip().octets()[3]; 20], nodes: vec![([200; 20], v4(200))], ..Reply::default() };
        dht.packet(to, &krpc::answer(&transaction, &knows, addr(1), false), at(long_after + 300));
        dht.tick(at(long_after + 500));
        assert!(!sent(&mut dht).iter().any(looked));

        // One that knows few rests from nothing: it has a table to fill.
        let mut few = node(1);
        introduce(&mut few, 2, at(0));
        few.rest(true);
        few.tick(at(long_after));
        assert!(!sent(&mut few).is_empty());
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
        let mut quiet = Dht::new([1; 20], [1; 20], Config { read_only: true, ..Config::default() }, at(0));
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

        // One address says it has the torrent at port after port: it is one peer of it,
        // at the port it said last.
        let mut dht = node(1);
        let hash = [0x33; 20];
        let mut now = 0;
        let mut says = |dht: &mut Dht, from: u8, info_hash: NodeId, port: u16| {
            now += 100;
            let token = Dht::token(&dht.secrets[0], Ipv4Addr::new(11, 0, 0, from).into(), &info_hash).to_vec();
            let having = Query::AnnouncePeer { info_hash, port, implied_port: false, token };
            reply(ask(dht, from, &having, at(now)));
        };
        for port in 2000..2300 {
            says(&mut dht, 50, hash, port);
        }
        assert_eq!((dht.kept[&hash].as_slice(), dht.kept_in_all), (&[(at_port(50, 2299), at(30_000))][..], 1));
        // A hundred and fifty say so, each from where it is: a hundred are kept, those that
        // said so last, and fifty of them are told at a time.
        let mut dht = node(1);
        for from in 60..210 {
            says(&mut dht, from, hash, 7000);
        }
        assert_eq!((dht.kept[&hash].len(), dht.kept_in_all), (MOST_OF_ONE, MOST_OF_ONE));
        assert!(dht.kept[&hash].iter().all(|(peer, _)| peer.ip() >= IpAddr::from([11, 0, 0, 110])));
        assert_eq!(dht.kept_from.values().sum::<u32>(), 100);
        let told = reply(ask(&mut dht, 51, &Query::GetPeers { info_hash: hash }, at(60_000)));
        assert_eq!(told.values.len(), MOST_TOLD);
        // And one that says it has torrent after torrent is kept as a peer of so many, and
        // leaves room for everybody else.
        let mut dht = node(1);
        for torrent in 0..MOST_FROM_ONE + 100 {
            let mut info_hash = [0x44; 20];
            info_hash[..4].copy_from_slice(&torrent.to_be_bytes());
            says(&mut dht, 50, info_hash, 7000);
        }
        assert_eq!((dht.kept.len(), dht.kept_in_all), (MOST_FROM_ONE as usize, MOST_FROM_ONE as usize));
        says(&mut dht, 51, [0x45; 20], 7000);
        assert_eq!(dht.kept_in_all, MOST_FROM_ONE as usize + 1);
        // What is counted for an address is what is kept of it, when the old is swept out.
        dht.tick(at(200_000));
        assert_eq!((dht.kept_from[&IpAddr::from([11, 0, 0, 50])], dht.kept_from.len()), (MOST_FROM_ONE, 2));
        dht.tick(at(200_000 + 31 * 60_000));
        assert!(dht.kept.is_empty() && dht.kept_from.is_empty() && dht.kept_in_all == 0);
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
        assert_eq!(transaction.len(), 8);
        let answer = |transaction: &[u8], id: u8| {
            krpc::answer(transaction, &Reply { id: [id; 20], ..Reply::default() }, addr(1), false)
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
        let at_port = |ip: [u8; 4], port: u16| SocketAddr::new(Ipv4Addr::from(ip).into(), port);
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
        dht.packet(addr(2), &krpc::answer(transaction, &told, addr(1), true), at(2));
        assert_eq!(dht.poll(), Some(Output::Peers { info_hash: hash, peers: vec!["11.0.0.20:7000".parse().unwrap()] }));
        // Only the one node is asked next: and when it does not answer, the search ends
        // with the first told that we have the torrent.
        let asked = sent(&mut dht);
        assert_eq!(asked.iter().map(|(to, _)| *to).collect::<Vec<_>>(), [addr(6)]);
        dht.tick(at(7100));
        let Some(Output::Send { to, packet }) = dht.poll() else { panic!() };
        let Packet { transaction, body: Body::Query { query, .. } } = krpc::decode(&packet).unwrap() else { panic!() };
        let expected =
            Query::AnnouncePeer { info_hash: hash, port: 7000, implied_port: false, token: b"token".to_vec() };
        assert_eq!((to, query), (addr(2), expected));
        assert!(!dht.is_searching(&hash));
        // The search is said to be over when the one told has said it heard: one told.
        // (What else the node asks meanwhile, of its own, is nothing to this.)
        assert!(sent(&mut dht).iter().all(|(to, _)| *to == addr(2)));
        dht.packet(
            addr(2),
            &krpc::answer(transaction, &Reply { id: [2; 20], ..Reply::default() }, addr(1), false),
            at(7200),
        );
        assert_eq!(dht.poll(), Some(Output::Searched { info_hash: hash, asked: 2, told: 1 }));
        // And when it never says so, or says no: none told.
        for how in ["silent", "refuses", "says it is us", "given up"] {
            let mut dht = node(1);
            introduce(&mut dht, 2, at(0));
            assert!(dht.search(hash, Some(7000), at(1)));
            let (_, packet) = sent(&mut dht).pop().unwrap();
            let asked = krpc::decode(&packet).unwrap().transaction.to_vec();
            let knows = Reply { id: [2; 20], token: Some(b"token".to_vec()), ..Reply::default() };
            dht.packet(addr(2), &krpc::answer(&asked, &knows, addr(1), true), at(2));
            let (_, packet) = sent(&mut dht).pop().unwrap();
            let asked = krpc::decode(&packet).unwrap().transaction.to_vec();
            let heard = |id: u8| krpc::answer(&asked, &Reply { id: [id; 20], ..Reply::default() }, addr(1), false);
            match how {
                "refuses" => dht.packet(addr(2), &krpc::error(&asked, krpc::PROTOCOL, "no"), at(3)),
                "says it is us" => dht.packet(addr(2), &heard(1), at(3)),
                "given up" => {
                    // The torrent is gone before the node has said it heard: what it
                    // says then, or that it says nothing, comes to nothing.
                    dht.give_up(&hash);
                    dht.packet(addr(2), &heard(2), at(3));
                    dht.tick(at(6000));
                    assert!(sent_or_nothing(&mut dht), "{how}");
                    continue;
                }
                _ => dht.tick(at(6000)),
            }
            assert_eq!(dht.poll(), Some(Output::Searched { info_hash: hash, asked: 1, told: 0 }), "{how}");
        }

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
