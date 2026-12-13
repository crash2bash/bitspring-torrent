//! What the pieces of a v2 torrent's files are to hash to, asked of peers (BEP 52): what
//! somebody with a magnet link needs after the torrent's description, which has only
//! the root of each file's tree.
//!
//! A `.torrent` file has these hashes beside the description, as `piece layers`. One
//! who has the description alone asks peers for them, so many at a time, each run with
//! the hashes above it that bring it to the file's root: and nothing is taken from a
//! peer that does not come to the root, which is in the description and so as good as
//! the torrent's own hash. So nobody has to be believed, and a run that one peer gave
//! stands whatever another gives.
//!
//! Like the rest of the crate this does nothing itself: it is told what peers said and
//! says what to send them.

use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

use crate::{
    ids::Sha256Digest,
    merkle,
    picker::PeerKey,
    time::Time,
    torrent::Outgoing,
    wire::{HashRequest, Message},
};

/// How many runs of hashes are asked of one peer at a time.
pub const AT_ONCE: u32 = 4;
/// How long a run asked for is waited for, with nothing else coming from the peer
/// meanwhile, before it is taken for one that does not give them.
const WITHIN: Duration = Duration::from_secs(30);
/// How many times in a row a peer may say no before it is let go. One that gives says
/// no too, when it is asked faster than it likes: and then to all that was asked of it
/// at once, which is one time and not as many as were asked.
const REFUSALS: u32 = 4;
/// How long a peer that said no is left alone, for each time in a row that it has.
const REST: Duration = Duration::from_secs(1);

/// Something for the driver to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    Send {
        peer: PeerKey,
        message: Outgoing,
    },
    /// Close the connection: the peer gave hashes that are not the file's. It is
    /// forgotten here already, and is not one to go back to.
    Lied {
        peer: PeerKey,
    },
    /// Close the connection: there is nothing to be had of this peer now. It has no
    /// hashes to give, or would not, or did not say. It is forgotten here already; it
    /// has done no wrong, and room is made for one that can give.
    NoUse {
        peer: PeerKey,
    },
    /// The hashes of the pieces of every file that is more than a piece, by the file's
    /// root: what a `.torrent` file has as `piece layers`. Nothing more comes after it.
    Done(BTreeMap<Sha256Digest, Vec<Sha256Digest>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Missing,
    Asked(PeerKey, Time),
    Here,
}

#[derive(Debug)]
struct File {
    root: Sha256Digest,
    /// How many layers its root is above the hashes of blocks.
    height: u32,
    /// How many hashes are asked for at once: a power of two.
    run: u32,
    /// Its first run, among the runs of all files.
    first: usize,
    pieces: u32,
    /// The hashes of its pieces, as far as the last run that has come, those of runs
    /// before it that have not being nothing yet: room is made for what a peer gave
    /// and it was right, and not for what a description says there is to come.
    layer: Vec<Sha256Digest>,
}

#[derive(Debug, Default)]
struct Peer {
    /// Runs asked of it and not come.
    owed: u32,
    /// How many times in a row it has said no.
    refused: u32,
    /// When it last gave a run.
    gave: Option<Time>,
    /// It is not asked before then.
    rests_until: Option<Time>,
    /// It gave what was no answer, or took too long, or said no too often: it is not
    /// asked again.
    unwilling: bool,
}

/// The fetching of what the pieces of one torrent's files are to hash to.
#[derive(Debug)]
pub struct Fetch {
    /// The layer the hashes of pieces are, above those of blocks.
    base: u32,
    files: Vec<File>,
    by_root: BTreeMap<Sha256Digest, usize>,
    /// Every run of every file, and the file it is of.
    slots: Vec<(usize, Slot)>,
    /// The runs to ask for, in the order they are asked.
    missing: VecDeque<usize>,
    here: usize,
    peers: BTreeMap<PeerKey, Peer>,
    out: VecDeque<Output>,
    done: bool,
}

