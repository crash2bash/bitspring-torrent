//! A torrent's description asked of peers (BEP 9): what somebody with only a magnet link
//! begins with.
//!
//! The description is the `info` dictionary, and the link has its hash. Peers say how
//! long it is and give it in pieces of 16 KiB; what the pieces make is believed only if
//! it has the hash. Until then nothing a peer says is taken on trust but one number, how
//! long the description is, and that is held under a limit and dropped with everything
//! else if what comes of it is wrong.
//!
//! Like the rest of the crate this does nothing itself: it is told what peers said and
//! says what to send them.

use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use crate::{
    hash,
    ids::{InfoHash, Sha256Digest},
    layers,
    picker::PeerKey,
    time::Time,
    torrent::{Hello, Outgoing},
    wire::{ExtendedHandshake, Message, MetadataMessage, UT_METADATA},
};

/// A piece of a description: all of them this long but the last.
pub const PIECE: u32 = 16 * 1024;
/// The longest description that is asked for at all. One of a torrent of a hundred
/// thousand pieces is two mebibytes.
pub const LONGEST: u32 = 32 * 1024 * 1024;
/// The number peers are told to send pieces of the description under.
pub const OUR_ID: u8 = 1;

/// How many pieces are asked of one peer at a time.
const AT_ONCE: u32 = 2;
/// How long a piece asked for is waited for before it is asked of another.
const WITHIN: Duration = Duration::from_secs(20);
/// How long a peer has to say whether it has the description to give.
const SAID_WITHIN: Duration = Duration::from_secs(20);

/// Something for the driver to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Send {
        peer: PeerKey,
        message: Outgoing,
    },
    /// Close the connection: the peer gave, all by itself, something that was not the
    /// description. It is forgotten here already, and is not one to go back to.
    Lied {
        peer: PeerKey,
    },
    /// Close the connection: there is nothing to be had of this peer now. It has no
    /// description to give, or would not, or did not say. It is forgotten here already;
    /// it has done no wrong, and room is made for one that can give.
    NoUse {
        peer: PeerKey,
    },
    /// The description, whole, with the hash the link has. Nothing more comes after it,
    /// unless more is asked for ([`Fetch::ask_layers`]).
    Done(Vec<u8>),
    /// What the pieces of the files are to hash to, which was asked for after the
    /// description: see [`layers::Output::Done`]. Nothing more comes after it.
    Layers(BTreeMap<Sha256Digest, Vec<Sha256Digest>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Missing,
    Asked(PeerKey, Time),
    Here(PeerKey),
}

#[derive(Debug, Default)]
struct Peer {
    since: Time,
    /// It has said what extensions it knows.
    greeted: bool,
    /// The port it says it listens on.
    listens: Option<u16>,
    /// The number it wants pieces of the description sent under, if it has them to give.
    their_id: Option<u8>,
    /// How long it says the description is.
    size: Option<u32>,
    /// Pieces asked of it and not come.
    owed: u32,
    /// It would not give a piece, or took too long: it is not asked again.
    unwilling: bool,
    /// What it calls itself, if it has said.
    client: Option<String>,
}

/// The fetching of one torrent's description.
#[derive(Debug)]
pub struct Fetch {
    hash: InfoHash,
    client: String,
    listen_port: Option<u16>,
    peers: BTreeMap<PeerKey, Peer>,
    /// How long the description is taken to be, by the word of the peers asked.
    size: Option<u32>,
    slots: Vec<Slot>,
    pieces: Vec<Vec<u8>>,
    /// What several peers gave between them was not the description, and which of them
    /// it was there was no saying: from then on it is taken from one peer at a time,
    /// and whoever gives a wrong one then is known.
    one_at_a_time: bool,
    /// The one it is being taken from, when it is one at a time.
    sole: Option<PeerKey>,
    out: VecDeque<Output>,
    done: bool,
    /// What is asked of the same peers once the description is here: what the pieces
    /// of its files are to hash to, of a torrent whose description does not say.
    layers: Option<Box<layers::Fetch>>,
}

fn pieces_of(size: u32) -> u32 {
    size.div_ceil(PIECE)
}

impl Fetch {
    /// `client` is what we are called and `listen_port` where peers reach us, both for
    /// the handshake.
    pub fn new(hash: InfoHash, client: &str, listen_port: Option<u16>) -> Fetch {
        Fetch {
            hash,
            client: client.to_owned(),
            listen_port,
            peers: BTreeMap::new(),
            size: None,
            slots: Vec::new(),
            pieces: Vec::new(),
            one_at_a_time: false,
            sole: None,
            out: VecDeque::new(),
            done: false,
            layers: None,
        }
    }

    /// The description is here already, from whoever has the torrent: nothing of it is
    /// asked of anybody, and what comes after it may be ([`Fetch::ask_layers`]).
    pub fn described(mut self) -> Fetch {
        self.done = true;
        self
    }

    /// The description has come and does not say what the pieces of its files are to
    /// hash to: that is asked of whoever is here, and of whoever comes, and given with
    /// [`Output::Layers`]. Those that are here stay as they are, with what they have
    /// said: those of them that are `still` connected, where whoever drives this let
    /// some go for what the description says without a word of it here.
    pub fn ask_layers(&mut self, mut layers: layers::Fetch, still: impl Fn(PeerKey) -> bool, now: Time) {
        if self.done {
            self.peers.retain(|key, _| still(*key));
            self.peers.keys().for_each(|key| layers.peer_connected(*key, now));
            self.layers = Some(Box::new(layers));
        }
    }

