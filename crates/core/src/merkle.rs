//! The hash trees of a v2 torrent (BEP 52).
//!
//! A v1 torrent has one hash for a whole piece, and a piece can be megabytes: when it does
//! not match, all of it is thrown away and nobody can say which of the peers that sent a
//! part of it sent the bad one. A v2 torrent has a hash for every 16 KiB block, so a block
//! is checked alone and a bad one names its sender. The hashes of a file's blocks are the
//! leaves of a tree in which every node is the SHA-256 of its two children, and the root of
//! that tree, the file's `pieces root`, is all that the torrent's description has to hold.
//! The rest of the tree can come from anybody, because it can be checked against the root.
//!
//! How the tree is made, as BEP 52 has it and, where it leaves room, as it is read here:
//!
//! - A leaf is the hash of a block as long as it really is: the last block of a file is
//!   not filled up with anything. The *leaves* are filled up, with leaves of 32 zero bytes,
//!   to a power of two.
//! - The tree is as tall as the file's own blocks need, whatever the piece length: a file
//!   of three blocks has four leaves in a torrent with pieces of a megabyte too. The BEP
//!   only says that the leaves "required to construct upper layers" are zero, but also that
//!   "identical files always result in the same root hash", which they would not if the
//!   piece length had a say. A file of one block has that block's hash for its root.
//! - The `piece layers` of a `.torrent` hold, for a file larger than a piece, the layer of
//!   that file's tree in which a node covers one piece, without the nodes that cover
//!   nothing but padding. Those are not zero bytes but [`pad_hash`]: the hash a node at
//!   that height has when every leaf under it is zero.
//! - A file no larger than a piece has no layer there. Its one piece is checked against
//!   its root, and that root is over the file's own blocks, not over a piece's worth.
//! - Peers ask each other for parts of a tree with `hash request`: some hashes of one
//!   layer, and the hashes that prove they belong under the root. See [`prove`] and
//!   [`verify_hashes`] for which.

use std::{collections::BTreeMap, ops::Range, sync::OnceLock};

use sha2::{Digest, Sha256};

use crate::{hash::sha256, ids::Sha256Digest, layout::BLOCK};

/// No tree is taller: one of this height has a leaf for every block a `u64` can count.
pub const MAX_HEIGHT: u32 = 64;

/// The most hashes of a layer to ask for in one `hash request`, or to answer with: BEP 52's
/// "length SHOULD NOT be greater than 512".
pub const MAX_HASHES: u32 = 512;

/// A piece length is 32 bits and a power of two, so a piece has no more blocks than this.
const MOST_BLOCKS_PER_PIECE: u32 = (1 << 31) / BLOCK;

const ZERO: Sha256Digest = Sha256Digest([0; 32]);

/// The node above two nodes.
fn parent(left: &Sha256Digest, right: &Sha256Digest) -> Sha256Digest {
    let mut hasher = Sha256::new();
    hasher.update(left.0);
    hasher.update(right.0);
    Sha256Digest(hasher.finalize().into())
}

/// The hash of a node `height` layers above the leaves when every leaf under it is zero:
/// what a layer is filled up with to a power of two. At the leaves that is 32 zero bytes,
/// above them the hash of two of the layer below.
///
/// There is no tree taller than [`MAX_HEIGHT`], and a greater height is answered as that.
pub fn pad_hash(height: u32) -> Sha256Digest {
    static PADS: OnceLock<[Sha256Digest; MAX_HEIGHT as usize + 1]> = OnceLock::new();
    let pads = PADS.get_or_init(|| {
        let mut pads = [ZERO; MAX_HEIGHT as usize + 1];
        let mut pad = ZERO;
        for slot in &mut pads {
            *slot = pad;
            pad = parent(&pad, &pad);
        }
        pads
    });
    pads[height.min(MAX_HEIGHT) as usize]
}

/// How tall the tree of a file of `blocks` blocks is: how many layers its root is above its
/// leaves. Nothing for one block, whose hash is the root.
pub fn height_of(blocks: u64) -> u32 {
    if blocks <= 1 { 0 } else { u64::BITS - (blocks - 1).leading_zeros() }
}

/// How many layers above the leaves the nodes that cover one piece are: the layer that
/// `piece layers` holds. `None` for a piece length a v2 torrent cannot have: one that is
/// not a power of two, or is less than a block.
pub fn piece_layer_height(piece_length: u32) -> Option<u32> {
    (piece_length.is_power_of_two() && piece_length >= BLOCK).then(|| (piece_length / BLOCK).trailing_zeros())
}

/// The same from the blocks in a piece, which are a power of two.
fn levels_of(blocks_per_piece: u32) -> Option<u32> {
    (blocks_per_piece.is_power_of_two() && blocks_per_piece <= MOST_BLOCKS_PER_PIECE)
        .then(|| blocks_per_piece.trailing_zeros())
}

/// Whether a layer `levels` below the root has a node `index`.
fn within(index: u64, levels: u32) -> bool {
    index.checked_shr(levels).is_none_or(|beyond| beyond == 0)
}

/// The node `levels` layers above nodes that are `height` above the leaves: `nodes` are the
/// first under it, and whatever else is under it is padding. There must be no more of them
/// than fit under it.
fn climb(nodes: &[Sha256Digest], height: u32, levels: u32) -> Sha256Digest {
    if nodes.is_empty() {
        return pad_hash(height.saturating_add(levels));
    }
    let mut layer = nodes.to_vec();
    for level in 0..levels {
        let pad = pad_hash(height.saturating_add(level));
        for at in 0..layer.len().div_ceil(2) {
            layer[at] = parent(&layer[at * 2], layer.get(at * 2 + 1).unwrap_or(&pad));
        }
        layer.truncate(layer.len().div_ceil(2));
    }
    layer[0]
}

/// The hashes of the blocks of a file that is all in memory: the leaves of its tree. The
/// last block is hashed as long as it is.
pub fn leaves_of(file: &[u8]) -> Vec<Sha256Digest> {
    file.chunks(BLOCK as usize).map(sha256).collect()
}

/// The root of the tree over these leaves, filled up to a power of two with zero leaves.
/// One leaf is its own root.
///
/// No leaves at all give 32 zero bytes. A file of nothing has no `pieces root` in a
/// torrent, so there is nothing that should be compared with.
pub fn root_of_leaves(leaves: &[Sha256Digest]) -> Sha256Digest {
    root_of_layer(leaves, 0)
}

/// The root of the tree from one of its layers: `nodes` are the nodes `height` layers above
/// the leaves, from the first, and the layer is filled up to a power of two with
/// [`pad_hash`] of that height. This is how a root comes out of `piece layers`, which
/// leave out the nodes that cover no data.
pub fn root_of_layer(nodes: &[Sha256Digest], height: u32) -> Sha256Digest {
    climb(nodes, height, height_of(nodes.len() as u64))
}

/// A file's `pieces root` from the hashes of its blocks.
pub fn file_root(block_hashes: &[Sha256Digest]) -> Sha256Digest {
    root_of_leaves(block_hashes)
}

/// What goes into `piece layers` for a file, when making a torrent: a hash for each of its
/// pieces, the last one over as many blocks as the file has left and zero leaves for the
/// rest of the piece.
///
/// Nothing for a file no larger than a piece: it has no entry there, and its one piece is
/// checked against its root. Nothing either if `blocks_per_piece` is not a power of two.
pub fn piece_layer(block_hashes: &[Sha256Digest], blocks_per_piece: u32) -> Vec<Sha256Digest> {
    let Some(levels) = levels_of(blocks_per_piece) else { return Vec::new() };
    if block_hashes.len() <= blocks_per_piece as usize {
        return Vec::new();
    }
    block_hashes.chunks(blocks_per_piece as usize).map(|piece| climb(piece, 0, levels)).collect()
}

/// Whether a file's entry in `piece layers` hashes up to its `pieces root`: what makes the
/// hashes of pieces in a `.torrent`, which are outside the `info` dictionary and so not
/// covered by the torrent's own hash, as good as the root that is inside it.
///
/// That there are as many hashes as the file has pieces is for the caller to see to, who
/// knows the file's length. It matters: a layer with a [`pad_hash`] too many at its end can
/// hash to the same root.
pub fn verify_piece_layer(layer: &[Sha256Digest], piece_length: u32, pieces_root: &Sha256Digest) -> bool {
    let Some(height) = piece_layer_height(piece_length) else { return false };
    !layer.is_empty() && root_of_layer(layer, height) == *pieces_root
}

