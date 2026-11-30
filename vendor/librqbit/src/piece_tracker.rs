//! Coordinates piece download state by wrapping ChunkTracker with inflight piece tracking.
//!
//! This module provides the [`PieceTracker`] type which encapsulates the relationship between
//! queued pieces (in ChunkTracker) and in-flight pieces (being downloaded by a peer).
//!
//! The key invariant maintained is: a piece is in exactly one state at any time:
//! - HAVE (completed)
//! - QUEUED (available to download)
//! - IN_FLIGHT (currently being downloaded)
//! - NOT_NEEDED (not selected for download)
//!
//! Ours (not rqbit's): which queued piece a peer is given. rqbit gives the first one in
//! the order of the files, which downloads a torrent from its beginning to its end. Here
//! that is one of two ways ([`PieceTracker::set_in_order`]); the other, and the one a
//! torrent starts with, is the piece the fewest connected peers have (see
//! `torrent_state/live/peers/availability.rs` for why). Files still come in the order
//! they were given, by tiers: nothing of a lower tier is asked for while the peer has
//! something of a higher one, and within a tier the rarest piece goes first whichever of
//! its files it is in. Pieces a stream is waiting for come before either.
//!
//! Ours too: the endgame. rqbit lets a peer with nothing to do take a piece from one
//! three times slower than itself, which a peer that has not finished a piece yet
//! cannot do at all, and which leaves the last pieces of a torrent with whoever has
//! them, however slow, while faster peers stand idle. Once every piece still wanted is
//! with somebody, a peer with nothing to do takes over the piece that has been with
//! another the longest, if that is longer than a whole piece takes it itself. It asks
//! only for the chunks the other has not brought (`ChunkTracker::is_chunk_downloaded`),
//! so nothing is downloaded twice, where the usual endgame asks several peers for the
//! same data and throws the copies away.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use buffers::ByteBuf;
use librqbit_core::lengths::ValidPieceIndex;
use peer_binary_protocol::Piece;

use crate::{
    chunk_tracker::{ChunkMarkingResult, ChunkTracker},
    file_info::FileInfo,
    torrent_state::live::peers::availability::Availability,
    type_aliases::{FileInfos, FilePriorities, PeerHandle},
};

/// Ours: in the endgame, how long a piece is left with whoever has it by a peer that
/// has not finished a piece yet, and at the least by any peer (so that two fast peers
/// do not pass the last piece between them).
const ENDGAME_PATIENCE: Duration = Duration::from_secs(5);
const ENDGAME_PATIENCE_LEAST: Duration = Duration::from_secs(2);

/// Tracks a piece currently being downloaded.
#[derive(Debug, Clone)]
pub struct InflightPiece {
    pub peer: PeerHandle,
    pub started: Instant,
}

/// Result of attempting to acquire a piece.
#[derive(Debug)]
pub enum AcquireResult {
    /// A new piece was reserved from the queue.
    Reserved(ValidPieceIndex),
    /// A piece was stolen from a slower peer.
    Stolen {
        piece: ValidPieceIndex,
        from_peer: PeerHandle,
    },
    /// No pieces are available for this peer.
    NoneAvailable,
}

/// Parameters for acquiring a piece.
pub struct AcquireRequest<'a, I, P, S>
where
    I: Iterator<Item = ValidPieceIndex>,
    P: Fn(ValidPieceIndex) -> bool,
    S: Fn(ValidPieceIndex) -> bool,
{
    /// The peer requesting a piece.
    pub peer: PeerHandle,
    /// The peer's average piece download time (for steal calculations).
    pub peer_avg_time: Option<Duration>,
    /// Priority pieces to check first (e.g., for streaming).
    pub priority_pieces: I,
    /// File download priority ordering.
    pub file_priorities: &'a FilePriorities,
    /// File metadata for iterating pieces.
    pub file_infos: &'a FileInfos,
    /// Returns true if the peer has the given piece.
    pub peer_has_piece: P,
    /// Returns true if the piece can be stolen (e.g., not locked for writing).
    pub can_steal: S,
}

/// Coordinates piece download state.
///
/// Wraps a [`ChunkTracker`] with tracking of which pieces are currently being downloaded
/// (in-flight) and by which peer. This ensures that:
///
/// - A piece is only assigned to one peer at a time (unless stolen)
/// - Pieces are properly requeued when a peer dies
/// - State transitions maintain invariants
pub struct PieceTracker {
    chunks: ChunkTracker,
    inflight: HashMap<ValidPieceIndex, InflightPiece>,

    /// How many connected peers have each piece, when somebody keeps count; without it
    /// pieces can only be given in order.
    availability: Option<Arc<Availability>>,
    /// Pieces are given in the order of the files, whatever their rarity.
    in_order: bool,
    /// Where each tier of files ends in the order of files. Empty: all files are one tier.
    tier_ends: Vec<usize>,
    /// [`ENDGAME_PATIENCE_LEAST`], which a test has no time for.
    endgame_patience_least: Duration,
}

impl PieceTracker {
    // === CONSTRUCTION ===

