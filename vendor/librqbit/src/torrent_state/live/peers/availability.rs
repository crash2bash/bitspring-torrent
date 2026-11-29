//! Ours (not rqbit's): how many of the peers we are connected to have each piece.
//!
//! A piece few have is the one to fetch first: when the last peer that has it leaves, the
//! torrent cannot be finished by anybody left, and a piece everybody has can wait. Fetching
//! in order does the opposite of what a swarm needs: everyone who downloads holds the same
//! beginning and has little to give anyone else.
//!
//! The counts are kept as peers say what they have (a bitfield when they connect, a "have"
//! for each piece after) and taken back when they go. They are atomics and not under a
//! lock: a peer changes them holding only its own entry of the peer table, and whoever
//! chooses a piece reads them as they are at that moment, which is all the precision a
//! choice between "rare" and "rarer" needs.

use std::sync::atomic::{AtomicU16, Ordering};

use crate::type_aliases::BS;

#[derive(Default)]
pub(crate) struct Availability(Box<[AtomicU16]>);

impl Availability {
    pub fn new(pieces: usize) -> Self {
        Self((0..pieces).map(|_| AtomicU16::new(0)).collect())
    }

    /// How many connected peers have the piece. Nothing is known of a piece that is not
    /// in the torrent.
    pub fn of(&self, piece: usize) -> u16 {
        self.0.get(piece).map_or(0, |n| n.load(Ordering::Relaxed))
    }

    /// A peer got one more piece.
    pub fn gained(&self, piece: usize) {
        if let Some(n) = self.0.get(piece) {
            let _ = n.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1));
        }
    }

    /// A peer said what it has. (Bits past the last piece are padding, whatever they say.)
    pub fn joined(&self, has: &BS) {
        for piece in has.iter_ones() {
            self.gained(piece);
        }
    }

    /// A peer with these pieces is no longer one we are connected to.
    pub fn left(&self, had: &BS) {
        for piece in had.iter_ones() {
            if let Some(n) = self.0.get(piece) {
                let _ = n.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::type_aliases::BF;

    fn bits(bytes: &[u8]) -> BF {
        BF::from_boxed_slice(bytes.to_vec().into_boxed_slice())
    }

    #[test]
    fn peers_come_say_and_go() {
        // Five pieces; a bitfield is a whole byte, with three bits of padding.
        let a = Availability::new(5);
        let seed = bits(&[0b1111_1000]);
        let half = bits(&[0b1010_0000]);
        a.joined(&seed);
        a.joined(&half);
        assert_eq!([a.of(0), a.of(1), a.of(2), a.of(3), a.of(4)], [2, 1, 2, 1, 1]);

        a.gained(1);
        assert_eq!(a.of(1), 2);

        a.left(&seed);
        assert_eq!([a.of(0), a.of(1), a.of(2), a.of(3), a.of(4)], [1, 1, 1, 0, 0]);

        // Padding bits set, a piece that is not there, a peer counted out twice: no harm.
        a.joined(&bits(&[0b0000_0111]));
        a.gained(99);
        a.left(&seed);
        assert_eq!([a.of(0), a.of(1), a.of(2), a.of(3), a.of(4), a.of(99)], [0, 0, 0, 0, 0, 0]);
    }
}
