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
//!
//! For as long as a torrent is kept under a name, from when it is added until it
//! is stopped or taken away, the storage known by that name is the one it was:
//! another is not known by it meanwhile, nor is it taken back ([`mount`],
//! [`unmount`]). What is here by one storage's word is never looked for, written
//! or taken away in another.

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

    /// Takes a file away, and nothing else: not the folder it was in. One that is
    /// not there is taken away already.
    fn remove(&self, path: &Path) -> io::Result<()>;

    /// Takes a folder away if there is nothing in it, and says so if it did not:
    /// asked of the folders a torrent's files were in, once those are taken away,
    /// and never of the folder the torrent was added to.
    fn remove_empty(&self, folder: &Path) -> io::Result<()>;

    /// Whether anything is there: a file, or a folder with something in it. A
    /// folder with nothing in it is what a card that was taken out may leave.
    fn anything_at(&self, path: &Path) -> io::Result<bool>;
}

/// A storage and the name it is known by, as they were when this was asked for:
/// what is gone by for as long as files are open there, whatever is known by the
/// name after.
#[derive(Clone)]
pub(crate) struct Bound {
    at: PathBuf,
    storage: Arc<dyn Storage>,
    /// Kept by whoever goes by it: while anybody does, the name is this storage's.
    _held: Arc<()>,
}

/// Keeps the storage a path is under the one known by its name, for as long as
/// this is kept ([`hold_storage`]).
pub struct StorageHeld {
    _bound: Bound,
}

/// Keeps the storage a path is under the one known by its name for as long as
/// what this gives is kept, as a torrent that is kept there does: for whoever looks
/// at what is there before adding one, so that what was looked at is what it is
/// added to. Nothing, of a path that is under no storage.
pub fn hold_storage(path: &Path) -> Option<StorageHeld> {
    Some(StorageHeld { _bound: Bound::of(path)? })
}

impl Bound {
    /// The storage a path is under, if it is under one: the nearest, where one is
    /// known by a name under another's.
    pub(crate) fn of(path: &Path) -> Option<Bound> {
        let mounted = mounted();
        if mounted.is_empty() {
            return None;
        }
        let path = said(path)?;
        let known = mounted
            .iter()
            .filter(|known| path.starts_with(&known.at))
            .max_by_key(|known| known.at.components().count())?;
        Some(Bound { at: known.at.clone(), storage: known.storage.clone(), _held: known.held.clone() })
    }

    /// The storage, and the part of a path that is under its name: nothing, of a
    /// path that is not under it.
    pub(crate) fn through(&self, path: &Path) -> Option<(Arc<dyn Storage>, PathBuf)> {
        Some((self.storage.clone(), said(path)?.strip_prefix(&self.at).ok()?.to_owned()))
    }
}

/// A storage, the name it is known by, and what those who go by it keep.
struct Known {
    at: PathBuf,
    storage: Arc<dyn Storage>,
    held: Arc<()>,
}

impl Known {
    /// Whether anybody goes by it now.
    fn in_use(&self) -> bool {
        Arc::strong_count(&self.held) > 1
    }
}

static MOUNTED: RwLock<Vec<Known>> = RwLock::new(Vec::new());

fn mounted() -> std::sync::RwLockReadGuard<'static, Vec<Known>> {
    MOUNTED.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn in_use() -> io::Error {
    io::Error::new(io::ErrorKind::ResourceBusy, "torrents are kept in the storage known by this name now")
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
/// module. In place of whatever was known by that name before, unless torrents are
/// kept there now (`io::ErrorKind::ResourceBusy`): they are stopped first. The one
/// that is known by it already is known by it still. For as long as the process
/// runs, or until it is taken back ([`unmount`]): whoever has torrents there says
/// so again each time, before they are added.
pub fn mount(at: &Path, storage: Arc<dyn Storage>) -> io::Result<()> {
    let wrong = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, why.to_owned());
    let at = said(at).ok_or_else(|| wrong("a storage is known by a path that goes up nowhere"))?;
    let a_file = |at: &Path| fs::symlink_metadata(at).map(|is| is.is_file());
    let is_one = match a_file(&at) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = at.parent() {
                fs::create_dir_all(parent)?;
            }
            match OpenOptions::new().write(true).create_new(true).open(&at) {
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            // Whatever came to be there meanwhile, if it was not this that made it.
            a_file(&at)?
        }
        is_one => is_one?,
    };
    if !is_one {
        return Err(wrong("a storage is known by the name of a file, and something else is by this one"));
    }
    let mut mounted = MOUNTED.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(known) = mounted.iter().find(|known| known.at == at) {
        if std::ptr::addr_eq(Arc::as_ptr(&known.storage), Arc::as_ptr(&storage)) {
            return Ok(());
        }
        if known.in_use() {
            return Err(in_use());
        }
    }
    mounted.retain(|known| known.at != at);
    mounted.push(Known { at, storage, held: Arc::new(()) });
    Ok(())
}