    /// Create a new PieceTracker wrapping the given ChunkTracker.
    pub fn new(chunks: ChunkTracker) -> Self {
        Self {
            chunks,
            inflight: HashMap::new(),
            availability: None,
            in_order: false,
            tier_ends: Vec::new(),
            endgame_patience_least: ENDGAME_PATIENCE_LEAST,
        }
    }

    /// Gives the rarest pieces first, by this count of who has what.
    pub(crate) fn rarest_first(mut self, availability: Arc<Availability>) -> Self {
        self.availability = Some(availability);
        self
    }

    /// Whether to give pieces in the order of the files instead, as a file that is being
    /// watched while it downloads wants them.
    pub(crate) fn set_in_order(&mut self, in_order: bool) {
        self.in_order = in_order;
    }

    /// Where each tier of files ends in the order of files (`AcquireRequest::file_priorities`).
    pub(crate) fn set_tiers(&mut self, ends: Vec<usize>) {
        self.tier_ends = ends;
    }

    /// Read-only access to the underlying ChunkTracker.
    pub fn chunks(&self) -> &ChunkTracker {
        &self.chunks
    }

    /// Consume the PieceTracker, requeuing any in-flight pieces.
    ///
    /// This is used when pausing a torrent - any pieces that were being downloaded
    /// need to be put back in the queue so they can be re-downloaded on resume.
    pub fn into_chunks(mut self) -> ChunkTracker {
        // Requeue all in-flight pieces so they'll be re-downloaded on resume
        for piece in self.inflight.into_keys() {
            self.chunks.mark_piece_broken_if_not_have(piece);
        }
        self.chunks
    }

    // === PIECE ACQUISITION ===

    /// Attempt to acquire a piece for the requesting peer.
    ///
    /// The acquisition strategy is:
    /// 1. Try to steal a piece from a peer that's 10x slower
    /// 2. Try to reserve a piece from the queue (priority pieces first)
    /// 3. Try to steal a piece from a peer that's 3x slower
    ///
    /// If `Stolen` is returned, the caller MUST call `peers.on_steal()` to notify
    /// the old peer and update counters.
    pub fn acquire_piece<I, P, S>(&mut self, req: AcquireRequest<I, P, S>) -> AcquireResult
    where
        I: Iterator<Item = ValidPieceIndex>,
        P: Fn(ValidPieceIndex) -> bool,
        S: Fn(ValidPieceIndex) -> bool,
    {
        self.acquire(req, true)
    }

    /// Ours: [`PieceTracker::acquire_piece`] without its first step. A piece is taken
    /// from another only when none is free, and then from one three times slower. For
    /// what is there to help the peers and not to do their work (a web seed).
    pub(crate) fn acquire_piece_politely<I, P, S>(
        &mut self,
        req: AcquireRequest<I, P, S>,
    ) -> AcquireResult
    where
        I: Iterator<Item = ValidPieceIndex>,
        P: Fn(ValidPieceIndex) -> bool,
        S: Fn(ValidPieceIndex) -> bool,
    {
        self.acquire(req, false)
    }

    fn acquire<I, P, S>(&mut self, mut req: AcquireRequest<I, P, S>, eager: bool) -> AcquireResult
    where
        I: Iterator<Item = ValidPieceIndex>,
        P: Fn(ValidPieceIndex) -> bool,
        S: Fn(ValidPieceIndex) -> bool,
    {
        // 1. Try steal with 10x threshold (very slow peer)
        if eager && let Some(result) = self.try_steal(&req, 10.0) {
            return result;
        }

        // 2. Try reserve from priority_pieces then queued pieces
        // First check priority pieces that aren't already downloaded or in-flight
        for piece in &mut req.priority_pieces {
            if !self.chunks.is_piece_have(piece)
                && !self.inflight.contains_key(&piece)
                && (req.peer_has_piece)(piece)
            {
                return self.reserve_piece(piece, req.peer);
            }
        }

        // Then the queued pieces, the rarest first or in the order of the files.
        // Note: iter_queued_pieces only returns pieces in queue_pieces (not in-flight)
        let piece = match &self.availability {
            Some(availability) if !self.in_order => self.rarest(&req, availability),
            _ => self
                .chunks
                .iter_queued_pieces(req.file_priorities, req.file_infos)
                .find(|piece| (req.peer_has_piece)(*piece)),
        };
        if let Some(piece) = piece {
            return self.reserve_piece(piece, req.peer);
        }

        // 3. Try steal with 3x threshold (moderately slow peer)
        if let Some(result) = self.try_steal(&req, 3.0) {
            return result;
        }

        // 4. Ours, the endgame: every piece still wanted is with somebody. The one that
        // has been with another the longest is taken over, if that is longer than a
        // whole piece takes this peer.
        if self
            .chunks
            .iter_queued_pieces(req.file_priorities, req.file_infos)
            .next()
            .is_none()
        {
            let patience = req
                .peer_avg_time
                .unwrap_or(ENDGAME_PATIENCE)
                .max(self.endgame_patience_least);
            if let Some(result) = self.try_steal_after(&req, patience) {
                return result;
            }
        }

        AcquireResult::NoneAvailable
    }

