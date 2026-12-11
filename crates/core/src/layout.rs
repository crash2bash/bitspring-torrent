//! Where everything is: which bytes of which files a piece is, how many blocks it has, which
//! pieces a file needs.
//!
//! Peers speak of a torrent as one run of pieces. In a v1 torrent the files lie in that run
//! end to end, so a piece can hold the end of one file and the start of the next (or of the
//! next hundred). In a v2 torrent every file starts a piece of its own, and the piece a
//! file ends in is as short as the file leaves it.

use std::ops::Range;

/// What is asked of a peer at a time: 16 KiB. A piece is some whole number of these and a
/// shorter last one; peers hang up on a request for more.
pub const BLOCK: u32 = 16 * 1024;

/// A block of a piece, by its number in the piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Block {
    pub piece: u32,
    pub index: u32,
}

impl Block {
    /// The byte of the piece it starts at.
    pub fn begin(&self) -> u32 {
        self.index * BLOCK
    }
}

/// A file's place in the run of pieces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub offset: u64,
    pub length: u64,
}

impl Extent {
    fn end(&self) -> u64 {
        self.offset + self.length
    }
}

/// Some bytes of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileSlice {
    pub file: usize,
    /// From the start of the file.
    pub offset: u64,
    pub length: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BadLayout {
    #[error("a piece length of nothing")]
    NoPieceLength,
    #[error("files larger together than can be counted")]
    TooLarge,
    #[error("more pieces than can be counted")]
    TooManyPieces,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    piece_length: u32,
    files: Vec<Extent>,
    /// The bytes of all files together.
    size: u64,
    /// Where the last file ends in the run of pieces.
    span: u64,
    /// Whether every file starts a piece (v2), or follows the one before it (v1).
    aligned: bool,
}

impl Layout {
    /// Files end to end, as in a v1 torrent. A hybrid torrent is this too: its padding
    /// files are files like any other here, and they are what makes each real file start a
    /// piece.
    pub fn end_to_end(piece_length: u32, lengths: impl IntoIterator<Item = u64>) -> Result<Layout, BadLayout> {
        Layout::new(piece_length, lengths, false)
    }

    /// Every file starting a piece of its own, as in a v2 torrent.
    pub fn piece_aligned(piece_length: u32, lengths: impl IntoIterator<Item = u64>) -> Result<Layout, BadLayout> {
        Layout::new(piece_length, lengths, true)
    }

    fn new(piece_length: u32, lengths: impl IntoIterator<Item = u64>, aligned: bool) -> Result<Layout, BadLayout> {
        if piece_length == 0 {
            return Err(BadLayout::NoPieceLength);
        }
        let step = u64::from(piece_length);
        let mut files = Vec::new();
        let (mut size, mut span) = (0u64, 0u64);
        for length in lengths {
            // A file of nothing takes no piece, and so does not move the next one either.
            let offset = if aligned && length > 0 {
                span.checked_next_multiple_of(step).ok_or(BadLayout::TooLarge)?
            } else {
                span
            };
            files.push(Extent { offset, length });
            span = offset.checked_add(length).ok_or(BadLayout::TooLarge)?;
            size = size.checked_add(length).ok_or(BadLayout::TooLarge)?;
        }
        if span.div_ceil(step) > u64::from(u32::MAX) {
            return Err(BadLayout::TooManyPieces);
        }
        Ok(Layout { piece_length, files, size, span, aligned })
    }

    pub fn piece_length(&self) -> u32 {
        self.piece_length
    }

    /// The bytes of all files together.
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn files(&self) -> &[Extent] {
        &self.files
    }

    pub fn piece_count(&self) -> u32 {
        self.span.div_ceil(u64::from(self.piece_length)) as u32
    }

    /// The file the byte at `at` of the run belongs to, if any does.
    fn file_at(&self, at: u64) -> Option<usize> {
        // Files of nothing share their offset with the file after them, which is the last
        // of those that start there: the one `partition_point` stops after.
        let file = self.files.partition_point(|f| f.offset <= at).checked_sub(1)?;
        (at < self.files[file].end()).then_some(file)
    }

    /// The bytes in a piece: the piece length, but for a last piece, which is whatever is
    /// left (of the torrent, or in a v2 torrent of its file). Nothing for a piece that is
    /// not there.
    pub fn piece_len(&self, piece: u32) -> u32 {
        let start = u64::from(piece) * u64::from(self.piece_length);
        let end = if self.aligned {
            match self.file_at(start) {
                Some(file) => self.files[file].end(),
                None => return 0,
            }
        } else {
            self.span
        };
        end.saturating_sub(start).min(u64::from(self.piece_length)) as u32
    }

