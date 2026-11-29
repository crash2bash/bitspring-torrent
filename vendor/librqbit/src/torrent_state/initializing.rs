use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::Context;

use rand::{RngExt, seq::IteratorRandom};
use size_format::SizeFormatterBinary as SF;
use tracing::{info, trace, warn};

use crate::{
    api::TorrentIdOrHash,
    bitv::BitV,
    bitv_factory::BitVFactory,
    chunk_tracker::{ChunkTracker, compute_selected_pieces},
    file_ops::{FileOps, PieceCheck},
    type_aliases::{BF, BS, FileStorage},
};

const MAX_FASTRESUME_CHECKS: usize = 64;

use super::{
    ManagedTorrentShared, TorrentMetadata, paused::TorrentStatePaused, streaming::TorrentStreams,
};

/// Ours (not rqbit's): what a check of every piece on disk against the torrent's hashes
/// came to. rqbit checks and says nothing; what was thought to be there and is not is
/// the thing a person who asked for the check wants to know.
#[derive(Debug, Clone)]
pub struct CheckReport {
    /// A person asked for it ([`crate::Session::recheck`]). Otherwise it is the check a
    /// torrent gets when it is added over files already there, after an error, or when
    /// the pieces sampled at start did not match what was remembered of them.
    pub asked: bool,
    pub finished: SystemTime,
    /// The time spent checking, without the time it stood paused.
    pub took: Duration,
    /// Bytes read and hashed: the whole torrent.
    pub checked_bytes: u64,
    pub total_pieces: u32,
    /// Pieces that are there and whole.
    pub good_pieces: u32,
    /// Pieces that were thought to be there and are not: damaged, or gone with their
    /// file. They are fetched again. Zero when nothing was known of the files before.
    pub lost_pieces: u32,
    pub lost_bytes: u64,
    /// Pieces that are there and whole and were not known to be.
    pub found_pieces: u32,
    pub found_bytes: u64,
    /// The files that lost something: each one's index and how many of its bytes are in
    /// lost pieces.
    pub lost_files: Vec<(usize, u64)>,
}

impl CheckReport {
    fn new(
        metadata: &TorrentMetadata,
        before: Option<&BS>,
        now: &BS,
        asked: bool,
        took: Duration,
    ) -> Self {
        let lengths = metadata.lengths();
        let total_pieces = lengths.total_pieces();
        let mut report = Self {
            asked,
            finished: SystemTime::now(),
            took,
            checked_bytes: lengths.total_length(),
            total_pieces,
            good_pieces: now
                .get(..total_pieces as usize)
                .map_or(0, |n| u32::try_from(n.count_ones()).unwrap_or(u32::MAX)),
            lost_pieces: 0,
            lost_bytes: 0,
            found_pieces: 0,
            found_bytes: 0,
            lost_files: Vec::new(),
        };
        let Some(before) = before else {
            return report;
        };
        let was = |piece: u32| before.get(piece as usize).is_some_and(|b| *b);
        let is = |piece: u32| now.get(piece as usize).is_some_and(|b| *b);
        for piece in lengths.iter_piece_infos() {
            let id = piece.piece_index.get();
            match (was(id), is(id)) {
                (true, false) => {
                    report.lost_pieces += 1;
                    report.lost_bytes += piece.len as u64;
                }
                (false, true) => {
                    report.found_pieces += 1;
                    report.found_bytes += piece.len as u64;
                }
                _ => {}
            }
        }
        if report.lost_pieces > 0 {
            for (index, file) in metadata.file_infos.iter().enumerate() {
                if file.attrs.padding {
                    continue;
                }
                let lost: u64 = file
                    .piece_range
                    .clone()
                    .filter(|&piece| was(piece) && !is(piece))
                    .map(|piece| {
                        lengths.size_of_piece_in_file(piece, file.offset_in_torrent, file.len)
                    })
                    .sum();
                if lost > 0 {
                    report.lost_files.push((index, lost));
                }
            }
        }
        report
    }
}

pub struct TorrentStateInitializing {
    pub(crate) files: FileStorage,
    pub(crate) shared: Arc<ManagedTorrentShared>,
    pub(crate) metadata: Arc<TorrentMetadata>,
    pub(crate) only_files: Option<Vec<usize>>,
    pub(crate) checked_bytes: AtomicU64,
    pause_requested: AtomicBool,
    check_running: AtomicBool,
    previously_errored: bool,

    // Ours, from here on.
    /// A person asked for this check.
    asked: bool,
    /// The pieces that were thought to be there when the check was asked for.
    before: Option<BF>,
    /// A check that was paused, to go on with when it is started again.
    partial: parking_lot::Mutex<Option<PieceCheck>>,
    /// The time spent checking so far, in milliseconds.
    took_ms: AtomicU64,
    /// Readers of the torrent's files that were open when the check began: they go on
    /// reading when it is over.
    streams: Arc<TorrentStreams>,
}