    /// The queued piece of the highest tier of files the peer has anything of that the
    /// fewest connected peers have. Among equally rare ones it is any of them, so that
    /// peers of one swarm do not all go for the same piece.
    fn rarest<I, P, S>(
        &self,
        req: &AcquireRequest<I, P, S>,
        availability: &Availability,
    ) -> Option<ValidPieceIndex>
    where
        I: Iterator<Item = ValidPieceIndex>,
        P: Fn(ValidPieceIndex) -> bool,
        S: Fn(ValidPieceIndex) -> bool,
    {
        use rand::RngExt;

        let files = req.file_priorities.as_slice();
        let one_tier = [files.len()];
        let ends: &[usize] = if self.tier_ends.last() == Some(&files.len()) {
            &self.tier_ends
        } else {
            &one_tier
        };
        let mut rng = rand::rng();
        let mut start = 0;
        for &end in ends {
            let tier = files.get(start..end)?;
            start = end;
            let mut rarest: Option<(u16, ValidPieceIndex)> = None;
            let mut as_rare = 0u32;
            for piece in self.chunks.iter_queued_pieces(tier, req.file_infos) {
                if !(req.peer_has_piece)(piece) {
                    continue;
                }
                let have_it = availability.of(piece.get_usize());
                match rarest {
                    Some((fewest, _)) if have_it > fewest => {}
                    // One of several as rare, each as likely as the others.
                    Some((fewest, _)) if have_it == fewest => {
                        as_rare += 1;
                        if rng.random_range(0..as_rare) == 0 {
                            rarest = Some((have_it, piece));
                        }
                    }
                    _ => {
                        rarest = Some((have_it, piece));
                        as_rare = 1;
                    }
                }
            }
            if let Some((_, piece)) = rarest {
                return Some(piece);
            }
        }
        None
    }

    /// Reserve a piece: remove from queue, add to inflight.
    fn reserve_piece(&mut self, piece: ValidPieceIndex, peer: PeerHandle) -> AcquireResult {
        self.chunks.reserve_needed_piece(piece);
        self.inflight.insert(
            piece,
            InflightPiece {
                peer,
                started: Instant::now(),
            },
        );
        AcquireResult::Reserved(piece)
    }

    /// Try to steal a piece from a slower peer.
    fn try_steal<I, P, S>(
        &mut self,
        req: &AcquireRequest<I, P, S>,
        threshold: f64,
    ) -> Option<AcquireResult>
    where
        I: Iterator<Item = ValidPieceIndex>,
        P: Fn(ValidPieceIndex) -> bool,
        S: Fn(ValidPieceIndex) -> bool,
    {
        let my_avg = req.peer_avg_time?;
        self.try_steal_after(req, Duration::from_secs_f64(my_avg.as_secs_f64() * threshold))
    }

    /// Ours, cut out of `try_steal`: takes the piece that has been with another peer the
    /// longest, if that is at least `min_elapsed`.
    fn try_steal_after<I, P, S>(
        &mut self,
        req: &AcquireRequest<I, P, S>,
        min_elapsed: Duration,
    ) -> Option<AcquireResult>
    where
        I: Iterator<Item = ValidPieceIndex>,
        P: Fn(ValidPieceIndex) -> bool,
        S: Fn(ValidPieceIndex) -> bool,
    {

        // Find the slowest piece from another peer that exceeds threshold
        // and that the stealing peer actually has (can download)
        let (piece, old_peer, _) = self
            .inflight
            .iter()
            .filter(|(_, info)| info.peer != req.peer)
            .filter(|(p, _)| (req.peer_has_piece)(**p))
            .map(|(p, info)| (*p, info.peer, info.started.elapsed()))
            .filter(|(_, _, elapsed)| *elapsed >= min_elapsed)
            .max_by_key(|(_, _, elapsed)| *elapsed)?;

        // Check can_steal (e.g., per_piece_lock)
        if !(req.can_steal)(piece) {
            return None;
        }

        // Update ownership (piece stays in inflight, just changes owner)
        let info = self.inflight.get_mut(&piece)?;
        info.peer = req.peer;
        info.started = Instant::now();

        Some(AcquireResult::Stolen {
            piece,
            from_peer: old_peer,
        })
    }

    // === PIECE COMPLETION ===

    /// Remove piece from inflight tracking (e.g., after all chunks received).
    ///
    /// Returns download duration if piece was in-flight.
    /// Note: Does NOT mark the piece as downloaded - caller should do hash check
    /// and then call `mark_piece_hash_ok` or `mark_piece_hash_failed`.
    pub fn take_inflight(&mut self, piece: ValidPieceIndex) -> Option<Duration> {
        let inflight = self.inflight.remove(&piece)?;
        Some(inflight.started.elapsed())
    }

    /// Mark piece as downloaded after successful hash verification.
    pub fn mark_piece_hash_ok(&mut self, piece: ValidPieceIndex) {
        self.chunks.mark_piece_downloaded(piece);
    }

    /// Mark piece as failed after hash verification failure - requeues the piece.
    pub fn mark_piece_hash_failed(&mut self, piece: ValidPieceIndex) {
        self.chunks.mark_piece_broken_if_not_have(piece);
    }

