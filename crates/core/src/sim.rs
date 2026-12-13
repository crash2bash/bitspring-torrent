//! A swarm in memory: torrents talking to each other over a network that is made up, on
//! disks that are made up, by a clock that goes as fast as there is work to do.
//!
//! Each peer here is a whole [`Torrent`], the same one a real connection drives, and what
//! passes between them is encoded and decoded as on a wire. Only the bytes of blocks are
//! left out: a block is its number, its size and whether it is what it should be. A peer
//! has an uplink of so many bytes a second, shared by turns among those it sends to, and
//! what it sends arrives after its delay and the receiver's. So minutes of a swarm take
//! milliseconds to live through, and it lives the same way every time: what went wrong
//! once in a run can be gone back to and looked at.
//!
//! This is for finding out how the rules behave, not how sockets do: there is no loss, no
//! congestion and no receiver too slow to take what it is sent.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use crate::{
    bitfield::Bitfield,
    layout::{BLOCK, Layout},
    picker::PeerKey,
    time::Time,
    torrent::{Checked, Config, Hello, Output, Torrent, Verdict, Why},
    wire::{BlockRequest, Decoder, Message, PIECE_HEADER_LEN},
};

/// How a peer behaves when asked for blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manner {
    /// It sends what it is asked for.
    Honest,
    /// Of the blocks it sends, one in so many is not what it should be.
    Lies { every: u32 },
    /// It sends this many blocks and then no more, and says nothing about it.
    Stalls { after: u32 },
}

/// A peer to put in a swarm.
#[derive(Debug, Clone)]
pub struct Spec {
    /// Bytes a second it can send, to all its peers together.
    pub up: f64,
    /// How long what it sends is on the way, and what is sent to it: its half of each.
    pub delay: Duration,
    /// The pieces it starts with.
    pub have: Bitfield,
    pub manner: Manner,
    /// Bytes a second it hashes.
    pub hashing: f64,
    pub hello: Hello,
    pub config: Config,
}

impl Spec {
    /// A peer with nothing, 1 MiB a second up, 20 ms away from the middle of the network.
    pub fn leech(layout: &Layout) -> Spec {
        Spec {
            up: 1024.0 * 1024.0,
            delay: Duration::from_millis(20),
            have: Bitfield::new(layout.piece_count()),
            manner: Manner::Honest,
            hashing: 500e6,
            hello: Hello { fast: true, extended: true, ..Hello::default() },
            config: Config::default(),
        }
    }

    /// The same with everything.
    pub fn seed(layout: &Layout) -> Spec {
        Spec { have: Bitfield::full(layout.piece_count()), ..Spec::leech(layout) }
    }
}

enum Frame {
    /// A message as it is encoded.
    Control(Vec<u8>),
    /// A `piece` message, without the piece.
    Block { request: BlockRequest, good: bool },
}

enum Event {
    Join {
        a: usize,
        b: usize,
    },
    Arrive {
        to: usize,
        from: usize,
        frame: Frame,
    },
    /// A peer's uplink has finished with what it was sending.
    Sent {
        node: usize,
        to: usize,
        block: Option<BlockRequest>,
    },
    Tick {
        node: usize,
    },
    Hashed {
        node: usize,
        piece: u32,
    },
    Leave {
        node: usize,
    },
    /// The other end of a connection closed it.
    Gone {
        node: usize,
        peer: usize,
    },
}

#[derive(Default)]
struct Link {
    control: VecDeque<Vec<u8>>,
    blocks: VecDeque<(BlockRequest, bool)>,
}

struct Node {
    spec: Spec,
    torrent: Torrent,
    alive: bool,
    links: BTreeMap<usize, Link>,
    /// The uplink is sending something.
    busy: bool,
    /// Who was sent to last: the next turn is the next peer's.
    turn: usize,
    /// The blocks kept of pieces not yet saved, and whether each is what it should be.
    kept: BTreeMap<u32, Vec<Option<bool>>>,
    /// The same of pieces that were found wrong, as they were then.
    remembered: BTreeMap<u32, Vec<Option<bool>>>,
    blocks_asked: u32,
    sent: u64,
    finished_at: Option<Time>,
    closed: Vec<(usize, Why)>,
}

