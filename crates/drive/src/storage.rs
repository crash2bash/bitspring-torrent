//! Storage that is not reached by name.
//!
//! On a phone, the folder a person chose to keep their files in is not a folder this
//! process may open by its path: it is something the system opens files in on the
//! app's behalf, one at a time, and hands over open. An engine that knows files only
//! by their paths can be given no such folder, and so is given one of the app's own,
//! from which whatever was fetched is copied out when it is whole: twice the room,
//! twice the writing, and a file that cannot be watched while it comes.
//!
//! So a storage is whoever opens the files, and it is known here by a name that is a
//! path as any other ([`mount`]): a torrent kept in a folder under that name has every
//! file of its own opened, measured and taken away through the storage, by the part
//! of the path that is under the name, and is written to where it is to be from the
//! first piece. What is kept of the torrent besides its files (what it has, what is
//! kept apart of files that are not wanted) is kept where that is always kept, by
//! name.
//!
//! The name is a file, and is made one where there is nothing: so that nothing under
//! it is a file or a folder to the system, and whatever might go by such a path
//! without asking here is refused by the system and writes nowhere.
//!
//! What is done by names alone is not done there, and says so: files are not taken
//! to or from such a folder, nor looked for under other names, nor put there from
//! another torrent's.

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Component, Path, PathBuf},
    sync::{Arc, RwLock},
};

/// Whoever opens the files of the torrents kept in a folder that is not reached by
/// name. Each is asked for by the parts of its path under that folder: names as a
/// torrent has them, made safe, and nothing else (no `..`, nothing from the root).
///
/// Asked from the threads the disks work on, and from more than one at once.
pub trait Storage: Send + Sync {
    /// Opens a file to read, and to write as well if `write`: at any place in it,
    /// which is how every piece is read and written, so one that can only be
    /// written from its beginning to its end is no file to keep a torrent in. One
    /// that is there is opened as it is, with all that is in it. One that is not
    /// there is made if `make`, with whatever folders it is in, and is else not
    /// found (`io::ErrorKind::NotFound`). One that may only be read is not opened
    /// to write (`io::ErrorKind::PermissionDenied`), and is asked for again to read.
    ///
    /// The file is the engine's from then: it is closed when the engine is done
    /// with it, and asked for again when it is wanted again.
    fn open(&self, path: &Path, write: bool, make: bool) -> io::Result<File>;

    /// How long a file is: none if there is no file there, which a folder is not.
    fn length(&self, path: &Path) -> io::Result<Option<u64>>;

    /// Takes a file away, and the folders it was in that are left with nothing in
    /// them, up to the folder this is and never that one. One that is not there is
    /// taken away already.
    fn remove(&self, path: &Path) -> io::Result<()>;
}

type Mounted = (PathBuf, Arc<dyn Storage>);

static MOUNTED: RwLock<Vec<Mounted>> = RwLock::new(Vec::new());

fn mounted() -> std::sync::RwLockReadGuard<'static, Vec<Mounted>> {
    MOUNTED.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A path as it is said, from the root: nothing is asked of the system, and a name
/// that leads somewhere else is not followed. None of one that goes up (`..`),
/// which is no path to know anything by.
fn said(path: &Path) -> Option<PathBuf> {
    // (Looked at as it was said: some systems make what goes up out of it themselves.)
    if path.components().any(|part| matches!(part, Component::ParentDir)) {
        return None;
    }
    std::path::absolute(path).ok()
}

/// From now, torrents kept in folders under `at` have their files opened by
/// `storage`. `at` is made a file if nothing is there, and has to be one: see the
/// module. In place of whatever was known by that name before. For as long as the
/// process runs, or until it is taken back ([`unmount`]): whoever has torrents there
/// says so again each time, before they are added.
pub fn mount(at: &Path, storage: Arc<dyn Storage>) -> io::Result<()> {
    let wrong = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, why.to_owned());
    let at = said(at).ok_or_else(|| wrong("a storage is known by a path that goes up nowhere"))?;
    match fs::symlink_metadata(&at) {
        Ok(is) if is.is_file() => {}
        Ok(_) => return Err(wrong("a storage is known by the name of a file, and something else is by this one")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = at.parent() {
                fs::create_dir_all(parent)?;
            }
            match OpenOptions::new().write(true).create_new(true).open(&at) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    }
    let mut mounted = MOUNTED.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    mounted.retain(|(known, _)| *known != at);
    mounted.push((at, storage));
    Ok(())
}

/// Nothing is opened by the storage known by this name any more. Whether there was
/// one. The file the name is stays: what was kept there is by no path still.
pub fn unmount(at: &Path) -> bool {
    let Some(at) = said(at) else { return false };
    let mut mounted = MOUNTED.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    let before = mounted.len();
    mounted.retain(|(known, _)| *known != at);
    mounted.len() != before
}

