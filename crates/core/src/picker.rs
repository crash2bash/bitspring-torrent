//! Which block to ask which peer for.
//!
//! The order is: what a stream is waiting for; then pieces of files of a higher priority
//! before any of a lower one; among those the pieces the fewest peers have, since those are
//! the ones a swarm loses first; among equally rare ones a piece already begun before a new
//! one, since only a whole piece can be checked, kept and given to others; and among equals,
//! any, by chance, so that the peers of a swarm do not all go for the same piece.
//!
//! A piece is not one peer's. Its blocks are handed out one by one to whoever asks next and
//! has it, so a fast peer and a slow one finish it together, and a peer that leaves takes
//! with it only the blocks it was asked for. A block can be asked of a second peer while
//! the first still owes it ([`Picker::pick_again`]): whichever answers first is taken and
//! the other is told to stop. That is what keeps one stalled peer from holding up the last
//! block of a piece, or the last piece of a torrent.
//!
//! Every piece that can be picked lies in a bucket of the pieces as good as itself, and
//! moving it to another bucket when a peer comes, goes or says it has a piece takes the
//! same time whether the torrent has a hundred pieces or a million.

use std::{collections::BTreeMap, sync::Arc};

use crate::{
    bitfield::Bitfield,
    layout::{Block, Layout},
};

/// A peer, as whoever drives the picker numbers them. Nothing is known of it here but
/// what it was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerKey(pub u32);

/// A piece nobody wants: of a file that was not chosen.
pub const SKIP: u8 = 0;
/// What a piece has until told otherwise.
pub const NORMAL: u8 = 4;
/// The highest priority there is.
pub const HIGHEST: u8 = 7;

/// How pieces of the same priority are chosen among.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// The piece the fewest peers have.
    Rarest,
    /// The first piece of the torrent that is not there yet: for somebody who will open
    /// the file before it is whole.
    InOrder,
    /// The piece the most peers have. For a peer that has stopped answering: whatever it
    /// is asked for may never come, so let it be something anyone else can give.
    Commonest,
}

/// What became of a block that arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arrival {
    /// Whether it was needed. It was not if the block, or its whole piece, was there already.
    pub fresh: bool,
    /// Peers the same block was asked of, who can be told not to send it.
    pub cancel: [Option<PeerKey>; 2],
    /// Whether that was the last block of its piece, which can now be checked.
    pub piece_complete: bool,
}

impl Arrival {
    const UNWANTED: Arrival = Arrival { fresh: false, cancel: [None, None], piece_complete: false };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Nothing of it asked for, nothing of it here.
    Open,
    /// Begun, with blocks still to ask for.
    Partial,
    /// Every block asked for or here: nothing to pick until one is given up or fails.
    Full,
    Have,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Free,
    Asked(PeerKey),
    AskedTwice(PeerKey, PeerKey),
    /// Here, and from whom: if the piece fails its check, one of those it came from lied.
    Done(PeerKey),
}

struct Partial {
    slots: Box<[Slot]>,
    free: u32,
    done: u32,
}

#[derive(Clone, Copy)]
struct Meta {
    /// Connected peers that have it, seeds not counted (see [`Picker::seed_joined`]).
    peers: u16,
    priority: u8,
    state: State,
    /// The bucket it lies in, and where in it.
    bucket: u16,
    at: u32,
}

const NO_BUCKET: u16 = u16::MAX;
/// Pieces more peers than this have are all "common": telling 300 from 400 buys nothing.
const RARITY_LEVELS: u16 = 256;
const BUCKETS_PER_PRIORITY: u16 = RARITY_LEVELS * 2;
const BUCKETS: usize = BUCKETS_PER_PRIORITY as usize * HIGHEST as usize;

pub struct Picker {
    layout: Arc<Layout>,
    pieces: Vec<Meta>,
    /// Pieces that can be picked, by how good a pick they are: the first bucket first.
    /// Within a bucket the order is chance.
    buckets: Vec<Vec<u32>>,
    /// A bit for every bucket that is not empty, so the empty ones cost nothing to pass.
    occupied: Vec<u64>,
    /// How many pickable pieces each priority has; index 0 is the highest.
    in_priority: [u32; HIGHEST as usize],
    partials: BTreeMap<u32, Partial>,
    urgent: Vec<u32>,
    have: Bitfield,
    wanted: Bitfield,
    seeds: u32,
    /// Below this no piece is missing that could be picked in order.
    first_missing: u32,
    partial_limit: usize,
    rng: u64,
}

impl Picker {
    /// A picker for a torrent of which `have` is already here. `seed` decides every choice
    /// among equals: the same seed and the same events give the same picks.
    pub fn new(layout: Arc<Layout>, have: &Bitfield, seed: u64) -> Picker {
        let count = layout.piece_count();
        let blank = Meta { peers: 0, priority: NORMAL, state: State::Open, bucket: NO_BUCKET, at: 0 };
        let mut picker = Picker {
            layout,
            pieces: vec![blank; count as usize],
            buckets: vec![Vec::new(); BUCKETS],
            occupied: vec![0; BUCKETS.div_ceil(64)],
            in_priority: [0; HIGHEST as usize],
            partials: BTreeMap::new(),
            urgent: Vec::new(),
            have: Bitfield::new(count),
            wanted: Bitfield::new(count),
            seeds: 0,
            first_missing: 0,
            partial_limit: usize::MAX,
            rng: scrambled(seed),
        };
        for piece in 0..count {
            if have.get(piece) {
                picker.pieces[piece as usize].state = State::Have;
                picker.have.set(piece, true);
            }
            picker.refresh(piece);
        }
        picker
    }

    // ---- What is here and what is wanted ----

    pub fn have(&self) -> &Bitfield {
        &self.have
    }

    /// Pieces that are wanted and not here.
    pub fn wanted(&self) -> &Bitfield {
        &self.wanted
    }

    /// Whether everything wanted is here.
    pub fn is_finished(&self) -> bool {
        self.wanted.none()
    }

    /// Whether a peer with these pieces has any we want and lack: whether to tell it we
    /// are interested.
    pub fn is_interesting(&self, has: &Bitfield) -> bool {
        has.intersects(&self.wanted)
    }

    /// How many connected peers have a piece.
    pub fn availability(&self, piece: u32) -> u32 {
        self.pieces.get(piece as usize).map_or(0, |m| u32::from(m.peers) + self.seeds)
    }

