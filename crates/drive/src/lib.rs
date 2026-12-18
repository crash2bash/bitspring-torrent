//! What drives BitSpring Torrent's own BitTorrent.
//!
//! `torrent-core` decides and does nothing: it is told what happened and says what to do.
//! Here are the sockets, the files and the clock it has none of. Peers are reached over
//! TCP and come to a port of ours, trackers are asked over HTTP and UDP, pieces are hashed
//! and written on a thread of their own, and what was written is written down, so that a
//! torrent taken up again is not checked.

mod announce;
mod beat;
mod client;
mod dht;
mod disk;
mod limit;
mod lsd;
mod make;
mod net;
mod peer;
mod portmap;
mod proxy;
mod storage;
mod stream;
mod utp;
mod webseed;
#[cfg(windows)]
mod windows;

pub use announce::{Failure, Tiers, Tracker, TrackerState};
pub use client::{
    Add, Client, Config, Error, FileState, Handle, PeerInfo, Stats, TrackersBy, Wanted, WebSeedState, described,
    files_gone, forget, found_again, hand_over, name_files, named, not_them, written_down,
};
pub use dht::{DhtConfig, ROUTERS};
pub use disk::{Check, Folder, Found, Start, UNFINISHED, no_room};
pub use limit::SpeedLimits;
pub use lsd::LsdConfig;
pub use make::{Making, Measured, make, measure};
pub use net::{Network, network};
pub use peer::{Encryption, Transport};
pub use portmap::{By, ForwardConfig, Forwarded};
pub use storage::{
    NOT_BY_NAME, Storage, StorageHeld, anything_in_storage, hold_storage, in_storage, length_in_storage, mount, unmount,
};
pub use stream::FileStream;
pub use torrent_core::picker::{HIGHEST, NORMAL, Order, SKIP};
pub use torrent_core::{bitfield::Bitfield, own::OwnAddress, socks::Proxy, torrent::PeerView};

/// Whether this is something a tracker can be asked at: an address over HTTP or UDP,
/// as a torrent takes them ([`Handle::add_trackers`]). For whoever keeps a torrent's
/// trackers while it has none of its own ([`Add::quiet`]).
pub fn is_tracker(url: &str) -> bool {
    announce::Trackers::is_one(url)
}
