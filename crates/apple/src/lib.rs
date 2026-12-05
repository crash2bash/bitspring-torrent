//! The C door between the SwiftUI Mac app (apps/apple) and the engine: the four functions of
//! include/bitspring_torrent.h. The commands behind it are in [`commands`].

pub mod commands;
mod door;

pub use door::{bst_free, bst_invoke, bst_shutdown, bst_start};