/// Nothing is opened by the storage known by this name any more. Whether there was
/// one. Not while torrents are kept there (`io::ErrorKind::ResourceBusy`): they are
/// stopped first. The file the name is stays: what was kept there is by no path
/// still.
pub fn unmount(at: &Path) -> io::Result<bool> {
    let Some(at) = said(at) else { return Ok(false) };
    let mut mounted = MOUNTED.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    if mounted.iter().any(|known| known.at == at && known.in_use()) {
        return Err(in_use());
    }
    let before = mounted.len();
    mounted.retain(|known| known.at != at);
    Ok(mounted.len() != before)
}

/// The storage a path is under, if it is under one, and the part of it that is under
/// that storage's name: the nearest, where one is known by a name under another's.
pub(crate) fn through(path: &Path) -> Option<(Arc<dyn Storage>, PathBuf)> {
    Bound::of(path)?.through(path)
}

/// How long the file at a path under a storage's name is, as whoever opens the
/// files there has it, and none if no file is there: nothing, of a path that is
/// under no storage, which is looked at by its name.
pub fn length_in_storage(path: &Path) -> Option<io::Result<Option<u64>>> {
    let (storage, within) = through(path)?;
    Some(storage.length(&within))
}

/// Whether anything is at a path under a storage's name, a file or a folder with
/// something in it, as whoever opens the files there has it: nothing, of a path
/// that is under no storage.
pub fn anything_in_storage(path: &Path) -> Option<io::Result<bool>> {
    let (storage, within) = through(path)?;
    Some(storage.anything_at(&within))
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

        fn remove_empty(&self, _: &Path) -> io::Result<()> {
            Ok(())
        }

        fn anything_at(&self, _: &Path) -> io::Result<bool> {
            Ok(self.0 > 1)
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
        assert!(matches!(length_in_storage(&outer.join("a.bin")), Some(Ok(Some(1)))));
        assert!(matches!(anything_in_storage(&outer.join("a")), Some(Ok(false))));
        assert!(length_in_storage(&dir.join("a.bin")).is_none() && anything_in_storage(&dir).is_none());
        // While anybody goes by the storage that is known by the name, no other is
        // known by it, nor is it taken back: but the same is, again.
        let same: Arc<dyn Storage> = Arc::new(Nothing(1));
        mount(&outer, same.clone()).unwrap();
        let bound = Bound::of(&outer.join("downloads")).unwrap();
        assert!(Bound::of(&dir.join("made")).is_none() && bound.through(&dir.join("made/x")).is_none());
        let held = hold_storage(&outer.join("elsewhere in it")).unwrap();
        assert!(hold_storage(&dir.join("made")).is_none());
        for kept in [Some(bound.clone()), None] {
            assert_eq!(mount(&outer, Arc::new(Nothing(7))).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
            assert_eq!(unmount(&outer).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
            mount(&outer, same.clone()).unwrap();
            drop(kept);
        }
        let still = bound.through(&outer.join("downloads/a.bin")).unwrap();
        assert_eq!((still.0.length(&still.1).unwrap(), still.1), (Some(1), PathBuf::from("downloads/a.bin")));
        drop(bound);
        assert_eq!(mount(&outer, Arc::new(Nothing(7))).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
        drop(held);
        // With nobody going by it, another is.
        mount(&outer, Arc::new(Nothing(7))).unwrap();
        assert_eq!(which(&outer.join("a.bin")).map(|(is, _)| is), Some(Some(7)));
        mount(&outer, Arc::new(Nothing(1))).unwrap();
        // What is beside it is under none, whatever its name begins with; nor what goes up.
        assert!(!in_storage(&dir.join("made/for it too")) && !in_storage(&dir.join("made")));
        assert!(!in_storage(&outer.join("downloads/../../other")));

        // One known by a name under another's has what is under its own.
        let under = Known { at: inner.clone(), storage: Arc::new(Nothing(2)), held: Arc::new(()) };
        MOUNTED.write().unwrap().push(under);
        assert_eq!(which(&inner.join("b.bin")), Some((Some(2), PathBuf::from("b.bin"))));
        assert_eq!(which(&outer.join("and/b.bin")), Some((Some(1), PathBuf::from("and/b.bin"))));
        assert!(unmount(&inner).unwrap() && !unmount(&inner).unwrap());
        assert_eq!(which(&inner.join("b.bin")), Some((Some(1), PathBuf::from("and/one under/b.bin"))));

        // Known by the name again, it is the one said last; taken back, the name
        // stays a file, and what was kept there is by no path.
        mount(&outer, Arc::new(Nothing(3))).unwrap();
        assert_eq!(which(&outer.join("a.bin")).map(|(is, _)| is), Some(Some(3)));
        assert!(unmount(&outer).unwrap() && !in_storage(&outer.join("a.bin")) && outer.is_file());
        assert!(fs::create_dir_all(outer.join("downloads")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