    /// How many wanted pieces no connected peer has. While this is not zero the torrent
    /// cannot finish, however fast its peers are: the one honest answer to "why is it stuck".
    pub fn unavailable(&self) -> u32 {
        if self.seeds > 0 {
            return 0;
        }
        self.wanted.ones().filter(|piece| self.pieces[*piece as usize].peers == 0).count() as u32
    }

    /// Whether there is nothing left to ask anybody for: every block that is wanted and
    /// not here has been asked of some peer. From then on, how soon the torrent is whole
    /// is how soon the slowest of those peers answers.
    pub fn all_asked(&self) -> bool {
        self.occupied.iter().all(|word| *word == 0)
    }

    /// Pieces begun and not yet checked.
    pub fn partial_count(&self) -> usize {
        self.partials.len()
    }

    pub fn priority(&self, piece: u32) -> u8 {
        self.pieces.get(piece as usize).map_or(SKIP, |m| m.priority)
    }

    /// Sets a piece's priority, [`SKIP`] to [`HIGHEST`]. What was already asked of peers
    /// for a piece now skipped is still taken when it comes.
    pub fn set_priority(&mut self, piece: u32, priority: u8) {
        if let Some(meta) = self.pieces.get_mut(piece as usize) {
            meta.priority = priority.min(HIGHEST);
            self.refresh(piece);
        }
    }

    /// The pieces a stream is waiting for, the most pressing first. They are picked
    /// before everything else, however low their priority and however common they are;
    /// a piece that is skipped stays skipped, and whoever opens a stream on a file that
    /// was not chosen has to choose it first.
    pub fn set_urgent(&mut self, pieces: &[u32]) {
        self.urgent.clear();
        self.urgent.extend(pieces.iter().filter(|p| (**p as usize) < self.pieces.len()));
    }

    /// With more pieces begun than this, begun pieces are finished before any piece is
    /// begun, however rare. A hundred pieces each nearly whole are worth nothing yet.
    pub fn set_partial_limit(&mut self, limit: usize) {
        self.partial_limit = limit;
    }

    // ---- Who has what ----

    /// A peer that has everything connected. Seeds are counted apart: one coming or going
    /// changes how rare every piece is by the same amount, so no piece need move. Whoever
    /// calls this for a peer calls [`Picker::seed_left`] for it, and not `peer_left`.
    pub fn seed_joined(&mut self) {
        self.seeds += 1;
    }

    pub fn seed_left(&mut self) {
        self.seeds = self.seeds.saturating_sub(1);
    }

    /// A peer with these pieces connected.
    pub fn peer_joined(&mut self, has: &Bitfield) {
        for piece in has.ones() {
            self.peer_has(piece);
        }
    }

    /// A peer with these pieces left. `has` is what it had by the end: what it came with
    /// and every piece it said it got since.
    pub fn peer_left(&mut self, has: &Bitfield) {
        for piece in has.ones() {
            self.peer_lost(piece);
        }
    }

    /// A connected peer got a piece.
    pub fn peer_has(&mut self, piece: u32) {
        if let Some(meta) = self.pieces.get_mut(piece as usize) {
            meta.peers = meta.peers.saturating_add(1);
            self.refresh(piece);
        }
    }

    /// A connected peer no longer has a piece it said it had.
    pub fn peer_lost(&mut self, piece: u32) {
        if let Some(meta) = self.pieces.get_mut(piece as usize) {
            meta.peers = meta.peers.saturating_sub(1);
            self.refresh(piece);
        }
    }

    // ---- Picking ----

    /// Chooses up to `want` blocks to ask of `peer`, which has the pieces in `has`, and
    /// puts them at the end of `out`. They count as asked for from now on: each has to
    /// come back as [`Picker::received`] or [`Picker::gave_up`].
    pub fn pick(&mut self, peer: PeerKey, has: &Bitfield, want: usize, order: Order, out: &mut Vec<Block>) {
        if want == 0 {
            return;
        }
        let target = out.len().saturating_add(want);

        for i in 0..self.urgent.len() {
            let piece = self.urgent[i];
            if self.pieces[piece as usize].bucket != NO_BUCKET && has.get(piece) {
                self.take(piece, peer, target, out);
                if out.len() >= target {
                    return;
                }
            }
        }

        if self.partials.len() > self.partial_limit {
            let mut begun: Vec<(u8, u32, u32)> = self
                .partials
                .iter()
                .filter(|(piece, partial)| {
                    partial.free > 0 && self.pieces[**piece as usize].bucket != NO_BUCKET && has.get(**piece)
                })
                .map(|(piece, partial)| (HIGHEST - self.pieces[*piece as usize].priority, partial.free, *piece))
                .collect();
            // The highest priority first, and of those the nearest to being whole.
            begun.sort_unstable();
            for (_, _, piece) in begun {
                self.take(piece, peer, target, out);
                if out.len() >= target {
                    return;
                }
            }
        }

        match order {
            Order::InOrder => self.pick_in_order(peer, has, target, out),
            Order::Rarest | Order::Commonest => self.pick_by_rarity(peer, has, target, order, out),
        }
    }

    fn pick_by_rarity(&mut self, peer: PeerKey, has: &Bitfield, target: usize, order: Order, out: &mut Vec<Block>) {
        let mut buckets: Vec<u16> = self.occupied_buckets().collect();
        if order == Order::Commonest {
            // Priorities stay in their order; within one, the common end comes first.
            buckets.sort_unstable_by_key(|b| (b / BUCKETS_PER_PRIORITY, u16::MAX - b));
        }
        for bucket in buckets {
            let bucket = usize::from(bucket);
            let mut i = 0;
            while let Some(&piece) = self.buckets[bucket].get(i) {
                if !has.get(piece) {
                    i += 1;
                    continue;
                }
                self.take(piece, peer, target, out);
                if out.len() >= target {
                    return;
                }
                // With every block asked for, the piece left the bucket and another lies
                // in its place: look at this place again.
                if self.buckets[bucket].get(i) == Some(&piece) {
                    i += 1;
                }
            }
        }
    }