/// What the blocks of one piece hash up to: its entry in the piece layer, for a file of
/// more than a piece. `block_hashes` are of all the blocks the piece has, as for
/// [`verify_piece`]. `None` for blocks that are no piece's.
pub fn piece_root(block_hashes: &[Sha256Digest], blocks_per_piece: u32) -> Option<Sha256Digest> {
    let levels = levels_of(blocks_per_piece)?;
    let fits = !block_hashes.is_empty() && block_hashes.len() <= blocks_per_piece as usize;
    fits.then(|| climb(block_hashes, 0, levels))
}

/// Whether the blocks of one piece hash up to its entry in the piece layer. `block_hashes`
/// are of all the blocks the piece has: fewer than `blocks_per_piece` for the last piece of
/// a file, where zero leaves take the place of the rest. (Given all of
/// `blocks_per_piece`, zero ones included, as a peer's `hashes` message gives them, it is
/// the same.)
///
/// Not for the one piece of a file no larger than a piece, which is checked against the
/// file's root and has a tree only as tall as its blocks need: for that,
/// `file_root(block_hashes) == pieces_root`.
pub fn verify_piece(block_hashes: &[Sha256Digest], blocks_per_piece: u32, expected: &Sha256Digest) -> bool {
    let Some(levels) = levels_of(blocks_per_piece) else { return false };
    let fits = !block_hashes.is_empty() && block_hashes.len() <= blocks_per_piece as usize;
    fits && climb(block_hashes, 0, levels) == *expected
}

/// The hashes of one piece's blocks, kept while the piece downloads.
///
/// When the right hashes of the blocks are known (a peer's `hashes` message that passed
/// [`verify_piece`]), every block is compared with its own as it arrives and this is only
/// where they are kept. When nothing but the hash of the piece is known, the piece can
/// only be checked whole, by [`PieceTree::root`], and if that fails the blocks' hashes are
/// asked of a peer: [`PieceTree::differing`] then says which blocks were the bad ones, and
/// only those are fetched again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PieceTree {
    /// How many layers the piece's hash is above the blocks'.
    levels: u32,
    blocks: Vec<Option<Sha256Digest>>,
}

impl PieceTree {
    /// For a piece that has `blocks` blocks, of a file whose full pieces have
    /// `blocks_per_piece`. `None` if that is not a power of two, or the piece has no blocks
    /// or more than a piece's worth.
    pub fn new(blocks_per_piece: u32, blocks: u32) -> Option<PieceTree> {
        let levels = levels_of(blocks_per_piece)?;
        (1..=blocks_per_piece).contains(&blocks).then(|| PieceTree { levels, blocks: vec![None; blocks as usize] })
    }

    /// For the one piece of a file no larger than a piece: its hash is the file's root,
    /// over a tree only as tall as the file's `blocks` need.
    pub fn whole_file(blocks: u32) -> Option<PieceTree> {
        PieceTree::new(blocks.checked_next_power_of_two()?, blocks)
    }

    /// How many blocks the piece has.
    pub fn blocks(&self) -> u32 {
        self.blocks.len() as u32
    }

    /// Keeps the hash of block `index`, in place of what was there. False, and nothing
    /// kept, if the piece has no such block.
    pub fn set_block(&mut self, index: u32, hash: Sha256Digest) -> bool {
        match self.blocks.get_mut(index as usize) {
            Some(block) => {
                *block = Some(hash);
                true
            }
            None => false,
        }
    }

    /// Forgets the hash of block `index`: the block was bad and is being fetched again.
    pub fn clear_block(&mut self, index: u32) {
        if let Some(block) = self.blocks.get_mut(index as usize) {
            *block = None;
        }
    }

    /// The hash kept for block `index`.
    pub fn block(&self, index: u32) -> Option<Sha256Digest> {
        self.blocks.get(index as usize).copied().flatten()
    }

    /// The blocks there is no hash for yet.
    pub fn missing(&self) -> impl Iterator<Item = u32> + '_ {
        self.blocks.iter().enumerate().filter(|(_, block)| block.is_none()).map(|(index, _)| index as u32)
    }

    pub fn is_complete(&self) -> bool {
        self.blocks.iter().all(Option::is_some)
    }

    /// What the piece hashes to, once there is a hash for every block: to compare with its
    /// entry in the piece layer.
    pub fn root(&self) -> Option<Sha256Digest> {
        let blocks: Vec<Sha256Digest> = self.blocks.iter().copied().collect::<Option<_>>()?;
        Some(climb(&blocks, 0, self.levels))
    }

    /// The blocks whose hash here is not the one in `trusted`, which are the hashes of the
    /// piece's blocks from its first, known to be right. Blocks with no hash here, or none
    /// there, are not among them.
    pub fn differing<'a>(&'a self, trusted: &'a [Sha256Digest]) -> impl Iterator<Item = u32> + 'a {
        let both = self.blocks.iter().zip(trusted).enumerate();
        both.filter(|(_, (ours, right))| ours.is_some_and(|ours| ours != **right)).map(|(index, _)| index as u32)
    }
}

/// How many layers a run of `length` hashes makes up above itself, if it is one a `hash
/// request` may ask for: a power of two, and at least two.
fn run_of(length: u64) -> Option<u32> {
    (length.is_power_of_two() && length >= 2).then(|| length.trailing_zeros())
}

/// The node that a run of hashes and the uncles above it hash up to. The run is a power of
/// two long and starts at a multiple of its length.
fn ancestor(base_layer: u32, index: u64, hashes: &[Sha256Digest], proof: &[Sha256Digest]) -> Sha256Digest {
    let spread = hashes.len().trailing_zeros();
    let mut node = climb(hashes, base_layer, spread);
    let mut at = index >> spread;
    for uncle in proof {
        node = if at & 1 == 0 { parent(&node, uncle) } else { parent(uncle, &node) };
        at >>= 1;
    }
    node
}

/// Whether what a peer sent in a `hashes` message belongs to the file with this root.
///
/// `hashes` are the hashes it was asked for: the ones from `index` on in the layer
/// `base_layer` above the leaves, as many as the request's `length`. `proof` is what the
/// message has after them: the uncle hashes, from the lowest to the one next to the root.
/// `tree_height` is [`height_of`] the file's blocks.
///
/// The hashes are a whole subtree (a power of two of them, at least two, starting at a
/// multiple of their number), so they give the node above them all with no help; each
/// uncle then gives the node one layer higher; and after the last uncle that must be the
/// root. So there have to be exactly as many uncles as there are layers between the top of
/// the subtree and the root: this checks an answer to a request that asked for the proof
/// all the way up, `proof_layers = tree_height - base_layer - 1` (see [`prove`]). An
/// answer that stops lower proves nothing by itself and is false here; hashes for one
/// piece, asked for with no proof because the hash of the piece is known, are checked by
/// [`verify_piece`].
///
/// [`MAX_HASHES`] is not looked at: whether an answer is to what was asked is for whoever
/// asked.
pub fn verify_hashes(
    pieces_root: &Sha256Digest,
    tree_height: u32,
    base_layer: u32,
    index: u32,
    hashes: &[Sha256Digest],
    proof: &[Sha256Digest],
) -> bool {
    let length = hashes.len() as u64;
    let Some(spread) = run_of(length) else { return false };
    if tree_height > MAX_HEIGHT || base_layer > tree_height {
        return false;
    }
    // The layers from the hashes up to the root, of which the hashes themselves make `spread`.
    let above = tree_height - base_layer;
    if spread > above || proof.len() as u64 != u64::from(above - spread) {
        return false;
    }
    let index = u64::from(index);
    if !index.is_multiple_of(length) || !within(index, above) {
        return false;
    }
    ancestor(base_layer, index, hashes, proof) == *pieces_root
}