impl TorrentStateInitializing {
    pub fn new(
        shared: Arc<ManagedTorrentShared>,
        metadata: Arc<TorrentMetadata>,
        only_files: Option<Vec<usize>>,
        files: FileStorage,
        previously_errored: bool,
    ) -> Self {
        Self {
            shared,
            metadata,
            only_files,
            files,
            checked_bytes: AtomicU64::new(0),
            pause_requested: AtomicBool::new(false),
            check_running: AtomicBool::new(false),
            previously_errored,
            asked: false,
            before: None,
            partial: Default::default(),
            took_ms: AtomicU64::new(0),
            streams: Arc::new(Default::default()),
        }
    }

    /// The check a person asked for, of a torrent that was thought to have `before`:
    /// every piece is read again, whatever was remembered of it.
    pub(crate) fn asked_for(mut self, before: Option<BF>, streams: Arc<TorrentStreams>) -> Self {
        self.asked = true;
        self.before = before;
        self.streams = streams;
        self
    }

    /// Whether the files are being read right now (not waiting for their turn, and not
    /// paused).
    pub(crate) fn is_check_running(&self) -> bool {
        self.check_running.load(Ordering::Relaxed)
    }

    pub fn get_checked_bytes(&self) -> u64 {
        self.checked_bytes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn request_pause(&self) {
        self.pause_requested.store(true, Ordering::Relaxed);
    }

    pub(crate) fn clear_pause_request(&self) {
        self.pause_requested.store(false, Ordering::Relaxed);
    }

    pub(crate) fn is_pause_requested(&self) -> bool {
        self.pause_requested.load(Ordering::Relaxed)
    }

    pub(crate) fn try_start_check(&self) -> bool {
        self.check_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub(crate) fn finish_check(&self) {
        self.check_running.store(false, Ordering::Release);
    }

    async fn validate_fastresume(
        &self,
        bitv_factory: &dyn BitVFactory,
        have_pieces: Option<Box<dyn BitV>>,
    ) -> Option<Box<dyn BitV>> {
        let hp = have_pieces?;
        let actual = hp.as_bytes().len();
        let expected = self.metadata.lengths().piece_bitfield_bytes();
        if actual != expected {
            warn!(
                actual,
                expected,
                "the bitfield loaded isn't of correct length, ignoring it, will do full check"
            );
            return None;
        }

        let is_broken = self
            .shared
            .spawner
            .block_in_place_with_semaphore(|| {
                let fo = crate::file_ops::FileOps::new(
                    &self.metadata.info,
                    &self.files,
                    &self.metadata.file_infos,
                );

                let mut to_validate = BF::from_boxed_slice(
                    vec![0u8; self.metadata.lengths().piece_bitfield_bytes()].into_boxed_slice(),
                );
                let mut queue = hp.as_slice().to_owned();

                // Validate at least one piece from each file, if we claim we have it.
                for fi in self.metadata.file_infos.iter() {
                    let prange = fi.piece_range_usize();
                    let offset = prange.start;
                    for piece_id in hp
                        .as_slice()
                        .get(fi.piece_range_usize())
                        .into_iter()
                        .flat_map(|s| s.iter_ones())
                        .map(|pid| pid + offset)
                        .take(1)
                    {
                        to_validate.set(piece_id, true);
                        queue.set(piece_id, false);
                    }
                }

                // For all the remaining pieces we claim we have, validate them with decreasing probability.
                let queue = queue
                    .iter_ones()
                    .sample(&mut rand::rng(), MAX_FASTRESUME_CHECKS);

                for (tmp_id, piece_id) in queue.into_iter().enumerate() {
                    let denom: u32 = (tmp_id + 1).min(50).try_into().unwrap();
                    if rand::rng().random_ratio(1, denom) {
                        to_validate.set(piece_id, true);
                    }
                }

                let to_validate_count = to_validate.count_ones();
                for (id, piece_id) in to_validate
                    .iter_ones()
                    .filter_map(|id| {
                        self.metadata
                            .lengths()
                            .validate_piece_index(id.try_into().ok()?)
                    })
                    .enumerate()
                {
                    if fo.check_piece(piece_id).is_err() {
                        return true;
                    }

                    #[allow(clippy::cast_possible_truncation)]
                    let progress = (self.metadata.lengths().total_length() as f64
                        / to_validate_count as f64
                        * (id + 1) as f64) as u64;
                    let progress = progress.min(self.metadata.lengths().total_length());
                    self.checked_bytes.store(progress, Ordering::Relaxed);
                }

                false
            })
            .await;

        if is_broken {
            warn!(
                id = ?self.shared.id,
                info_hash = ?self.shared.info_hash,
                "data corrupted, ignoring fastresume data"
            );
            if let Err(e) = bitv_factory.clear(self.shared.id.into()).await {
                warn!(id=?self.shared.id, info_hash = ?self.shared.info_hash, "error clearing bitfield: {e:#}");
            }
            self.checked_bytes.store(0, Ordering::Relaxed);
            return None;
        }

        Some(hp)
    }

    pub async fn check(&self) -> anyhow::Result<TorrentStatePaused> {
        let id: TorrentIdOrHash = self.shared.info_hash.into();
        let bitv_factory = self
            .shared
            .session
            .upgrade()
            .context("session is dead")?
            .bitv_factory
            .clone();
        let have_pieces = if self.asked {
            // Every piece is read anew. What is remembered stays where it is kept until
            // the check has something to put in its place: a check that is cut short by
            // the program closing then leaves the torrent as it was, not as one of which
            // nothing is known.
            None
        } else if self.previously_errored {
            if let Err(e) = bitv_factory.clear(id).await {
                warn!(id=?self.shared.id, info_hash = ?self.shared.info_hash, error=?e, "error clearing bitfield");
            }
            None
        } else {
            bitv_factory
                .load(id)
                .await
                .context("error loading have_pieces")?
        };

        // What was remembered, should the files turn out not to match it.
        let remembered: Option<BF> = match &self.before {
            Some(before) => Some(before.clone()),
            None => have_pieces
                .as_ref()
                .map(|h| h.as_slice().to_bitvec().into_boxed_bitslice()),
        };

        let have_pieces = self.validate_fastresume(&*bitv_factory, have_pieces).await;

        let have_pieces = match have_pieces {
            Some(h) => h,
            None => {
                info!("Doing initial checksum validation, this might take a while...");
                // Where a paused check stopped, or the start.
                let mut check = match self.partial.lock().take() {
                    Some(partial) => partial,
                    None => {
                        self.checked_bytes.store(0, Ordering::Relaxed);
                        PieceCheck::new(self.metadata.lengths())
                    }
                };
                let started = Instant::now();
                let complete = self
                    .shared
                    .spawner
                    .block_in_place_with_semaphore(|| {
                        FileOps::new(&self.metadata.info, &self.files, &self.metadata.file_infos)
                            .check_pieces(&mut check, &self.checked_bytes, &self.pause_requested)
                    })
                    .await;
                self.took_ms
                    .fetch_add(
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        Ordering::Relaxed,
                    );
                if !complete? {
                    *self.partial.lock() = Some(check);
                    anyhow::bail!("initial check paused");
                }
                let report = CheckReport::new(
                    &self.metadata,
                    remembered.as_deref(),
                    &check.have,
                    self.asked,
                    Duration::from_millis(self.took_ms.load(Ordering::Relaxed)),
                );
                if report.lost_pieces > 0 {
                    warn!(
                        id = ?self.shared.id,
                        info_hash = ?self.shared.info_hash,
                        "{} pieces ({}) that were downloaded are damaged or gone, in {} files",
                        report.lost_pieces,
                        SF::new(report.lost_bytes),
                        report.lost_files.len()
                    );
                }
                *self.shared.last_check.write() = Some(Arc::new(report));
                bitv_factory
                    .store_initial_check(id, check.have)
                    .await
                    .context("error storing initial check bitfield")?
            }
        };

        let selected_pieces = compute_selected_pieces(
            self.metadata.lengths(),
            |idx| {
                self.only_files
                    .as_ref()
                    .map(|o| o.contains(&idx))
                    .unwrap_or(true)
            },
            &self.metadata.file_infos,
        );

        let chunk_tracker = ChunkTracker::new(
            have_pieces.into_dyn(),
            selected_pieces,
            *self.metadata.lengths(),
            &self.metadata.file_infos,
        )
        .context("error creating chunk tracker")?;

        let hns = chunk_tracker.get_hns();

        info!(
            torrent=?self.shared.id,
            "Initial check results: have {}, needed {}, total selected {}",
            SF::new(hns.have_bytes),
            SF::new(hns.needed_bytes),
            SF::new(hns.selected_bytes)
        );

        // Ensure file lengths are correct, and reopen read-only.
        self.shared
            .spawner
            .block_in_place_with_semaphore(|| {
                for (idx, fi) in self.metadata.file_infos.iter().enumerate() {
                    if self
                        .only_files
                        .as_ref()
                        .map(|v| v.contains(&idx))
                        .unwrap_or(true)
                    {
                        let now = Instant::now();
                        if fi.attrs.padding {
                            continue;
                        }
                        if let Err(err) = self.files.ensure_file_length(idx, fi.len) {
                            warn!(
                                id=?self.shared.id, info_hash = ?self.shared.info_hash,
                                "Error setting length for file {:?} to {}: {:#?}",
                                fi.relative_filename, fi.len, err
                            );
                        } else {
                            trace!(
                                "Set length for file {:?} to {} in {:?}",
                                fi.relative_filename,
                                SF::new(fi.len),
                                now.elapsed()
                            );
                        }
                    }
                }
                Ok::<_, anyhow::Error>(())
            })
            .await?;

        let paused = TorrentStatePaused {
            shared: self.shared.clone(),
            metadata: self.metadata.clone(),
            files: self.files.take()?,
            chunk_tracker,
            streams: self.streams.clone(),
        };
        Ok(paused)
    }
}