/// The storage a path is under, if it is under one, and the part of it that is under
/// that storage's name: the nearest, where one is known by a name under another's.
pub(crate) fn through(path: &Path) -> Option<(Arc<dyn Storage>, PathBuf)> {
    let mounted = mounted();
    if mounted.is_empty() {
        return None;
    }
    let path = said(path)?;
    let (at, storage) =
        mounted.iter().filter(|(at, _)| path.starts_with(at)).max_by_key(|(at, _)| at.components().count())?;
    Some((storage.clone(), path.strip_prefix(at).ok()?.to_owned()))
}

/// Whether a path is under a storage's name ([`mount`]): what is there is not to be
/// looked at by that path, then, by whoever would.
pub fn in_storage(path: &Path) -> bool {
    through(path).is_some()
}

/// Whether a file is at a path that is under a storage's name, as whoever opens the
/// files there has it: nothing, of a path that is under none.
pub(crate) fn file_at(path: &Path) -> Option<bool> {
    let (storage, within) = through(path)?;
    Some(storage.length(&within).is_ok_and(|is| is.is_some()))
}

/// What is done by names alone is not done in a storage.
pub(crate) fn by_name_only(what: &str) -> io::Error {
    let why = format!("{what}: {NOT_BY_NAME}");
    io::Error::new(io::ErrorKind::Unsupported, why)
}

/// Why something was not done in a storage.
pub const NOT_BY_NAME: &str = "the folder is a storage that is not reached by name";

#[cfg(test)]
mod tests {
    use super::*;

    /// A storage with nothing in it, that says which it is by what it says a file is long.
    struct Nothing(u64);

    impl Storage for Nothing {
        fn open(&self, _: &Path, _: bool, _: bool) -> io::Result<File> {
            Err(io::ErrorKind::NotFound.into())
        }

        fn length(&self, _: &Path) -> io::Result<Option<u64>> {
            Ok(Some(self.0))
        }

        fn remove(&self, _: &Path) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_storage_is_known_by_the_name_of_a_file_and_a_path_is_under_the_nearest() {
        let dir = std::env::temp_dir().join(format!("torrent-drive-test-{}-storage-names", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a folder")).unwrap();
        let (outer, inner) = (dir.join("made/for it"), dir.join("made/for it/and/one under"));
        let which = |path: &Path| through(path).map(|(storage, within)| (storage.length(&within).unwrap(), within));

        // Nothing is under a storage before one is known; nor is a path that goes up.
        assert!(!in_storage(&outer.join("x")) && file_at(&outer.join("x")).is_none());
        // By the name of a folder, or by a path that goes up, none is known.
        assert_eq!(mount(&dir.join("a folder"), Arc::new(Nothing(0))).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(mount(&dir.join("a/../b"), Arc::new(Nothing(0))).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(!dir.join("b").exists());

        // The name is made a file, with the folders it is in: nothing is a file or
        // a folder under it, to the system.
        mount(&outer, Arc::new(Nothing(1))).unwrap();
        assert!(outer.is_file() && fs::create_dir_all(outer.join("downloads")).is_err());
        assert_eq!(which(&outer.join("downloads/a.bin")), Some((Some(1), PathBuf::from("downloads/a.bin"))));
        assert_eq!(which(&outer), Some((Some(1), PathBuf::new())));
        assert_eq!(file_at(&outer.join("a.bin")), Some(true));
        // What is beside it is under none, whatever its name begins with; nor what goes up.
        assert!(!in_storage(&dir.join("made/for it too")) && !in_storage(&dir.join("made")));
        assert!(!in_storage(&outer.join("downloads/../../other")));

        // One known by a name under another's has what is under its own.
        MOUNTED.write().unwrap().push((inner.clone(), Arc::new(Nothing(2))));
        assert_eq!(which(&inner.join("b.bin")), Some((Some(2), PathBuf::from("b.bin"))));
        assert_eq!(which(&outer.join("and/b.bin")), Some((Some(1), PathBuf::from("and/b.bin"))));
        assert!(unmount(&inner) && !unmount(&inner));
        assert_eq!(which(&inner.join("b.bin")), Some((Some(1), PathBuf::from("and/one under/b.bin"))));

        // Known by the name again, it is the one said last; taken back, the name
        // stays a file, and what was kept there is by no path.
        mount(&outer, Arc::new(Nothing(3))).unwrap();
        assert_eq!(which(&outer.join("a.bin")).map(|(is, _)| is), Some(Some(3)));
        assert!(unmount(&outer) && !in_storage(&outer.join("a.bin")) && outer.is_file());
        assert!(fs::create_dir_all(outer.join("downloads")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