/// Whether a `hash request` keeps to the rules, for a tree of this height (they are told
/// in [`FileTree::prove`]); and if it does, how many layers its hashes make up themselves.
fn asked_rightly(height: u32, base_layer: u32, index: u32, length: u32, proof_layers: u32) -> Option<u32> {
    let spread = run_of(u64::from(length)).filter(|_| length <= MAX_HASHES)?;
    let above = height.checked_sub(base_layer)?;
    let index = u64::from(index);
    let in_the_layer = spread <= above && index.is_multiple_of(u64::from(length)) && within(index, above);
    (in_the_layer && proof_layers < above).then_some(spread)
}

/// Every node of one file's tree: what it takes to answer `hash request`s for the file
/// without hashing half of it again for each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTree {
    /// From the lowest layer it has to the root, each without the nodes that cover
    /// nothing but padding.
    layers: Vec<Vec<Sha256Digest>>,
    /// How many layers above the leaves the lowest it has is: none, for one that has
    /// the leaves.
    base: u32,
}

impl FileTree {
    /// The tree over the hashes of a file's blocks.
    pub fn new(leaves: Vec<Sha256Digest>) -> FileTree {
        FileTree::above(leaves, 0)
    }

    /// The tree from the hashes of a file's pieces up, as `piece layers` has them for a
    /// file of more than a piece: all of it that can be had without the file, and what
    /// answers whoever has the file's root and wants the hashes of its pieces. `None`
    /// for pieces of no length a v2 torrent has.
    pub fn over_pieces(layer: Vec<Sha256Digest>, blocks_per_piece: u32) -> Option<FileTree> {
        Some(FileTree::above(layer, levels_of(blocks_per_piece)?))
    }

    /// The tree over the nodes of a layer `base` above the leaves.
    fn above(lowest: Vec<Sha256Digest>, base: u32) -> FileTree {
        let mut layers = vec![lowest];
        let mut height = base;
        while let Some(below) = layers.last().filter(|below| below.len() > 1) {
            let pad = pad_hash(height);
            layers.push(below.chunks(2).map(|pair| parent(&pair[0], pair.get(1).unwrap_or(&pad))).collect());
            height += 1;
        }
        FileTree { layers, base }
    }

    /// How many layers the root is above the leaves.
    pub fn height(&self) -> u32 {
        self.base + self.layers.len() as u32 - 1
    }

    /// The file's `pieces root`.
    pub fn root(&self) -> Sha256Digest {
        self.layers.last().and_then(|top| top.first()).copied().unwrap_or(ZERO)
    }

    /// The node `index` of the layer `layer` above the leaves. One that covers nothing but
    /// padding is [`pad_hash`]; `None` for one that the tree, filled up, still does not
    /// have, and for one of a layer below the lowest that is held.
    pub fn node(&self, layer: u32, index: u64) -> Option<Sha256Digest> {
        let nodes = self.layers.get(layer.checked_sub(self.base)? as usize)?;
        if !within(index, self.height() - layer) {
            return None;
        }
        Some(usize::try_from(index).ok().and_then(|index| nodes.get(index)).copied().unwrap_or_else(|| pad_hash(layer)))
    }

    /// The answer to a `hash request`: the hashes asked for, and the uncle hashes that
    /// prove them. `None` for a request that breaks the rules or asks for what the tree
    /// does not have, which is answered with `hash reject`.
    ///
    /// The rules, from BEP 52: `length` is a power of two and at least two, and here no
    /// more than [`MAX_HASHES`]; `index` is a multiple of `length`; and the hashes must be
    /// in the layer, which filled up has `2^(height - base_layer)` nodes. Those past the
    /// end of the file are sent as the padding they are.
    ///
    /// `proof_layers` is "the number of ancestor layers to include": the layers
    /// `base_layer + 1` to `base_layer + proof_layers`, each of which contributes "at-most
    /// one uncle hash", the sibling of the node in that layer which the requested hashes
    /// are under. "A proof layer is omitted if the requested hashes include the entire
    /// child layer. In other words, the first log2(length)-1 proof layers are ommitted. The
    /// ommitted layers are still counted towards the requested proof layers." So the uncles
    /// given are the siblings of the ancestors of the hashes in the layers
    /// `base_layer + log2(length)` (the node above all of them) to
    /// `base_layer + proof_layers`, lowest first: `proof_layers + 1 - log2(length)` of
    /// them, or none if that is not positive. The root has no sibling, so `proof_layers`
    /// can be `height - base_layer - 1` at most, and that is what proves the hashes all the
    /// way to the root.
    pub fn prove(
        &self,
        base_layer: u32,
        index: u32,
        length: u32,
        proof_layers: u32,
    ) -> Option<(Vec<Sha256Digest>, Vec<Sha256Digest>)> {
        let spread = asked_rightly(self.height(), base_layer, index, length, proof_layers)?;
        let index = u64::from(index);
        let hashes = (index..index + u64::from(length)).map(|at| self.node(base_layer, at)).collect::<Option<_>>()?;
        let uncles = (spread..=proof_layers).map(|up| self.node(base_layer + up, (index >> up) ^ 1));
        Some((hashes, uncles.collect::<Option<_>>()?))
    }
}

/// The trees over the pieces of a torrent's files, of those that are more than a piece:
/// what a `hash request` is answered from by one that knows what the pieces of the
/// files are to hash to. The hashes of blocks are not here, and nobody is told them.
///
/// A file's tree is put here when it has been made of the hashes of its pieces, and is
/// here from then on: twice as much as those hashes, for a file somebody asked about.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PieceLayers {
    blocks_per_piece: u32,
    /// By the file's root.
    grown: BTreeMap<Sha256Digest, FileTree>,
}

impl PieceLayers {
    pub fn new(piece_length: u32) -> PieceLayers {
        PieceLayers { blocks_per_piece: piece_length / BLOCK, grown: BTreeMap::new() }
    }

    /// Whether the tree of the file with this root is here.
    pub fn has(&self, pieces_root: &Sha256Digest) -> bool {
        self.grown.contains_key(pieces_root)
    }

    /// Whether a `hash request` could be answered from the tree over a file of so many
    /// pieces: it keeps to the rules ([`FileTree::prove`]) and asks for nothing below
    /// the hashes of pieces. Asked before the tree is made, so that a request there is
    /// no answer to costs no hashing.
    pub fn may_be_asked(&self, pieces: u64, base_layer: u32, index: u32, length: u32, proof_layers: u32) -> bool {
        let Some(levels) = levels_of(self.blocks_per_piece) else { return false };
        let height = levels.saturating_add(height_of(pieces));
        base_layer >= levels && asked_rightly(height, base_layer, index, length, proof_layers).is_some()
    }

    /// Makes the tree of a file of the hashes of its pieces, as `piece layers` has them.
    /// They are taken as they are: that they come to the root is for whoever read them
    /// to have seen ([`verify_piece_layer`]). This hashes as many times as the file has
    /// pieces: [`PieceLayers::put`] is for a tree that was made somewhere it may take long.
    pub fn grow(&mut self, pieces_root: Sha256Digest, layer: Vec<Sha256Digest>) -> bool {
        match FileTree::over_pieces(layer, self.blocks_per_piece) {
            Some(tree) => self.put(pieces_root, tree),
            None => return false,
        }
        true
    }

    /// The tree of the file with this root, made already.
    pub fn put(&mut self, pieces_root: Sha256Digest, tree: FileTree) {
        self.grown.insert(pieces_root, tree);
    }

    /// The answer to a `hash request` for the file with this root, as [`FileTree::prove`]
    /// gives it. `None`, which is answered with `hash reject`, for a file whose tree is
    /// not here, for a layer below that of the pieces, and for a request that breaks
    /// the rules.
    pub fn prove(
        &self,
        pieces_root: &Sha256Digest,
        base_layer: u32,
        index: u32,
        length: u32,
        proof_layers: u32,
    ) -> Option<(Vec<Sha256Digest>, Vec<Sha256Digest>)> {
        self.grown.get(pieces_root)?.prove(base_layer, index, length, proof_layers)
    }

