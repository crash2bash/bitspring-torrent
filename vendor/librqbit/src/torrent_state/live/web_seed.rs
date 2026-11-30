//! Ours (not rqbit's): asking a torrent's web seeds (BEP 19) for its pieces.
//!
//! A web seed is one more place pieces come from, beside the peers, and is treated as
//! a peer that has everything: it is given pieces by the same rules (what a stream is
//! waiting for, then the files in their order, the rarest pieces first), is held to the
//! same speed limits, and what it gives is checked against the torrent's hashes like
//! anything else. It differs in manners. It takes a piece from a peer only when there
//! is nothing else left for it to do, where a fast peer takes one from a much slower
//! peer at once: a web seed is somebody's server, there to help where the peers do
//! not reach, not to do their work. And it is asked for one piece at a time.
//!
//! A piece is asked for as the parts of the files it lies in, each an HTTP request for
//! a range of bytes. What a file that is only padding would hold is not asked for.

use std::{
    collections::HashMap,
    net::{Ipv6Addr, SocketAddr},
    num::NonZeroU32,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use librqbit_core::{
    lengths::{ChunkInfo, ValidPieceIndex},
    spawn_utils::spawn_with_cancel,
};
use peer_binary_protocol::Piece;
use tokio_util::sync::CancellationToken;
use tracing::{debug, debug_span};
use url::Url;

use super::{Accepted, AtomicPeerCounters, TorrentStateLive, TorrentStateLocked, write_to_disk};
use crate::{
    Error,
    piece_tracker::{AcquireRequest, AcquireResult},
    type_aliases::PeerHandle,
    web_seeds::{WebSeedState, file_url},
};

/// A request that gets no answer, or an answer that stops coming, for this long has failed.
const STALLED: Duration = Duration::from_secs(30);
/// How long a web seed that failed is left alone: this the first time, twice as long
/// each time after, to the longest.
const FIRST_WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(300);
/// Failing this many times in a row, it is not asked again while the torrent runs.
const FAILURES_TO_GIVE_UP: u32 = 6;
/// Nor is one that gave this many pieces in a row that were not the torrent's.
const BAD_PIECES_TO_GIVE_UP: u32 = 3;
/// How long one with nothing to do waits before it looks again, unless it is told sooner.
const IDLE_LOOK: Duration = Duration::from_secs(5);

/// Why a piece was not had from a web seed.
enum Trouble {
    /// This time: it is asked again later.
    Later(String),
    /// For good: it is not one that can be asked.
    Never(WebSeedState, String),
}

/// What asking for a piece came to.
enum Fetched {
    /// It is there and is the torrent's.
    Piece,
    /// It was whole and was not the torrent's.
    Bad,
    /// It became another's on the way (a peer took it over), or was there already.
    NotOurs,
}

/// The chunks of a piece as they are put together from what a web seed sends.
struct Assembly {
    chunks: Vec<ChunkInfo>,
    next: usize,
    buf: Vec<u8>,
}

fn later(e: impl std::fmt::Display) -> Trouble {
    Trouble::Later(e.to_string())
}

/// A request's failure in words, without the address it went to (that is known).
fn words(e: reqwest::Error) -> Trouble {
    Trouble::Later(format!("{:#}", anyhow::Error::from(e.without_url())))
}

/// Pieces belong to whoever downloads them, by a peer's address. A web seed has none of
/// that kind, so it is given one no peer can have: in the range that leads nowhere
/// (100::/64), with no port.
fn handle(n: u16) -> PeerHandle {
    SocketAddr::new(Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, n).into(), 0)
}

/// Gives back what a web seed holds when it is asked no more, however that came about.
struct Leave {
    state: Arc<TorrentStateLive>,
    handle: PeerHandle,
    url: Url,
}

impl Drop for Leave {
    fn drop(&mut self) {
        self.state.release(self.handle);
        self.state.shared.web_seeds.rest(&self.url);
    }
}

impl TorrentStateLive {
    /// Asks the torrent's web seeds for as long as it runs: one task for each, started
    /// and stopped as the list changes.
    pub(crate) async fn task_web_seeds(self: Arc<Self>) -> crate::Result<()> {
        let mut asked: HashMap<Url, CancellationToken> = HashMap::new();
        let mut n = 0u16;
        loop {
            let changed = self.shared.web_seeds.changed();
            let urls = self.shared.web_seeds.urls();
            asked.retain(|url, token| {
                let stays = urls.contains(url);
                if !stays {
                    token.cancel();
                }
                stays
            });
            for url in urls {
                if asked.contains_key(&url) {
                    continue;
                }
                let token = self.cancellation_token.child_token();
                n = n.wrapping_add(1);
                spawn_with_cancel(
                    debug_span!(parent: self.shared.span.clone(), "web_seed", url = %url),
                    format!("[{}]web_seed", self.shared.id),
                    token.clone(),
                    self.clone().task_web_seed(url.clone(), handle(n)),
                );
                asked.insert(url, token);
            }
            changed.await;
        }
    }