    pub fn blocks_in(&self, piece: u32) -> u32 {
        self.piece_len(piece).div_ceil(BLOCK)
    }

    /// The bytes in a block: [`BLOCK`], but for the last one of a piece that does not
    /// divide evenly. Nothing for a block that is not there.
    pub fn block_len(&self, block: Block) -> u32 {
        self.piece_len(block.piece).saturating_sub(block.begin()).min(BLOCK)
    }

    /// Whether `length` bytes from `begin` are all inside the piece: whether a request for
    /// them, ours or a peer's, makes sense.
    pub fn holds(&self, piece: u32, begin: u32, length: u32) -> bool {
        length > 0 && begin.checked_add(length).is_some_and(|end| end <= self.piece_len(piece))
    }

    /// The pieces that have some of a file in them. None for a file of nothing.
    pub fn pieces_of(&self, file: usize) -> Range<u32> {
        let Some(extent) = self.files.get(file) else { return 0..0 };
        let step = u64::from(self.piece_length);
        let first = (extent.offset / step) as u32;
        if extent.length == 0 {
            return first..first;
        }
        first..extent.end().div_ceil(step) as u32
    }

    /// The files that have some of a piece in them. Files of nothing that happen to lie
    /// between two of them are among these.
    pub fn files_of(&self, piece: u32) -> Range<usize> {
        let length = self.piece_len(piece);
        if length == 0 {
            return 0..0;
        }
        let start = u64::from(piece) * u64::from(self.piece_length);
        match (self.file_at(start), self.file_at(start + u64::from(length) - 1)) {
            (Some(first), Some(last)) => first..last + 1,
            _ => 0..0,
        }
    }

    /// Whether a piece holds bytes of more than one file. Such a piece of a file somebody
    /// wants brings bytes of a file they may not want, and those have to be kept somewhere
    /// that is not that file.
    pub fn is_shared(&self, piece: u32) -> bool {
        let files = self.files_of(piece);
        self.files[files].iter().filter(|f| f.length > 0).count() > 1
    }

    /// Where in the run of pieces a byte of a file is: its piece, and the byte of the piece.
    pub fn place_of(&self, file: usize, offset: u64) -> Option<(u32, u32)> {
        let extent = self.files.get(file)?;
        if offset >= extent.length {
            return None;
        }
        let at = extent.offset + offset;
        let step = u64::from(self.piece_length);
        Some(((at / step) as u32, (at % step) as u32))
    }

    /// The bytes of files that `length` bytes of a piece from `begin` are, in order. Fewer
    /// than asked if they run past the end of the piece.
    pub fn slices(&self, piece: u32, begin: u32, length: u32) -> Slices<'_> {
        let in_piece = self.piece_len(piece).saturating_sub(begin).min(length);
        let at = u64::from(piece) * u64::from(self.piece_length) + u64::from(begin);
        let file = if in_piece == 0 { self.files.len() } else { self.file_at(at).unwrap_or(self.files.len()) };
        Slices { layout: self, file, at, left: in_piece }
    }
}

/// What [`Layout::slices`] gives.
pub struct Slices<'a> {
    layout: &'a Layout,
    file: usize,
    at: u64,
    left: u32,
}