    fn pick_in_order(&mut self, peer: PeerKey, has: &Bitfield, target: usize, out: &mut Vec<Block>) {
        while self.pieces.get(self.first_missing as usize).is_some_and(|m| m.state == State::Have) {
            self.first_missing += 1;
        }
        for priority in (1..=HIGHEST).rev() {
            if self.in_priority[usize::from(HIGHEST - priority)] == 0 {
                continue;
            }
            for piece in self.first_missing..self.pieces.len() as u32 {
                let meta = &self.pieces[piece as usize];
                if meta.priority == priority && meta.bucket != NO_BUCKET && has.get(piece) {
                    self.take(piece, peer, target, out);
                    if out.len() >= target {
                        return;
                    }
                }
            }
        }
    }

    /// Chooses up to `want` blocks that were asked of one other peer and have not come,
    /// to be asked of `peer` as well, and puts them at the end of `out`. Which of them are
    /// worth asking twice is the caller's to say, in `worth`, of each block and the peer
    /// that owes it: one that has been owed too long, by a peer that is slower than this
    /// one. The pieces a stream waits for are offered first, then those nearest to whole.
    pub fn pick_again(
        &mut self,
        peer: PeerKey,
        has: &Bitfield,
        want: usize,
        worth: impl FnMut(Block, PeerKey) -> bool,
        out: &mut Vec<Block>,
    ) {
        self.again(peer, has, want, false, worth, out);
    }

    /// As [`Picker::pick_again`], of the pieces a stream waits for and of no others:
    /// for before anything new is asked for, when a block of any other piece asked
    /// twice would be a block of what is waited for not asked at all.
    pub fn pick_urgent_again(
        &mut self,
        peer: PeerKey,
        has: &Bitfield,
        want: usize,
        worth: impl FnMut(Block, PeerKey) -> bool,
        out: &mut Vec<Block>,
    ) {
        self.again(peer, has, want, true, worth, out);
    }

    fn again(
        &mut self,
        peer: PeerKey,
        has: &Bitfield,
        want: usize,
        urgent_only: bool,
        mut worth: impl FnMut(Block, PeerKey) -> bool,
        out: &mut Vec<Block>,
    ) {
        if want == 0 {
            return;
        }
        let target = out.len().saturating_add(want);
        // Where a piece stands among those a stream waits for, if it is one of them.
        let pressing = |piece: &u32| self.urgent.iter().position(|urgent| urgent == piece);
        let mut begun: Vec<(bool, u32, u32)> = self
            .partials
            .iter()
            .filter(|(piece, partial)| has.get(**piece) && partial.done + partial.free < partial.slots.len() as u32)
            // What is wanted no more is taken if it comes, and not asked for again.
            .filter(|(piece, _)| self.pieces[**piece as usize].priority > SKIP)
            .filter_map(|(piece, partial)| match (urgent_only, pressing(piece)) {
                // Among those alone, in the order they are waited for: the piece being
                // read before the one after it, however near to whole that one is.
                (true, Some(place)) => Some((false, place as u32, *piece)),
                (true, None) => None,
                (false, place) => Some((place.is_none(), partial.slots.len() as u32 - partial.done, *piece)),
            })
            .collect();
        begun.sort_unstable();
        for (_, _, piece) in begun {
            let Some(partial) = self.partials.get_mut(&piece) else { continue };
            for (index, slot) in partial.slots.iter_mut().enumerate() {
                let block = Block { piece, index: index as u32 };
                if let Slot::Asked(first) = *slot
                    && first != peer
                    && worth(block, first)
                {
                    *slot = Slot::AskedTwice(first, peer);
                    out.push(block);
                    if out.len() >= target {
                        return;
                    }
                }
            }
        }
    }

    /// Asks `peer` for free blocks of a piece until `out` holds `target`.
    fn take(&mut self, piece: u32, peer: PeerKey, target: usize, out: &mut Vec<Block>) {
        let blocks = self.layout.blocks_in(piece);
        let partial = self.partials.entry(piece).or_insert_with(|| Partial::new(blocks));
        for (index, slot) in partial.slots.iter_mut().enumerate() {
            if out.len() >= target {
                break;
            }
            if *slot == Slot::Free {
                *slot = Slot::Asked(peer);
                partial.free -= 1;
                out.push(Block { piece, index: index as u32 });
            }
        }
        self.settle(piece);
    }

    // ---- What became of what was asked ----

    /// A block came from `peer`, asked for or not.
    pub fn received(&mut self, block: Block, peer: PeerKey) -> Arrival {
        let Some(meta) = self.pieces.get(block.piece as usize) else { return Arrival::UNWANTED };
        let blocks = self.layout.blocks_in(block.piece);
        if meta.state == State::Have || block.index >= blocks {
            return Arrival::UNWANTED;
        }
        let partial = self.partials.entry(block.piece).or_insert_with(|| Partial::new(blocks));
        let slot = &mut partial.slots[block.index as usize];
        let others = |asked: &[PeerKey]| {
            let mut cancel = [None, None];
            for (place, other) in cancel.iter_mut().zip(asked.iter().filter(|p| **p != peer)) {
                *place = Some(*other);
            }
            cancel
        };
        let cancel = match *slot {
            Slot::Done(_) => return Arrival::UNWANTED,
            Slot::Free => {
                partial.free -= 1;
                [None, None]
            }
            Slot::Asked(a) => others(&[a]),
            Slot::AskedTwice(a, b) => others(&[a, b]),
        };
        *slot = Slot::Done(peer);
        partial.done += 1;
        let piece_complete = partial.done as usize == partial.slots.len();
        self.settle(block.piece);
        Arrival { fresh: true, cancel, piece_complete }
    }

    /// A block asked of `peer` will not come from it: it said so, it choked us, it left,
    /// or it took too long. The block can be picked again unless another peer still owes it.
    pub fn gave_up(&mut self, block: Block, peer: PeerKey) {
        let Some(partial) = self.partials.get_mut(&block.piece) else { return };
        let Some(slot) = partial.slots.get_mut(block.index as usize) else { return };
        match *slot {
            Slot::Asked(a) if a == peer => {
                *slot = Slot::Free;
                partial.free += 1;
            }
            Slot::AskedTwice(a, b) if a == peer => *slot = Slot::Asked(b),
            Slot::AskedTwice(a, b) if b == peer => *slot = Slot::Asked(a),
            _ => return,
        }
        self.settle(block.piece);
    }

