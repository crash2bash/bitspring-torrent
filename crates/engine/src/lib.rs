//! BitSpring Torrent's engine.
//!
//! Everything the apps know about BitTorrent goes through [`Engine`]: the desktop and Android
//! app, the command-line client, and the players that read a file while it is still downloading.
//! The types in [`model`] are what crosses that boundary. librqbit, which does the protocol
//! work underneath, does not appear in this crate's public interface, so the implementation
//! can change without the apps noticing.

// Read by nothing yet: the engine is put on it when the one under it is changed.
#[cfg_attr(not(test), allow(dead_code))]
mod before;
mod care;
mod engine;
pub mod incoming;
pub mod may_open;
pub mod media;
pub mod model;
pub mod outside;
mod rss;
mod schedule;
// As `before`: nothing is on it yet.
#[cfg_attr(not(test), allow(dead_code))]
mod session;
mod settings;
mod shares;
mod stream;

pub use care::{Priority, SeedRule};
/// Whether a host, as an address has it written, is this machine or the local network by
/// its look alone. (What a name points to is found out when a tracker is asked.)
pub use librqbit::is_local_host;
pub use engine::{Engine, Paths};
pub use model::*;
pub use schedule::{Schedule, Span};
pub use settings::Settings;