    /// The pieces that have to be read to answer a `hash request` for hashes of the
    /// blocks of a file of so many pieces, more than one, and so many blocks: counted
    /// from the file's first. Nobody keeps the hashes of blocks, and they are made of
    /// the blocks again: of the pieces what is asked for is in, or, where that is
    /// less than a piece, of all of its piece, whose other blocks prove it as far as
    /// the piece's own hash. `None` for a request that breaks the rules
    /// ([`FileTree::prove`]), and for one that begins past the file's last block.
    pub fn pieces_to_read(
        &self,
        pieces: u64,
        blocks: u64,
        index: u32,
        length: u32,
        proof_layers: u32,
    ) -> Option<Range<u64>> {
        let levels = levels_of(self.blocks_per_piece)?;
        asked_rightly(levels.saturating_add(height_of(pieces)), 0, index, length, proof_layers)?;
        let (index, per_piece) = (u64::from(index), u64::from(self.blocks_per_piece));
        if index >= blocks {
            return None;
        }
        let first = index / per_piece;
        let end = (index + u64::from(length)).div_ceil(per_piece).min(pieces);
        Some(first..end.max(first + 1))
    }

    /// The answer to a `hash request` for hashes of the blocks of the file with this
    /// root, as [`FileTree::prove`] gives it: `leaves` are the hashes of the blocks of
    /// the pieces [`PieceLayers::pieces_to_read`] said, all of them, and `first` is
    /// the first of those pieces. What proves them above a piece's own hash is in the
    /// tree over the file's pieces, which has to be here; below it, in `leaves`.
    pub fn prove_blocks(
        &self,
        pieces_root: &Sha256Digest,
        first: u64,
        leaves: &[Sha256Digest],
        index: u32,
        length: u32,
        proof_layers: u32,
    ) -> Option<(Vec<Sha256Digest>, Vec<Sha256Digest>)> {
        let tree = self.grown.get(pieces_root)?;
        let spread = asked_rightly(tree.height(), 0, index, length, proof_layers)?;
        let index = u64::from(index);
        // Where a block is among those that were read, if it is one of them.
        let from = first.checked_mul(u64::from(self.blocks_per_piece))?;
        let read = |block: u64| block.checked_sub(from).and_then(|at| usize::try_from(at).ok());
        // A block past the end of the file is the padding it is.
        let leaf = |block: u64| read(block).and_then(|at| leaves.get(at)).copied().unwrap_or(ZERO);
        let hashes = (index..index + u64::from(length)).map(leaf).collect();
        let uncle = |up: u32| {
            let node = (index >> up) ^ 1;
            if up >= tree.base {
                return tree.node(up, node);
            }
            // Within the piece: of the blocks under it that the file has.
            let (begin, end) = (read(node << up)?, read((node + 1) << up)?);
            Some(climb(leaves.get(begin.min(leaves.len())..end.min(leaves.len()))?, 0, up))
        };
        Some((hashes, (spread..=proof_layers).map(uncle).collect::<Option<_>>()?))
    }
}

/// Whether a `hash request` for hashes of the blocks of a file that is one piece, of so
/// many blocks, keeps to the rules ([`FileTree::prove`]) and begins at a block the file
/// has. Such a file's tree is over its own blocks and no taller, and [`prove`] answers
/// from the hashes of all of them.
pub fn blocks_may_be_asked(blocks: u64, index: u32, length: u32, proof_layers: u32) -> bool {
    u64::from(index) < blocks && asked_rightly(height_of(blocks), 0, index, length, proof_layers).is_some()
}