    pub fn poll(&mut self) -> Option<Output> {
        if let Some(output) = self.out.pop_front() {
            return Some(output);
        }
        Some(match self.layers.as_mut()?.poll()? {
            layers::Output::Send { peer, message } => Output::Send { peer, message },
            layers::Output::Lied { peer } => {
                self.peers.remove(&peer);
                Output::Lied { peer }
            }
            layers::Output::NoUse { peer } => {
                self.peers.remove(&peer);
                Output::NoUse { peer }
            }
            layers::Output::Done(layers) => Output::Layers(layers),
        })
    }

    /// Whether all that was asked for is here: the description, and what was asked
    /// for after it, if anything was.
    pub fn is_done(&self) -> bool {
        self.done && self.layers.as_ref().is_none_or(|layers| layers.is_done())
    }

    /// How many pieces are here and how many there are, once it is known how long the
    /// description is.
    pub fn progress(&self) -> Option<(u32, u32)> {
        if let Some(layers) = &self.layers {
            return Some(layers.progress());
        }
        let here = self.slots.iter().filter(|slot| matches!(slot, Slot::Here(_))).count() as u32;
        self.size.map(|_| (here, self.slots.len() as u32))
    }

    /// The port a peer says it listens on: where to go back to one that came to us.
    pub fn listens(&self, key: PeerKey) -> Option<u16> {
        self.peers.get(&key).and_then(|peer| peer.listens)
    }

    /// What a peer calls itself, if it has said: its own word, for showing.
    pub fn client(&self, key: PeerKey) -> Option<&str> {
        self.peers.get(&key).and_then(|peer| peer.client.as_deref())
    }

    pub fn peer_connected(&mut self, key: PeerKey, hello: Hello, now: Time) {
        if !hello.extended {
            // One that knows no extensions has no way to give a description. What
            // is asked for after it is asked without them.
            match &mut self.layers {
                Some(layers) => {
                    if hello.fast {
                        self.out.push_back(Output::Send { peer: key, message: Outgoing::HaveNone });
                    }
                    layers.peer_connected(key, now);
                }
                None => self.out.push_back(Output::NoUse { peer: key }),
            }
            return;
        }
        self.peers.insert(key, Peer { since: now, ..Peer::default() });
        let ours = ExtendedHandshake {
            m: vec![(UT_METADATA.to_owned(), OUR_ID)],
            client: Some(self.client.clone()).filter(|called| !called.is_empty()),
            listen_port: self.listen_port,
            ..ExtendedHandshake::default()
        };
        self.out.push_back(Output::Send { peer: key, message: Outgoing::Extended { id: 0, payload: ours.encode() } });
        // Between two that know the fast extension, what one has is the first thing said
        // (BEP 6); and of a torrent we cannot so much as count the pieces of, it is nothing.
        if hello.fast {
            self.out.push_back(Output::Send { peer: key, message: Outgoing::HaveNone });
        }
        if let Some(layers) = &mut self.layers {
            layers.peer_connected(key, now);
        }
    }

    pub fn peer_closed(&mut self, key: PeerKey) {
        if let Some(layers) = &mut self.layers {
            layers.peer_closed(key);
        }
        if self.peers.remove(&key).is_some() {
            for slot in &mut self.slots {
                if matches!(slot, Slot::Asked(of, _) if *of == key) {
                    *slot = Slot::Missing;
                }
            }
        }
    }

    /// A peer said something. Anything that is not about the description, or about what
    /// is asked for after it, is passed by.
    pub fn message(&mut self, key: PeerKey, message: &Message<'_>, now: Time) {
        let (done, all) = (self.done, self.is_done());
        if let Some(layers) = &mut self.layers {
            layers.message(key, message, now);
        }
        let Message::Extended { id, payload } = *message else { return };
        let Some(peer) = self.peers.get_mut(&key) else { return };
        match id {
            0 => {
                let Ok(theirs) = ExtendedHandshake::decode(payload) else { return };
                // A later handshake may name only what has changed: what it leaves
                // unsaid stays as it was.
                peer.greeted = true;
                if let Some(client) = theirs.client.as_ref().filter(|client| !client.trim().is_empty()) {
                    peer.client = Some(client.clone());
                }
                if let Some(change) = theirs.said_of(UT_METADATA) {
                    peer.their_id = change;
                }
                if let Some(size) = theirs.metadata_size {
                    peer.size = Some(size).filter(|size| (1..=LONGEST).contains(size));
                }
                if let Some(port) = theirs.listen_port.filter(|port| *port != 0) {
                    peer.listens = Some(port);
                }
            }
            OUR_ID => match MetadataMessage::decode(payload) {
                Ok(MetadataMessage::Data { piece, data, .. }) if !done => self.came(key, piece, data),
                Ok(MetadataMessage::Reject { piece }) if !done => {
                    peer.unwilling = true;
                    self.take_back(key, piece);
                }
                // All of it is here already.
                Ok(MetadataMessage::Data { .. } | MetadataMessage::Reject { .. }) => {}
                // We have nothing to give yet, and say so: nor while more is asked
                // for, which may be long. With all of it here, the torrent that
                // comes of it is what answers.
                Ok(MetadataMessage::Request { .. }) if all => {}
                Ok(MetadataMessage::Request { piece }) => {
                    if let Some(id) = peer.their_id {
                        let payload = MetadataMessage::Reject { piece }.encode();
                        self.out.push_back(Output::Send { peer: key, message: Outgoing::Extended { id, payload } });
                    }
                }
                Err(_) => {}
            },
            _ => {}
        }
        if !done {
            self.ask(now);
        }
    }

