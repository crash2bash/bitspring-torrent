//! BitSpring Torrent's own BitTorrent.
//!
//! What the protocol is, and what a torrent should do next: reading `.torrent` files and
//! magnet links, the messages peers exchange, which block to ask which peer for. It decides
//! from what it is told has happened and answers with what should be done; the sockets, the
//! files and the clock belong to whoever drives it. That is what lets a whole swarm be run
//! in a test, in simulated time, the same way every time.

pub mod bencode;
pub mod bitfield;
pub mod choice;
pub mod dht;
pub mod exchange;
pub mod hash;
pub mod ids;
pub mod kept_out;
pub mod layers;
pub mod layout;
pub mod limit;
pub mod lsd;
pub mod magnet;
pub mod make;
pub mod merkle;
pub mod metadata;
pub mod metainfo;
pub mod mse;
pub mod own;
pub mod pace;
pub mod picker;
pub mod portmap;
pub mod punch;
pub mod reach;
pub mod sim;
pub mod socks;
pub mod stream;
pub mod time;
pub mod torrent;
pub mod tracker;
pub mod utp;
pub mod webseed;
pub mod wire;

pub use bitfield::Bitfield;
pub use ids::{InfoHash, PeerId, Protocol, Sha1Digest, Sha256Digest};
pub use layout::{BLOCK, Block, Layout};