impl Fetch {
    /// For files by their roots, each with how many pieces it has: those of more than a
    /// piece ([`crate::metainfo::Info::layers_wanted`]). `None` for pieces of no length
    /// a v2 torrent has, and where there is nothing to ask for.
    pub fn new(piece_length: u32, wanted: &[(Sha256Digest, u32)]) -> Option<Fetch> {
        let base = merkle::piece_layer_height(piece_length)?;
        let (mut files, mut by_root, mut slots) = (Vec::new(), BTreeMap::new(), Vec::new());
        for (root, pieces) in wanted.iter().filter(|(_, pieces)| *pieces > 1) {
            if by_root.contains_key(root) {
                continue;
            }
            let above = merkle::height_of(u64::from(*pieces));
            // As many as the layer has, filled up, where that is fewer than may be
            // asked for at once.
            let run = 1u32.checked_shl(above)?.min(merkle::MAX_HASHES);
            by_root.insert(*root, files.len());
            let (first, layer) = (slots.len(), Vec::new());
            files.push(File { root: *root, height: base + above, run, first, pieces: *pieces, layer });
            slots.extend((0..pieces.div_ceil(run)).map(|_| (files.len() - 1, Slot::Missing)));
        }
        let missing = (0..slots.len()).collect();
        (!slots.is_empty()).then(|| Fetch {
            base,
            files,
            by_root,
            slots,
            missing,
            here: 0,
            peers: BTreeMap::new(),
            out: VecDeque::new(),
            done: false,
        })
    }