    /// Time has passed. To be called about once a second.
    pub fn tick(&mut self, now: Time) {
        if let Some(layers) = &mut self.layers {
            layers.tick(now);
        }
        if self.done {
            return;
        }
        for at in 0..self.slots.len() {
            if let Slot::Asked(of, since) = self.slots[at]
                && now.since(since) > WITHIN
            {
                if let Some(peer) = self.peers.get_mut(&of) {
                    peer.unwilling = true;
                }
                self.take_back(of, at as u32);
            }
        }
        self.ask(now);
    }

    /// A piece asked of a peer will not come from it.
    fn take_back(&mut self, key: PeerKey, piece: u32) {
        if let Some(slot) = self.slots.get_mut(piece as usize)
            && matches!(slot, Slot::Asked(of, _) if *of == key)
        {
            *slot = Slot::Missing;
            if let Some(peer) = self.peers.get_mut(&key) {
                peer.owed = peer.owed.saturating_sub(1);
            }
        }
    }

    /// A piece came. It is taken only from the peer it was asked of, and only if it is
    /// as long as that piece is.
    fn came(&mut self, key: PeerKey, piece: u32, data: &[u8]) {
        let Some(size) = self.size else { return };
        let Some(slot) = self.slots.get_mut(piece as usize) else { return };
        if !matches!(slot, Slot::Asked(of, _) if *of == key) {
            return;
        }
        let length = (size - piece * PIECE).min(PIECE);
        if let Some(peer) = self.peers.get_mut(&key) {
            peer.owed = peer.owed.saturating_sub(1);
        }
        if data.len() != length as usize {
            *slot = Slot::Missing;
            if let Some(peer) = self.peers.get_mut(&key) {
                peer.unwilling = true;
            }
            return;
        }
        *slot = Slot::Here(key);
        self.pieces[piece as usize] = data.to_vec();
        if self.slots.iter().all(|slot| matches!(slot, Slot::Here(_))) {
            self.whole();
        }
    }

    /// Every piece is here: it is the description if it has the hash, and if not, nothing
    /// of it is kept and nobody who gave a piece of it is asked again.
    fn whole(&mut self) {
        let bytes = std::mem::take(&mut self.pieces).concat();
        let v1 = self.hash.v1().is_none_or(|v1| hash::sha1(&bytes) == v1);
        let v2 = self.hash.v2().is_none_or(|v2| hash::sha256(&bytes) == v2);
        if v1 && v2 {
            self.done = true;
            self.out.push_back(Output::Done(bytes));
            return;
        }
        let mut gave: Vec<PeerKey> =
            self.slots.iter().filter_map(|slot| if let Slot::Here(of) = slot { Some(*of) } else { None }).collect();
        gave.sort();
        gave.dedup();
        self.size = None;
        self.slots.clear();
        self.sole = None;
        if let [alone] = gave[..] {
            // All of it was this one's: it lied.
            self.peers.remove(&alone);
            self.out.push_back(Output::Lied { peer: alone });
        } else {
            // One of them lied and the rest did not, and nobody is to be shut out for
            // having been asked beside a liar: it is found out by asking each alone.
            self.one_at_a_time = true;
        }
        for peer in self.peers.values_mut() {
            peer.owed = 0;
        }
    }

    /// Lets go of the peers there is nothing to be had of: one that has said it has no
    /// description to give, one that would not give or did not answer, one that has not
    /// said either way in the time it had. They hold places that others could have.
    fn weed(&mut self, now: Time) {
        let no_use = |peer: &Peer| {
            let cannot = peer.greeted && (peer.their_id.is_none() || peer.size.is_none());
            cannot || peer.unwilling || (!peer.greeted && now.since(peer.since) > SAID_WITHIN)
        };
        let going: Vec<PeerKey> = self.peers.iter().filter(|(_, peer)| no_use(peer)).map(|(key, _)| *key).collect();
        for key in going {
            self.peer_closed(key);
            self.out.push_back(Output::NoUse { peer: key });
        }
    }