    /// Release all pieces owned by a peer (on peer death).
    ///
    /// Moves all pieces owned by the peer from IN_FLIGHT back to QUEUED.
    /// Returns the number of pieces released.
    pub fn release_pieces_owned_by(&mut self, peer: PeerHandle) -> usize {
        // Collect pieces to release (can't modify while iterating)
        let pieces_to_release: Vec<_> = self
            .inflight
            .iter()
            .filter(|(_, info)| info.peer == peer)
            .map(|(p, _)| *p)
            .collect();

        let count = pieces_to_release.len();
        for piece in pieces_to_release {
            self.inflight.remove(&piece);
            self.chunks.mark_piece_broken_if_not_have(piece);
        }
        count
    }

    // === QUERIES ===

    /// Get the inflight info for a piece, if it's currently being downloaded.
    pub fn get_inflight(&self, piece: ValidPieceIndex) -> Option<&InflightPiece> {
        self.inflight.get(&piece)
    }

    /// Check if a piece is currently in-flight.
    #[allow(dead_code)]
    pub fn is_inflight(&self, piece: ValidPieceIndex) -> bool {
        self.inflight.contains_key(&piece)
    }

    /// Get the number of pieces currently in-flight.
    #[allow(dead_code)]
    pub fn inflight_count(&self) -> usize {
        self.inflight.len()
    }

    // === PASS-THROUGH METHODS ===

    /// Mark a chunk as downloaded. Returns the result indicating if the piece is complete.
    pub fn mark_chunk_downloaded(
        &mut self,
        piece: &Piece<ByteBuf<'_>>,
    ) -> Option<ChunkMarkingResult> {
        self.chunks.mark_chunk_downloaded(piece)
    }

    /// Update which files are selected for download.
    pub fn update_only_files(
        &mut self,
        file_infos: &FileInfos,
        new_only_files: &HashSet<usize>,
    ) -> anyhow::Result<crate::chunk_tracker::HaveNeededSelected> {
        self.chunks.update_only_files(file_infos, new_only_files)
    }

    /// Update per-file have bytes when a piece completes. Returns remaining bytes for the file.
    pub fn update_file_have_on_piece_completed(
        &mut self,
        piece_id: ValidPieceIndex,
        file_id: usize,
        file_info: &FileInfo,
    ) -> u64 {
        self.chunks
            .update_file_have_on_piece_completed(piece_id, file_id, file_info)
    }