    pub fn poll(&mut self) -> Option<Output> {
        self.out.pop_front()
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    /// How many runs of hashes are here and how many there are.
    pub fn progress(&self) -> (u32, u32) {
        (self.here as u32, self.slots.len() as u32)
    }

    pub fn peer_connected(&mut self, key: PeerKey, now: Time) {
        if !self.done {
            self.peers.entry(key).or_default();
            self.ask(now);
        }
    }

    pub fn peer_closed(&mut self, key: PeerKey) {
        if self.peers.remove(&key).is_some() {
            self.take_back_all(key);
        }
    }

    /// A peer said something. Anything that is not hashes, or a no to a request for
    /// them, is passed by; and so are hashes nobody asked it for.
    pub fn message(&mut self, key: PeerKey, message: &Message<'_>, now: Time) {
        if self.done || !self.peers.contains_key(&key) {
            return;
        }
        match *message {
            Message::Hashes { request, hashes } => self.came(key, &request, hashes, now),
            Message::HashReject(request) => {
                let Some(slot) = self.asked_of(key, &request) else { return };
                self.slots[slot].1 = Slot::Missing;
                self.missing.push_front(slot);
                if let Some(peer) = self.peers.get_mut(&key) {
                    peer.owed = peer.owed.saturating_sub(1);
                    // A no while it is being left alone is to what was asked before
                    // the last one: the same time over.
                    if !peer.rests_until.is_some_and(|until| now < until) {
                        peer.refused += 1;
                        peer.rests_until = Some(now + REST * peer.refused);
                        peer.unwilling |= peer.refused >= REFUSALS;
                    }
                }
            }
            _ => return,
        }
        self.ask(now);
    }

    /// Time has passed. To be called about once a second.
    pub fn tick(&mut self, now: Time) {
        if self.done {
            return;
        }
        // One that is giving, however slowly, is waited for: what is asked of it
        // comes one after another, and the last of it no sooner than the rest.
        for (_, slot) in &self.slots {
            if let Slot::Asked(of, since) = *slot
                && let Some(peer) = self.peers.get_mut(&of)
                && now.since(peer.gave.map_or(since, |gave| gave.max(since))) > WITHIN
            {
                peer.unwilling = true;
            }
        }
        self.ask(now);
    }

    /// What is asked for a run.
    fn request(&self, slot: usize) -> HashRequest {
        let file = &self.files[self.slots[slot].0];
        HashRequest {
            pieces_root: file.root.0,
            base_layer: self.base,
            index: (slot - file.first) as u32 * file.run,
            length: file.run,
            // All the way to the root: nothing between is known that it could be
            // held against.
            proof_layers: file.height - self.base - 1,
        }
    }

    /// The run this is the request for, if it was asked of this peer and has not come.
    fn asked_of(&self, key: PeerKey, request: &HashRequest) -> Option<usize> {
        let file = &self.files[*self.by_root.get(&Sha256Digest(request.pieces_root))?];
        let slot = file.first + (request.index / file.run) as usize;
        let asked = matches!(self.slots.get(slot)?, (_, Slot::Asked(of, _)) if *of == key);
        (asked && self.request(slot) == *request).then_some(slot)
    }

    /// Hashes came. They are taken only from the peer they were asked of, and only if
    /// they come to the root of the file.
    fn came(&mut self, key: PeerKey, request: &HashRequest, hashes: &[u8], now: Time) {
        let Some(slot) = self.asked_of(key, request) else { return };
        let file = &mut self.files[self.slots[slot].0];
        let (hashes, rest) = hashes.as_chunks::<32>();
        let hashes: Vec<Sha256Digest> = hashes.iter().map(|hash| Sha256Digest(*hash)).collect();
        // As many above them as there are layers from where the run comes together
        // to the root: an answer of another shape is no answer to what was asked.
        let above = (file.height - self.base - file.run.trailing_zeros()) as usize;
        if !rest.is_empty() || hashes.len() != file.run as usize + above {
            self.slots[slot].1 = Slot::Missing;
            self.missing.push_front(slot);
            if let Some(peer) = self.peers.get_mut(&key) {
                peer.owed = peer.owed.saturating_sub(1);
                peer.unwilling = true;
            }
            return;
        }
        let (run, proof) = hashes.split_at(file.run as usize);
        if !merkle::verify_hashes(&file.root, file.height, self.base, request.index, run, proof) {
            self.peers.remove(&key);
            self.take_back_all(key);
            self.out.push_back(Output::Lied { peer: key });
            return;
        }
        // The file's own are kept; what fills the layer up after them stands for no
        // piece.
        let from = request.index as usize;
        let kept = (file.pieces as usize).saturating_sub(from).min(run.len());
        if file.layer.len() < from + kept {
            file.layer.resize(from + kept, Sha256Digest([0; 32]));
        }
        file.layer[from..from + kept].copy_from_slice(&run[..kept]);
        self.slots[slot].1 = Slot::Here;
        self.here += 1;
        if let Some(peer) = self.peers.get_mut(&key) {
            peer.owed = peer.owed.saturating_sub(1);
            peer.refused = 0;
            peer.rests_until = None;
            peer.gave = Some(now);
        }
        if self.here == self.slots.len() {
            self.done = true;
            self.missing.clear();
            let files = std::mem::take(&mut self.files);
            self.out.push_back(Output::Done(files.into_iter().map(|file| (file.root, file.layer)).collect()));
        }
    }

    /// Nothing that was asked of this peer will come from it: it is asked of others
    /// before anything else is, in the order it was.
    fn take_back_all(&mut self, key: PeerKey) {
        for (at, (_, slot)) in self.slots.iter_mut().enumerate().rev() {
            if matches!(slot, Slot::Asked(of, _) if *of == key) {
                *slot = Slot::Missing;
                self.missing.push_front(at);
            }
        }
    }

    /// Lets go of the peers there is nothing to be had of, and asks whoever may be
    /// asked for what is missing.
    fn ask(&mut self, now: Time) {
        if self.done {
            return;
        }
        let going: Vec<PeerKey> = self.peers.iter().filter(|(_, peer)| peer.unwilling).map(|(key, _)| *key).collect();
        for key in going {
            self.peer_closed(key);
            self.out.push_back(Output::NoUse { peer: key });
        }
        let keys: Vec<PeerKey> = self.peers.keys().copied().collect();
        for key in keys {
            while let Some(peer) = self.peers.get_mut(&key) {
                if peer.owed >= AT_ONCE || peer.rests_until.is_some_and(|until| now < until) {
                    break;
                }
                let Some(slot) = self.missing.pop_front() else { return };
                peer.owed += 1;
                self.slots[slot].1 = Slot::Asked(key, now);
                let message = Outgoing::HashRequest(self.request(slot));
                self.out.push_back(Output::Send { peer: key, message });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hash::sha256, layout::BLOCK, merkle::FileTree};

    fn at(millis: u64) -> Time {
        Time::from_micros(millis * 1000)
    }

    /// A file of so many pieces of two blocks: the hashes of its pieces and its tree.
    fn file(pieces: u32, seed: u8) -> (Vec<Sha256Digest>, FileTree) {
        let layer: Vec<Sha256Digest> =
            (0..pieces).map(|piece| sha256(&[&[seed][..], &piece.to_be_bytes()].concat())).collect();
        let tree = FileTree::over_pieces(layer.clone(), 2).unwrap();
        (layer, tree)
    }

    fn drain(fetch: &mut Fetch) -> Vec<Output> {
        std::iter::from_fn(|| fetch.poll()).collect()
    }

    fn asked(outputs: &[Output], of: u32) -> Vec<HashRequest> {
        let request = |output: &Output| match output {
            Output::Send { peer, message: Outgoing::HashRequest(request) } if *peer == PeerKey(of) => Some(*request),
            _ => None,
        };
        outputs.iter().filter_map(request).collect()
    }

    /// What one that has the file answers with.
    fn answer(tree: &FileTree, request: &HashRequest) -> Vec<u8> {
        let HashRequest { base_layer, index, length, proof_layers, .. } = *request;
        let (hashes, proof) = tree.prove(base_layer, index, length, proof_layers).unwrap();
        hashes.iter().chain(&proof).flat_map(|hash| hash.0).collect()
    }

    /// Answers everything asked of every peer, from these trees, until nothing more is
    /// asked: what came of it besides.
    fn serve(fetch: &mut Fetch, trees: &[&FileTree], now: Time) -> Vec<Output> {
        let mut rest = Vec::new();
        loop {
            let outputs = drain(fetch);
            if outputs.is_empty() {
                return rest;
            }
            for output in outputs {
                match output {
                    Output::Send { peer, message: Outgoing::HashRequest(request) } => {
                        let tree = trees.iter().find(|tree| tree.root().0 == request.pieces_root).unwrap();
                        let hashes = answer(tree, &request);
                        fetch.message(peer, &Message::Hashes { request, hashes: &hashes }, now);
                    }
                    other => rest.push(other),
                }
            }
        }
    }

    /// Answers these requests, which were asked and taken out already, and then
    /// everything else that is asked.
    fn serve_asked(fetch: &mut Fetch, tree: &FileTree, asked: &[HashRequest], now: Time) -> Vec<Output> {
        for request in asked {
            let hashes = answer(tree, request);
            fetch.message(PeerKey(1), &Message::Hashes { request: *request, hashes: &hashes }, now);
        }
        serve(fetch, &[tree], now)
    }

    #[test]
    fn the_hashes_of_every_files_pieces_come_from_whoever_has_them() {
        // One of five pieces, whose layer is asked for whole; one of two; one of
        // twelve hundred, which is three runs of five hundred and twelve, the last
        // mostly of what stands for no piece; and the first again, which is asked
        // for once.
        let ((small, small_tree), (two, two_tree), (large, large_tree)) = (file(5, 1), file(2, 2), file(1200, 3));
        let wanted = [(small_tree.root(), 5), (two_tree.root(), 2), (large_tree.root(), 1200), (small_tree.root(), 5)];
        let mut fetch = Fetch::new(2 * BLOCK, &wanted).unwrap();
        assert_eq!(fetch.progress(), (0, 5));
        fetch.peer_connected(PeerKey(1), at(0));
        let first = drain(&mut fetch);
        let whole = |root: Sha256Digest, length, proof_layers| HashRequest {
            pieces_root: root.0,
            base_layer: 1,
            index: 0,
            length,
            proof_layers,
        };
        let of_large = |index| HashRequest { index, ..whole(large_tree.root(), 512, 10) };
        // No more than so many of one peer at a time.
        assert_eq!(
            asked(&first, 1),
            [whole(small_tree.root(), 8, 2), whole(two_tree.root(), 2, 0), of_large(0), of_large(512)]
        );
        // What is left is asked of the next to come.
        fetch.peer_connected(PeerKey(2), at(0));
        for output in first {
            let Output::Send { peer, message } = output else { panic!() };
            let Outgoing::HashRequest(request) = message else { panic!() };
            let tree =
                [&small_tree, &two_tree, &large_tree].into_iter().find(|tree| tree.root().0 == request.pieces_root);
            let hashes = answer(tree.unwrap(), &request);
            fetch.message(peer, &Message::Hashes { request, hashes: &hashes }, at(1));
        }
        let rest = serve(&mut fetch, &[&large_tree], at(2));
        let [Output::Done(layers)] = &rest[..] else { panic!("{rest:?}") };
        assert_eq!(layers.len(), 3);
        assert_eq!((&layers[&small_tree.root()], &layers[&two_tree.root()]), (&small, &two));
        assert_eq!(layers[&large_tree.root()], large);
        assert!(fetch.is_done() && fetch.progress() == (5, 5));
        // Nothing more is asked of anybody, whoever comes or speaks.
        fetch.peer_connected(PeerKey(3), at(3));
        fetch.tick(at(100_000));
        assert_eq!(drain(&mut fetch), []);

        // Nothing to ask for, of files of one piece each, or of pieces of no length
        // there is.
        assert!(Fetch::new(2 * BLOCK, &[(small_tree.root(), 1)]).is_none());
        assert!(Fetch::new(3 * BLOCK, &wanted).is_none());
    }

    #[test]
    fn nothing_is_taken_that_does_not_come_to_the_root_and_whoever_gave_it_is_known() {
        let ((layer, tree), (_, other)) = (file(1200, 3), file(1200, 4));
        let mut fetch = Fetch::new(2 * BLOCK, &[(tree.root(), 1200)]).unwrap();
        fetch.peer_connected(PeerKey(1), at(0));
        fetch.peer_connected(PeerKey(2), at(0));
        let first = drain(&mut fetch);
        let (of_one, of_two) = (asked(&first, 1), asked(&first, 2));
        assert_eq!((of_one.len(), of_two.len()), (3, 0));
        // Hashes of another file, as a run of this one: a lie, and whoever told it is
        // let go for good. What was asked of it is asked of the other.
        let lie = answer(&other, &of_one[0]);
        fetch.message(PeerKey(1), &Message::Hashes { request: of_one[0], hashes: &lie }, at(1));
        let after = drain(&mut fetch);
        assert_eq!(after[0], Output::Lied { peer: PeerKey(1) });
        assert_eq!(asked(&after, 2).len(), 3);
        // Hashes nobody asked this peer for, and those of a request that was never
        // made, are passed by: so is a no to one.
        fetch.peer_connected(PeerKey(3), at(1));
        let unasked = HashRequest { index: 2048, ..of_one[0] };
        let hashes = answer(&tree, &of_one[0]);
        fetch.message(PeerKey(3), &Message::Hashes { request: of_one[0], hashes: &hashes }, at(1));
        fetch.message(PeerKey(9), &Message::Hashes { request: of_one[0], hashes: &hashes }, at(1));
        fetch.message(PeerKey(2), &Message::Hashes { request: unasked, hashes: &hashes }, at(1));
        fetch.message(PeerKey(2), &Message::HashReject(unasked), at(1));
        assert_eq!((drain(&mut fetch), fetch.progress()), (vec![], (0, 3)));
        // An answer with a hash too few is no answer: the peer is no use, and the
        // other has it all to give.
        let mut short = answer(&tree, &of_one[0]);
        short.truncate(short.len() - 32);
        fetch.message(PeerKey(2), &Message::Hashes { request: of_one[0], hashes: &short }, at(1));
        let rest = serve(&mut fetch, &[&tree], at(2));
        assert_eq!(rest, [Output::NoUse { peer: PeerKey(2) }, Output::Done(BTreeMap::from([(tree.root(), layer)]))]);
    }

    #[test]
    fn one_that_says_no_is_left_alone_a_while_and_let_go_if_it_goes_on() {
        let (layer, tree) = file(5000, 5);
        let mut fetch = Fetch::new(2 * BLOCK, &[(tree.root(), 5000)]).unwrap();
        fetch.peer_connected(PeerKey(1), at(0));
        let first = asked(&drain(&mut fetch), 1);
        assert_eq!(first.len(), AT_ONCE as usize);
        // It says no once: nothing is asked of it for a second, and then the same
        // again and the next.
        fetch.message(PeerKey(1), &Message::HashReject(first[0]), at(0));
        fetch.tick(at(900));
        assert_eq!(drain(&mut fetch), []);
        fetch.tick(at(1000));
        assert_eq!(asked(&drain(&mut fetch), 1), [first[0]]);
        // What it gives after that makes it one that gives: it may say no again, one
        // time less than so many in a row, and is still asked.
        let hashes = answer(&tree, &first[1]);
        fetch.message(PeerKey(1), &Message::Hashes { request: first[1], hashes: &hashes }, at(1000));
        assert_eq!((asked(&drain(&mut fetch), 1).len(), fetch.progress()), (1, (1, 10)));
        let mut now = 1000;
        for _ in 0..REFUSALS - 1 {
            fetch.message(PeerKey(1), &Message::HashReject(first[0]), at(now));
            assert_eq!(drain(&mut fetch), []);
            now += 5000;
            fetch.tick(at(now));
            assert_eq!(asked(&drain(&mut fetch), 1), [first[0]]);
        }
        // A no to everything that was asked of it at once is one no: it is asked for
        // all of it again when it has been left alone, and gives.
        let mut fetch = Fetch::new(2 * BLOCK, &[(tree.root(), 5000)]).unwrap();
        fetch.peer_connected(PeerKey(1), at(0));
        let first = asked(&drain(&mut fetch), 1);
        for round in 0..REFUSALS as u64 - 1 {
            for request in &first {
                fetch.message(PeerKey(1), &Message::HashReject(*request), at(round * 5000));
            }
            assert_eq!(drain(&mut fetch), []);
            fetch.tick(at(round * 5000 + 4000));
            let mut again = asked(&drain(&mut fetch), 1);
            again.sort_by_key(|request| request.index);
            assert_eq!(again, first);
        }
        let rest = serve_asked(&mut fetch, &tree, &first, at(20_000));
        assert_eq!(rest, [Output::Done(BTreeMap::from([(tree.root(), layer.clone())]))]);

        // So many times in a row, and it is no use; and one that does not answer at
        // all is no use either, when it has had its time.
        let mut fetch = Fetch::new(2 * BLOCK, &[(tree.root(), 5000)]).unwrap();
        fetch.peer_connected(PeerKey(1), at(0));
        let first = asked(&drain(&mut fetch), 1);
        for refusal in 1..=REFUSALS {
            fetch.message(PeerKey(1), &Message::HashReject(first[0]), at(u64::from(refusal) * 5000));
            let after = drain(&mut fetch);
            assert_eq!(after.contains(&Output::NoUse { peer: PeerKey(1) }), refusal == REFUSALS, "{refusal}");
            fetch.tick(at(u64::from(refusal) * 5000 + 4000));
            drain(&mut fetch);
        }
        fetch.peer_connected(PeerKey(2), at(1_000_000));
        let second = asked(&drain(&mut fetch), 2);
        assert_eq!(second.len(), AT_ONCE as usize);
        fetch.tick(at(1_030_000));
        assert_eq!(drain(&mut fetch), []);
        // One that gives, however slowly, has its time again from when it last gave.
        let hashes = answer(&tree, &second[0]);
        fetch.message(PeerKey(2), &Message::Hashes { request: second[0], hashes: &hashes }, at(1_030_000));
        assert_eq!(asked(&drain(&mut fetch), 2).len(), 1);
        fetch.tick(at(1_060_000));
        assert_eq!(drain(&mut fetch), []);
        fetch.tick(at(1_061_000));
        assert_eq!(drain(&mut fetch), [Output::NoUse { peer: PeerKey(2) }]);
        // One that goes is asked nothing more, and what was asked of it is asked of
        // whoever comes next: from the beginning, and to the end.
        fetch.peer_connected(PeerKey(3), at(1_061_000));
        assert_eq!(asked(&drain(&mut fetch), 3).len(), AT_ONCE as usize);
        fetch.peer_closed(PeerKey(3));
        fetch.peer_connected(PeerKey(4), at(1_062_000));
        let rest = serve(&mut fetch, &[&tree], at(1_062_000));
        assert_eq!(rest, [Output::Done(BTreeMap::from([(tree.root(), layer)]))]);
    }
}