    /// Asks whoever can give for what is missing.
    fn ask(&mut self, now: Time) {
        self.weed(now);
        // Nobody is left who could give a description of the length that was settled on,
        // and somebody is here who could give one of another: it is settled again. With
        // nobody at all, what has come is kept for whoever comes next.
        let able = |peer: &Peer| peer.their_id.is_some() && !peer.unwilling && peer.size.is_some();
        let (mut of_this, mut of_another) = (false, false);
        for peer in self.peers.values().filter(|peer| able(peer)) {
            if peer.size == self.size { of_this = true } else { of_another = true }
        }
        if self.size.is_some() && !of_this && of_another {
            self.size = None;
            self.slots.clear();
            self.pieces.clear();
            for peer in self.peers.values_mut() {
                peer.owed = 0;
            }
        }
        if self.size.is_none() {
            // The length most of those who could give it agree on; of two as common, the
            // shorter, which is the less to have fetched for nothing.
            let mut said: BTreeMap<u32, u32> = BTreeMap::new();
            for peer in self.peers.values().filter(|peer| peer.their_id.is_some() && !peer.unwilling) {
                if let Some(size) = peer.size {
                    *said.entry(size).or_default() += 1;
                }
            }
            let Some((size, _)) = said.into_iter().max_by_key(|(size, count)| (*count, std::cmp::Reverse(*size)))
            else {
                return;
            };
            self.size = Some(size);
            self.slots = vec![Slot::Missing; pieces_of(size) as usize];
            self.pieces = vec![Vec::new(); pieces_of(size) as usize];
        }
        if self.one_at_a_time {
            let still = |key: &PeerKey| self.peers.get(key).is_some_and(|peer| able(peer) && peer.size == self.size);
            if !self.sole.as_ref().is_some_and(still) {
                // Another's turn, from the beginning: what one gave is not put with
                // what the next gives.
                let next = self.peers.iter().find(|(_, peer)| able(peer) && peer.size == self.size);
                self.sole = next.map(|(key, _)| *key);
                self.slots.fill(Slot::Missing);
                self.pieces.iter_mut().for_each(Vec::clear);
                for peer in self.peers.values_mut() {
                    peer.owed = 0;
                }
            }
        }
        let mut missing = (0..self.slots.len()).filter(|at| self.slots[*at] == Slot::Missing).collect::<VecDeque<_>>();
        for (key, peer) in &mut self.peers {
            let Some(id) = peer.their_id else { continue };
            if peer.unwilling || peer.size != self.size || (self.one_at_a_time && self.sole != Some(*key)) {
                continue;
            }
            while peer.owed < AT_ONCE
                && let Some(piece) = missing.pop_front()
            {
                peer.owed += 1;
                self.slots[piece] = Slot::Asked(*key, now);
                let payload = MetadataMessage::Request { piece: piece as u32 }.encode();
                self.out.push_back(Output::Send { peer: *key, message: Outgoing::Extended { id, payload } });
            }
        }
    }
}

