//! BitSpring Torrent's engine.
//!
//! Everything the apps know about BitTorrent goes through [`Engine`]: the desktop and Android
//! app, the command-line client, and the players that read a file while it is still downloading.
//! The types in [`model`] are what crosses that boundary. The engine underneath, our own
//! (`torrent-drive` on `torrent-core`), does not appear in this crate's public interface,
//! so the implementation can change without the apps noticing.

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
mod session;
mod settings;
mod shares;
mod stream;
mod takeover;

pub use care::{Priority, SeedRule};
pub use outside::is_local_host;
pub use engine::{Engine, Paths};
pub use model::*;
pub use schedule::{Schedule, Span};
pub use settings::Settings;