/// Peers, what is on its way between them, and the time.
pub struct Swarm {
    layout: Arc<Layout>,
    now: Time,
    /// What is to happen, by when and then by the order it was put here.
    events: BTreeMap<(Time, u64), Event>,
    count: u64,
    nodes: Vec<Node>,
    fingerprint: u64,
}

static NOTHING: [u8; BLOCK as usize] = [0; BLOCK as usize];

impl Swarm {
    pub fn new(layout: Arc<Layout>) -> Swarm {
        Swarm { layout, now: Time::START, events: BTreeMap::new(), count: 0, nodes: Vec::new(), fingerprint: 0 }
    }

    /// Puts a peer in the swarm, connected to nobody. Gives its number.
    pub fn add(&mut self, mut spec: Spec) -> usize {
        let node = self.nodes.len();
        // Each peer its own chance, or they would all make the same choices.
        spec.config.seed = spec.config.seed.wrapping_add(node as u64 + 1);
        let torrent = Torrent::new(self.layout.clone(), &spec.have, spec.config.clone());
        let finished_at = torrent.is_finished().then_some(self.now);
        self.nodes.push(Node {
            spec,
            torrent,
            alive: true,
            links: BTreeMap::new(),
            busy: false,
            turn: 0,
            kept: BTreeMap::new(),
            remembered: BTreeMap::new(),
            blocks_asked: 0,
            sent: 0,
            finished_at,
            closed: Vec::new(),
        });
        // Not all on the same beat.
        let first = Duration::from_millis(1000 - (node as u64 * 37) % 1000);
        self.at(self.now + first, Event::Tick { node });
        node
    }

    /// Connects two peers, now.
    pub fn connect(&mut self, a: usize, b: usize) {
        self.connect_at(self.now, a, b);
    }

    pub fn connect_at(&mut self, at: Time, a: usize, b: usize) {
        self.at(at, Event::Join { a, b });
    }

    /// Connects every peer to every other.
    pub fn connect_all(&mut self) {
        for a in 0..self.nodes.len() {
            for b in a + 1..self.nodes.len() {
                self.connect(a, b);
            }
        }
    }

    /// Has a peer go away, at a time: its connections close and it does nothing more.
    pub fn leave_at(&mut self, at: Time, node: usize) {
        self.at(at, Event::Leave { node });
    }

    pub fn now(&self) -> Time {
        self.now
    }

    pub fn torrent(&self, node: usize) -> &Torrent {
        &self.nodes[node].torrent
    }

    /// A peer's torrent, to tell it what its user wants. What it wants done about that it
    /// does when something next happens to it.
    pub fn torrent_mut(&mut self, node: usize) -> &mut Torrent {
        &mut self.nodes[node].torrent
    }

    /// When a peer had everything, if it has. For one that came with everything, when it came.
    pub fn finished_at(&self, node: usize) -> Option<Time> {
        self.nodes[node].finished_at
    }

    /// Whether every peer that is still there has everything.
    pub fn all_finished(&self) -> bool {
        self.nodes.iter().all(|node| !node.alive || node.finished_at.is_some())
    }

    /// The peers a peer closed its connection to, and why.
    pub fn closed(&self, node: usize) -> &[(usize, Why)] {
        &self.nodes[node].closed
    }

    /// Whether two peers are connected.
    pub fn connected(&self, a: usize, b: usize) -> bool {
        self.nodes[a].links.contains_key(&b)
    }

    /// Bytes a peer has put on its uplink, messages and all.
    pub fn sent(&self, node: usize) -> u64 {
        self.nodes[node].sent
    }

    /// A number that is the same for two runs in which the same things happened at the
    /// same times in the same order.
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Lets things happen until `done` says so or the time is `limit`. Says whether it
    /// was `done` that stopped it.
    pub fn run_until(&mut self, limit: Time, done: impl Fn(&Swarm) -> bool) -> bool {
        loop {
            if done(self) {
                return true;
            }
            match self.events.first_key_value() {
                Some(((at, _), _)) if *at <= limit => {}
                _ => {
                    self.now = self.now.max(limit);
                    return false;
                }
            }
            let Some(((at, order), event)) = self.events.pop_first() else { return false };
            self.now = at;
            self.mark(order);
            self.happen(event);
        }
    }

    /// Lets things happen for so long.
    pub fn run_for(&mut self, time: Duration) {
        let limit = self.now + time;
        self.run_until(limit, |_| false);
    }

