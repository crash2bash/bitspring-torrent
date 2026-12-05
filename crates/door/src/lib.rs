//! The C door between the native apps (the SwiftUI Mac app in apps/apple, the WinUI Windows app
//! in apps/windows) and the engine: the four functions of include/bitspring_torrent.h. The
//! commands behind it are in [`commands`].

pub mod commands;
mod door;

pub use door::{bst_free, bst_invoke, bst_shutdown, bst_start};
