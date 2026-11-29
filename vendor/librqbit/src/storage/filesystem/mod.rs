mod fs;
mod opened_file;
mod sparse;

pub use fs::{FilesystemStorage, FilesystemStorageFactory};
pub use opened_file::OurFileExt;
// Ours: for a file copied when a torrent's files are moved to another disk.
#[cfg(windows)]
pub(crate) use sparse::mark_file_sparse;