    /// A whole piece was checked and is right.
    pub fn piece_passed(&mut self, piece: u32) {
        let Some(meta) = self.pieces.get_mut(piece as usize) else { return };
        meta.state = State::Have;
        self.partials.remove(&piece);
        self.have.set(piece, true);
        self.urgent.retain(|p| *p != piece);
        self.refresh(piece);
    }

    /// Who each block of a begun piece came from, by the block's number; nobody for a block
    /// that is not here. Asked before [`Picker::piece_failed`], which forgets it, by whoever
    /// means to find out later which of them it was that lied.
    pub fn senders(&self, piece: u32) -> Vec<Option<PeerKey>> {
        let Some(partial) = self.partials.get(&piece) else { return Vec::new() };
        let sender = |slot: &Slot| match slot {
            Slot::Done(peer) => Some(*peer),
            _ => None,
        };
        partial.slots.iter().map(sender).collect()
    }

    /// A whole piece was checked and is wrong: all of it is to be fetched again. Gives the
    /// peers its blocks came from. One of them sent rubbish, and if there is only one,
    /// that one did.
    pub fn piece_failed(&mut self, piece: u32) -> Vec<PeerKey> {
        let Some(partial) = self.partials.remove(&piece) else { return Vec::new() };
        let mut from: Vec<PeerKey> = partial
            .slots
            .iter()
            .filter_map(|slot| match slot {
                Slot::Done(peer) => Some(*peer),
                _ => None,
            })
            .collect();
        from.sort_unstable();
        from.dedup();
        self.pieces[piece as usize].state = State::Open;
        self.refresh(piece);
        from
    }

    /// One block was checked on its own and is wrong, which a v2 torrent can tell: only
    /// it is to be fetched again. Gives the peer it came from.
    pub fn block_failed(&mut self, block: Block) -> Option<PeerKey> {
        let partial = self.partials.get_mut(&block.piece)?;
        let slot = partial.slots.get_mut(block.index as usize)?;
        let Slot::Done(from) = *slot else { return None };
        *slot = Slot::Free;
        partial.free += 1;
        partial.done -= 1;
        self.settle(block.piece);
        Some(from)
    }

    /// Pieces begun that are wanted no more, of which nobody owes a block: what is here
    /// of them waits for the rest, which is not coming.
    pub fn stranded(&self) -> Vec<u32> {
        let owed = |slot: &Slot| matches!(slot, Slot::Asked(_) | Slot::AskedTwice(..));
        let stranded = |piece: u32, partial: &Partial| {
            self.priority(piece) == SKIP && partial.free > 0 && !partial.slots.iter().any(owed)
        };
        self.partials.iter().filter(|(piece, partial)| stranded(**piece, partial)).map(|(piece, _)| *piece).collect()
    }

    /// A piece that was here is not any more: its file was deleted, or a later check
    /// found the disk had spoiled it.
    pub fn piece_lost(&mut self, piece: u32) {
        let Some(meta) = self.pieces.get_mut(piece as usize) else { return };
        if meta.state == State::Have {
            meta.state = State::Open;
            self.have.set(piece, false);
            self.first_missing = self.first_missing.min(piece);
            self.refresh(piece);
        }
    }

    // ---- Keeping the buckets ----

    /// Sets a begun piece's state from its blocks, and puts it where it now belongs.
    fn settle(&mut self, piece: u32) {
        let Some(partial) = self.partials.get(&piece) else { return };
        let state = if partial.free as usize == partial.slots.len() {
            // Everything asked for was given up: it is as if never begun.
            self.partials.remove(&piece);
            State::Open
        } else if partial.free == 0 {
            State::Full
        } else {
            State::Partial
        };
        self.pieces[piece as usize].state = state;
        self.refresh(piece);
    }

    /// Puts a piece in the bucket its priority, rarity and state call for, or in none.
    fn refresh(&mut self, piece: u32) {
        let meta = self.pieces[piece as usize];
        self.wanted.set(piece, meta.priority > SKIP && meta.state != State::Have);
        let pickable = meta.priority > SKIP && matches!(meta.state, State::Open | State::Partial);
        let bucket = if pickable {
            let rarity = meta.peers.min(RARITY_LEVELS - 1);
            // A piece already begun comes before one as rare that is not.
            let untouched = u16::from(meta.state == State::Open);
            u16::from(HIGHEST - meta.priority) * BUCKETS_PER_PRIORITY + rarity * 2 + untouched
        } else {
            NO_BUCKET
        };
        if bucket == meta.bucket {
            return;
        }
        if meta.bucket != NO_BUCKET {
            self.take_out(piece);
        }
        if bucket != NO_BUCKET {
            self.put_in(piece, bucket);
        }
    }

    fn take_out(&mut self, piece: u32) {
        let Meta { bucket, at, .. } = self.pieces[piece as usize];
        let pieces = &mut self.buckets[usize::from(bucket)];
        pieces.swap_remove(at as usize);
        if let Some(moved) = pieces.get(at as usize) {
            self.pieces[*moved as usize].at = at;
        }
        if pieces.is_empty() {
            self.occupied[usize::from(bucket) / 64] &= !(1 << (bucket % 64));
        }
        self.in_priority[usize::from(bucket / BUCKETS_PER_PRIORITY)] -= 1;
        self.pieces[piece as usize].bucket = NO_BUCKET;
    }

    fn put_in(&mut self, piece: u32, bucket: u16) {
        let chance = self.chance();
        let pieces = &mut self.buckets[usize::from(bucket)];
        // At a place drawn by chance, which keeps the whole bucket in an order of chance.
        let at = (chance % (pieces.len() as u64 + 1)) as usize;
        pieces.push(piece);
        let last = pieces.len() - 1;
        pieces.swap(at, last);
        let moved = pieces[last];
        self.pieces[moved as usize].at = last as u32;
        self.pieces[piece as usize].at = at as u32;
        self.pieces[piece as usize].bucket = bucket;
        self.occupied[usize::from(bucket) / 64] |= 1 << (bucket % 64);
        self.in_priority[usize::from(bucket / BUCKETS_PER_PRIORITY)] += 1;
    }

