//! Which pieces a file that is being read is waiting for.
//!
//! A film is watched while it comes: whatever plays it reads the file from where it
//! is, forward, and goes somewhere else in it when the one watching does. The pieces
//! under where it reads, and for a little way on, are wanted before any others
//! ([`crate::picker::Picker::set_urgent`]); which those are is all that is said here.
//! Whoever drives this knows where each reader is, and asks again when one has moved.

use crate::{bitfield::Bitfield, layout::Layout};

/// Something reading a file: which of the torrent's, and how far into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reader {
    pub file: usize,
    pub at: u64,
}

/// How far on from where a reader is its pieces are pressing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ahead {
    /// So many bytes of the file from where it reads.
    pub bytes: u64,
    /// Never fewer pieces than this, however long a piece is: the one being read is
    /// soon read, and the next has to be on its way by then.
    pub least: u32,
    /// Nor more than this for one reader, however short a piece is.
    pub most: u32,
    /// Nor more than this for all of them together: every peer that is asked for
    /// anything is asked for these first, and they are looked through each time.
    pub in_all: usize,
    /// So many bytes at the end of the file it reads, which come after the `least`
    /// pieces it is at and before the rest that is looked ahead for: it is there, as
    /// often as at the beginning, that a film says where everything in it is, and
    /// what plays it goes there before it plays anything. Never more pieces of it
    /// than an eighth of `most`, and at least one, unless this is nought; they are
    /// among the `most` and not on top of them.
    pub end: u64,
}

impl Default for Ahead {
    fn default() -> Ahead {
        Ahead { bytes: 8 << 20, least: 2, most: 64, in_all: 128, end: 2 << 20 }
    }
}

