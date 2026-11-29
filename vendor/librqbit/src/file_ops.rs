use std::{
    marker::PhantomData,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

use anyhow::Context;
use buffers::{ByteBuf, ByteBufOwned};
use librqbit_core::{
    lengths::{ChunkInfo, ValidPieceIndex},
    torrent_metainfo::ValidatedTorrentMetaV1Info,
};
use peer_binary_protocol::{DoubleBufHelper, Piece};
use sha1w::{ISha1, Sha1};
use tracing::{trace, warn};

use crate::{
    file_info::FileInfo,
    storage::TorrentStorage,
    type_aliases::{BF, FileInfos, PeerHandle},
};

pub fn update_hash_from_file<Sha1: ISha1>(
    file_id: usize,
    file_info: &FileInfo,
    mut pos: u64,
    files: &dyn TorrentStorage,
    hash: &mut Sha1,
    buf: &mut [u8],
    mut bytes_to_read: usize,
) -> anyhow::Result<()> {
    let mut read = 0;
    while bytes_to_read > 0 {
        let chunk = std::cmp::min(buf.len(), bytes_to_read);
        if file_info.attrs.padding {
            buf[..chunk].fill(0);
        } else {
            files
                .pread_exact(file_id, pos, &mut buf[..chunk])
                .with_context(|| {
                    format!("failed reading chunk of size {chunk}, read so far {read}")
                })?;
        }
        bytes_to_read -= chunk;
        read += chunk;
        pos += chunk as u64;
        hash.update(&buf[..chunk]);
    }
    Ok(())
}

/// How many threads check a torrent's files. Past a few the disk is what is waited for.
const MAX_CHECK_THREADS: usize = 4;
/// What each of them reads at a time.
const CHECK_READ_BUF: usize = 256 * 1024;

/// A check of a torrent's pieces against its hashes, as far as it has got.
pub(crate) struct PieceCheck {
    /// The first piece not looked at yet.
    pub next: u32,
    /// The pieces looked at that are there and whole.
    pub have: BF,
}

impl PieceCheck {
    pub fn new(lengths: &librqbit_core::lengths::Lengths) -> Self {
        Self {
            next: 0,
            have: BF::from_boxed_slice(vec![0u8; lengths.piece_bitfield_bytes()].into()),
        }
    }
}

pub(crate) struct FileOps<'a> {
    torrent: &'a ValidatedTorrentMetaV1Info<ByteBufOwned>,
    files: &'a dyn TorrentStorage,
    file_infos: &'a FileInfos,
    // (Of a function, so that what checks the files can be shared between threads.)
    phantom_data: PhantomData<fn() -> Sha1>,
}

impl<'a> FileOps<'a> {
    pub fn new(
        torrent: &'a ValidatedTorrentMetaV1Info<ByteBufOwned>,
        files: &'a dyn TorrentStorage,
        file_infos: &'a FileInfos,
    ) -> Self {
        Self {
            torrent,
            files,
            file_infos,
            phantom_data: PhantomData,
        }
    }

    /// Ours (in place of rqbit's `initial_check`, which read the torrent on one thread
    /// and started over after a pause): checks the pieces from `check.next` on against
    /// the torrent's hashes, marking in `check.have` those that are there and whole.
    ///
    /// Several threads take pieces one after another from the same place, so the disk is
    /// read nearly in order and the hashing, which is what takes the time on a fast disk,
    /// is shared between them. When a pause is asked for, each finishes the piece it has
    /// and stops; `check` then says where to go on from, and the call returns `false`.
    pub fn check_pieces(
        &self,
        check: &mut PieceCheck,
        progress: &AtomicU64,
        pause_requested: &AtomicBool,
    ) -> anyhow::Result<bool> {
        let lengths = self.torrent.lengths();
        let total = lengths.total_pieces();
        let next = AtomicU32::new(check.next.min(total));
        let threads = std::thread::available_parallelism()
            .map_or(2, |n| n.get())
            .clamp(1, MAX_CHECK_THREADS);

        let found: Vec<std::thread::Result<Vec<u32>>> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    scope.spawn(|| {
                        let mut good = Vec::new();
                        let mut buf = vec![0u8; CHECK_READ_BUF];
                        // A piece taken is a piece finished: whatever is below `next` when
                        // everybody has stopped has been looked at.
                        while !pause_requested.load(Ordering::Relaxed) {
                            let index = next.fetch_add(1, Ordering::Relaxed);
                            let Some(piece) = lengths.validate_piece_index(index) else {
                                break;
                            };
                            if self.piece_is_whole(piece, &mut buf) {
                                good.push(index);
                            }
                            progress
                                .fetch_add(lengths.piece_length(piece) as u64, Ordering::Relaxed);
                        }
                        good
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join()).collect()
        });

