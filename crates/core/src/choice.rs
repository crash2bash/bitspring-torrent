//! Which pieces are wanted, by which files are.
//!
//! Whoever has a torrent may want some of its files and not others, and some sooner
//! than others. Pieces are what is fetched, and a piece may hold the end of one file
//! and the beginning of the next: it is wanted as much as the most wanted file that
//! has a byte in it. So a file that is wanted is whole when its pieces are here,
//! though the file beside it was not wanted at all; what then becomes of the bytes of
//! that other file is for whoever writes to the disk.

use crate::{
    bitfield::Bitfield,
    layout::Layout,
    picker::{HIGHEST, SKIP},
};

/// How much each piece is wanted, [`SKIP`] to [`HIGHEST`], when each file is wanted as
/// much as `files` says, one for each file of the torrent in its order. A file `files`
/// says nothing of is not wanted; neither is the filler between files, whatever is
/// said of it, which whoever calls this is to say nothing for.
pub fn of_pieces(layout: &Layout, files: &[u8]) -> Vec<u8> {
    (0..layout.piece_count())
        .map(|piece| {
            let within = layout.files_of(piece);
            let lengths = layout.files()[within.clone()].iter().map(|file| file.length);
            let wanted = within.zip(lengths).filter(|(_, length)| *length > 0);
            wanted.map(|(file, _)| files.get(file).copied().unwrap_or(SKIP).min(HIGHEST)).max().unwrap_or(SKIP)
        })
        .collect()
}

/// How many bytes of a file are here: those of them in pieces that are.
pub fn here_of(layout: &Layout, have: &Bitfield, file: usize) -> u64 {
    let Some(extent) = layout.files().get(file) else { return 0 };
    let step = u64::from(layout.piece_length());
    let (from, to) = (extent.offset, extent.offset + extent.length);
    layout
        .pieces_of(file)
        .filter(|piece| have.get(*piece))
        .map(|piece| {
            let begins = u64::from(piece) * step;
            (begins + step).min(to) - begins.max(from)
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picker::NORMAL;

    /// Files of 2500 bytes, of nothing, of 1500 and of 3000, in pieces of a thousand:
    /// the third piece is the end of the first file and the beginning of the third,
    /// which ends with the fourth piece, where the last file begins a piece of its own.
    fn layout() -> Layout {
        Layout::end_to_end(1000, [2500, 0, 1500, 3000]).unwrap()
    }

    #[test]
    fn a_piece_is_wanted_as_much_as_the_most_wanted_file_with_a_byte_in_it() {
        let layout = layout();
        assert_eq!(of_pieces(&layout, &[NORMAL; 4]), [NORMAL; 7]);
        assert_eq!(of_pieces(&layout, &[SKIP; 4]), [SKIP; 7]);
        // The first file alone: its pieces, the last of which it shares.
        assert_eq!(of_pieces(&layout, &[NORMAL, SKIP, SKIP, SKIP]), [4, 4, 4, 0, 0, 0, 0]);
        // The third alone: the piece it shares with the first, and its own.
        assert_eq!(of_pieces(&layout, &[SKIP, SKIP, 6, SKIP]), [0, 0, 6, 6, 0, 0, 0]);
        // Of two that share a piece, the more wanted says how much the piece is.
        assert_eq!(of_pieces(&layout, &[1, SKIP, HIGHEST, 2]), [1, 1, 7, 7, 2, 2, 2]);
        // A file of nothing wants no piece, however much it is wanted itself.
        assert_eq!(of_pieces(&layout, &[SKIP, HIGHEST, SKIP, SKIP]), [SKIP; 7]);
        // Too few said, or too many, or more than the most there is.
        assert_eq!(of_pieces(&layout, &[NORMAL]), [4, 4, 4, 0, 0, 0, 0]);
        assert_eq!(of_pieces(&layout, &[0, 0, 0, 200, 9, 9]), [0, 0, 0, 0, 7, 7, 7]);
        assert_eq!(of_pieces(&layout, &[]), [SKIP; 7]);
    }

    #[test]
    fn so_much_of_a_file_is_here_as_is_in_the_pieces_that_are() {
        let layout = layout();
        let mut have = Bitfield::new(layout.piece_count());
        let here = |have: &Bitfield| (0..5).map(|file| here_of(&layout, have, file)).collect::<Vec<_>>();
        assert_eq!(here(&have), [0, 0, 0, 0, 0]);
        // The piece two files share is so much of each as each has in it.
        have.set(2, true);
        assert_eq!(here(&have), [500, 0, 500, 0, 0]);
        have.set(0, true);
        have.set(6, true);
        assert_eq!(here(&have), [1500, 0, 500, 1000, 0]);
        for piece in 0..layout.piece_count() {
            have.set(piece, true);
        }
        assert_eq!(here(&have), [2500, 0, 1500, 3000, 0]);
    }
}