    fn occupied_buckets(&self) -> impl Iterator<Item = u16> + '_ {
        self.occupied.iter().enumerate().flat_map(|(at, word)| {
            let mut word = *word;
            std::iter::from_fn(move || {
                if word == 0 {
                    return None;
                }
                let bit = word.trailing_zeros();
                word &= word - 1;
                Some((at as u32 * 64 + bit) as u16)
            })
        })
    }

    /// The next number of a sequence that looks like chance and is the same for the same
    /// seed (xorshift64*).
    fn chance(&mut self) -> u64 {
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

/// A seed made fit to start the sequence from: small seeds, which are the ones people
/// choose, would start it with small numbers, and zero would never leave zero (splitmix64).
fn scrambled(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (z ^ (z >> 31)).max(1)
}

impl Partial {
    fn new(blocks: u32) -> Partial {
        Partial { slots: vec![Slot::Free; blocks as usize].into(), free: blocks, done: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::BLOCK;

    const A: PeerKey = PeerKey(1);
    const B: PeerKey = PeerKey(2);
    const C: PeerKey = PeerKey(3);

    /// A torrent of `pieces` pieces of `blocks` blocks each, none of it here.
    fn picker(pieces: u32, blocks: u32) -> Picker {
        seeded(pieces, blocks, 7)
    }

    fn seeded(pieces: u32, blocks: u32, seed: u64) -> Picker {
        let piece = blocks * BLOCK;
        let layout = Layout::end_to_end(piece, [u64::from(piece) * u64::from(pieces)]).unwrap();
        Picker::new(Arc::new(layout), &Bitfield::new(pieces), seed)
    }

    fn having(pieces: u32, which: &[u32]) -> Bitfield {
        let mut has = Bitfield::new(pieces);
        for piece in which {
            has.set(*piece, true);
        }
        has
    }

    fn pick(picker: &mut Picker, peer: PeerKey, has: &Bitfield, want: usize, order: Order) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        picker.pick(peer, has, want, order, &mut out);
        picker.check();
        out.into_iter().map(|b| (b.piece, b.index)).collect()
    }

    fn pieces_picked(picker: &mut Picker, peer: PeerKey, has: &Bitfield, order: Order) -> Vec<u32> {
        pick(picker, peer, has, usize::MAX, order).into_iter().map(|(piece, _)| piece).collect()
    }

    impl Picker {
        /// Everything that has to hold whatever happened.
        fn check(&self) {
            let mut in_buckets = 0;
            for (bucket, pieces) in self.buckets.iter().enumerate() {
                let bit = self.occupied[bucket / 64] >> (bucket % 64) & 1 == 1;
                assert_eq!(bit, !pieces.is_empty(), "bucket {bucket}");
                for (at, piece) in pieces.iter().enumerate() {
                    let meta = &self.pieces[*piece as usize];
                    assert_eq!((usize::from(meta.bucket), meta.at as usize), (bucket, at), "piece {piece}");
                    in_buckets += 1;
                }
            }
            assert_eq!(self.in_priority.iter().sum::<u32>(), in_buckets);
            for (piece, meta) in self.pieces.iter().enumerate() {
                let piece = piece as u32;
                let partial = self.partials.get(&piece);
                let state = match partial {
                    _ if meta.state == State::Have => State::Have,
                    None => State::Open,
                    Some(p) if p.free == 0 => State::Full,
                    Some(_) => State::Partial,
                };
                assert_eq!(meta.state, state, "piece {piece}");
                assert_eq!(self.have.get(piece), meta.state == State::Have);
                assert_eq!(self.wanted.get(piece), meta.priority > 0 && meta.state != State::Have);
                let pickable = meta.priority > 0 && matches!(meta.state, State::Open | State::Partial);
                assert_eq!(meta.bucket != NO_BUCKET, pickable, "piece {piece}");
                if let Some(p) = partial {
                    assert_ne!(meta.state, State::Have, "a piece that is here has no blocks to keep track of");
                    assert_eq!(p.free as usize, p.slots.iter().filter(|s| **s == Slot::Free).count());
                    assert_eq!(p.done as usize, p.slots.iter().filter(|s| matches!(s, Slot::Done(_))).count());
                    assert!((p.free as usize) < p.slots.len(), "a piece nothing is asked of is not begun");
                }
            }
        }
    }

    #[test]
    fn the_rarest_piece_first() {
        let mut picker = picker(4, 1);
        picker.peer_joined(&having(4, &[0, 1, 2, 3]));
        picker.peer_joined(&having(4, &[0, 1, 2]));
        picker.peer_joined(&having(4, &[0, 1]));
        picker.peer_joined(&having(4, &[0]));
        assert_eq!((0..4).map(|p| picker.availability(p)).collect::<Vec<_>>(), [4, 3, 2, 1]);
        let all = Bitfield::full(4);
        assert_eq!(pieces_picked(&mut picker, A, &all, Order::Rarest), [3, 2, 1, 0]);
    }

    #[test]
    fn the_commonest_first_for_a_peer_that_may_never_answer() {
        let mut picker = picker(4, 1);
        picker.peer_joined(&having(4, &[0, 1, 2]));
        picker.peer_joined(&having(4, &[1, 2]));
        picker.peer_joined(&having(4, &[2]));
        picker.set_priority(3, HIGHEST);
        let all = Bitfield::full(4);
        // The priority still comes before how common a piece is.
        assert_eq!(pieces_picked(&mut picker, A, &all, Order::Commonest), [3, 2, 1, 0]);
    }

    #[test]
    fn a_higher_priority_before_any_rarity() {
        let mut picker = picker(4, 1);
        picker.peer_joined(&having(4, &[0, 1, 2]));
        picker.peer_joined(&having(4, &[0, 1]));
        picker.set_priority(0, HIGHEST);
        picker.set_priority(3, 1);
        picker.set_priority(2, SKIP);
        let all = Bitfield::full(4);
        // Piece 0 is the most common and goes first; piece 3 the rarest and goes last;
        // piece 2 is not wanted at all.
        assert_eq!(pieces_picked(&mut picker, A, &all, Order::Rarest), [0, 1, 3]);
        assert!(!picker.wanted().get(2));
    }

    #[test]
    fn a_peer_is_asked_only_for_what_it_has() {
        let mut picker = picker(5, 2);
        let has = having(5, &[1, 3]);
        picker.peer_joined(&has);
        let mut picked = pieces_picked(&mut picker, A, &has, Order::Rarest);
        picked.dedup();
        picked.sort_unstable();
        assert_eq!(picked, [1, 3]);
        assert!(pick(&mut picker, B, &has, 10, Order::Rarest).is_empty(), "all of it is asked for");
        assert!(pick(&mut picker, B, &Bitfield::new(5), 10, Order::Rarest).is_empty());
    }

    #[test]
    fn in_order_when_asked_to() {
        let mut picker = picker(5, 1);
        picker.peer_joined(&having(5, &[0, 1, 2, 3]));
        picker.peer_joined(&having(5, &[0, 1]));
        picker.piece_passed(0);
        let all = Bitfield::full(5);
        assert_eq!(pieces_picked(&mut picker, A, &all, Order::InOrder), [1, 2, 3, 4]);
        // And a piece that was lost is gone back for.
        picker.piece_lost(0);
        assert_eq!(pieces_picked(&mut picker, B, &all, Order::InOrder), [0]);
    }

    #[test]
    fn what_a_stream_waits_for_before_everything() {
        let mut picker = picker(6, 1);
        picker.peer_joined(&having(6, &[0, 1, 2, 3, 4]));
        picker.set_priority(5, HIGHEST);
        picker.set_priority(3, SKIP);
        picker.set_urgent(&[4, 3, 2, 99]);
        let all = Bitfield::full(6);
        let picked = pieces_picked(&mut picker, A, &all, Order::Rarest);
        // In the stream's order, then the highest priority; piece 3 is skipped, stream or not.
        assert_eq!(picked[..3], [4, 2, 5]);
        assert!(!picked.contains(&3));
        picker.piece_passed(4);
        assert!(!picker.urgent.contains(&4));
    }

    #[test]
    fn a_piece_begun_is_finished_before_another_is_begun() {
        let mut picker = picker(3, 4);
        let all = Bitfield::full(3);
        picker.seed_joined();
        let first = pick(&mut picker, A, &all, 2, Order::Rarest);
        let piece = first[0].0;
        assert_eq!(first, [(piece, 0), (piece, 1)]);
        // Another peer takes the rest of the same piece, and only then a new one.
        let second = pick(&mut picker, B, &all, 3, Order::Rarest);
        assert_eq!(second[..2], [(piece, 2), (piece, 3)]);
        assert_ne!(second[2].0, piece);
        assert_eq!(picker.partial_count(), 2);
    }

    #[test]
    fn blocks_that_arrive() {
        let mut picker = picker(2, 2);
        let all = Bitfield::full(2);
        picker.seed_joined();
        let picked = pick(&mut picker, A, &all, 2, Order::Rarest);
        let piece = picked[0].0;
        let block = |index| Block { piece, index };

        let arrival = picker.received(block(0), A);
        assert_eq!(arrival, Arrival { fresh: true, cancel: [None, None], piece_complete: false });
        assert_eq!(picker.received(block(0), A), Arrival::UNWANTED, "twice");
        // From a peer it was not asked of: taken all the same, and the one asked can stop.
        let arrival = picker.received(block(1), B);
        assert_eq!(arrival, Arrival { fresh: true, cancel: [Some(A), None], piece_complete: true });
        picker.check();
        assert!(pick(&mut picker, C, &having(2, &[piece]), 9, Order::Rarest).is_empty(), "nothing left to ask");

        picker.piece_passed(piece);
        picker.check();
        assert!(picker.have().get(piece));
        assert_eq!(picker.received(block(0), A), Arrival::UNWANTED);
        assert_eq!(picker.received(Block { piece: 9, index: 0 }, A), Arrival::UNWANTED);
        assert_eq!(picker.received(Block { piece: 1 - piece, index: 9 }, A), Arrival::UNWANTED);
        assert!(!picker.is_finished());
        // A block nobody asked for, of a piece nobody began.
        let other = 1 - piece;
        assert!(picker.received(Block { piece: other, index: 1 }, C).fresh);
        assert!(picker.received(Block { piece: other, index: 0 }, C).piece_complete);
        picker.piece_passed(other);
        assert!(picker.is_finished());
        assert!(!picker.is_interesting(&all));
        picker.check();
    }

    #[test]
    fn a_piece_that_fails_its_check_is_fetched_again() {
        let mut picker = picker(1, 3);
        let all = Bitfield::full(1);
        picker.seed_joined();
        pick(&mut picker, A, &all, 2, Order::Rarest);
        pick(&mut picker, B, &all, 1, Order::Rarest);
        for (index, peer) in [(0, A), (1, A), (2, B)] {
            picker.received(Block { piece: 0, index }, peer);
        }
        assert_eq!(picker.piece_failed(0), [A, B], "one of these two");
        picker.check();
        assert_eq!(pick(&mut picker, C, &all, 9, Order::Rarest), [(0, 0), (0, 1), (0, 2)]);
        assert_eq!(picker.piece_failed(5), []);
    }

    #[test]
    fn a_block_that_fails_alone_is_fetched_alone() {
        let mut picker = picker(1, 3);
        let all = Bitfield::full(1);
        picker.seed_joined();
        pick(&mut picker, A, &all, 3, Order::Rarest);
        for index in 0..3 {
            picker.received(Block { piece: 0, index }, if index == 1 { B } else { A });
        }
        assert_eq!(picker.block_failed(Block { piece: 0, index: 1 }), Some(B));
        assert_eq!(picker.block_failed(Block { piece: 0, index: 1 }), None);
        picker.check();
        assert_eq!(pick(&mut picker, C, &all, 9, Order::Rarest), [(0, 1)]);
        assert!(picker.received(Block { piece: 0, index: 1 }, C).piece_complete);
    }

    #[test]
    fn what_a_peer_gives_up_can_be_asked_of_another() {
        let mut picker = picker(1, 2);
        let all = Bitfield::full(1);
        picker.seed_joined();
        assert_eq!(pick(&mut picker, A, &all, 9, Order::Rarest), [(0, 0), (0, 1)]);
        picker.gave_up(Block { piece: 0, index: 1 }, B);
        assert!(pick(&mut picker, B, &all, 9, Order::Rarest).is_empty(), "it was not B's to give up");
        picker.gave_up(Block { piece: 0, index: 1 }, A);
        picker.check();
        assert_eq!(pick(&mut picker, B, &all, 9, Order::Rarest), [(0, 1)]);
        // With all of it given up the piece is as if never begun.
        picker.gave_up(Block { piece: 0, index: 0 }, A);
        picker.gave_up(Block { piece: 0, index: 1 }, B);
        picker.check();
        assert_eq!(picker.partial_count(), 0);
        picker.gave_up(Block { piece: 0, index: 7 }, A);
        picker.gave_up(Block { piece: 3, index: 0 }, A);
    }

    #[test]
    fn a_block_asked_of_a_second_peer() {
        let mut picker = picker(2, 2);
        let all = Bitfield::full(2);
        picker.seed_joined();
        let picked = pick(&mut picker, A, &all, 3, Order::Rarest);
        let (whole, begun) = (picked[0].0, picked[2].0);

        let mut again = Vec::new();
        picker.pick_again(A, &all, 9, |_, _| true, &mut again);
        assert!(again.is_empty(), "not of the peer that already owes it");
        // Of what a stream waits for and of nothing else, where that is what is asked.
        let offered = std::cell::RefCell::new(Vec::new());
        let looked_at = |block, _| {
            offered.borrow_mut().push(block);
            false
        };
        picker.pick_urgent_again(B, &all, 9, looked_at, &mut again);
        assert_eq!(*offered.borrow(), []);
        picker.set_urgent(&[begun]);
        picker.pick_urgent_again(B, &all, 9, looked_at, &mut again);
        assert_eq!(*offered.borrow(), [Block { piece: begun, index: 0 }]);
        // In the order they are waited for, and not the nearest to whole first.
        offered.borrow_mut().clear();
        picker.set_urgent(&[begun, whole]);
        picker.pick_urgent_again(B, &all, 9, looked_at, &mut again);
        assert_eq!(offered.borrow().iter().map(|block| block.piece).collect::<Vec<_>>(), [begun, whole, whole]);
        // And a piece that is wanted no more is asked of nobody again, either way.
        offered.borrow_mut().clear();
        picker.set_priority(begun, SKIP);
        picker.pick_urgent_again(B, &all, 9, looked_at, &mut again);
        picker.pick_again(B, &all, 9, looked_at, &mut again);
        assert!(offered.borrow().iter().all(|block| block.piece == whole) && offered.borrow().len() == 4);
        picker.set_priority(begun, NORMAL);
        picker.set_urgent(&[]);
        assert!(again.is_empty());
        let mut asked_about = Vec::new();
        picker.pick_again(
            B,
            &all,
            9,
            |block, owes| {
                asked_about.push((block, owes));
                block.index == 0
            },
            &mut again,
        );
        // The piece nearest to whole is offered first; here both lack as much, so by number.
        assert_eq!(asked_about.len(), 3);
        assert!(asked_about.iter().all(|(_, owes)| *owes == A));
        assert_eq!(again.len(), 2);
        assert!(again.iter().all(|b| b.index == 0));
        picker.check();

        again.clear();
        picker.pick_again(C, &all, 9, |_, _| true, &mut again);
        assert_eq!(again, [Block { piece: whole, index: 1 }], "twice is as many times as a block is asked for");

        // Whoever answers first is taken, and the other told to stop.
        let arrival = picker.received(Block { piece: begun, index: 0 }, B);
        assert_eq!(arrival.cancel, [Some(A), None]);
        // One of the two giving up leaves the other owing it.
        picker.gave_up(Block { piece: whole, index: 0 }, A);
        assert!(pick(&mut picker, C, &having(2, &[whole]), 9, Order::Rarest).is_empty());
        picker.gave_up(Block { piece: whole, index: 0 }, B);
        assert_eq!(pick(&mut picker, C, &having(2, &[whole]), 9, Order::Rarest), [(whole, 0)]);
        picker.check();
    }

    #[test]
    fn too_many_pieces_begun() {
        let mut picker = picker(4, 2);
        picker.peer_joined(&having(4, &[0, 1]));
        // Pieces 2 and 3 are rarer (nobody but the seed has them) and would go first.
        picker.seed_joined();
        let all = Bitfield::full(4);
        let common = having(4, &[0, 1]);
        assert_eq!(pick(&mut picker, A, &common, 1, Order::Rarest).len(), 1);
        let begun = picker.partials.keys().copied().next().unwrap();
        picker.set_partial_limit(0);
        assert_eq!(pick(&mut picker, B, &all, 1, Order::Rarest), [(begun, 1)]);
    }

    #[test]
    fn the_same_seed_picks_the_same() {
        let all = Bitfield::full(64);
        let picks = |seed| {
            let mut picker = seeded(64, 1, seed);
            picker.seed_joined();
            pieces_picked(&mut picker, A, &all, Order::Rarest)
        };
        assert_eq!(picks(1), picks(1));
        assert_ne!(picks(1), picks(2));
        let mut sorted = picks(3);
        sorted.sort_unstable();
        assert_eq!(sorted, (0..64).collect::<Vec<_>>(), "every piece, once");
        assert_ne!(picks(3), sorted, "and not simply in order");
    }

    #[test]
    fn what_nobody_has() {
        let mut picker = picker(4, 1);
        assert_eq!(picker.unavailable(), 4);
        let has = having(4, &[0, 1]);
        picker.peer_joined(&has);
        assert_eq!(picker.unavailable(), 2);
        assert!(picker.is_interesting(&has));
        picker.set_priority(3, SKIP);
        assert_eq!(picker.unavailable(), 1);
        picker.seed_joined();
        assert_eq!(picker.unavailable(), 0);
        picker.seed_left();
        picker.peer_left(&has);
        picker.check();
        assert_eq!(picker.unavailable(), 3);
        assert_eq!(picker.availability(0), 0);
        picker.piece_passed(0);
        picker.piece_passed(1);
        assert!(!picker.is_interesting(&has));
    }

    #[test]
    fn what_is_here_at_the_start() {
        let layout = Arc::new(Layout::end_to_end(BLOCK, [u64::from(BLOCK) * 3 + 1]).unwrap());
        let mut picker = Picker::new(layout, &having(4, &[0, 2]), 1);
        picker.check();
        picker.seed_joined();
        let all = Bitfield::full(4);
        let mut picked = pick(&mut picker, A, &all, 9, Order::Rarest);
        picked.sort_unstable();
        assert_eq!(picked, [(1, 0), (3, 0)]);
    }

    /// Not a check of anything: how long the common things take on a torrent of a million
    /// pieces. `cargo test -p torrent-core --release a_million_pieces -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn a_million_pieces() {
        use std::time::Instant;
        let pieces = 1_000_000;
        let started = Instant::now();
        let mut picker = seeded(pieces, 16, 5);
        println!("made in {:?}", started.elapsed());

        let mut dice = 88172645463325252u64;
        let mut roll = move |sides: u32| {
            dice ^= dice << 13;
            dice ^= dice >> 7;
            dice ^= dice << 17;
            (dice % u64::from(sides)) as u32
        };
        let mut peers = Vec::new();
        let started = Instant::now();
        for peer in 0..200 {
            let mut has = Bitfield::new(pieces);
            for piece in 0..pieces {
                has.set(piece, roll(100) < 30 + peer % 60);
            }
            picker.peer_joined(&has);
            peers.push(has);
        }
        println!("200 peers with bitfields joined in {:?} ({:?} each)", started.elapsed(), started.elapsed() / 200);

        let started = Instant::now();
        for _ in 0..1_000_000 {
            picker.peer_has(roll(pieces));
        }
        println!("a million `have`s in {:?}", started.elapsed());

        let started = Instant::now();
        let mut out = Vec::new();
        let rounds = 20_000;
        for round in 0..rounds {
            let peer = round % 200;
            picker.pick(PeerKey(peer), &peers[peer as usize], 16, Order::Rarest, &mut out);
        }
        println!("{rounds} picks of 16 blocks in {:?} ({:?} each)", started.elapsed(), started.elapsed() / rounds);
        assert_eq!(out.len(), rounds as usize * 16);

        let started = Instant::now();
        for (at, block) in out.iter().enumerate() {
            picker.received(*block, PeerKey(at as u32 / 16 % 200));
        }
        println!("{} blocks received in {:?}", out.len(), started.elapsed());
        picker.check();
    }

    #[test]
    fn whatever_happens_the_books_balance() {
        let (pieces, blocks) = (40, 3);
        let mut picker = seeded(pieces, blocks, 99);
        let mut dice = 0x9E37_79B9_7F4A_7C15u64;
        let mut roll = |sides: u32| {
            dice ^= dice << 13;
            dice ^= dice >> 7;
            dice ^= dice << 17;
            (dice % u64::from(sides)) as u32
        };
        let mut peers: Vec<(PeerKey, Bitfield, Vec<Block>)> = Vec::new();
        for step in 0..6000 {
            match roll(12) {
                0 if peers.len() < 8 => {
                    let mut has = Bitfield::new(pieces);
                    for piece in 0..pieces {
                        has.set(piece, roll(3) > 0);
                    }
                    picker.peer_joined(&has);
                    peers.push((PeerKey(step), has, Vec::new()));
                }
                1 if !peers.is_empty() => {
                    let (peer, has, owed) = peers.swap_remove(roll(peers.len() as u32) as usize);
                    for block in owed {
                        picker.gave_up(block, peer);
                    }
                    picker.peer_left(&has);
                }
                2 if !peers.is_empty() => {
                    let at = roll(peers.len() as u32) as usize;
                    let (_, has, _) = &mut peers[at];
                    let piece = roll(pieces);
                    if has.set(piece, true) {
                        picker.peer_has(piece);
                    }
                }
                3 => picker.set_priority(roll(pieces), roll(8) as u8),
                4 => {
                    let piece = roll(pieces);
                    if picker.partials.get(&piece).is_some_and(|p| p.done == blocks) {
                        if roll(4) == 0 {
                            picker.piece_failed(piece);
                        } else {
                            picker.piece_passed(piece);
                        }
                    }
                }
                5 => picker.piece_lost(roll(pieces)),
                6 if !peers.is_empty() => {
                    let at = roll(peers.len() as u32) as usize;
                    let (peer, has, owed) = &mut peers[at];
                    let before = owed.len();
                    picker.pick_again(*peer, has, 2, |_, _| true, owed);
                    assert!(owed[before..].iter().all(|b| has.get(b.piece)));
                }
                7 if !peers.is_empty() => {
                    let at = roll(peers.len() as u32) as usize;
                    let (peer, _, owed) = &mut peers[at];
                    if !owed.is_empty() {
                        let block = owed.swap_remove(roll(owed.len() as u32) as usize);
                        picker.gave_up(block, *peer);
                    }
                }
                8 | 9 if !peers.is_empty() => {
                    let at = roll(peers.len() as u32) as usize;
                    if !peers[at].2.is_empty() {
                        let which = roll(peers[at].2.len() as u32) as usize;
                        let block = peers[at].2.swap_remove(which);
                        let arrival = picker.received(block, peers[at].0);
                        // Whoever else owed it is told to stop, and owes it no longer.
                        for other in arrival.cancel.into_iter().flatten() {
                            if let Some((_, _, owed)) = peers.iter_mut().find(|(peer, _, _)| *peer == other) {
                                owed.retain(|b| *b != block);
                            }
                        }
                    }
                }
                _ if !peers.is_empty() => {
                    let at = roll(peers.len() as u32) as usize;
                    let order = [Order::Rarest, Order::InOrder, Order::Commonest][roll(3) as usize];
                    let (peer, has, owed) = &mut peers[at];
                    let before = owed.len();
                    picker.pick(*peer, has, roll(5) as usize, order, owed);
                    assert!(owed[before..].iter().all(|b| has.get(b.piece) && picker.priority(b.piece) > SKIP));
                }
                _ => {}
            }
            picker.check();
            // What the peers think they owe is what the picker thinks it asked of them:
            // every block of every peer, once, and nothing besides.
            let mut owed: Vec<(Block, PeerKey)> =
                peers.iter().flat_map(|(peer, _, owed)| owed.iter().map(|b| (*b, *peer))).collect();
            owed.sort_unstable();
            let mut asked: Vec<(Block, PeerKey)> = Vec::new();
            for (piece, partial) in &picker.partials {
                for (index, slot) in partial.slots.iter().enumerate() {
                    let block = Block { piece: *piece, index: index as u32 };
                    match *slot {
                        Slot::Asked(a) => asked.push((block, a)),
                        Slot::AskedTwice(a, b) => asked.extend([(block, a), (block, b)]),
                        Slot::Free | Slot::Done(_) => {}
                    }
                }
            }
            asked.sort_unstable();
            assert_eq!(owed, asked, "step {step}");
        }
    }
}
