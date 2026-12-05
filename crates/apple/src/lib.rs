//! The C door between the SwiftUI Mac app (apps/apple) and the engine: the four functions of
//! include/bitspring_torrent.h. The commands behind it are in [`commands`].

pub mod commands;
// The door is for Apple's platforms (paths cross it as the file system's bytes); on any other
// this crate is the commands alone, so that the workspace builds and tests on Windows too.
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod door;

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub use door::{bst_free, bst_invoke, bst_shutdown, bst_start};