    fn at(&mut self, at: Time, event: Event) {
        self.count += 1;
        self.events.insert((at, self.count), event);
    }

    fn mark(&mut self, order: u64) {
        for part in [self.now.micros(), order] {
            self.fingerprint = (self.fingerprint ^ part).wrapping_mul(0x0100_0000_01b3).rotate_left(23);
        }
    }

    fn delay(&self, a: usize, b: usize) -> Duration {
        self.nodes[a].spec.delay + self.nodes[b].spec.delay
    }

    fn happen(&mut self, event: Event) {
        let now = self.now;
        match event {
            Event::Join { a, b } => {
                let both = self.nodes.get(a).is_some_and(|node| node.alive)
                    && self.nodes.get(b).is_some_and(|node| node.alive);
                if a == b || !both || self.nodes[a].links.contains_key(&b) {
                    return;
                }
                let (ours, theirs) = (self.nodes[a].spec.hello, self.nodes[b].spec.hello);
                let hello = Hello {
                    fast: ours.fast && theirs.fast,
                    extended: ours.extended && theirs.extended,
                    ..Hello::default()
                };
                for (node, peer) in [(a, b), (b, a)] {
                    self.nodes[node].links.insert(peer, Link::default());
                    self.nodes[node].torrent.peer_connected(PeerKey(peer as u32), hello, now);
                }
                self.drain(a);
                self.drain(b);
            }
            Event::Arrive { to, from, frame } => {
                let node = &mut self.nodes[to];
                if !node.alive || !node.links.contains_key(&from) {
                    return;
                }
                let peer = PeerKey(from as u32);
                match frame {
                    Frame::Control(bytes) => {
                        if let Ok(Some((message, _))) = Decoder::default().decode(&bytes) {
                            node.torrent.message(peer, &message, now);
                        }
                    }
                    Frame::Block { request, good } => {
                        let data = &NOTHING[..request.length.min(BLOCK) as usize];
                        let message = Message::Piece { piece: request.piece, begin: request.begin, data };
                        if let Verdict::Keep(block) = node.torrent.message(peer, &message, now) {
                            let blocks = self.layout.blocks_in(block.piece) as usize;
                            let kept = node.kept.entry(block.piece).or_insert_with(|| vec![None; blocks]);
                            kept[block.index as usize] = Some(good);
                        }
                    }
                }
                self.drain(to);
            }
            Event::Sent { node, to, block } => {
                self.nodes[node].busy = false;
                if let Some(request) = block {
                    self.nodes[node].torrent.sent(PeerKey(to as u32), request, now);
                }
                self.drain(node);
            }
            Event::Tick { node } => {
                if !self.nodes[node].alive {
                    return;
                }
                self.nodes[node].torrent.tick(now);
                self.at(now + Duration::from_secs(1), Event::Tick { node });
                self.drain(node);
            }
            Event::Hashed { node, piece } => {
                let peer = &mut self.nodes[node];
                if !peer.alive {
                    return;
                }
                let kept = peer.kept.get(&piece);
                let good = kept.is_some_and(|blocks| blocks.iter().all(|block| *block == Some(true)));
                let result = if good {
                    // What is not as it was when the piece was wrong.
                    let was = peer.remembered.remove(&piece).unwrap_or_default();
                    let now_is = kept.map(Vec::as_slice).unwrap_or_default();
                    let differed = was.iter().zip(now_is).enumerate().filter(|(_, (was, is))| was != is);
                    Checked::Good { differed: differed.map(|(block, _)| block as u32).collect() }
                } else {
                    Checked::Bad
                };
                peer.torrent.checked(piece, result, now);
                self.drain(node);
            }
            Event::Leave { node } => {
                if !std::mem::take(&mut self.nodes[node].alive) {
                    return;
                }
                let peers: Vec<usize> = std::mem::take(&mut self.nodes[node].links).into_keys().collect();
                for peer in peers {
                    self.at(now + self.delay(node, peer), Event::Gone { node: peer, peer: node });
                }
            }
            Event::Gone { node, peer } => {
                if self.nodes[node].links.remove(&peer).is_some() {
                    self.nodes[node].torrent.peer_closed(PeerKey(peer as u32), now);
                    self.drain(node);
                }
            }
        }
    }