impl Iterator for Slices<'_> {
    type Item = FileSlice;

    fn next(&mut self) -> Option<FileSlice> {
        while self.left > 0 {
            let extent = self.layout.files.get(self.file)?;
            let here = extent.end().saturating_sub(self.at).min(u64::from(self.left)) as u32;
            if here == 0 {
                self.file += 1;
                continue;
            }
            let slice = FileSlice { file: self.file, offset: self.at - extent.offset, length: here };
            self.at += u64::from(here);
            self.left -= here;
            self.file += 1;
            return Some(slice);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slices(layout: &Layout, piece: u32, begin: u32, length: u32) -> Vec<(usize, u64, u32)> {
        layout.slices(piece, begin, length).map(|s| (s.file, s.offset, s.length)).collect()
    }

    #[test]
    fn files_end_to_end() {
        // Pieces of 100: |a a a a a a|b b b|c ... c|, with a file of nothing among them.
        let layout = Layout::end_to_end(100, [250, 0, 30, 140]).unwrap();
        assert_eq!(layout.size(), 420);
        assert_eq!(layout.piece_count(), 5);
        assert_eq!((0..6).map(|p| layout.piece_len(p)).collect::<Vec<_>>(), [100, 100, 100, 100, 20, 0]);
        assert_eq!(layout.pieces_of(0), 0..3);
        assert_eq!(layout.pieces_of(1), 2..2);
        assert_eq!(layout.pieces_of(2), 2..3);
        assert_eq!(layout.pieces_of(3), 2..5);
        assert_eq!(layout.pieces_of(9), 0..0);
        assert_eq!(layout.files_of(0), 0..1);
        assert_eq!(layout.files_of(2), 0..4);
        assert_eq!(layout.files_of(4), 3..4);
        assert_eq!(layout.files_of(5), 0..0);
        assert!(!layout.is_shared(0) && layout.is_shared(2) && !layout.is_shared(3));
        // The third piece is the end of the first file, all of the third, and some of the last.
        assert_eq!(slices(&layout, 2, 0, 100), [(0, 200, 50), (2, 0, 30), (3, 0, 20)]);
        assert_eq!(slices(&layout, 2, 60, 30), [(2, 10, 20), (3, 0, 10)]);
        assert_eq!(slices(&layout, 4, 0, 100), [(3, 120, 20)], "no further than the piece goes");
        assert_eq!(slices(&layout, 5, 0, 100), []);
        assert_eq!(slices(&layout, 0, 100, 1), []);
        assert_eq!(layout.place_of(3, 0), Some((2, 80)));
        assert_eq!(layout.place_of(3, 139), Some((4, 19)));
        assert_eq!(layout.place_of(3, 140), None);
        assert_eq!(layout.place_of(1, 0), None);
    }

    #[test]
    fn every_file_starting_a_piece() {
        let layout = Layout::piece_aligned(100, [250, 0, 30, 140]).unwrap();
        assert_eq!(layout.size(), 420);
        assert_eq!(layout.files().iter().map(|f| f.offset).collect::<Vec<_>>(), [0, 250, 300, 400]);
        assert_eq!(layout.piece_count(), 6);
        assert_eq!((0..7).map(|p| layout.piece_len(p)).collect::<Vec<_>>(), [100, 100, 50, 30, 100, 40, 0]);
        assert_eq!(layout.pieces_of(0), 0..3);
        assert_eq!(layout.pieces_of(1), 2..2);
        assert_eq!(layout.pieces_of(2), 3..4);
        assert_eq!(layout.pieces_of(3), 4..6);
        assert!((0..6).all(|p| !layout.is_shared(p)), "no piece is of two files");
        assert_eq!(slices(&layout, 2, 0, 100), [(0, 200, 50)]);
        assert_eq!(slices(&layout, 3, 10, 100), [(2, 10, 20)]);
        assert_eq!(layout.place_of(3, 139), Some((5, 39)));
        assert!(layout.holds(2, 0, 50) && !layout.holds(2, 0, 51) && !layout.holds(2, 50, 0));
    }

    #[test]
    fn blocks_of_a_piece() {
        let piece = 2 * BLOCK + 100;
        let layout = Layout::end_to_end(piece, [u64::from(piece) + 5]).unwrap();
        assert_eq!(layout.blocks_in(0), 3);
        assert_eq!(layout.blocks_in(1), 1);
        assert_eq!(layout.block_len(Block { piece: 0, index: 1 }), BLOCK);
        assert_eq!(layout.block_len(Block { piece: 0, index: 2 }), 100);
        assert_eq!(layout.block_len(Block { piece: 0, index: 3 }), 0);
        assert_eq!(layout.block_len(Block { piece: 1, index: 0 }), 5);
        assert_eq!(Block { piece: 0, index: 2 }.begin(), 2 * BLOCK);
        assert!(!layout.holds(0, u32::MAX, 2));
    }

    #[test]
    fn what_cannot_be_laid_out() {
        assert_eq!(Layout::end_to_end(0, [1]), Err(BadLayout::NoPieceLength));
        assert_eq!(Layout::end_to_end(16, [u64::MAX, 1]), Err(BadLayout::TooLarge));
        assert_eq!(Layout::end_to_end(1, [u64::from(u32::MAX) + 1]), Err(BadLayout::TooManyPieces));
        assert_eq!(Layout::piece_aligned(1 << 30, [u64::MAX - 5, 9]), Err(BadLayout::TooLarge));
        let empty = Layout::end_to_end(16, []).unwrap();
        assert_eq!((empty.piece_count(), empty.size()), (0, 0));
    }
}