/// The piece of a description a peer asked for, as the message to answer with; a refusal
/// if there is no such piece. `id` is the number the peer wants it sent under.
pub fn serve(info: &[u8], piece: u32, id: u8) -> Outgoing {
    // The number is the peer's, and may be any: where the piece begins is worked out in
    // numbers wide enough for the largest of them, wherever this runs.
    let from = usize::try_from(u64::from(piece) * u64::from(PIECE)).ok();
    let message = match from.and_then(|from| info.get(from..)) {
        Some(rest) if !rest.is_empty() && info.len() <= LONGEST as usize => {
            let data = &rest[..rest.len().min(PIECE as usize)];
            MetadataMessage::Data { piece, total_size: info.len() as u32, data }
        }
        _ => MetadataMessage::Reject { piece },
    };
    Outgoing::Extended { id, payload: message.encode() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bencode, ids::Sha1Digest};

    const FAST: Hello = Hello {
        fast: true,
        extended: true,
        addr: None,
        dialed: false,
        dht: false,
        utp: false,
        told_nothing: false,
        server: false,
    };

    fn at(seconds: u64) -> Time {
        Time::from_micros(seconds * 1_000_000)
    }

    fn description(length: usize) -> Vec<u8> {
        (0..length).map(|at| (at * 7 + at / 251) as u8).collect()
    }

    fn fetch_of(info: &[u8]) -> Fetch {
        Fetch::new(InfoHash::V1(hash::sha1(info)), "test", Some(6881))
    }

    fn drain(fetch: &mut Fetch) -> Vec<Output> {
        std::iter::from_fn(|| fetch.poll()).collect()
    }

    /// The pieces asked of a peer, of everything there is to do.
    fn asked(outputs: &[Output], of: u32, id: u8) -> Vec<u32> {
        let request = |output: &Output| match output {
            Output::Send { peer, message: Outgoing::Extended { id: under, payload } }
                if *peer == PeerKey(of) && *under == id =>
            {
                match MetadataMessage::decode(payload) {
                    Ok(MetadataMessage::Request { piece }) => Some(piece),
                    _ => None,
                }
            }
            _ => None,
        };
        outputs.iter().filter_map(request).collect()
    }

    /// A peer comes that has the description to give, of the length it says, and wants
    /// to be asked under `id`.
    fn comes(fetch: &mut Fetch, key: u32, id: u8, size: u32, now: Time) {
        fetch.peer_connected(PeerKey(key), FAST, now);
        let theirs = ExtendedHandshake {
            m: vec![(UT_METADATA.to_owned(), id)],
            metadata_size: Some(size),
            ..ExtendedHandshake::default()
        };
        fetch.message(PeerKey(key), &Message::Extended { id: 0, payload: &theirs.encode() }, now);
    }

    fn gives(fetch: &mut Fetch, key: u32, info: &[u8], piece: u32, now: Time) {
        let Outgoing::Extended { payload, .. } = serve(info, piece, OUR_ID) else { unreachable!() };
        fetch.message(PeerKey(key), &Message::Extended { id: OUR_ID, payload: &payload }, now);
    }

    #[test]
    fn a_description_from_two_peers() {
        let info = description(5 * PIECE as usize + 100);
        let mut fetch = fetch_of(&info);
        assert_eq!(fetch.progress(), None);
        comes(&mut fetch, 1, 3, info.len() as u32, at(0));
        let outputs = drain(&mut fetch);
        // What we say first: that we take pieces of a description, and under which number.
        let Output::Send { message: Outgoing::Extended { id: 0, payload }, .. } = &outputs[0] else {
            panic!("{outputs:?}")
        };
        let ours = ExtendedHandshake::decode(payload).unwrap();
        assert_eq!((ours.id_of(UT_METADATA), ours.listen_port, ours.metadata_size), (Some(OUR_ID), Some(6881), None));
        // Two pieces at a time of one peer, under the number it asked for.
        assert_eq!(asked(&outputs, 1, 3), [0, 1]);
        comes(&mut fetch, 2, 9, info.len() as u32, at(0));
        assert_eq!(asked(&drain(&mut fetch), 2, 9), [2, 3]);
        assert_eq!(fetch.progress(), Some((0, 6)));

        gives(&mut fetch, 1, &info, 0, at(1));
        assert_eq!(asked(&drain(&mut fetch), 1, 3), [4]);
        // A piece from a peer it was not asked of, and one that was not asked at all.
        gives(&mut fetch, 2, &info, 1, at(1));
        gives(&mut fetch, 2, &info, 5, at(1));
        assert_eq!((fetch.progress(), drain(&mut fetch)), (Some((1, 6)), vec![]));
        for (peer, piece) in [(1, 1), (2, 2), (2, 3), (1, 4)] {
            gives(&mut fetch, peer, &info, piece, at(2));
        }
        // The last piece is the short one.
        let outputs = drain(&mut fetch);
        let last = [asked(&outputs, 1, 3), asked(&outputs, 2, 9)].concat();
        assert_eq!(last, [5]);
        assert!(!fetch.is_done());
        let giver = if asked(&outputs, 1, 3).is_empty() { 2 } else { 1 };
        gives(&mut fetch, giver, &info, 5, at(3));
        assert_eq!(drain(&mut fetch), [Output::Done(info)]);
        assert!(fetch.is_done());
    }

    #[test]
    fn what_the_pieces_are_to_hash_to_is_asked_of_the_same_peers_when_the_description_is_here() {
        use crate::{layout::BLOCK, merkle::FileTree, wire::HashRequest};
        let info = description(100);
        let mut fetch = fetch_of(&info);
        comes(&mut fetch, 1, 3, 100, at(0));
        drain(&mut fetch);
        // Nothing is asked for before the description is here.
        let layer: Vec<Sha256Digest> = (0..5u8).map(|piece| hash::sha256(&[piece])).collect();
        let tree = FileTree::over_pieces(layer.clone(), 2).unwrap();
        let wanted = || layers::Fetch::new(2 * BLOCK, &[(tree.root(), 5)]).unwrap();
        fetch.ask_layers(wanted(), |_| true, at(0));
        // Nor is anything asked of anybody where the description is here from the
        // first: but what comes after it.
        let mut given = fetch_of(&info).described();
        comes(&mut given, 1, 3, 100, at(0));
        assert_eq!((asked(&drain(&mut given), 1, 3), given.is_done()), (vec![], true));
        given.ask_layers(wanted(), |_| true, at(0));
        assert!(matches!(drain(&mut given)[..], [Output::Send { message: Outgoing::HashRequest(_), .. }]));
        gives(&mut fetch, 1, &info, 0, at(1));
        assert_eq!(drain(&mut fetch), [Output::Done(info.clone())]);
        // Then it is asked of who is here, with nothing said anew: but not of one that
        // was let go since, for what the description says.
        comes(&mut fetch, 0, 4, 100, at(1));
        drain(&mut fetch);
        fetch.ask_layers(wanted(), |key| key != PeerKey(0), at(1));
        let request = HashRequest { pieces_root: tree.root().0, base_layer: 1, index: 0, length: 8, proof_layers: 2 };
        let asks = Output::Send { peer: PeerKey(1), message: Outgoing::HashRequest(request) };
        assert_eq!((drain(&mut fetch), fetch.progress()), (vec![asks], Some((0, 1))));
        // One that comes is greeted as any is; and one that knows no extensions,
        // which is no use for a description, may have hashes to give.
        comes(&mut fetch, 3, 9, 100, at(1));
        let greeting = drain(&mut fetch);
        assert!(matches!(greeting[..], [Output::Send { .. }, Output::Send { message: Outgoing::HaveNone, .. }]));
        fetch.peer_closed(PeerKey(3));
        fetch.peer_connected(PeerKey(2), Hello { extended: false, ..FAST }, at(1));
        assert_eq!(drain(&mut fetch), [Output::Send { peer: PeerKey(2), message: Outgoing::HaveNone }]);
        // One that asks for the description is told no for as long as more is asked
        // for, as before. What comes of the description now is passed by, and time
        // passing lets nobody go for having none to give.
        let asked = MetadataMessage::Request { piece: 0 }.encode();
        fetch.message(PeerKey(1), &Message::Extended { id: OUR_ID, payload: &asked }, at(2));
        let told_no = MetadataMessage::Reject { piece: 0 }.encode();
        let no = Output::Send { peer: PeerKey(1), message: Outgoing::Extended { id: 3, payload: told_no } };
        assert_eq!((drain(&mut fetch), fetch.is_done()), (vec![no], false));
        gives(&mut fetch, 1, &info, 0, at(2));
        fetch.tick(at(25));
        assert_eq!(drain(&mut fetch), []);
        // One that does not answer is no use; what was asked of it is asked of the
        // other, and what that gives is what there is to know.
        fetch.tick(at(32));
        let after = drain(&mut fetch);
        let asks = Output::Send { peer: PeerKey(2), message: Outgoing::HashRequest(request) };
        assert_eq!(after, [Output::NoUse { peer: PeerKey(1) }, asks]);
        let (hashes, proof) = tree.prove(1, 0, 8, 2).unwrap();
        let hashes: Vec<u8> = hashes.iter().chain(&proof).flat_map(|hash| hash.0).collect();
        fetch.message(PeerKey(1), &Message::Hashes { request, hashes: &hashes }, at(33));
        assert_eq!(drain(&mut fetch), []);
        fetch.message(PeerKey(2), &Message::Hashes { request, hashes: &hashes }, at(33));
        assert_eq!(drain(&mut fetch), [Output::Layers(BTreeMap::from([(tree.root(), layer)]))]);
        assert_eq!(fetch.progress(), Some((1, 1)));
        // With all of it here, one that asks is answered by the torrent that comes of it.
        fetch.message(PeerKey(2), &Message::Extended { id: OUR_ID, payload: &asked }, at(34));
        assert!(fetch.is_done() && drain(&mut fetch).is_empty());
    }

    #[test]
    fn what_is_not_the_description_is_not_taken_for_it() {
        let info = description(2 * PIECE as usize);
        let wrong = description(2 * PIECE as usize + 1)[1..].to_vec();
        let mut fetch = fetch_of(&info);
        comes(&mut fetch, 1, 3, info.len() as u32, at(0));
        drain(&mut fetch);
        gives(&mut fetch, 1, &wrong, 0, at(1));
        gives(&mut fetch, 1, &wrong, 1, at(1));
        // Nothing of it is kept, and who gave it is not asked again.
        assert_eq!(drain(&mut fetch), [Output::Lied { peer: PeerKey(1) }]);
        assert_eq!(fetch.progress(), None);
        comes(&mut fetch, 2, 4, info.len() as u32, at(2));
        assert_eq!(asked(&drain(&mut fetch), 2, 4), [0, 1]);
        gives(&mut fetch, 2, &info, 0, at(3));
        gives(&mut fetch, 2, &info, 1, at(3));
        assert_eq!(drain(&mut fetch), [Output::Done(info)]);
    }

    #[test]
    fn of_two_that_gave_what_was_not_it_the_one_that_lied_is_found_and_the_other_kept() {
        let info = description(4 * PIECE as usize);
        let wrong = description(4 * PIECE as usize + 1)[1..].to_vec();
        for liar in [1, 2] {
            let honest = 3 - liar;
            let mut fetch = fetch_of(&info);
            comes(&mut fetch, 1, 3, info.len() as u32, at(0));
            comes(&mut fetch, 2, 3, info.len() as u32, at(0));
            let outputs = drain(&mut fetch);
            assert_eq!((asked(&outputs, 1, 3), asked(&outputs, 2, 3)), (vec![0, 1], vec![2, 3]));
            let of = |peer: u32| if peer == liar { &wrong } else { &info };
            for (peer, piece) in [(1, 0), (1, 1), (2, 2), (2, 3)] {
                gives(&mut fetch, peer, of(peer), piece, at(1));
            }
            // It is not the description, and neither is shut out for it: each is asked alone.
            let mut outputs = drain(&mut fetch);
            assert!(!fetch.is_done() && outputs.iter().all(|output| matches!(output, Output::Send { .. })));
            let mut shut_out = Vec::new();
            for round in 0..8 {
                let asked_of = |peer: u32| asked(&outputs, peer, 3);
                assert!(asked_of(1).is_empty() || asked_of(2).is_empty(), "one at a time");
                let turns: Vec<(u32, u32)> = [1, 2]
                    .into_iter()
                    .flat_map(|peer| asked_of(peer).into_iter().map(move |piece| (peer, piece)))
                    .collect();
                for (peer, piece) in turns {
                    gives(&mut fetch, peer, of(peer), piece, at(2 + round));
                }
                outputs = drain(&mut fetch);
                shut_out.extend(outputs.iter().filter_map(|output| match output {
                    Output::Lied { peer } => Some(peer.0),
                    _ => None,
                }));
                if fetch.is_done() {
                    break;
                }
            }
            assert!(fetch.is_done(), "liar {liar}");
            assert_eq!(outputs.last(), Some(&Output::Done(info.clone())));
            // The honest one is never shut out; the liar is, if its turn came before the end.
            assert!(!shut_out.contains(&honest), "liar {liar}: {shut_out:?}");
            assert_eq!(shut_out, if liar < honest { vec![liar] } else { vec![] });
        }
    }

    #[test]
    fn how_long_it_is_goes_by_what_most_say_and_never_past_the_limit() {
        let info = description(PIECE as usize + 5);
        let mut fetch = fetch_of(&info);
        // One that says it is longer than any is: it has said nothing.
        comes(&mut fetch, 1, 3, LONGEST + 1, at(0));
        assert_eq!((asked(&drain(&mut fetch), 1, 3), fetch.progress()), (vec![], None));
        // One that says it is short is believed, there being nobody else; then two say
        // otherwise, and are not asked while the first is being heard out.
        comes(&mut fetch, 2, 3, 10, at(0));
        assert_eq!(asked(&drain(&mut fetch), 2, 3), [0]);
        comes(&mut fetch, 3, 3, info.len() as u32, at(0));
        comes(&mut fetch, 4, 3, info.len() as u32, at(0));
        assert_eq!(asked(&drain(&mut fetch), 3, 3), []);
        // What the first gives is ten bytes that are not the description: it goes, and
        // the length the other two agree on is the one asked for now.
        gives(&mut fetch, 2, &[0; 10], 0, at(1));
        let outputs = drain(&mut fetch);
        assert_eq!(outputs[0], Output::Lied { peer: PeerKey(2) });
        assert_eq!((asked(&outputs, 3, 3), fetch.progress()), (vec![0, 1], Some((0, 2))));
        // A piece that is not as long as its place is not taken, and whoever sent it is
        // let go: what it was asked for is asked of the other.
        gives(&mut fetch, 3, &info[..PIECE as usize - 1], 0, at(2));
        assert_eq!(fetch.progress(), Some((0, 2)));
        let outputs = drain(&mut fetch);
        assert_eq!(outputs[0], Output::NoUse { peer: PeerKey(3) });
        assert_eq!(asked(&outputs, 4, 3), [0, 1]);
    }

    #[test]
    fn a_peer_that_will_not_give_or_does_not_answer_is_let_go() {
        let info = description(3 * PIECE as usize);
        let mut fetch = fetch_of(&info);
        let no_use = |peer: u32| Output::NoUse { peer: PeerKey(peer) };
        comes(&mut fetch, 1, 3, info.len() as u32, at(0));
        assert_eq!(asked(&drain(&mut fetch), 1, 3), [0, 1]);
        let refusal = MetadataMessage::Reject { piece: 0 }.encode();
        fetch.message(PeerKey(1), &Message::Extended { id: OUR_ID, payload: &refusal }, at(1));
        assert_eq!(drain(&mut fetch), [no_use(1)]);
        // Another is asked for all the first was; it gives one piece and not the next.
        comes(&mut fetch, 2, 5, info.len() as u32, at(1));
        assert_eq!(asked(&drain(&mut fetch), 2, 5), [0, 1]);
        gives(&mut fetch, 2, &info, 0, at(2));
        assert_eq!(asked(&drain(&mut fetch), 2, 5), [2]);
        fetch.tick(at(21));
        assert_eq!(drain(&mut fetch), []);
        // Twenty seconds on it is let go as well; what it gave is kept.
        fetch.tick(at(22));
        assert_eq!((drain(&mut fetch), fetch.progress()), (vec![no_use(2)], Some((1, 3))));
        comes(&mut fetch, 3, 7, info.len() as u32, at(22));
        assert_eq!(asked(&drain(&mut fetch), 3, 7), [1, 2]);
        // One that leaves gives back what it was asked for.
        comes(&mut fetch, 4, 7, info.len() as u32, at(22));
        assert_eq!(asked(&drain(&mut fetch), 4, 7), []);
        fetch.peer_closed(PeerKey(3));
        fetch.tick(at(23));
        assert_eq!(asked(&drain(&mut fetch), 4, 7), [1, 2]);
        gives(&mut fetch, 4, &info, 1, at(24));
        gives(&mut fetch, 4, &info, 2, at(24));
        assert_eq!(drain(&mut fetch), [Output::Done(info)]);
    }

    #[test]
    fn a_length_nobody_is_left_to_give_is_not_waited_for() {
        let info = description(2 * PIECE as usize);
        let mut fetch = fetch_of(&info);
        // One says it is a piece long and goes before giving it.
        comes(&mut fetch, 1, 3, PIECE, at(0));
        assert_eq!(asked(&drain(&mut fetch), 1, 3), [0]);
        fetch.peer_closed(PeerKey(1));
        assert_eq!(fetch.progress(), Some((0, 1)));
        // Another comes that says otherwise: it is the one to go by now.
        comes(&mut fetch, 2, 3, info.len() as u32, at(1));
        assert_eq!((asked(&drain(&mut fetch), 2, 3), fetch.progress()), (vec![0, 1], Some((0, 2))));
        gives(&mut fetch, 2, &info, 0, at(2));
        gives(&mut fetch, 2, &info, 1, at(2));
        assert_eq!(drain(&mut fetch), [Output::Done(info)]);
    }

    #[test]
    fn peers_that_cannot_give_are_let_go_and_one_that_asks_us_is_told_no() {
        let info = description(100);
        let mut fetch = fetch_of(&info);
        let no_use = |peer: u32| Output::NoUse { peer: PeerKey(peer) };
        // One that knows no extensions is said nothing to, and holds no place.
        fetch.peer_connected(PeerKey(1), Hello { extended: false, ..FAST }, at(0));
        assert_eq!(drain(&mut fetch), [no_use(1)]);
        // One that has no description either: it has the extension and no length to say.
        // It is told what we have, which is nothing, as the fast extension has it.
        fetch.peer_connected(PeerKey(2), FAST, at(0));
        let outputs = drain(&mut fetch);
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[1], Output::Send { peer: PeerKey(2), message: Outgoing::HaveNone });
        let theirs = ExtendedHandshake { m: vec![(UT_METADATA.to_owned(), 8)], ..ExtendedHandshake::default() };
        fetch.message(PeerKey(2), &Message::Extended { id: 0, payload: &theirs.encode() }, at(0));
        assert_eq!(drain(&mut fetch), [no_use(2)]);
        // One that says nothing of itself at all has twenty seconds to.
        fetch.peer_connected(PeerKey(3), Hello { fast: false, ..FAST }, at(1));
        assert_eq!(drain(&mut fetch).len(), 1);
        fetch.tick(at(21));
        assert_eq!(drain(&mut fetch), []);
        fetch.tick(at(22));
        assert_eq!(drain(&mut fetch), [no_use(3)]);

        // One that can give and asks us all the same is told we have none to give.
        comes(&mut fetch, 4, 8, 100, at(30));
        assert_eq!(asked(&drain(&mut fetch), 4, 8), [0]);
        // What it calls itself, once it has said, is kept for showing.
        assert_eq!(fetch.client(PeerKey(4)), None);
        let named = ExtendedHandshake { client: Some("Some Client 1.2".to_owned()), ..ExtendedHandshake::default() };
        fetch.message(PeerKey(4), &Message::Extended { id: 0, payload: &named.encode() }, at(30));
        assert_eq!((fetch.client(PeerKey(4)), fetch.client(PeerKey(9))), (Some("Some Client 1.2"), None));
        let request = MetadataMessage::Request { piece: 0 }.encode();
        fetch.message(PeerKey(4), &Message::Extended { id: OUR_ID, payload: &request }, at(31));
        let refusal = Outgoing::Extended { id: 8, payload: MetadataMessage::Reject { piece: 0 }.encode() };
        assert_eq!(drain(&mut fetch), [Output::Send { peer: PeerKey(4), message: refusal }]);
        // Rubbish under our number, and everything that is not about the description.
        fetch.message(PeerKey(4), &Message::Extended { id: OUR_ID, payload: b"nothing" }, at(31));
        fetch.message(PeerKey(4), &Message::HaveAll, at(31));
        fetch.message(PeerKey(9), &Message::Extended { id: 0, payload: &theirs.encode() }, at(31));
        assert_eq!(drain(&mut fetch), []);

        // A later handshake that names only what has changed leaves the rest as it was;
        // one that turns the extension off is one that has nothing to give any more.
        let only_this = bencode::Item::dict([("reqq", bencode::Item::Int(100))]).encode();
        fetch.message(PeerKey(4), &Message::Extended { id: 0, payload: &only_this }, at(32));
        assert_eq!((drain(&mut fetch), fetch.listens(PeerKey(4))), (vec![], None));
        let port = ExtendedHandshake { listen_port: Some(7000), ..ExtendedHandshake::default() };
        fetch.message(PeerKey(4), &Message::Extended { id: 0, payload: &port.encode() }, at(32));
        assert_eq!((drain(&mut fetch), fetch.listens(PeerKey(4))), (vec![], Some(7000)));
        gives(&mut fetch, 4, &info, 0, at(33));
        assert_eq!(drain(&mut fetch), [Output::Done(info.clone())]);
        let mut fetch = fetch_of(&info);
        comes(&mut fetch, 5, 8, 100, at(0));
        drain(&mut fetch);
        let off = ExtendedHandshake { m: vec![(UT_METADATA.to_owned(), 0)], ..ExtendedHandshake::default() };
        fetch.message(PeerKey(5), &Message::Extended { id: 0, payload: &off.encode() }, at(1));
        assert_eq!(drain(&mut fetch), [no_use(5)]);
    }

    #[test]
    fn a_description_is_given_in_pieces() {
        let info = description(PIECE as usize + 7);
        let piece = |at: u32| {
            let Outgoing::Extended { id: 4, payload } = serve(&info, at, 4) else { panic!() };
            payload
        };
        let first = piece(0);
        let expected = MetadataMessage::Data { piece: 0, total_size: info.len() as u32, data: &info[..PIECE as usize] };
        assert_eq!(MetadataMessage::decode(&first), Ok(expected));
        let second = piece(1);
        let expected = MetadataMessage::Data { piece: 1, total_size: info.len() as u32, data: &info[PIECE as usize..] };
        assert_eq!(MetadataMessage::decode(&second), Ok(expected));
        assert_eq!(MetadataMessage::decode(&piece(2)), Ok(MetadataMessage::Reject { piece: 2 }));
        assert_eq!(MetadataMessage::decode(&piece(u32::MAX)), Ok(MetadataMessage::Reject { piece: u32::MAX }));
        // A hybrid is believed only if it has both hashes.
        let hybrid = InfoHash::Hybrid { v1: hash::sha1(&info), v2: hash::sha256(&info) };
        let half = InfoHash::Hybrid { v1: Sha1Digest([0; 20]), v2: hash::sha256(&info) };
        for (hash, right) in [(hybrid, true), (half, false)] {
            let mut fetch = Fetch::new(hash, "test", None);
            comes(&mut fetch, 1, 3, info.len() as u32, at(0));
            gives(&mut fetch, 1, &info, 0, at(1));
            gives(&mut fetch, 1, &info, 1, at(1));
            assert_eq!(fetch.is_done(), right);
        }
    }
}