    /// Does what a peer's torrent wants done, and starts its uplink if it stands idle.
    fn drain(&mut self, node: usize) {
        let now = self.now;
        while let Some(output) = self.nodes[node].torrent.poll() {
            let this = &mut self.nodes[node];
            match output {
                Output::Send { peer, message } => {
                    if let Some(link) = this.links.get_mut(&(peer.0 as usize)) {
                        let mut bytes = Vec::new();
                        message.as_message().encode(&mut bytes);
                        link.control.push_back(bytes);
                    }
                }
                Output::Upload { peer, request } => {
                    let nth = this.blocks_asked;
                    this.blocks_asked += 1;
                    let good = match this.spec.manner {
                        Manner::Honest => true,
                        Manner::Lies { every } => !(nth + 1).is_multiple_of(every.max(1)),
                        // Taken, and never sent: nor is the torrent told it was.
                        Manner::Stalls { after } if nth >= after => continue,
                        Manner::Stalls { .. } => true,
                    };
                    if let Some(link) = this.links.get_mut(&(peer.0 as usize)) {
                        link.blocks.push_back((request, good));
                    }
                }
                Output::Check { piece } => {
                    let took = f64::from(self.layout.piece_len(piece)) / this.spec.hashing.max(1.0);
                    self.at(now + Duration::from_secs_f64(took), Event::Hashed { node, piece });
                }
                Output::Save { piece } => {
                    this.kept.remove(&piece);
                }
                // Everybody here is connected to whom they are going to be.
                Output::Peers { .. } | Output::Node { .. } | Output::Lied { .. } | Output::Punch { .. } => {}
                // No torrent here is asked for hashes it would have to give.
                Output::SeenAt { .. } | Output::Grow { .. } | Output::Leaves { .. } => {}
                Output::Discard { piece, remember } => {
                    let blocks = this.kept.remove(&piece);
                    if let Some(blocks) = blocks.filter(|_| remember) {
                        this.remembered.insert(piece, blocks);
                    }
                }
                Output::DiscardBlocks { piece, blocks } => {
                    if let Some(kept) = this.kept.get_mut(&piece) {
                        for block in blocks {
                            if let Some(kept) = kept.get_mut(block as usize) {
                                *kept = None;
                            }
                        }
                    }
                }
                Output::Close { peer, why } => {
                    let peer = peer.0 as usize;
                    this.closed.push((peer, why));
                    if this.links.remove(&peer).is_some() {
                        self.at(now + self.delay(node, peer), Event::Gone { node: peer, peer: node });
                    }
                }
                Output::Finished => this.finished_at = Some(now),
            }
        }
        self.send_next(node);
    }

    /// Puts the next thing a peer has to send on its uplink, if the uplink is free:
    /// messages before blocks, since a block can wait and a request for one cannot, and
    /// among blocks each peer's in turn.
    fn send_next(&mut self, node: usize) {
        let this = &mut self.nodes[node];
        if this.busy || !this.alive {
            return;
        }
        let after = this.turn;
        let in_turn = |links: &BTreeMap<usize, Link>, has: fn(&Link) -> bool| {
            let later = links.range(after + 1..).find(|(_, link)| has(link));
            later.or_else(|| links.range(..=after).find(|(_, link)| has(link))).map(|(peer, _)| *peer)
        };
        let to = in_turn(&this.links, |link| !link.control.is_empty())
            .or_else(|| in_turn(&this.links, |link| !link.blocks.is_empty()));
        let Some(to) = to else { return };
        let Some(link) = this.links.get_mut(&to) else { return };
        let (frame, size, block) = match link.control.pop_front() {
            Some(bytes) => {
                let size = bytes.len();
                (Frame::Control(bytes), size, None)
            }
            None => {
                let Some((request, good)) = link.blocks.pop_front() else { return };
                // Its turn is spent only by a block: messages are too small to count.
                this.turn = to;
                (Frame::Block { request, good }, PIECE_HEADER_LEN + request.length as usize, Some(request))
            }
        };
        this.busy = true;
        this.sent += size as u64;
        let sent = self.now + Duration::from_secs_f64(size as f64 / this.spec.up.max(1.0));
        let arrives = sent + self.delay(node, to);
        self.at(sent, Event::Sent { node, to, block });
        self.at(arrives, Event::Arrive { to, from: node, frame });
    }
}