        for good in found {
            let good =
                good.map_err(|_| anyhow::anyhow!("a thread checking the files panicked"))?;
            for index in good {
                check.have.set(index as usize, true);
            }
        }
        check.next = next.load(Ordering::Relaxed).min(total);
        Ok(check.next == total)
    }

    /// Whether the piece on disk is the torrent's. A piece that cannot be read (its file
    /// is not there, or is shorter than it should be) is not, and says so quietly: on a
    /// torrent half downloaded that is most of them.
    fn piece_is_whole(&self, piece: ValidPieceIndex, buf: &mut [u8]) -> bool {
        let lengths = self.torrent.lengths();
        let mut offset = lengths.piece_offset(piece);
        let mut left = lengths.piece_length(piece) as u64;
        let mut hash = Sha1::new();
        // The file the piece starts in: the first that ends after the piece's first byte.
        let first = self
            .file_infos
            .partition_point(|f| f.offset_in_torrent + f.len <= offset);
        for (id, file) in self.file_infos.iter().enumerate().skip(first) {
            if left == 0 {
                break;
            }
            let at = offset.saturating_sub(file.offset_in_torrent);
            let in_file = file.len.saturating_sub(at).min(left);
            if in_file == 0 {
                continue;
            }
            // (No more than a piece, which a `usize` holds.)
            let Ok(to_read) = usize::try_from(in_file) else {
                return false;
            };
            if update_hash_from_file(id, file, at, self.files, &mut hash, buf, to_read).is_err() {
                return false;
            }
            offset += in_file;
            left -= in_file;
        }
        left == 0
            && self
                .torrent
                .info()
                .compare_hash(piece.get(), hash.finish())
                == Some(true)
    }

    pub fn check_piece(&self, piece_index: ValidPieceIndex) -> anyhow::Result<bool> {
        if cfg!(feature = "_disable_disk_write_net_benchmark") {
            return Ok(true);
        }

        let mut h = Sha1::new();
        let piece_length = self.torrent.lengths().piece_length(piece_index);
        let mut absolute_offset = self.torrent.lengths().piece_offset(piece_index);
        let mut buf = vec![0u8; std::cmp::min(65536, piece_length as usize)];

        let mut piece_remaining_bytes = piece_length as usize;

        for (file_idx, fi) in self.file_infos.iter().enumerate() {
            let file_len = fi.len;
            if absolute_offset > file_len {
                absolute_offset -= file_len;
                continue;
            }
            let file_remaining_len = file_len - absolute_offset;

            let to_read_in_file: usize =
                std::cmp::min(file_remaining_len, piece_remaining_bytes as u64).try_into()?;
            trace!(
                "piece={}, file_idx={}, seeking to {}",
                piece_index, file_idx, absolute_offset,
            );
            update_hash_from_file(
                file_idx,
                fi,
                absolute_offset,
                self.files,
                &mut h,
                &mut buf,
                to_read_in_file,
            )
            .with_context(|| {
                format!(
                    "error reading {to_read_in_file} bytes, file_id: {file_idx} (\"{:?}\")",
                    fi.relative_filename
                )
            })?;

            piece_remaining_bytes -= to_read_in_file;

            if piece_remaining_bytes == 0 {
                break;
            }

            absolute_offset = 0;
        }

        match self
            .torrent
            .info()
            .compare_hash(piece_index.get(), h.finish())
        {
            Some(true) => {
                trace!("piece={} hash matches", piece_index);
                Ok(true)
            }
            Some(false) => {
                let piece_length = self.torrent.lengths().piece_length(piece_index);
                let absolute_offset = self.torrent.lengths().piece_offset(piece_index);
                warn!(
                    piece_length,
                    absolute_offset, "the piece={} hash does not match", piece_index
                );
                Ok(false)
            }
            None => {
                // this is probably a bug?
                warn!("compare_hash() did not find the piece");
                anyhow::bail!("compare_hash() did not find the piece");
            }
        }
    }

    pub fn read_chunk(
        &self,
        who_sent: PeerHandle,
        chunk_info: &ChunkInfo,
        result_buf: &mut [u8],
    ) -> anyhow::Result<()> {
        if result_buf.len() < chunk_info.size as usize {
            anyhow::bail!("read_chunk(): not enough capacity in the provided buffer")
        }
        let mut absolute_offset = self.torrent.lengths().chunk_absolute_offset(chunk_info);
        let mut buf = result_buf;

        for (file_idx, file_info) in self.file_infos.iter().enumerate() {
            let file_len = file_info.len;
            if absolute_offset > file_len {
                absolute_offset -= file_len;
                continue;
            }
            let file_remaining_len = file_len - absolute_offset;
            let to_read_in_file = std::cmp::min(file_remaining_len, buf.len() as u64).try_into()?;

            trace!(
                "piece={}, handle={}, file_idx={}, seeking to {}. To read chunk: {:?}",
                chunk_info.piece_index, who_sent, file_idx, absolute_offset, &chunk_info
            );
            if file_info.attrs.padding {
                buf[..to_read_in_file].fill(0);
            } else {
                self.files
                    .pread_exact(file_idx, absolute_offset, &mut buf[..to_read_in_file])
                    .with_context(|| {
                        format!("error reading {file_idx} bytes, file_id: {to_read_in_file}")
                    })?;
            }

            buf = &mut buf[to_read_in_file..];

            if buf.is_empty() {
                break;
            }

            absolute_offset = 0;
        }

        Ok(())
    }

    pub fn write_chunk(
        &self,
        who_sent: PeerHandle,
        data: &Piece<ByteBuf<'a>>,
        chunk_info: &ChunkInfo,
    ) -> anyhow::Result<()> {
        let mut absolute_offset = self.torrent.lengths().chunk_absolute_offset(chunk_info);
        let mut data = DoubleBufHelper::new(data.data().0, data.data().1);

        for (file_idx, file_info) in self.file_infos.iter().enumerate() {
            let file_len = file_info.len;
            if absolute_offset > file_len {
                absolute_offset -= file_len;
                continue;
            }

            let remaining_len = file_len - absolute_offset;
            let to_write = std::cmp::min(data.len() as u64, remaining_len).try_into()?;

            trace!(
                "piece={}, chunk={:?}, handle={}, begin={}, file={}, writing {} bytes at {}",
                chunk_info.piece_index,
                chunk_info,
                who_sent,
                chunk_info.offset,
                file_idx,
                to_write,
                absolute_offset
            );
            let slices = data.as_ioslices(to_write);
            debug_assert_eq!(slices[0].len() + slices[1].len(), to_write);
            if !file_info.attrs.padding {
                let written = self
                    .files
                    .pwrite_all_vectored(file_idx, absolute_offset, slices)
                    .with_context(|| {
                        format!(
                            "error writing to file {file_idx} (\"{:?}\")",
                            file_info.relative_filename
                        )
                    })?;
                debug_assert_eq!(written, to_write);
            }
            data.advance(to_write);
            if data.is_empty() {
                break;
            }

            absolute_offset = 0;
        }

        Ok(())
    }
}
