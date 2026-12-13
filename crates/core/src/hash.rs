//! Hashing: SHA-1 for the pieces of a v1 torrent, SHA-256 for the blocks of a v2 one.
//!
//! The usual way to check a piece is to write its blocks to the disk as they come and, once
//! the last is in, read the whole piece back and hash it: every byte crosses the disk twice.
//! Here a block is hashed while it is still in memory, on its way to the disk.
//!
//! For a v2 torrent that is easy: every block has a hash of its own ([`sha256`], and
//! [`crate::merkle`] for what is made of them). A v1 piece has one SHA-1 over all its
//! bytes, and SHA-1 takes them in order only, while blocks come from several peers in
//! whatever order they like. So a [`PieceHasher`] takes what continues from where it is and
//! says so; a block that is ahead of it stays in the caller's buffer of the piece and is
//! offered again when the gap before it has closed.

use sha1::{Digest, Sha1};
use sha2::Sha256;

use crate::ids::{Sha1Digest, Sha256Digest};

/// The SHA-1 of some bytes at once.
pub fn sha1(bytes: &[u8]) -> Sha1Digest {
    Sha1Digest(Sha1::digest(bytes).into())
}

/// The SHA-256 of some bytes at once: of a block of a v2 torrent, of an `info` dictionary.
pub fn sha256(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest(Sha256::digest(bytes).into())
}

/// What a [`PieceHasher`] did with the bytes it was offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fed {
    /// They went on from where the hasher was (or reached past it) and are hashed now. What
    /// is waiting in the piece's buffer at the new [`PieceHasher::fed`] can be offered next.
    Taken,
    /// They start further on than the hasher has got: keep them, and offer them again when
    /// it has got there.
    Early,
    /// All of them are hashed already: a block asked of two peers and sent by both. They
    /// were not looked at, and there is nothing to do with them.
    Duplicate,
}

/// A v1 piece being hashed while it downloads.
#[derive(Debug, Clone, Default)]
pub struct PieceHasher {
    state: Sha1,
    fed: u32,
}

impl PieceHasher {
    pub fn new() -> PieceHasher {
        PieceHasher::default()
    }

    /// How many bytes from the start of the piece have been hashed: where the bytes it
    /// takes next must start.
    pub fn fed(&self) -> u32 {
        self.fed
    }

    /// Offers the bytes of the piece that start at `begin`.
    ///
    /// Blocks are whole and start on multiples of [`crate::BLOCK`], so a block either goes
    /// on from where the hasher is, or is ahead of it, or is one it has had. Should bytes
    /// nonetheless start before that point and end after it, the part not hashed yet is
    /// taken and the rest left alone: the bytes hashed first are the ones that count, and
    /// whether they were the right ones the piece's hash will say.
    ///
    /// A piece is never longer than `u32::MAX` bytes, so neither is what is hashed: bytes
    /// that would lie past that are left out.
    pub fn feed(&mut self, begin: u32, data: &[u8]) -> Fed {
        if begin > self.fed {
            return Fed::Early;
        }
        // Both are positions in a piece, and `begin` is the smaller.
        let had = (self.fed - begin) as usize;
        if had > 0 && had >= data.len() {
            return Fed::Duplicate;
        }
        let room = (u32::MAX - self.fed) as usize;
        let new = &data[had..];
        let new = &new[..new.len().min(room)];
        self.state.update(new);
        // No more than `room`, so it fits.
        self.fed += new.len() as u32;
        Fed::Taken
    }

    /// The hash of everything taken so far: of the piece, if that was all of it.
    pub fn finish(self) -> Sha1Digest {
        Sha1Digest(self.state.finalize().into())
    }
}