    async fn task_web_seed(self: Arc<Self>, url: Url, handle: PeerHandle) -> crate::Result<()> {
        let seeds = self.shared.web_seeds.clone();
        let Some((client, local)) = self.shared.session.upgrade().map(|s| s.web_client()) else {
            return Ok(());
        };
        if !matches!(url.scheme(), "http" | "https") {
            seeds.set(&url, WebSeedState::Unsupported, Some("not an http or https address".into()));
            return Ok(());
        }
        if !local && url.host_str().is_none_or(tracker_comms::is_local_host) {
            seeds.set(&url, WebSeedState::Refused, Some("it is on this machine or the local network".into()));
            return Ok(());
        }

        let _leave = Leave { state: self.clone(), handle, url: url.clone() };
        let counters = AtomicPeerCounters::default();
        let (mut failures, mut bad) = (0u32, 0u32);
        loop {
            let news = self.new_pieces_notify.notified();
            let piece = if self.is_finished_and_no_active_streams() { None } else { self.acquire_for(handle, &counters)? };
            let Some(piece) = piece else {
                seeds.rest(&url);
                let _ = tokio::time::timeout(IDLE_LOOK, news).await;
                continue;
            };
            let trouble = match self.fetch(&client, &url, handle, &counters, piece).await {
                Ok(Fetched::Piece) => {
                    (failures, bad) = (0, 0);
                    seeds.set(&url, WebSeedState::Working, None);
                    seeds.gave(&url, u64::from(self.lengths.piece_length(piece)), true);
                    continue;
                }
                Ok(Fetched::NotOurs) => continue,
                Ok(Fetched::Bad) => {
                    bad += 1;
                    if bad < BAD_PIECES_TO_GIVE_UP {
                        continue;
                    }
                    Trouble::Never(WebSeedState::Failed, "what it gives is not what the torrent has".into())
                }
                Err(trouble) => trouble,
            };
            // What it was asked for is anybody's again.
            self.release(handle);
            match trouble {
                Trouble::Never(state, why) => {
                    debug!("not asked again: {why}");
                    seeds.set(&url, state, Some(why));
                    return Ok(());
                }
                Trouble::Later(why) => {
                    failures += 1;
                    debug!(failures, "failed: {why}");
                    seeds.set(&url, WebSeedState::Failed, Some(why));
                    if failures >= FAILURES_TO_GIVE_UP {
                        return Ok(());
                    }
                    tokio::time::sleep((FIRST_WAIT * 2u32.pow(failures - 1)).min(LONGEST_WAIT)).await;
                }
            }
        }
    }

    /// Puts the pieces this one was downloading back among those anybody may take.
    fn release(&self, handle: PeerHandle) {
        let released = match self.lock_write("web seed: release").get_pieces_mut() {
            Ok(pieces) => pieces.release_pieces_owned_by(handle),
            Err(_) => 0,
        };
        if released > 0 {
            self.new_pieces_notify.notify_waiters();
        }
    }

    /// A piece for a web seed to fetch, as a peer that has every piece would be given
    /// one, but taken from a peer only when none is free.
    fn acquire_for(&self, handle: PeerHandle, counters: &AtomicPeerCounters) -> crate::Result<Option<ValidPieceIndex>> {
        let mut taken_from = None;
        let piece = {
            let mut g = self.lock_write("web seed: acquire");
            let TorrentStateLocked { pieces, file_priorities, .. } = &mut **g;
            let pieces = pieces.as_mut().ok_or(Error::ChunkTrackerEmpty)?;
            match pieces.acquire_piece_politely(AcquireRequest {
                peer: handle,
                peer_avg_time: counters.average_piece_download_time(),
                priority_pieces: self.streams.iter_next_pieces(&self.lengths),
                file_priorities,
                file_infos: &self.metadata.file_infos,
                peer_has_piece: |_| true,
                can_steal: |p| self.per_piece_locks[p.get_usize()].try_write().is_some(),
            }) {
                AcquireResult::Reserved(piece) => Some(piece),
                AcquireResult::Stolen { piece, from_peer } => {
                    taken_from = Some((from_peer, piece));
                    Some(piece)
                }
                AcquireResult::NoneAvailable => None,
            }
        };
        // Told with the lock let go of: the peer's own is taken for it.
        if let Some((from_peer, piece)) = taken_from {
            self.peers.on_steal(from_peer, handle, piece);
        }
        Ok(piece)
    }