/// The pieces the readers wait for and that are not here, the most pressing first:
/// what each is reading now, then what each reads after that, turn and turn about, so
/// that no reader waits for another's second piece before its own first. The end of
/// its file has its turns after the pieces a reader is at, before the rest of what is
/// looked ahead for. Nothing past the end of a reader's file, and nothing for one that
/// has read its file to the end.
pub fn urgent(layout: &Layout, have: &Bitfield, readers: &[Reader], ahead: Ahead) -> Vec<u32> {
    let step = u64::from(layout.piece_length()).max(1);
    // Each reader's, as three stretches one after another that have no piece in
    // common: what it is at, the end of its file, and the rest of what is looked ahead
    // for. They are gone through as the turns come, and are not written out first:
    // a stretch may be as long as the torrent is.
    let mut wanted: Vec<_> = readers
        .iter()
        .filter_map(|reader| {
            let (first, _) = layout.place_of(reader.file, reader.at)?;
            let file = layout.files().get(reader.file)?;
            let from = file.offset + reader.at;
            let file_ends = (file.offset + file.length).div_ceil(step).min(u64::from(layout.piece_count()));
            let by_bytes = from.saturating_add(ahead.bytes).div_ceil(step);
            let by_count = |pieces: u32| u64::from(first) + u64::from(pieces);
            let end = by_bytes.max(by_count(ahead.least)).min(by_count(ahead.most)).min(file_ends);
            let at = by_count(ahead.least).min(end);
            // The end of the file, as much of it as the reader is not at already;
            // what is looked ahead for stops where it begins.
            let file_end = match ahead.end {
                0 => file_ends,
                bytes => {
                    let most = u64::from((ahead.most / 8).max(1));
                    let from = (file.offset + file.length).saturating_sub(bytes) / step;
                    from.max(file_ends.saturating_sub(most)).max(at).min(file_ends)
                }
            };
            let stretch = |from: u64, to: u64| from as u32..(to as u32).max(from as u32);
            let rest = stretch(at, end.min(file_end));
            // And no more in all than the most one reader may wait for.
            Some(
                stretch(u64::from(first), at).chain(stretch(file_end, file_ends)).chain(rest).take(ahead.most as usize),
            )
        })
        .collect();
    let mut out = Vec::new();
    loop {
        // One that has had all its turns has no more, however many another has.
        let mut any = false;
        for wanted in &mut wanted {
            let Some(piece) = wanted.next() else { continue };
            any = true;
            if out.len() >= ahead.in_all {
                return out;
            }
            if !have.get(piece) && !out.contains(&piece) {
                out.push(piece);
            }
        }
        if !any {
            return out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIECE: u32 = 1000;

    /// Three files: of 4500 bytes, of nothing, and of 10 000; so the fifth piece is the
    /// end of the first and the beginning of the last.
    fn layout() -> Layout {
        Layout::end_to_end(PIECE, [4500, 0, 10_000]).unwrap()
    }

    fn none() -> Bitfield {
        Bitfield::new(layout().piece_count())
    }

    fn ahead(bytes: u64) -> Ahead {
        Ahead { bytes, least: 2, most: 6, in_all: 8, end: 0 }
    }

    fn at(file: usize, at: u64) -> Reader {
        Reader { file, at }
    }

    #[test]
    fn what_a_reader_is_at_comes_first_and_then_what_follows_as_far_as_is_looked_ahead() {
        let (layout, none) = (layout(), none());
        // Three thousand bytes on from the middle of the second piece are in four pieces.
        assert_eq!(urgent(&layout, &none, &[at(0, 1500)], ahead(3000)), [1, 2, 3, 4]);
        // From the beginning of a piece they are in three.
        assert_eq!(urgent(&layout, &none, &[at(0, 1000)], ahead(3000)), [1, 2, 3]);
        // What is here is not waited for, and nothing is looked further ahead for it.
        let mut have = none.clone();
        have.set(2, true);
        assert_eq!(urgent(&layout, &have, &[at(0, 1500)], ahead(3000)), [1, 3, 4]);
        // However little is looked ahead, the piece after the one being read is on its
        // way; and however much, no more than so many pieces are.
        assert_eq!(urgent(&layout, &none, &[at(2, 0)], ahead(1)), [4, 5]);
        assert_eq!(urgent(&layout, &none, &[at(2, 600)], ahead(1 << 40)), [5, 6, 7, 8, 9, 10]);
        assert_eq!(urgent(&layout, &none, &[at(2, 600)], Ahead { bytes: u64::MAX, ..ahead(0) }), [5, 6, 7, 8, 9, 10]);
    }

    #[test]
    fn the_end_of_a_file_comes_after_what_is_being_read_and_before_the_rest_that_is_looked_ahead_for() {
        let (layout, none) = (layout(), none());
        let with_end = |end: u64| Ahead { end, most: 16, ..ahead(4000) };
        // The last file is in the fifth piece to the fifteenth. Read from its
        // beginning, the two pieces it is at, the two its last 1500 bytes are in, and
        // then the rest of four thousand bytes on.
        assert_eq!(urgent(&layout, &none, &[at(2, 0)], with_end(1500)), [4, 5, 13, 14, 6, 7, 8]);
        // No more pieces of the end than an eighth of the most there may be, however
        // much of it is asked for; and none where none is.
        assert_eq!(urgent(&layout, &none, &[at(2, 0)], with_end(u64::MAX)), [4, 5, 13, 14, 6, 7, 8]);
        assert_eq!(urgent(&layout, &none, &[at(2, 0)], with_end(1)), [4, 5, 14, 6, 7, 8]);
        assert_eq!(urgent(&layout, &none, &[at(2, 0)], with_end(0)), [4, 5, 6, 7, 8]);
        // What is here of it is not waited for.
        let mut have = none.clone();
        have.set(14, true);
        assert_eq!(urgent(&layout, &have, &[at(2, 0)], with_end(1500)), [4, 5, 13, 6, 7, 8]);
        // One that reads at the end waits for it once; and where what is looked ahead
        // for reaches the end, the end still comes before what is between.
        assert_eq!(urgent(&layout, &none, &[at(2, 8600)], with_end(1500)), [13, 14]);
        assert_eq!(urgent(&layout, &none, &[at(2, 7600)], with_end(1500)), [12, 13, 14]);
        assert_eq!(urgent(&layout, &none, &[at(2, 6000)], with_end(1500)), [10, 11, 13, 14, 12]);
        // The end of the first file is in the piece the last begins in, and no further.
        assert_eq!(urgent(&layout, &none, &[at(0, 0)], with_end(600)), [0, 1, 3, 4, 2]);
        // The end is among the most pieces a reader may wait for, and not on top of
        // them: it is what is looked ahead for that there is less of.
        let few = |most: u32| Ahead { most, ..with_end(1500) };
        assert_eq!(urgent(&layout, &none, &[at(2, 0)], few(8)), [4, 5, 14, 6, 7, 8]);
        assert_eq!(urgent(&layout, &none, &[at(2, 0)], few(4)), [4, 5, 14, 6]);
        assert_eq!(urgent(&layout, &none, &[at(2, 0)], few(2)), [4, 5]);
        assert_eq!(urgent(&layout, &none, &[at(2, 0)], few(0)), []);
        // Each reader's end has its turns with that reader's: the end of the first
        // file is in a piece the other reader is at already. One that has read its
        // file to the end waits for nothing of it.
        let two = [at(0, 0), at(2, 0)];
        assert_eq!(urgent(&layout, &none, &two, with_end(600)), [0, 4, 1, 5, 3, 13, 14, 2]);
        // And however long the file and however far is looked ahead, no more is gone
        // through than is waited for.
        let vast = Layout::end_to_end(1, [u64::from(u32::MAX)]).unwrap();
        let far = Ahead { bytes: u64::MAX, least: 2, most: u32::MAX, in_all: 3, end: 1 };
        assert_eq!(urgent(&vast, &Bitfield::new(0), &[at(0, 7)], far), [7, 8, u32::MAX - 1]);
        assert_eq!(urgent(&layout, &none, &[at(2, 10_000)], with_end(1500)), []);
    }

    #[test]
    fn nothing_past_the_end_of_the_file_is_waited_for_and_nothing_by_one_that_has_read_it_all() {
        let (layout, none) = (layout(), none());
        // The first file ends in the fifth piece, which the last file begins in: that
        // piece is waited for, and the one after it is the other file's alone.
        assert_eq!(urgent(&layout, &none, &[at(0, 3200)], ahead(1 << 20)), [3, 4]);
        assert_eq!(urgent(&layout, &none, &[at(0, 4499)], ahead(1 << 20)), [4]);
        // The last piece of the torrent is as short as it is.
        assert_eq!(urgent(&layout, &none, &[at(2, 9999)], ahead(1 << 20)), [14]);
        // At the end, past it, in a file of nothing, in no file at all: nothing.
        for reader in [at(0, 4500), at(0, u64::MAX), at(1, 0), at(2, 10_000), at(3, 0), at(usize::MAX, 0)] {
            assert_eq!(urgent(&layout, &none, &[reader], ahead(1 << 20)), [], "{reader:?}");
        }
        // And with everything here there is nothing to wait for.
        let mut all = none.clone();
        for piece in 0..layout.piece_count() {
            all.set(piece, true);
        }
        assert_eq!(urgent(&layout, &all, &[at(0, 0), at(2, 0)], ahead(1 << 20)), []);
    }

    #[test]
    fn readers_take_turns_and_all_of_them_together_wait_for_no_more_than_so_many() {
        let (layout, none) = (layout(), none());
        // One at the beginning of the last file and one near its end: the first piece
        // of each before the second of either.
        let two = [at(2, 0), at(2, 7600)];
        assert_eq!(urgent(&layout, &none, &two, ahead(2500)), [4, 12, 5, 13, 6, 14]);
        // Two that read the same thing wait for it once.
        assert_eq!(urgent(&layout, &none, &[at(0, 0), at(0, 10), at(0, 1100)], ahead(1500)), [0, 1, 2]);
        // And however many there are, so many pieces are waited for and no more.
        let many: Vec<Reader> = (0..10).map(|i| at(2, i * 1000 + 500)).collect();
        let pressing = urgent(&layout, &none, &many, ahead(1 << 20));
        assert_eq!(pressing, [5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(urgent(&layout, &none, &many, Ahead { in_all: 3, ..ahead(1 << 20) }), [5, 6, 7]);
        assert_eq!(urgent(&layout, &none, &many, Ahead { in_all: 0, ..ahead(1 << 20) }), []);
        // In a torrent of as many pieces as there can be, one reader at the very end
        // and one with turns left after it has had its last.
        let vast = Layout::end_to_end(1, [u64::from(u32::MAX)]).unwrap();
        // Nothing is here, by a bitfield of no pieces at all: one of all of them would
        // be half a gigabyte of noughts.
        let (last, none) = (u32::MAX - 1, Bitfield::new(0));
        let pressing = urgent(&vast, &none, &[at(0, u64::from(last)), at(0, 7)], ahead(4));
        assert_eq!(pressing, [last, 7, 8, 9, 10]);
    }
}