    /// Flush the have pieces bitfield to disk.
    pub fn flush_have_pieces(&mut self, flush_async: bool) -> anyhow::Result<()> {
        self.chunks.get_have_pieces_mut().flush(flush_async)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bitv::BitV as BitVTrait, type_aliases::BF};
    use librqbit_core::lengths::Lengths;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn peer(id: u8) -> PeerHandle {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, id)), 6881)
    }

    /// Create a simple ChunkTracker for testing.
    /// Creates a torrent with the specified number of pieces, all selected.
    fn make_test_chunk_tracker(num_pieces: u32) -> ChunkTracker {
        // Create a simple single-file torrent
        let piece_length = 16384u32; // 16KB pieces
        let total_length = piece_length as u64 * num_pieces as u64;

        let lengths = Lengths::new(total_length, piece_length).unwrap();

        let bf_len = lengths.piece_bitfield_bytes();

        // No pieces downloaded yet (empty have)
        let have = BF::from_boxed_slice(vec![0u8; bf_len].into_boxed_slice());

        // All pieces selected
        let mut selected = BF::from_boxed_slice(vec![0u8; bf_len].into_boxed_slice());
        for i in 0..num_pieces as usize {
            selected.set(i, true);
        }

        // Single file spanning all pieces
        let file_infos = vec![crate::file_info::FileInfo {
            relative_filename: "test.dat".into(),
            offset_in_torrent: 0,
            len: total_length,
            piece_range: 0..num_pieces,
            attrs: Default::default(),
        }];

        ChunkTracker::new(have.into_dyn(), selected, lengths, &file_infos).unwrap()
    }

    fn make_test_file_infos(num_pieces: u32) -> FileInfos {
        let piece_length = 16384u64;
        vec![crate::file_info::FileInfo {
            relative_filename: "test.dat".into(),
            offset_in_torrent: 0,
            len: piece_length * num_pieces as u64,
            piece_range: 0..num_pieces,
            attrs: Default::default(),
        }]
    }

    fn make_default_file_priorities(file_infos: &FileInfos) -> FilePriorities {
        (0..file_infos.len()).collect()
    }

    #[test]
    fn test_new_piece_tracker() {
        let chunks = make_test_chunk_tracker(10);
        let tracker = PieceTracker::new(chunks);
        assert_eq!(tracker.inflight_count(), 0);
    }

    #[test]
    fn test_reserve_piece_from_queue() {
        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);

        let file_infos = make_test_file_infos(5);
        let file_priorities = make_default_file_priorities(&file_infos);

        let result = tracker.acquire_piece(AcquireRequest {
            peer: peer(1),
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true, // Peer has all pieces
            can_steal: |_| true,
        });

        // Should reserve piece 0 (first in queue)
        match result {
            AcquireResult::Reserved(piece) => {
                assert_eq!(piece.get(), 0);
                assert!(tracker.is_inflight(piece));
                assert_eq!(tracker.inflight_count(), 1);
            }
            _ => panic!("Expected Reserved, got {:?}", result),
        }
    }

    #[test]
    fn test_reserve_filters_by_peer_has_piece() {
        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);

        let file_infos = make_test_file_infos(5);
        let file_priorities = make_default_file_priorities(&file_infos);

        // Peer only has piece 2 and later
        // Note: iter_queued_pieces iterates in order: first, last, middle
        // So for 0..5: 0, 4, 1, 2, 3
        // With filter >= 2, we get 4 first (skips 0, takes 4)
        let result = tracker.acquire_piece(AcquireRequest {
            peer: peer(1),
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |p| p.get() >= 2,
            can_steal: |_| true,
        });

        match result {
            AcquireResult::Reserved(piece) => {
                // Got piece 4 (first one peer has in iteration order)
                assert!(piece.get() >= 2, "Should have gotten a piece >= 2");
            }
            _ => panic!("Expected Reserved, got {:?}", result),
        }
    }

    #[test]
    fn test_complete_piece() {
        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);

        let file_infos = make_test_file_infos(5);
        let file_priorities = make_default_file_priorities(&file_infos);

        // Reserve a piece first
        let result = tracker.acquire_piece(AcquireRequest {
            peer: peer(1),
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        });

        let piece = match result {
            AcquireResult::Reserved(p) => p,
            _ => panic!("Expected Reserved"),
        };

        // Complete the piece (take_inflight + hash check + mark_piece_hash_ok)
        let duration = tracker.take_inflight(piece);
        assert!(duration.is_some());
        assert!(!tracker.is_inflight(piece));
        // Simulate successful hash check
        tracker.mark_piece_hash_ok(piece);
        assert!(tracker.chunks().is_piece_have(piece));
    }

    #[test]
    fn test_fail_piece_requeues() {
        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);

        let file_infos = make_test_file_infos(5);
        let file_priorities = make_default_file_priorities(&file_infos);

        // Reserve piece 0
        let result = tracker.acquire_piece(AcquireRequest {
            peer: peer(1),
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        });

        let piece = match result {
            AcquireResult::Reserved(p) => p,
            _ => panic!("Expected Reserved"),
        };

        assert!(tracker.is_inflight(piece));

        // Fail the piece (take_inflight + hash check fails + mark_piece_hash_failed)
        let duration = tracker.take_inflight(piece);
        assert!(duration.is_some());
        // Simulate failed hash check
        tracker.mark_piece_hash_failed(piece);

        // Should no longer be in-flight
        assert!(!tracker.is_inflight(piece));
        // Should not be in have
        assert!(!tracker.chunks().is_piece_have(piece));
        // Should be back in queue - verify by trying to reserve it again
        let result2 = tracker.acquire_piece(AcquireRequest {
            peer: peer(2),
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |p| p == piece, // Only has the failed piece
            can_steal: |_| true,
        });

        match result2 {
            AcquireResult::Reserved(p) => assert_eq!(p, piece),
            _ => panic!("Expected piece to be re-reservable after fail"),
        }
    }

    #[test]
    fn test_release_pieces_owned_by_peer() {
        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);

        let file_infos = make_test_file_infos(5);
        let file_priorities = make_default_file_priorities(&file_infos);

        let peer_a = peer(1);
        let peer_b = peer(2);

        // Peer A reserves first two pieces (order: 0, 4, 1, 2, 3)
        // So peer A gets pieces 0 and 4
        let piece_a1 = match tracker.acquire_piece(AcquireRequest {
            peer: peer_a,
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        }) {
            AcquireResult::Reserved(p) => p,
            _ => panic!("Expected Reserved"),
        };
        let piece_a2 = match tracker.acquire_piece(AcquireRequest {
            peer: peer_a,
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        }) {
            AcquireResult::Reserved(p) => p,
            _ => panic!("Expected Reserved"),
        };

        // Peer B reserves next piece
        let piece_b = match tracker.acquire_piece(AcquireRequest {
            peer: peer_b,
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        }) {
            AcquireResult::Reserved(p) => p,
            _ => panic!("Expected Reserved"),
        };

        assert_eq!(tracker.inflight_count(), 3);
        assert!(tracker.is_inflight(piece_a1));
        assert!(tracker.is_inflight(piece_a2));
        assert!(tracker.is_inflight(piece_b));

        // Peer A dies
        let released = tracker.release_pieces_owned_by(peer_a);
        assert_eq!(released, 2);
        assert_eq!(tracker.inflight_count(), 1); // Only peer B's piece remains

        // Verify peer B's piece is still in-flight
        assert!(tracker.is_inflight(piece_b));
        // Verify peer A's pieces are no longer in-flight
        assert!(!tracker.is_inflight(piece_a1));
        assert!(!tracker.is_inflight(piece_a2));
    }

    #[test]
    fn test_into_chunks_requeues_inflight() {
        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);

        let file_infos = make_test_file_infos(5);
        let file_priorities = make_default_file_priorities(&file_infos);

        // Reserve pieces 0 and 1
        tracker.acquire_piece(AcquireRequest {
            peer: peer(1),
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        });
        tracker.acquire_piece(AcquireRequest {
            peer: peer(1),
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        });

        assert_eq!(tracker.inflight_count(), 2);

        // Convert back to chunks (simulates pause)
        let chunks = tracker.into_chunks();

        // Create a new tracker and verify pieces are back in queue
        let mut new_tracker = PieceTracker::new(chunks);
        let result = new_tracker.acquire_piece(AcquireRequest {
            peer: peer(2),
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        });

        // Should get piece 0 again (was requeued)
        match result {
            AcquireResult::Reserved(p) => assert_eq!(p.get(), 0),
            _ => panic!("Expected to reserve piece 0 after into_chunks"),
        }
    }

    #[test]
    fn test_priority_pieces_checked_first() {
        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);

        let file_infos = make_test_file_infos(5);
        let file_priorities = make_default_file_priorities(&file_infos);

        // Priority pieces: piece 3, then piece 2
        let piece3 = tracker
            .chunks()
            .get_lengths()
            .validate_piece_index(3)
            .unwrap();
        let piece2 = tracker
            .chunks()
            .get_lengths()
            .validate_piece_index(2)
            .unwrap();
        let priority = vec![piece3, piece2];

        let result = tracker.acquire_piece(AcquireRequest {
            peer: peer(1),
            peer_avg_time: None,
            priority_pieces: priority.into_iter(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        });

        // Should get piece 3 (first priority piece)
        match result {
            AcquireResult::Reserved(p) => assert_eq!(p.get(), 3),
            _ => panic!("Expected Reserved(3), got {:?}", result),
        }
    }

    #[test]
    fn test_none_available_when_no_pieces() {
        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);

        let file_infos = make_test_file_infos(5);
        let file_priorities = make_default_file_priorities(&file_infos);

        // Peer has no pieces
        let result = tracker.acquire_piece(AcquireRequest {
            peer: peer(1),
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| false, // Peer has nothing
            can_steal: |_| true,
        });

        match result {
            AcquireResult::NoneAvailable => {}
            _ => panic!("Expected NoneAvailable, got {:?}", result),
        }
    }

    #[test]
    fn test_take_inflight_nonexistent_piece_returns_none() {
        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);
        let piece = tracker
            .chunks()
            .get_lengths()
            .validate_piece_index(0)
            .unwrap();

        // Try to take a piece that's not in-flight
        let result = tracker.take_inflight(piece);
        assert!(result.is_none());
    }

    #[test]
    fn test_steal_only_pieces_peer_has() {
        // This test verifies the fix for a bug where try_steal didn't check
        // if the stealing peer actually has the piece in their bitfield.
        // Without this check, a peer could "steal" a piece they can't download,
        // leaving it stuck in inflight forever.

        let chunks = make_test_chunk_tracker(5);
        let mut tracker = PieceTracker::new(chunks);

        let file_infos = make_test_file_infos(5);
        let file_priorities = make_default_file_priorities(&file_infos);

        let peer_a = peer(1);
        let peer_b = peer(2);

        // Peer A reserves pieces 0 and 4 (first two in iteration order)
        let piece_0 = match tracker.acquire_piece(AcquireRequest {
            peer: peer_a,
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        }) {
            AcquireResult::Reserved(p) => {
                assert_eq!(p.get(), 0);
                p
            }
            _ => panic!("Expected Reserved"),
        };

        let piece_4 = match tracker.acquire_piece(AcquireRequest {
            peer: peer_a,
            peer_avg_time: None,
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |_| true,
            can_steal: |_| true,
        }) {
            AcquireResult::Reserved(p) => {
                assert_eq!(p.get(), 4);
                p
            }
            _ => panic!("Expected Reserved"),
        };

        // Sleep briefly so pieces become stealable
        std::thread::sleep(Duration::from_millis(5));

        // Peer B tries to acquire with:
        // - Very short avg_time (1ms) so 3x threshold = 3ms < 5ms elapsed
        // - peer_has_piece returns true ONLY for piece 4, NOT piece 0
        let result = tracker.acquire_piece(AcquireRequest {
            peer: peer_b,
            peer_avg_time: Some(Duration::from_millis(1)),
            priority_pieces: std::iter::empty(),
            file_priorities: &file_priorities,
            file_infos: &file_infos,
            peer_has_piece: |p| p.get() == 4, // Peer B only has piece 4
            can_steal: |_| true,
        });

        // Should steal piece 4 (which peer B has), NOT piece 0 (which peer B doesn't have)
        match result {
            AcquireResult::Stolen { piece, from_peer } => {
                assert_eq!(piece, piece_4, "Should steal piece 4 (the one peer B has)");
                assert_eq!(from_peer, peer_a);
                // Verify piece 0 is still owned by peer A (wasn't stolen)
                assert_eq!(tracker.get_inflight(piece_0).unwrap().peer, peer_a);
            }
            _ => panic!("Expected Stolen, got {:?}", result),
        }
    }

    // === Ours: the rarest piece first ===

    const PIECE: u32 = 16384;

    /// A torrent of several files, each of so many whole pieces, nothing downloaded.
    fn make_files(pieces_per_file: &[u32]) -> (ChunkTracker, FileInfos) {
        let total: u32 = pieces_per_file.iter().sum();
        let lengths = Lengths::new(u64::from(PIECE) * u64::from(total), PIECE).unwrap();
        let bytes = lengths.piece_bitfield_bytes();
        let have = BF::from_boxed_slice(vec![0u8; bytes].into_boxed_slice());
        let mut selected = BF::from_boxed_slice(vec![0u8; bytes].into_boxed_slice());
        selected[..total as usize].fill(true);
        let mut first = 0;
        let file_infos: FileInfos = pieces_per_file
            .iter()
            .enumerate()
            .map(|(i, &pieces)| {
                let info = crate::file_info::FileInfo {
                    relative_filename: format!("{i}.dat").into(),
                    offset_in_torrent: u64::from(PIECE) * u64::from(first),
                    len: u64::from(PIECE) * u64::from(pieces),
                    piece_range: first..first + pieces,
                    attrs: Default::default(),
                };
                first += pieces;
                info
            })
            .collect();
        let chunks = ChunkTracker::new(have.into_dyn(), selected, lengths, &file_infos).unwrap();
        (chunks, file_infos)
    }

    /// How many peers have each piece, piece by piece.
    fn counted(have: &[u16]) -> Arc<Availability> {
        let availability = Availability::new(have.len());
        for (piece, &peers) in have.iter().enumerate() {
            for _ in 0..peers {
                availability.gained(piece);
            }
        }
        Arc::new(availability)
    }

    /// The pieces a peer that has `has` is given, one after another, until there are none.
    fn given(
        tracker: &mut PieceTracker,
        file_infos: &FileInfos,
        order: &FilePriorities,
        has: impl Fn(u32) -> bool,
    ) -> Vec<u32> {
        let mut pieces = Vec::new();
        loop {
            let result = tracker.acquire_piece(AcquireRequest {
                peer: peer(1),
                peer_avg_time: None,
                priority_pieces: std::iter::empty(),
                file_priorities: order,
                file_infos,
                peer_has_piece: |p| has(p.get()),
                can_steal: |_| true,
            });
            match result {
                AcquireResult::Reserved(piece) => pieces.push(piece.get()),
                AcquireResult::NoneAvailable => return pieces,
                other => panic!("{other:?}"),
            }
        }
    }

    /// What a peer asking for a piece is given, nobody keeping count of who has what.
    fn asked(
        tracker: &mut PieceTracker,
        files: &(FileInfos, FilePriorities),
        peer: PeerHandle,
        avg_ms: Option<u64>,
        has: impl Fn(ValidPieceIndex) -> bool,
    ) -> AcquireResult {
        tracker.acquire_piece(AcquireRequest {
            peer,
            peer_avg_time: avg_ms.map(Duration::from_millis),
            priority_pieces: std::iter::empty(),
            file_priorities: &files.1,
            file_infos: &files.0,
            peer_has_piece: has,
            can_steal: |_| true,
        })
    }

    #[test]
    fn the_endgame() {
        let mut tracker = PieceTracker::new(make_test_chunk_tracker(2));
        tracker.endgame_patience_least = Duration::ZERO;
        let file_infos = make_test_file_infos(2);
        let files = (file_infos.clone(), make_default_file_priorities(&file_infos));
        let (slow, fast) = (peer(1), peer(2));

        // One piece is with a slow peer, the other still anybody's.
        let AcquireResult::Reserved(first) = asked(&mut tracker, &files, slow, None, |_| true) else {
            panic!("the first piece is free");
        };
        std::thread::sleep(Duration::from_millis(30));
        // A faster peer that has only that piece gets nothing: the slow one is not three
        // times slower, and this is no endgame while a piece is nobody's.
        let only_first = |p: ValidPieceIndex| p == first;
        assert!(matches!(asked(&mut tracker, &files, fast, Some(20), only_first), AcquireResult::NoneAvailable));
        // It takes the other piece: now every piece wanted is with somebody.
        let AcquireResult::Reserved(second) = asked(&mut tracker, &files, fast, Some(20), |_| true) else {
            panic!("the second piece is free");
        };
        assert_ne!(first, second);
        // With nothing else to do, it takes over the piece the slow peer has had for
        // longer than a piece takes it.
        match asked(&mut tracker, &files, fast, Some(20), |_| true) {
            AcquireResult::Stolen { piece, from_peer } => assert_eq!((piece, from_peer), (first, slow)),
            other => panic!("the endgame: {other:?}"),
        }
        // And is left with it: nobody takes a piece that was only just taken. Least of
        // all a peer that has not finished one yet, which waits the longest.
        assert!(matches!(asked(&mut tracker, &files, slow, None, |_| true), AcquireResult::NoneAvailable));
        assert!(matches!(asked(&mut tracker, &files, peer(3), Some(20), |_| true), AcquireResult::NoneAvailable));
    }

    #[test]
    fn the_rarest_piece_first() {
        let (chunks, file_infos) = make_files(&[6]);
        let order = make_default_file_priorities(&file_infos);
        let mut tracker =
            PieceTracker::new(chunks).rarest_first(counted(&[5, 3, 9, 1, 3, 2]));
        // By how few have them; the two that three peers have, in either order.
        let got = given(&mut tracker, &file_infos, &order, |_| true);
        assert_eq!([got[0], got[1]], [3, 5]);
        assert!(got[2..4] == [1, 4] || got[2..4] == [4, 1], "{got:?}");
        assert_eq!(got[4..], [0, 2]);
    }

    #[test]
    fn the_rarest_piece_of_those_the_peer_has() {
        let (chunks, file_infos) = make_files(&[6]);
        let order = make_default_file_priorities(&file_infos);
        let mut tracker =
            PieceTracker::new(chunks).rarest_first(counted(&[5, 3, 9, 1, 3, 2]));
        // The peer has none of the rare ones: it is not kept waiting for them.
        assert_eq!(given(&mut tracker, &file_infos, &order, |p| p == 0 || p == 2), [0, 2]);
        // What is left goes to whoever has it, the rarest first again.
        assert_eq!(given(&mut tracker, &file_infos, &order, |p| p != 3)[0], 5);
    }

    #[test]
    fn equally_rare_pieces_in_no_order() {
        // A swarm of seeds: every piece is as rare as the next. Peers that all asked for
        // the same one first would be a swarm that downloads in order after all.
        let first: HashSet<u32> = (0..64)
            .map(|_| {
                let (chunks, file_infos) = make_files(&[32]);
                let order = make_default_file_priorities(&file_infos);
                let mut tracker = PieceTracker::new(chunks).rarest_first(counted(&[4; 32]));
                given(&mut tracker, &file_infos, &order, |_| true)[0]
            })
            .collect();
        assert!(first.len() > 8, "{first:?}");
    }

    #[test]
    fn a_tier_of_files_before_the_next() {
        // Three files of two pieces each. The last file is wanted first; the other two
        // are one tier. The rarest pieces of all are in the first file.
        let (chunks, file_infos) = make_files(&[2, 2, 2]);
        let order: FilePriorities = vec![2, 0, 1];
        let mut tracker =
            PieceTracker::new(chunks).rarest_first(counted(&[1, 1, 4, 2, 9, 8]));
        tracker.set_tiers(vec![1, 3]);
        let got = given(&mut tracker, &file_infos, &order, |_| true);
        // The wanted file, its rarer piece first; then the rest by rarity, across files.
        assert_eq!(got[..2], [5, 4]);
        assert!(got[2..4] == [0, 1] || got[2..4] == [1, 0], "{got:?}");
        assert_eq!(got[4..], [3, 2]);
    }

    #[test]
    fn a_peer_with_nothing_of_the_first_tier() {
        let (chunks, file_infos) = make_files(&[2, 2]);
        let order: FilePriorities = vec![1, 0];
        let mut tracker = PieceTracker::new(chunks).rarest_first(counted(&[3, 2, 1, 1]));
        tracker.set_tiers(vec![1, 2]);
        // It has only the second tier's file: it is asked for that, not left idle.
        assert_eq!(given(&mut tracker, &file_infos, &order, |p| p < 2), [1, 0]);
    }

    #[test]
    fn in_order_whatever_the_rarity() {
        let (chunks, file_infos) = make_files(&[4, 3]);
        let order: FilePriorities = vec![1, 0];
        let mut tracker =
            PieceTracker::new(chunks).rarest_first(counted(&[1, 9, 9, 9, 9, 9, 9]));
        tracker.set_tiers(vec![1, 2]);
        tracker.set_in_order(true);
        // File by file as listed; of each its first piece, its last, then the middle.
        assert_eq!(
            given(&mut tracker, &file_infos, &order, |_| true),
            [4, 6, 5, 0, 3, 1, 2]
        );
        // And back: the rarest of what is left.
        let (chunks, file_infos) = make_files(&[4]);
        let order = make_default_file_priorities(&file_infos);
        let mut tracker = PieceTracker::new(chunks).rarest_first(counted(&[9, 9, 1, 9]));
        tracker.set_in_order(true);
        tracker.set_in_order(false);
        assert_eq!(given(&mut tracker, &file_infos, &order, |_| true)[0], 2);
    }

    #[test]
    fn tiers_that_do_not_fit_the_files() {
        // Ends that are not the order's: all files are one tier, and nothing is skipped.
        let (chunks, file_infos) = make_files(&[2, 2]);
        let order = make_default_file_priorities(&file_infos);
        let mut tracker = PieceTracker::new(chunks).rarest_first(counted(&[4, 3, 2, 1]));
        tracker.set_tiers(vec![1, 7]);
        assert_eq!(given(&mut tracker, &file_infos, &order, |_| true), [3, 2, 1, 0]);
    }
}