    /// Asks the web seed for a piece and hands in what comes, chunk by chunk.
    async fn fetch(
        &self,
        client: &reqwest::Client,
        seed: &Url,
        handle: PeerHandle,
        counters: &AtomicPeerCounters,
        piece: ValidPieceIndex,
    ) -> Result<Fetched, Trouble> {
        let info = self.metadata.info.info();
        let name = info.name.as_ref().and_then(|n| std::str::from_utf8(n.as_ref()).ok());
        let several_files = info.files.is_some();
        let (start, end) = {
            let start = self.lengths.piece_offset(piece);
            (start, start + u64::from(self.lengths.piece_length(piece)))
        };
        let mut assembly = Assembly { chunks: self.lengths.iter_chunk_infos(piece).collect(), next: 0, buf: Vec::new() };
        // A piece taken over from a peer comes with what the peer brought of it, from
        // its start: that much of it is not asked for again.
        {
            let g = self.lock_read("web seed: chunks downloaded");
            let chunks = g.get_chunks().map_err(later)?;
            assembly.next = assembly.chunks.iter().take_while(|c| chunks.is_chunk_downloaded(c)).count();
        }
        let Some(first) = assembly.chunks.get(assembly.next) else {
            return Err(later("the piece is whole already"));
        };
        let start = start + u64::from(first.offset);

        for file in self.metadata.file_infos.iter() {
            let (from, to) = (start.max(file.offset_in_torrent), end.min(file.offset_in_torrent + file.len));
            if from >= to {
                continue;
            }
            let (in_file, len) = (from - file.offset_in_torrent, to - from);
            // Nothing is where padding is, and nothing is asked for it.
            if file.attrs.padding {
                let zeros = vec![0u8; len.min(1 << 16) as usize];
                let mut left = len;
                while left > 0 {
                    let n = left.min(zeros.len() as u64) as usize;
                    left -= n as u64;
                    if let Some(fetched) = self.take(handle, counters, &zeros[..n], &mut assembly).await? {
                        return Ok(fetched);
                    }
                }
                continue;
            }
            let url = file_url(seed, name, several_files, &file.relative_filename)
                .ok_or_else(|| Trouble::Never(WebSeedState::Unsupported, "no address can be made of it for the torrent's files".into()))?;
            let request = client
                .get(url)
                .header(reqwest::header::RANGE, format!("bytes={}-{}", in_file, in_file + len - 1))
                .header(reqwest::header::ACCEPT_ENCODING, "identity")
                .send();
            let mut answer = tokio::time::timeout(STALLED, request).await.map_err(|_| later("no answer"))?.map_err(words)?;
            match answer.status() {
                reqwest::StatusCode::PARTIAL_CONTENT => {}
                // All of the file was asked for, and all of it is what comes.
                reqwest::StatusCode::OK if in_file == 0 && len == file.len => {}
                reqwest::StatusCode::OK => return Err(Trouble::Never(WebSeedState::Unsupported, "the server does not give parts of a file".into())),
                status => return Err(Trouble::Later(format!("HTTP {status}"))),
            }
            let mut left = len;
            while left > 0 {
                let bytes = tokio::time::timeout(STALLED, answer.chunk())
                    .await
                    .map_err(|_| later("it stopped giving"))?
                    .map_err(words)?
                    .ok_or_else(|| later("it gave less than it was asked for"))?;
                let n = (bytes.len() as u64).min(left) as usize;
                left -= n as u64;
                if let Some(fetched) = self.take(handle, counters, &bytes[..n], &mut assembly).await? {
                    return Ok(fetched);
                }
            }
        }
        Err(later("the piece did not come whole"))
    }

    /// Takes in bytes of the piece, in the order they are in it. Says what the piece
    /// came to, once that is known.
    async fn take(&self, handle: PeerHandle, counters: &AtomicPeerCounters, mut data: &[u8], assembly: &mut Assembly) -> Result<Option<Fetched>, Trouble> {
        while !data.is_empty() {
            let Some(chunk) = assembly.chunks.get(assembly.next).copied() else { break };
            let n = (chunk.size as usize - assembly.buf.len()).min(data.len());
            assembly.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            if assembly.buf.len() < chunk.size as usize {
                continue;
            }
            let accepted = self.hand_in(handle, counters, &chunk, &assembly.buf).await?;
            assembly.buf.clear();
            assembly.next += 1;
            match accepted {
                Accepted::Written => {}
                Accepted::PieceDone => return Ok(Some(Fetched::Piece)),
                Accepted::HashFailed => return Ok(Some(Fetched::Bad)),
                Accepted::NotOurs => return Ok(Some(Fetched::NotOurs)),
            }
        }
        Ok(None)
    }

    /// One chunk, as if a peer had sent it: within the speed limits, counted, written.
    async fn hand_in(&self, handle: PeerHandle, counters: &AtomicPeerCounters, chunk: &ChunkInfo, data: &[u8]) -> Result<Accepted, Trouble> {
        let Some(len) = NonZeroU32::new(chunk.size) else { return Ok(Accepted::Written) };
        self.ratelimits.prepare_for_download(len).await.map_err(later)?;
        if let Some(session) = self.shared.session.upgrade() {
            session.ratelimits.prepare_for_download(len).await.map_err(later)?;
        }
        let bytes = u64::from(chunk.size);
        counters.fetched_bytes.fetch_add(bytes, Ordering::Relaxed);
        counters.fetched_chunks.fetch_add(1, Ordering::Relaxed);
        self.stats.fetched_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.session_stats.counters.fetched_bytes.fetch_add(bytes, Ordering::Relaxed);

        let piece = Piece::from_data(chunk.piece_index.get(), chunk.offset, data);
        self.shared
            .spawner
            .block_in_place_with_semaphore(|| write_to_disk(self, handle, counters, &piece, chunk))
            .await
            .map_err(|e| Trouble::Later(format!("{e:#}")))
    }
}