/// The SHA-1 of a piece of `length` bytes from its blocks, each with the byte of the piece
/// it starts at, in whatever order they are given. `None` if they are not the whole piece:
/// if some of it is missing, or they go on past its end.
///
/// This is a piece that is all in memory hashed again, and what tests are written with;
/// while a piece downloads, a [`PieceHasher`] is fed as its blocks arrive.
pub fn sha1_of_blocks<'a>(length: u32, blocks: impl IntoIterator<Item = (u32, &'a [u8])>) -> Option<Sha1Digest> {
    let mut blocks: Vec<(u32, &[u8])> = blocks.into_iter().collect();
    blocks.sort_by_key(|(begin, _)| *begin);
    let mut hasher = PieceHasher::new();
    for (begin, data) in blocks {
        let end = u64::from(begin) + data.len() as u64;
        if end > u64::from(length) || hasher.feed(begin, data) == Fed::Early {
            return None;
        }
    }
    (hasher.fed() == length).then(|| hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::from_hex;

    /// Bytes that are not the same in any two blocks.
    fn piece(length: usize) -> Vec<u8> {
        (0..length).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    /// A piece as blocks of `size`, each with where it starts.
    fn blocks(piece: &[u8], size: usize) -> Vec<(u32, &[u8])> {
        piece.chunks(size).enumerate().map(|(i, data)| ((i * size) as u32, data)).collect()
    }

    #[test]
    fn digests_everybody_knows() {
        assert_eq!(sha1(b"abc").0, from_hex::<20>("a9993e364706816aba3e25717850c26c9cd0d89d").unwrap());
        assert_eq!(sha1(b"").0, from_hex::<20>("da39a3ee5e6b4b0d3255bfef95601890afd80709").unwrap());
        assert_eq!(
            sha256(b"abc").0,
            from_hex::<32>("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad").unwrap()
        );
        assert_eq!(
            sha256(b"").0,
            from_hex::<32>("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855").unwrap()
        );
        assert_eq!(PieceHasher::new().finish(), sha1(b""), "a hasher fed nothing");
    }

    #[test]
    fn blocks_in_order_hash_as_the_piece_at_once() {
        let piece = piece(5 * 1000 + 123);
        let mut hasher = PieceHasher::new();
        for (begin, data) in blocks(&piece, 1000) {
            assert_eq!(hasher.fed(), begin);
            assert_eq!(hasher.feed(begin, data), Fed::Taken);
        }
        assert_eq!(hasher.fed() as usize, piece.len());
        assert_eq!(hasher.finish(), sha1(&piece));
    }

    #[test]
    fn blocks_out_of_order_wait_until_the_gap_before_them_closes() {
        let piece = piece(7 * 1000 + 1);
        let arriving = blocks(&piece, 1000);
        // Every order a few peers might deliver in: backwards, odd ones first, shuffled.
        let orders: [[usize; 8]; 4] =
            [[0, 1, 2, 3, 4, 5, 6, 7], [7, 6, 5, 4, 3, 2, 1, 0], [1, 3, 5, 7, 0, 2, 4, 6], [4, 0, 7, 2, 1, 6, 3, 5]];
        for order in orders {
            let mut hasher = PieceHasher::new();
            let mut waiting: Vec<(u32, &[u8])> = Vec::new();
            for at in order {
                let (begin, data) = arriving[at];
                match hasher.feed(begin, data) {
                    Fed::Early => waiting.push((begin, data)),
                    Fed::Duplicate => panic!("no block came twice"),
                    // The gap may have closed for some of those that were early, and taking
                    // one of them may close it for the next.
                    Fed::Taken => {
                        while let Some(next) = waiting.iter().position(|(begin, _)| *begin == hasher.fed()) {
                            let (begin, data) = waiting.swap_remove(next);
                            assert_eq!(hasher.feed(begin, data), Fed::Taken);
                        }
                    }
                }
            }
            assert!(waiting.is_empty(), "{order:?}");
            assert_eq!(hasher.fed() as usize, piece.len());
            assert_eq!(hasher.finish(), sha1(&piece), "{order:?}");
        }
    }

    #[test]
    fn a_block_that_comes_twice_is_hashed_once() {
        let piece = piece(3000);
        let mut hasher = PieceHasher::new();
        assert_eq!(hasher.feed(1000, &piece[1000..2000]), Fed::Early);
        assert_eq!(hasher.fed(), 0, "what is early is not taken");
        assert_eq!(hasher.feed(0, &piece[..1000]), Fed::Taken);
        assert_eq!(hasher.feed(0, &piece[..1000]), Fed::Duplicate);
        assert_eq!(hasher.feed(0, &[0xee; 1000]), Fed::Duplicate, "and is not looked at");
        assert_eq!(hasher.feed(1000, &piece[1000..2000]), Fed::Taken);
        assert_eq!(hasher.feed(500, &piece[500..1500]), Fed::Duplicate);
        assert_eq!(hasher.feed(1000, &piece[1000..2000]), Fed::Duplicate);
        assert_eq!(hasher.fed(), 2000);
        assert_eq!(hasher.feed(2000, &piece[2000..]), Fed::Taken);
        assert_eq!(hasher.finish(), sha1(&piece));
    }

    #[test]
    fn of_bytes_partly_hashed_already_the_rest_is_taken() {
        let piece = piece(3000);
        let mut hasher = PieceHasher::new();
        assert_eq!(hasher.feed(0, &piece[..1000]), Fed::Taken);
        assert_eq!(hasher.feed(600, &piece[600..1700]), Fed::Taken);
        assert_eq!(hasher.fed(), 1700);
        assert_eq!(hasher.feed(1700, &piece[1700..]), Fed::Taken);
        assert_eq!(hasher.finish(), sha1(&piece));
    }

    #[test]
    fn nothing_at_all_changes_nothing() {
        let mut hasher = PieceHasher::new();
        assert_eq!(hasher.feed(0, b""), Fed::Taken);
        assert_eq!(hasher.feed(1, b""), Fed::Early);
        assert_eq!(hasher.feed(0, b"abc"), Fed::Taken);
        assert_eq!(hasher.feed(2, b""), Fed::Duplicate);
        assert_eq!(hasher.feed(3, b""), Fed::Taken);
        assert_eq!(hasher.fed(), 3);
        assert_eq!(hasher.finish(), sha1(b"abc"));
    }

    #[test]
    fn no_piece_is_hashed_past_four_gigabytes() {
        // Nobody will feed it that much to see; say it has been fed.
        let mut hasher = PieceHasher { state: Sha1::new(), fed: u32::MAX - 2 };
        assert_eq!(hasher.feed(u32::MAX - 2, b"abcde"), Fed::Taken);
        assert_eq!(hasher.fed(), u32::MAX);
        assert_eq!(hasher.clone().finish(), sha1(b"ab"), "what did not fit was left out");
        assert_eq!(hasher.feed(u32::MAX, b"more"), Fed::Taken);
        assert_eq!(hasher.feed(u32::MAX - 1, b"more"), Fed::Taken);
        assert_eq!(hasher.feed(u32::MAX - 1, b"m"), Fed::Duplicate);
        assert_eq!(hasher.fed(), u32::MAX);
        assert_eq!(hasher.finish(), sha1(b"ab"));
    }

    #[test]
    fn a_hasher_can_be_copied_to_look_at_the_hash_so_far() {
        let mut hasher = PieceHasher::new();
        hasher.feed(0, b"ab");
        assert_eq!(hasher.clone().finish(), sha1(b"ab"));
        hasher.feed(2, b"c");
        assert_eq!(hasher.finish(), sha1(b"abc"));
    }

    #[test]
    fn a_piece_from_its_blocks_in_any_order() {
        let piece = piece(4 * 1000 + 77);
        let mut shuffled = blocks(&piece, 1000);
        shuffled.swap(0, 3);
        shuffled.swap(1, 4);
        let length = piece.len() as u32;
        assert_eq!(sha1_of_blocks(length, shuffled.clone()), Some(sha1(&piece)));
        // One that came twice is no harm.
        let twice = shuffled.iter().copied().chain([shuffled[2]]);
        assert_eq!(sha1_of_blocks(length, twice), Some(sha1(&piece)));
        // One missing is: in the middle, or at the end.
        let gap = shuffled.iter().copied().filter(|(begin, _)| *begin != 2000);
        assert_eq!(sha1_of_blocks(length, gap), None);
        let short = shuffled.iter().copied().filter(|(begin, _)| *begin != 4000);
        assert_eq!(sha1_of_blocks(length, short), None);
        // And so is more than the piece.
        assert_eq!(sha1_of_blocks(length - 1, shuffled), None);
        assert_eq!(sha1_of_blocks(0, []), Some(sha1(b"")));
        assert_eq!(sha1_of_blocks(1, []), None);
    }
}