/// The answer to a `hash request` from the hashes of all the file's blocks: see
/// [`FileTree::prove`]. This hashes the whole tree for one answer; to give many, keep a
/// [`FileTree`].
pub fn prove(
    leaves: &[Sha256Digest],
    base_layer: u32,
    index: u32,
    length: u32,
    proof_layers: u32,
) -> Option<(Vec<Sha256Digest>, Vec<Sha256Digest>)> {
    // Asked first, so that a request there is no answer to costs no hashing.
    asked_rightly(height_of(leaves.len() as u64), base_layer, index, length, proof_layers)?;
    FileTree::new(leaves.to_vec()).prove(base_layer, index, length, proof_layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::from_hex;

    fn hex(digits: &str) -> Sha256Digest {
        Sha256Digest(from_hex(digits).unwrap())
    }

    /// The hashes of `count` blocks, no two the same and none of them padding.
    fn leaves(count: usize) -> Vec<Sha256Digest> {
        (0..count).map(|i| sha256(format!("block {i}").as_bytes())).collect()
    }

    /// A file of `length` bytes. The same bytes as the script that made the roots in
    /// `roots_worked_out_another_way`.
    fn file(length: usize) -> Vec<u8> {
        (0..length).map(|i| (i * 31 + (i >> 8) * 7 + 5) as u8).collect()
    }

    /// The same hash with one bit of byte `at` turned over.
    fn spoiled(hash: &Sha256Digest, at: usize) -> Sha256Digest {
        let mut bytes = hash.0;
        bytes[at % 32] ^= 1 << (at % 8);
        Sha256Digest(bytes)
    }

    /// The root the plainest way: every leaf there, the zero ones too, and every layer in full.
    fn root_in_full(leaves: &[Sha256Digest]) -> Sha256Digest {
        let mut layer = leaves.to_vec();
        layer.resize(leaves.len().next_power_of_two(), ZERO);
        while layer.len() > 1 {
            layer = layer.chunks(2).map(|pair| parent(&pair[0], &pair[1])).collect();
        }
        layer[0]
    }

    #[test]
    fn padding_at_every_height() {
        assert_eq!(pad_hash(0), ZERO);
        assert_eq!(pad_hash(1), sha256(&[0; 64]));
        // Trees of SHA-256 over zero leaves are not BitTorrent's alone: these are the "zero
        // hashes" of Ethereum's deposit contract too, and can be read there.
        assert_eq!(pad_hash(1), hex("f5a5fd42d16a20302798ef6ed309979b43003d2320d9f0e8ea9831a92759fb4b"));
        assert_eq!(pad_hash(2), hex("db56114e00fdd4c1f85c892bf35ac9a89289aaecb1ebd0a96cde606a748b5d71"));
        assert_eq!(pad_hash(3), hex("c78009fdf07fc56a11f122370658a353aaa542ed63e44c4bc15ff4cd105ab33c"));
        assert_eq!(pad_hash(4), hex("536d98837f2dd165a55d5eeae91485954472d56f246df256bf3cae19352a123c"));
        for height in 0..MAX_HEIGHT {
            assert_eq!(pad_hash(height + 1), parent(&pad_hash(height), &pad_hash(height)));
        }
        assert_eq!(pad_hash(5), root_in_full(&[ZERO; 32]));
        assert_eq!(pad_hash(u32::MAX), pad_hash(MAX_HEIGHT), "no taller tree, and no hour spent hashing");
    }

    #[test]
    fn how_tall_a_tree_is() {
        let heights: Vec<u32> = [0, 1, 2, 3, 4, 5, 8, 9, 1024, 1025].map(height_of).into();
        assert_eq!(heights, [0, 0, 1, 2, 2, 3, 3, 4, 10, 11]);
        assert_eq!(height_of(u64::MAX), MAX_HEIGHT);
        assert_eq!(piece_layer_height(BLOCK), Some(0), "pieces of a block: the leaves themselves");
        assert_eq!(piece_layer_height(128 * 1024), Some(3), "BEP 52: \"3rd layer up from the leaf hashes\"");
        assert_eq!(piece_layer_height(1 << 31), Some(17));
        assert_eq!(piece_layer_height(BLOCK / 2), None);
        assert_eq!(piece_layer_height(3 * BLOCK), None);
        assert_eq!(piece_layer_height(0), None);
    }

    #[test]
    fn the_root_of_a_few_blocks() {
        let h = leaves(3);
        assert_eq!(file_root(&h[..1]), h[0], "one block is its own root");
        assert_eq!(file_root(&h[..2]), parent(&h[0], &h[1]));
        assert_eq!(file_root(&h), parent(&parent(&h[0], &h[1]), &parent(&h[2], &ZERO)));
        // The same written out as bytes, to be sure of the order they are hashed in.
        let pair = |left: &Sha256Digest, right: &Sha256Digest| sha256(&[left.0, right.0].concat());
        assert_eq!(file_root(&h), pair(&pair(&h[0], &h[1]), &pair(&h[2], &Sha256Digest([0; 32]))));
        assert_eq!(root_of_leaves(&[]), ZERO);
        assert_eq!(root_of_layer(&[], 3), pad_hash(3));
    }

    #[test]
    fn the_root_is_what_the_tree_in_full_gives() {
        for count in 1..=40 {
            let leaves = leaves(count);
            assert_eq!(file_root(&leaves), root_in_full(&leaves), "{count} blocks");
            let tree = FileTree::new(leaves.clone());
            assert_eq!(tree.root(), root_in_full(&leaves));
            assert_eq!(tree.height(), height_of(count as u64));
        }
    }

    #[test]
    fn the_last_block_is_hashed_as_long_as_it_is() {
        let block = BLOCK as usize;
        let data = file(2 * block + 10);
        let hashes = leaves_of(&data);
        assert_eq!(hashes, [sha256(&data[..block]), sha256(&data[block..2 * block]), sha256(&data[2 * block..])]);
        assert_eq!(leaves_of(&data[..block]).len(), 1);
        assert_eq!(leaves_of(&data[..block + 1]).len(), 2);
        assert!(leaves_of(&[]).is_empty());
    }

    /// Roots and piece hashes of files, from a script of a dozen lines that builds the tree
    /// of BEP 52 the plainest way (Python's hashlib, all leaves and layers in full).
    #[test]
    fn roots_worked_out_another_way() {
        let block = BLOCK as usize;
        let root = |length: usize| file_root(&leaves_of(&file(length)));
        assert_eq!(root(1), hex("e77b9a9ae9e30b0dbdb6f510a264ef9de781501d7b6b92ae89eb059c5ab743db"));
        assert_eq!(root(1), sha256(&file(1)));
        assert_eq!(root(block), hex("d30700e85930c667acbf19a220ddacef7410afd0c8e9be5e601350f69e8763f8"));
        assert_eq!(root(block + 1), hex("ce272fa0ab4eedc9ead98449cbea6cd3f5fef0669abe4ec5fcfba059bc06af9b"));
        assert_eq!(root(3 * block), hex("22a9077260f915de2912213bb411dfd97522acd82737909577494e6e040c83a1"));
        assert_eq!(root(5 * block + 100), hex("9150255ae2f55130b4d691444a2dec628aaf851c1181977f02eee2dbcdbc356f"));
        assert_eq!(root(8 * block), hex("95d324196bd342fd4cecbc8289648db2ea899ec930db3aeb21ebf3edc9b69466"));
        assert_eq!(root(11 * block - 1), hex("3c8cbefe5c27bdd5b375863069d2df7865503a712210013c106b1e931896e6e8"));

        // The hash of the last piece, which in all of these is a short one.
        let last = |length: usize, blocks_per_piece: u32| {
            *piece_layer(&leaves_of(&file(length)), blocks_per_piece).last().unwrap()
        };
        let expected = hex("84c1c8c259849338da881307767010f8bcb8abe969d90c1a1d5cbdc5941d018d");
        assert_eq!(last(5 * block + 100, 2), expected);
        let expected = hex("6e94f6dc5521710409f1e8feb710e58eee3836d77c414eb1569dd356abefdb9f");
        assert_eq!(last(5 * block + 100, 4), expected);
        let expected = hex("8e74be6be3f30aeedb88987283e8bfb5f64175c0af084c75439f725c5f671d15");
        assert_eq!(last(11 * block - 1, 2), expected);
        let expected = hex("50c38289f8b569bf4458012e6da67566ecd26f762aabad6c9dcb05a5e41d5fb0");
        assert_eq!(last(11 * block - 1, 4), expected);

        // And the whole layer, as it would be in a `.torrent`, hashed to keep this short.
        let layer = |length: usize, blocks_per_piece: u32| {
            let layer = piece_layer(&leaves_of(&file(length)), blocks_per_piece);
            sha256(&layer.iter().flat_map(|hash| hash.0).collect::<Vec<u8>>())
        };
        let expected = hex("cc6ca054cc846abbd3e5930e125c9596ed530c49986e111cc4b302042e957579");
        assert_eq!(layer(5 * block + 100, 2), expected);
        let expected = hex("627a1c15142aba71db4dd96fd15428b60c79d5dcabba4103cbcd86e34cd0726d");
        assert_eq!(layer(11 * block - 1, 4), expected);
    }

    #[test]
    fn a_piece_layer_hashes_up_to_the_root() {
        for blocks_per_piece in [1u32, 2, 4] {
            let piece_length = blocks_per_piece * BLOCK;
            let per_piece = blocks_per_piece as usize;
            // Files of one piece to nine, with a last piece of every length there is.
            for blocks in 1..=9 * per_piece {
                let what = format!("{blocks} blocks, {blocks_per_piece} to a piece");
                let leaves = leaves(blocks);
                let root = file_root(&leaves);
                let layer = piece_layer(&leaves, blocks_per_piece);
                if blocks <= per_piece {
                    assert!(layer.is_empty(), "a file no larger than a piece has no layer: {what}");
                    continue;
                }
                assert_eq!(layer.len(), blocks.div_ceil(per_piece), "{what}");
                assert!(verify_piece_layer(&layer, piece_length, &root), "{what}");

                // Every piece is checked against its hash in the layer, the short last one too.
                for (piece, hash) in leaves.chunks(per_piece).zip(&layer) {
                    assert!(verify_piece(piece, blocks_per_piece, hash), "{what}");
                }

                // No hash of it can be another, none can be missing, and none can be added.
                for at in 0..layer.len() {
                    let mut altered = layer.clone();
                    altered[at] = spoiled(&altered[at], at);
                    assert!(!verify_piece_layer(&altered, piece_length, &root), "{what}, hash {at} altered");
                }
                assert!(!verify_piece_layer(&layer[..layer.len() - 1], piece_length, &root), "{what}");
                let longer = [&layer[..], &[sha256(b"one more")]].concat();
                assert!(!verify_piece_layer(&longer, piece_length, &root), "{what}");
                assert!(!verify_piece_layer(&layer, piece_length, &spoiled(&root, 7)), "{what}");
                // Nor is it the layer for pieces of another size, where padding tells them apart.
                if !layer.len().is_power_of_two() {
                    assert!(!verify_piece_layer(&layer, piece_length * 2, &root), "{what}");
                }
            }
        }
    }

    #[test]
    fn a_layer_is_padded_with_the_padding_of_its_height_not_with_zeros() {
        // Five pieces of four blocks: three nodes of padding fill the layer up to eight.
        let leaves = leaves(18);
        let layer = piece_layer(&leaves, 4);
        assert_eq!(layer.len(), 5);
        let filled = [&layer[..], &[pad_hash(2); 3]].concat();
        assert_eq!(root_in_full(&filled), file_root(&leaves));
        assert_eq!(root_of_layer(&layer, 2), file_root(&leaves));
        let zeros = [&layer[..], &[ZERO; 3]].concat();
        assert_ne!(root_in_full(&zeros), file_root(&leaves));
        assert_ne!(root_of_layer(&layer, 0), file_root(&leaves), "nor is it another layer");
    }

    #[test]
    fn what_the_hashes_of_a_layer_cannot_say_and_their_number_must() {
        // Why the number of hashes has to be checked against the file's length as well.
        let leaves = leaves(18);
        let root = file_root(&leaves);
        let layer = piece_layer(&leaves, 4);
        // Padding too many at the end is the padding the root was made with.
        let longer = [&layer[..], &[pad_hash(2)]].concat();
        assert!(verify_piece_layer(&longer, 4 * BLOCK, &root));
        // And a layer that needs no padding hashes to its root at whatever height it is
        // said to be: eight pieces of two blocks, passed off as eight pieces of four.
        let leaves = &leaves[..16];
        let layer = piece_layer(leaves, 2);
        assert!(verify_piece_layer(&layer, 2 * BLOCK, &file_root(leaves)));
        assert!(verify_piece_layer(&layer, 4 * BLOCK, &file_root(leaves)));
    }

    #[test]
    fn what_is_no_piece_layer() {
        let leaves = leaves(8);
        let root = file_root(&leaves);
        let layer = piece_layer(&leaves, 2);
        assert!(verify_piece_layer(&layer, 2 * BLOCK, &root));
        assert!(!verify_piece_layer(&[], 2 * BLOCK, &root));
        assert!(!verify_piece_layer(&[], 2 * BLOCK, &pad_hash(1)));
        assert!(!verify_piece_layer(&layer, 2 * BLOCK + 1, &root));
        assert!(!verify_piece_layer(&layer, 0, &root));
        assert!(!verify_piece_layer(&layer, BLOCK / 2, &root));
        assert!(piece_layer(&leaves, 3).is_empty());
        assert!(piece_layer(&leaves, 0).is_empty());
        assert!(piece_layer(&leaves, 8).is_empty(), "exactly a piece is no more than a piece");
        assert_eq!(piece_layer(&leaves, 1), leaves, "pieces of a block: the leaves themselves");
    }

    #[test]
    fn one_piece_against_its_hash() {
        let leaves = leaves(11);
        let layer = piece_layer(&leaves, 4);
        // A full piece.
        assert!(verify_piece(&leaves[4..8], 4, &layer[1]));
        assert!(!verify_piece(&leaves[4..8], 4, &layer[0]));
        assert!(!verify_piece(&leaves[4..7], 4, &layer[1]), "a block short");
        let mut wrong = leaves[4..8].to_vec();
        wrong.swap(0, 1);
        assert!(!verify_piece(&wrong, 4, &layer[1]), "blocks in another order");
        wrong.swap(0, 1);
        wrong[3] = spoiled(&wrong[3], 0);
        assert!(!verify_piece(&wrong, 4, &layer[1]));
        // The last piece, of three blocks: a zero leaf in place of the fourth.
        assert_eq!(layer[2], parent(&parent(&leaves[8], &leaves[9]), &parent(&leaves[10], &ZERO)));
        assert!(verify_piece(&leaves[8..], 4, &layer[2]));
        let as_a_peer_sends_them = [&leaves[8..], &[ZERO]].concat();
        assert!(verify_piece(&as_a_peer_sends_them, 4, &layer[2]));
        assert!(!verify_piece(&leaves[8..10], 4, &layer[2]));
        // What cannot be a piece.
        assert!(!verify_piece(&leaves[..5], 4, &layer[0]), "more blocks than a piece has");
        assert!(!verify_piece(&[], 4, &pad_hash(2)));
        assert!(!verify_piece(&leaves[..3], 3, &file_root(&leaves[..3])));
        assert!(!verify_piece(&leaves[..1], 0, &leaves[0]));
    }

    #[test]
    fn a_file_smaller_than_a_piece_is_rooted_over_its_own_blocks() {
        // Three blocks in a torrent with pieces of sixteen: the tree has four leaves, not sixteen.
        let leaves = leaves(3);
        let root = file_root(&leaves);
        assert_eq!(root, parent(&parent(&leaves[0], &leaves[1]), &parent(&leaves[2], &ZERO)));
        assert!(!verify_piece(&leaves, 16, &root), "the piece's worth of zero leaves is not hashed in");
        assert!(verify_piece(&leaves, 4, &root));
        let mut tree = PieceTree::whole_file(3).unwrap();
        for (index, hash) in leaves.iter().enumerate() {
            tree.set_block(index as u32, *hash);
        }
        assert_eq!(tree.root(), Some(root));
        // And so the same file has the same root whatever the piece length of its torrent.
        assert_eq!(PieceTree::whole_file(1).unwrap().blocks(), 1);
        assert_eq!(PieceTree::whole_file(0), None);
        assert_eq!(PieceTree::whole_file(u32::MAX), None);
    }

    #[test]
    fn a_piece_as_its_blocks_arrive() {
        let leaves = leaves(7);
        let layer = piece_layer(&leaves, 4);
        // The last piece: three blocks where a full piece has four.
        let mut tree = PieceTree::new(4, 3).unwrap();
        assert_eq!(tree.blocks(), 3);
        assert_eq!(tree.missing().collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(tree.root(), None);
        assert!(tree.set_block(2, leaves[6]));
        assert!(tree.set_block(0, leaves[4]));
        assert!(!tree.set_block(3, leaves[6]), "the piece has no fourth block");
        assert_eq!(tree.missing().collect::<Vec<_>>(), [1]);
        assert!(!tree.is_complete());
        assert_eq!(tree.root(), None);
        assert_eq!((tree.block(0), tree.block(1), tree.block(3)), (Some(leaves[4]), None, None));
        assert!(tree.set_block(1, leaves[5]));
        assert!(tree.is_complete());
        assert_eq!(tree.missing().count(), 0);
        assert_eq!(tree.root(), Some(layer[1]));

        // A full piece.
        let mut tree = PieceTree::new(4, 4).unwrap();
        for (index, hash) in leaves[..4].iter().enumerate() {
            tree.set_block(index as u32, *hash);
        }
        assert_eq!(tree.root(), Some(layer[0]));

        assert_eq!(PieceTree::new(4, 0), None);
        assert_eq!(PieceTree::new(4, 5), None);
        assert_eq!(PieceTree::new(3, 2), None);
        assert_eq!(PieceTree::new(0, 0), None);
        assert_eq!(PieceTree::new(u32::MAX, 1), None);
        assert_eq!(PieceTree::new(1 << 31, 1 << 31), None, "no piece is that long");
    }

    #[test]
    fn which_block_of_a_piece_was_the_bad_one() {
        let leaves = leaves(8);
        let layer = piece_layer(&leaves, 4);
        let mut tree = PieceTree::new(4, 4).unwrap();
        for (index, hash) in leaves[4..].iter().enumerate() {
            tree.set_block(index as u32, *hash);
        }
        // A peer sent rubbish for the third block.
        tree.set_block(2, sha256(b"rubbish"));
        assert_ne!(tree.root(), Some(layer[1]), "the piece fails, and that is all its hash can say");
        // The hashes of its blocks, asked of another peer and checked against the piece's.
        let trusted = &leaves[4..];
        assert!(verify_piece(trusted, 4, &layer[1]));
        assert_eq!(tree.differing(trusted).collect::<Vec<_>>(), [2]);
        tree.clear_block(2);
        tree.clear_block(9);
        assert_eq!(tree.missing().collect::<Vec<_>>(), [2]);
        assert_eq!(tree.differing(trusted).count(), 0, "a block that is not there is not a bad one");
        tree.set_block(2, leaves[6]);
        assert_eq!(tree.root(), Some(layer[1]));
        assert_eq!(tree.differing(&trusted[..1]).count(), 0);
        assert_eq!(tree.differing(&leaves[..4]).collect::<Vec<_>>(), [0, 1, 2, 3]);
    }

    #[test]
    fn the_nodes_of_a_tree() {
        let leaves = leaves(5);
        let tree = FileTree::new(leaves.clone());
        assert_eq!(tree.height(), 3);
        assert_eq!(tree.node(0, 4), Some(leaves[4]));
        assert_eq!(tree.node(0, 5), Some(ZERO), "past the file, padding");
        assert_eq!(tree.node(0, 7), Some(ZERO));
        assert_eq!(tree.node(0, 8), None, "past the tree, nothing");
        assert_eq!(tree.node(1, 2), Some(parent(&leaves[4], &ZERO)));
        assert_eq!(tree.node(1, 3), Some(pad_hash(1)));
        assert_eq!(tree.node(1, 4), None);
        assert_eq!(tree.node(2, 1), Some(parent(&parent(&leaves[4], &ZERO), &pad_hash(1))));
        assert_eq!(tree.node(3, 0), Some(tree.root()));
        assert_eq!(tree.node(3, 1), None);
        assert_eq!(tree.node(4, 0), None);
        assert_eq!(tree.node(0, u64::MAX), None);
        assert_eq!(tree.root(), file_root(&leaves));
        // The layer a node covers a piece in is the piece layer.
        let pieces: Vec<Sha256Digest> = (0..3).map(|piece| tree.node(1, piece).unwrap()).collect();
        assert_eq!(pieces, piece_layer(&leaves, 2));

        let one = FileTree::new(leaves[..1].to_vec());
        assert_eq!((one.height(), one.root(), one.node(0, 0), one.node(0, 1)), (0, leaves[0], Some(leaves[0]), None));
        let none = FileTree::new(Vec::new());
        assert_eq!((none.height(), none.root(), none.node(0, 0)), (0, ZERO, Some(ZERO)));
    }

    #[test]
    fn which_uncles_answer_a_hash_request() {
        // Eight blocks: three layers above the leaves.
        let tree = FileTree::new(leaves(8));
        let node = |layer, index| tree.node(layer, index).unwrap();
        let leaf_run = |from: u64, to: u64| (from..to).map(|at| node(0, at)).collect::<Vec<_>>();

        // Two leaves prove themselves one layer up; from there on an uncle a layer.
        assert_eq!(tree.prove(0, 4, 2, 0), Some((leaf_run(4, 6), vec![])));
        assert_eq!(tree.prove(0, 4, 2, 1), Some((leaf_run(4, 6), vec![node(1, 3)])));
        assert_eq!(tree.prove(0, 4, 2, 2), Some((leaf_run(4, 6), vec![node(1, 3), node(2, 0)])));
        assert_eq!(tree.prove(0, 2, 2, 2), Some((leaf_run(2, 4), vec![node(1, 0), node(2, 1)])));
        // Four leaves make the first proof layer themselves: "the first log2(length)-1 proof
        // layers are omitted", and "are still counted".
        assert_eq!(tree.prove(0, 4, 4, 0), Some((leaf_run(4, 8), vec![])));
        assert_eq!(tree.prove(0, 4, 4, 1), Some((leaf_run(4, 8), vec![])));
        assert_eq!(tree.prove(0, 4, 4, 2), Some((leaf_run(4, 8), vec![node(2, 0)])));
        // All eight need no proof, however many layers of it are asked for.
        assert_eq!(tree.prove(0, 0, 8, 2), Some((leaf_run(0, 8), vec![])));
        // The same from a layer higher up.
        assert_eq!(tree.prove(1, 2, 2, 1), Some((vec![node(1, 2), node(1, 3)], vec![node(2, 0)])));
        assert_eq!(tree.prove(2, 0, 2, 0), Some((vec![node(2, 0), node(2, 1)], vec![])));

        // The root has no sibling: there is no proof layer that high.
        assert_eq!(tree.prove(0, 4, 2, 3), None);
        assert_eq!(tree.prove(1, 2, 2, 2), None);
        assert_eq!(tree.prove(2, 0, 2, 1), None);
        assert_eq!(tree.prove(0, 0, 8, 3), None);
    }

    #[test]
    fn the_hashes_of_blocks_are_proved_from_the_pieces_they_are_in_as_from_the_whole_tree() {
        // Pieces of four blocks; a file of five pieces and three blocks of a sixth.
        let leaves: Vec<Sha256Digest> = (0..23u32).map(|block| sha256(&block.to_be_bytes())).collect();
        let whole = FileTree::new(leaves.clone());
        let (root, height) = (whole.root(), whole.height());
        let mut layers = PieceLayers::new(4 * BLOCK);
        assert!(layers.grow(root, piece_layer(&leaves, 4)));
        let mut answered = 0;
        for length in [2u32, 4, 8, 16, 32] {
            for index in (0..32).step_by(length as usize) {
                for proof_layers in 0..height {
                    let read = layers.pieces_to_read(6, 23, index, length, proof_layers);
                    let right = whole.prove(0, index, length, proof_layers).filter(|_| index < 23);
                    assert_eq!(read.is_some(), right.is_some(), "{index} {length} {proof_layers}");
                    let Some(read) = read else { continue };
                    // No more is read than what is asked for is in, or one piece.
                    let most = u64::from(length.div_ceil(4).max(1));
                    assert!(read.start == u64::from(index / 4) && read.end - read.start <= most && read.end <= 6);
                    let of_those = &leaves[read.start as usize * 4..(read.end as usize * 4).min(23)];
                    let proved = layers.prove_blocks(&root, read.start, of_those, index, length, proof_layers);
                    assert_eq!(proved, right, "{index} {length} {proof_layers}");
                    let (hashes, uncles) = proved.unwrap();
                    assert!(verify_hashes(&root, height, 0, index, &hashes, &uncles) || proof_layers + 1 < height);
                    answered += 1;
                }
            }
        }
        assert!(answered > 50);
        // Not of a file whose tree is not here, nor from blocks that were not read.
        assert_eq!(layers.prove_blocks(&ZERO, 0, &leaves[..4], 0, 4, 0), None);
        assert_eq!(layers.prove_blocks(&root, 2, &leaves[8..12], 4, 2, 4), None);
        // A file that is one piece is asked for the hashes of its own blocks, where it has them.
        assert!(blocks_may_be_asked(3, 0, 4, 1) && blocks_may_be_asked(3, 2, 2, 1) && !blocks_may_be_asked(3, 4, 4, 0));
        assert!(!blocks_may_be_asked(3, 0, 4, 2) && !blocks_may_be_asked(1, 0, 2, 0));
    }

    #[test]
    fn a_tree_over_the_pieces_of_a_file_answers_as_the_whole_tree_does_from_there_up() {
        // Pieces of four blocks, and files that end in the middle of one, at the end
        // of one, and a block into the next.
        for blocks in [5, 8, 9, 13, 16, 17, 100] {
            let whole = FileTree::new(leaves(blocks));
            let layer = piece_layer(&leaves(blocks), 4);
            let above = FileTree::over_pieces(layer.clone(), 4).unwrap();
            assert_eq!((above.height(), above.root()), (whole.height(), whole.root()), "{blocks} blocks");
            let mut kept = PieceLayers::new(4 * BLOCK);
            let pieces = layer.len() as u64;
            // What is asked for wrongly is seen to be before anything is made of it: a
            // layer below the pieces', a run that is no power of two or begins where
            // none does, a layer above the root.
            for (base, index, length, proof) in [(0, 0, 2, 0), (1, 0, 2, 0), (2, 0, 3, 0), (2, 1, 2, 0), (9, 0, 2, 0)] {
                assert!(!kept.may_be_asked(pieces, base, index, length, proof));
            }
            assert_eq!((kept.has(&whole.root()), kept.prove(&whole.root(), 2, 0, 2, 0)), (false, None));
            assert!(kept.grow(whole.root(), layer) && kept.has(&whole.root()));
            assert_eq!(kept.prove(&sha256(b"nobody's"), 2, 0, 2, 0), None);
            for base in 0..whole.height() {
                for length in [2u32, 4, 8] {
                    for index in (0..16).step_by(length as usize) {
                        for proof in 0..whole.height() {
                            let all = whole.prove(base, index, length, proof);
                            let from_pieces = above.prove(base, index, length, proof);
                            assert_eq!(
                                from_pieces,
                                all.clone().filter(|_| base >= 2),
                                "{blocks}: {base} {index} {length}"
                            );
                            assert_eq!(kept.prove(&whole.root(), base, index, length, proof), from_pieces);
                            assert_eq!(kept.may_be_asked(pieces, base, index, length, proof), from_pieces.is_some());
                        }
                    }
                }
            }
        }
        // Pieces of no length a torrent has make no tree.
        assert_eq!(FileTree::over_pieces(leaves(3), 3), None);
    }

    #[test]
    fn hash_requests_that_are_rejected() {
        let leaves = leaves(700);
        let tree = FileTree::new(leaves.clone());
        assert_eq!(tree.height(), 10);
        assert!(tree.prove(0, 512, 512, 9).is_some());
        assert_eq!(tree.prove(0, 0, 1, 9), None, "one hash is not asked for");
        assert_eq!(tree.prove(0, 0, 0, 9), None);
        assert_eq!(tree.prove(0, 0, 3, 9), None, "nor a number that is not a power of two");
        assert_eq!(tree.prove(0, 0, 1024, 9), None, "nor more than 512");
        assert_eq!(tree.prove(0, 2, 4, 9), None, "the first is a multiple of how many");
        assert_eq!(tree.prove(0, 1024, 2, 9), None, "past the layer");
        assert_eq!(tree.prove(0, u32::MAX - 1, 2, 9), None);
        assert_eq!(tree.prove(9, 2, 2, 0), None);
        assert_eq!(tree.prove(10, 0, 2, 0), None, "the root is alone in its layer");
        assert_eq!(tree.prove(11, 0, 2, 0), None);
        assert_eq!(tree.prove(u32::MAX, 0, 2, 0), None);
        assert_eq!(tree.prove(0, 0, 2, 10), None);
        assert_eq!(tree.prove(0, 0, 2, u32::MAX), None);
        // Hashes past the end of the file are padding, and are given.
        let (hashes, _) = tree.prove(0, 696, 8, 9).unwrap();
        assert_eq!(hashes, [&leaves[696..], &[ZERO; 4]].concat());
        let (hashes, proof) = tree.prove(0, 1016, 8, 9).unwrap();
        assert_eq!(hashes, [ZERO; 8]);
        assert!(verify_hashes(&tree.root(), 10, 0, 1016, &hashes, &proof));

        assert_eq!(prove(&leaves, 0, 512, 512, 9), tree.prove(0, 512, 512, 9));
        assert_eq!(prove(&leaves, 10, 0, 2, 0), None);
        assert_eq!(prove(&leaves[..1], 0, 0, 2, 0), None, "a file of one block has nothing to ask for");
        assert_eq!(prove(&[], 0, 0, 2, 0), None);
    }

    /// Every request the rules allow, of every tree of up to forty blocks.
    fn every_request(mut each: impl FnMut(&FileTree, u32, u32, u32, u32)) {
        for blocks in 1..=40 {
            let tree = FileTree::new(leaves(blocks));
            for base_layer in 0..tree.height() {
                let above = tree.height() - base_layer;
                for length in (1..=above).map(|spread| 1u32 << spread) {
                    for index in (0..1u32 << above).step_by(length as usize) {
                        for proof_layers in 0..above {
                            each(&tree, base_layer, index, length, proof_layers);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_answer_to_a_hash_request_proves_what_it_should() {
        let mut answers = 0;
        every_request(|tree, base_layer, index, length, proof_layers| {
            let what = format!(
                "height {}, base layer {base_layer}, index {index}, length {length}, proof layers {proof_layers}",
                tree.height()
            );
            let (hashes, proof) = tree.prove(base_layer, index, length, proof_layers).expect(&what);
            let spread = length.trailing_zeros();
            assert_eq!(hashes.len() as u32, length, "{what}");
            assert_eq!(proof.len() as u32, (proof_layers + 1).saturating_sub(spread), "{what}");

            // The hashes and their uncles give the node they are all under, as high as the
            // proof was asked to go.
            let top = base_layer + spread + proof.len() as u32;
            let under = tree.node(top, u64::from(index) >> (top - base_layer)).expect(&what);
            assert_eq!(ancestor(base_layer, u64::from(index), &hashes, &proof), under, "{what}");

            // And when that is the root, the answer is proved by the root alone.
            // That is the root when the proof goes as high as there are uncles, or when the
            // hashes are the whole of their layer and need none.
            let above = tree.height() - base_layer;
            let reaches_the_root = top == tree.height();
            assert_eq!(reaches_the_root, proof_layers == above - 1 || spread == above, "{what}");
            let verified = verify_hashes(&tree.root(), tree.height(), base_layer, index, &hashes, &proof);
            assert_eq!(verified, reaches_the_root, "{what}");
            answers += 1;
        });
        assert!(answers > 5000, "{answers}");
    }

    #[test]
    fn an_answer_with_anything_altered_proves_nothing() {
        every_request(|tree, base_layer, index, length, proof_layers| {
            let (height, root) = (tree.height(), tree.root());
            if proof_layers != height - base_layer - 1 {
                return;
            }
            let what = format!("height {height}, base layer {base_layer}, index {index}, length {length}");
            let (hashes, proof) = tree.prove(base_layer, index, length, proof_layers).unwrap();
            assert!(verify_hashes(&root, height, base_layer, index, &hashes, &proof), "{what}");

            // A bit of any hash or any uncle, at a place that moves from one to the next.
            for at in 0..hashes.len() {
                let mut altered = hashes.clone();
                altered[at] = spoiled(&altered[at], at * 5 + index as usize);
                assert!(!verify_hashes(&root, height, base_layer, index, &altered, &proof), "{what}, hash {at}");
            }
            for at in 0..proof.len() {
                let mut altered = proof.clone();
                altered[at] = spoiled(&altered[at], at * 11 + index as usize);
                assert!(!verify_hashes(&root, height, base_layer, index, &hashes, &altered), "{what}, uncle {at}");
            }

            // The right hashes for another place, another layer, another tree.
            // (Unless there is the very same there: two runs of padding side by side.)
            let beside = tree.prove(base_layer, index ^ length, length, proof_layers);
            if beside != Some((hashes.clone(), proof.clone())) {
                assert!(!verify_hashes(&root, height, base_layer, index ^ length, &hashes, &proof), "{what}");
            }
            assert!(!verify_hashes(&root, height, base_layer, index + 1, &hashes, &proof), "{what}");
            assert!(!verify_hashes(&root, height, base_layer + 1, index, &hashes, &proof), "{what}");
            assert!(!verify_hashes(&root, height + 1, base_layer, index, &hashes, &proof), "{what}");
            assert!(!verify_hashes(&root, height - 1, base_layer, index, &hashes, &proof), "{what}");
            assert!(!verify_hashes(&spoiled(&root, 3), height, base_layer, index, &hashes, &proof), "{what}");

            // An uncle too many, an uncle too few, uncles in another order.
            let longer = [&proof[..], &[pad_hash(height)]].concat();
            assert!(!verify_hashes(&root, height, base_layer, index, &hashes, &longer), "{what}");
            if let Some((_, shorter)) = proof.split_last() {
                assert!(!verify_hashes(&root, height, base_layer, index, &hashes, shorter), "{what}");
            }
            if proof.len() > 1 {
                let mut turned = proof.clone();
                turned.reverse();
                assert!(!verify_hashes(&root, height, base_layer, index, &hashes, &turned), "{what}");
            }
            // Half the hashes are not the hashes.
            let half = &hashes[..hashes.len() / 2];
            assert!(!verify_hashes(&root, height, base_layer, index, half, &proof), "{what}");
        });
    }

    #[test]
    fn every_byte_of_an_answer_counts() {
        let tree = FileTree::new(leaves(21));
        let (hashes, proof) = tree.prove(0, 16, 4, 4).unwrap();
        assert_eq!((hashes.len(), proof.len()), (4, 3));
        assert!(verify_hashes(&tree.root(), 5, 0, 16, &hashes, &proof));
        for at in 0..hashes.len() * 32 {
            for bit in 0..8 {
                let mut altered = hashes.clone();
                altered[at / 32].0[at % 32] ^= 1 << bit;
                assert!(!verify_hashes(&tree.root(), 5, 0, 16, &altered, &proof), "byte {at} of the hashes");
            }
        }
        for at in 0..proof.len() * 32 {
            for bit in 0..8 {
                let mut altered = proof.clone();
                altered[at / 32].0[at % 32] ^= 1 << bit;
                assert!(!verify_hashes(&tree.root(), 5, 0, 16, &hashes, &altered), "byte {at} of the proof");
            }
        }
    }

    #[test]
    fn what_is_no_answer_at_all() {
        let leaves = leaves(8);
        let root = file_root(&leaves);
        assert!(verify_hashes(&root, 3, 0, 0, &leaves, &[]));
        assert!(!verify_hashes(&root, 3, 0, 0, &[], &[]));
        assert!(!verify_hashes(&leaves[0], 0, 0, 0, &leaves[..1], &[]), "one hash is not asked for");
        assert!(!verify_hashes(&root, 3, 0, 0, &leaves[..3], &[]));
        assert!(!verify_hashes(&root, 3, 0, 8, &leaves, &[]), "past the layer");
        assert!(!verify_hashes(&root, 3, 4, 0, &leaves, &[]), "a layer above the root");
        assert!(!verify_hashes(&root, 2, 0, 0, &leaves, &[]), "more hashes than the layer has");
        assert!(!verify_hashes(&root, MAX_HEIGHT + 1, MAX_HEIGHT - 2, 0, &leaves, &[]));
        assert!(!verify_hashes(&root, u32::MAX, u32::MAX - 3, 0, &leaves, &[]));
        assert!(!verify_hashes(&root, u32::MAX, 0, 0, &leaves, &[]));
        // The whole leaf layer of a file of three blocks, as a peer sends it: padding and all.
        let three = leaves_of(&file(3 * BLOCK as usize));
        let sent = [three.clone(), vec![ZERO]].concat();
        assert!(verify_hashes(&file_root(&three), 2, 0, 0, &sent, &[]));
    }
}
