//! Ours (not rqbit's): moving a torrent's files from one folder to another.
//!
//! The published crate fixes a torrent's folder when the torrent is added. Moving its
//! files meant removing the torrent and adding it again over them, with every byte read
//! and hashed anew. Here the files are moved and the torrent goes on from where it was.
//!
//! Nothing is lost whatever happens on the way. On the same disk a file is renamed, and
//! the renames are undone if a later one fails. To another disk the files are copied
//! first, all of them, and the ones they were copied from are removed only when every
//! copy is there: a disk that fills up, or a person who thinks better of it, leaves the
//! torrent where it was with nothing missing. A file that is already where it would go
//! is never written over: if the one to move is there too, nothing is moved at all. If
//! it is not, the one found may be the torrent's, moved by hand before, or somebody's
//! own file of that name, which a download would write over: nothing is moved then
//! either ([`FoundFiles`]) unless the caller says such files are to be taken, and then
//! the caller is told how many were, to check them.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use anyhow::{Context, bail};
use tracing::{debug, warn};

/// How far a move has got, for whoever shows it, and the way to call it off.
#[derive(Default, Debug)]
pub struct MoveProgress {
    /// The bytes there are to move: the sizes of the files as they are on disk.
    pub total_bytes: AtomicU64,
    pub moved_bytes: AtomicU64,
    cancelled: AtomicBool,
}

impl MoveProgress {
    /// Calls the move off: what was moved is put back.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// What a move came to.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MoveReport {
    /// Files moved, and their bytes.
    pub moved_files: usize,
    pub moved_bytes: u64,
    /// The files went to another disk: they were copied there.
    pub copied: bool,
    /// Files that were not where the torrent had them and were found where they would
    /// have gone. They are the torrent's now, and nobody has looked at what is in them.
    pub found_files: usize,
    /// Copied files whose originals could not be removed afterwards; they are still there.
    pub left_behind: Vec<PathBuf>,
}

/// Why nothing was moved: this many files of the torrent's names are at the new place,
/// and not where the torrent had them. Whether they are its own is for a person to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoundFiles(pub usize);

impl std::fmt::Display for FoundFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} file(s) of the torrent's names are there already, and not where the torrent had them; nothing was moved", self.0)
    }
}

impl std::error::Error for FoundFiles {}

/// A copy in the making has this added to its name, and gets its own name when it is whole.
const UNFINISHED: &str = ".moving";
const COPY_BUF: usize = 1024 * 1024;

enum Done {
    Renamed { from: PathBuf, to: PathBuf },
    Copied { from: PathBuf, to: PathBuf },
}

/// What is left at the old place when every file is at the new one: the originals of
/// files that were copied, and folders with nothing in them. Clearing it away is a step
/// of its own, so that where the files are now can be written down before it: a program
/// that stops in between finds its files, and at worst a copy of them besides.
#[derive(Debug)]
pub(crate) struct Leftovers {
    from: PathBuf,
    originals: Vec<PathBuf>,
    files: Vec<PathBuf>,
    remove_root: bool,
}

impl Leftovers {
    /// Removes them; says which files could not be removed.
    pub(crate) fn clear(self) -> Vec<PathBuf> {
        let mut left_behind = Vec::new();
        for original in self.originals {
            if let Err(e) = std::fs::remove_file(&original) {
                warn!("moved, but could not remove {}: {e:#}", original.display());
                left_behind.push(original);
            }
        }
        remove_empty_folders(&self.from, &self.files, self.remove_root);
        left_behind
    }
}

/// How many of the files are at the new place and not at the old: the ones a move takes
/// as the torrent's only when told to. Asked before anything is touched, so that a move
/// that stops at them leaves the torrent's files as they were, open or not.
pub(crate) fn found_files(from: &Path, to: &Path, files: &[PathBuf]) -> usize {
    files
        .iter()
        .filter(|file| from.join(file).symlink_metadata().is_err() && to.join(file).symlink_metadata().is_ok())
        .count()
}

/// Moves the files (paths under `from`, the same under `to`). `remove_root`: `from` is the
/// torrent's own folder, to be removed if nothing is left in it; the folders inside it
/// that are left empty are removed either way. `take_found`: files found at the new
/// place where the torrent's own are missing are taken as the torrent's; without it
/// they stop the move ([`FoundFiles`]).
pub(crate) fn move_files(
    from: &Path,
    to: &Path,
    files: &[PathBuf],
    remove_root: bool,
    take_found: bool,
    progress: &MoveProgress,
) -> anyhow::Result<(MoveReport, Leftovers)> {
    move_files_by(from, to, files, remove_root, take_found, progress, |a, b| std::fs::rename(a, b))
}

/// [`move_files`] with the renaming given: a test has no second disk to rename across.
fn move_files_by(
    from: &Path,
    to: &Path,
    files: &[PathBuf],
    remove_root: bool,
    take_found: bool,
    progress: &MoveProgress,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> anyhow::Result<(MoveReport, Leftovers)> {
    let to_was_there = to.exists();
    if from == to {
        bail!("the files are in {} already", to.display());
    }
    if to.starts_with(from) && files.iter().any(|f| to.starts_with(from.join(f))) {
        bail!("{} is one of the torrent's own files", to.display());
    }

    // What there is to do, before anything is done.
    let mut report = MoveReport::default();
    let mut to_move: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
    for file in files {
        let (src, dst) = (from.join(file), to.join(file));
        let there = dst.symlink_metadata().is_ok();
        match (src.symlink_metadata(), there) {
            (Ok(_), true) => bail!("{} is there already; nothing was moved", dst.display()),
            (Ok(m), false) => to_move.push((src, dst, m.len())),
            (Err(_), true) => report.found_files += 1,
            // Not downloaded yet, and not made yet either: it will be, at the new place.
            (Err(_), false) => {}
        }
    }
    if report.found_files > 0 && !take_found {
        return Err(FoundFiles(report.found_files).into());
    }
    progress.total_bytes.store(to_move.iter().map(|(_, _, len)| len).sum(), Ordering::Relaxed);
    progress.moved_bytes.store(0, Ordering::Relaxed);

    let mut done: Vec<Done> = Vec::new();
    let moved = (|| -> anyhow::Result<()> {
        for (src, dst, len) in &to_move {
            if progress.is_cancelled() {
                bail!("the move was called off");
            }
            let parent = dst.parent().context("bug: a file with no folder")?;
            std::fs::create_dir_all(parent).with_context(|| format!("making {}", parent.display()))?;
            match rename(src, dst) {
                Ok(()) => {
                    done.push(Done::Renamed { from: src.clone(), to: dst.clone() });
                    progress.moved_bytes.fetch_add(*len, Ordering::Relaxed);
                }
                Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
                    // Written down before it is made: a copy cut short is cleared away too.
                    done.push(Done::Copied { from: src.clone(), to: dst.clone() });
                    copy_file(src, dst, progress).with_context(|| format!("copying {} to {}", src.display(), dst.display()))?;
                    report.copied = true;
                }
                Err(e) => return Err(e).with_context(|| format!("moving {} to {}", src.display(), dst.display())),
            }
        }
        Ok(())
    })();

    if let Err(e) = moved {
        // Back as it was: the latest first.
        for d in done.iter().rev() {
            match d {
                Done::Renamed { from, to } => {
                    if let Err(back) = rename(to, from) {
                        warn!("could not put {} back to {}: {back:#}", to.display(), from.display());
                    }
                }
                Done::Copied { to, .. } => {
                    let _ = std::fs::remove_file(unfinished(to));
                    let _ = std::fs::remove_file(to);
                }
            }
        }
        // (A folder that was there before the move is not ours to remove.)
        remove_empty_folders(to, files, !to_was_there);
        progress.moved_bytes.store(0, Ordering::Relaxed);
        return Err(e);
    }

    // Every file is at the new place: the copies' originals can go, when the caller says.
    let originals = done
        .into_iter()
        .filter_map(|d| match d {
            Done::Copied { from, .. } => Some(from),
            Done::Renamed { .. } => None,
        })
        .collect();
    report.moved_files = to_move.len();
    report.moved_bytes = to_move.iter().map(|(_, _, len)| len).sum();
    debug!(?report, "moved {} to {}", from.display(), to.display());
    Ok((report, Leftovers { from: from.to_owned(), originals, files: files.to_owned(), remove_root }))
}

fn unfinished(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(UNFINISHED);
    PathBuf::from(name)
}

/// Copies a file as it is on disk: the parts of it that hold nothing (a file half
/// downloaded is mostly that) are left as holes, where the disk has them, and not
/// written out as zeros to take up the room the torrent does not use yet.
fn copy_file(src: &Path, dst: &Path, progress: &MoveProgress) -> anyhow::Result<()> {
    let part = unfinished(dst);
    let mut input = File::open(src)?;
    let len = input.metadata()?.len();
    let mut output = File::create(&part).with_context(|| format!("making {}", part.display()))?;
    #[cfg(windows)]
    crate::storage::filesystem::mark_file_sparse(&output);
    let mut buf = vec![0u8; COPY_BUF];
    let mut at = 0u64;
    let mut hole = false;
    loop {
        if progress.is_cancelled() {
            bail!("the move was called off");
        }
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if buf[..n].iter().all(|b| *b == 0) {
            hole = true;
        } else {
            if hole {
                output.seek(SeekFrom::Start(at))?;
                hole = false;
            }
            output.write_all(&buf[..n])?;
        }
        at += n as u64;
        progress.moved_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    // The length last: it is what makes a hole at the end one.
    output.set_len(at.max(len))?;
    output.sync_all()?;
    drop(output);
    std::fs::rename(&part, dst)?;
    Ok(())
}

/// Removes the folders the files were in that have nothing left in them, the deepest
/// first, and the root itself only when told to.
fn remove_empty_folders(root: &Path, files: &[PathBuf], and_root: bool) {
    let mut folders: Vec<PathBuf> = files
        .iter()
        .flat_map(|f| f.ancestors().skip(1).map(Path::to_owned).collect::<Vec<_>>())
        .filter(|a| !a.as_os_str().is_empty())
        .collect();
    folders.sort_by_key(|f| std::cmp::Reverse(f.components().count()));
    folders.dedup();
    for folder in folders {
        // (Fails on a folder with something in it, which is the point.)
        let _ = std::fs::remove_dir(root.join(folder));
    }
    if and_root {
        let _ = std::fs::remove_dir(root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    /// Both steps of a move, as a session makes them.
    fn moved(from: &Path, to: &Path, files: &[PathBuf], remove_root: bool, progress: &MoveProgress) -> anyhow::Result<MoveReport> {
        let (mut report, leftovers) = move_files(from, to, files, remove_root, true, progress)?;
        report.left_behind = leftovers.clear();
        Ok(report)
    }

    /// As between two disks: nothing can be renamed from one folder to the other.
    fn other_disk(from: &Path) -> impl Fn(&Path, &Path) -> std::io::Result<()> + '_ {
        move |a, b| {
            if a.starts_with(from) != b.starts_with(from) {
                Err(std::io::ErrorKind::CrossesDevices.into())
            } else {
                std::fs::rename(a, b)
            }
        }
    }

    #[test]
    fn on_the_same_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("old/Torrent"), dir.path().join("new/Torrent"));
        let files = paths(&["a.bin", "sub/b.bin", "sub/deep/c.bin", "not-yet.bin"]);
        write(&from.join("a.bin"), b"aaaa");
        write(&from.join("sub/b.bin"), b"bb");
        write(&from.join("sub/deep/c.bin"), b"c");
        let progress = MoveProgress::default();

        let report = moved(&from, &to, &files, true, &progress).unwrap();
        assert_eq!((report.moved_files, report.moved_bytes, report.copied, report.found_files), (3, 7, false, 0));
        assert_eq!(std::fs::read(to.join("sub/deep/c.bin")).unwrap(), b"c");
        assert_eq!(std::fs::read(to.join("a.bin")).unwrap(), b"aaaa");
        assert!(!to.join("not-yet.bin").exists());
        assert!(!from.exists(), "the torrent's own folder, left empty, is removed");
        assert!(dir.path().join("old").exists(), "and nothing above it");
        assert_eq!(progress.moved_bytes.load(Ordering::Relaxed), 7);
        assert_eq!(progress.total_bytes.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn what_is_not_the_torrents_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("downloads"), dir.path().join("elsewhere"));
        write(&from.join("film.mkv"), b"film");
        write(&from.join("notes.txt"), b"mine");
        write(&from.join("sub/b.bin"), b"bb");
        write(&from.join("sub/mine.txt"), b"mine too");
        moved(&from, &to, &paths(&["film.mkv", "sub/b.bin"]), false, &MoveProgress::default()).unwrap();
        assert!(to.join("film.mkv").exists() && to.join("sub/b.bin").exists());
        assert_eq!(std::fs::read(from.join("notes.txt")).unwrap(), b"mine");
        assert_eq!(std::fs::read(from.join("sub/mine.txt")).unwrap(), b"mine too");

        // A folder that is not the torrent's own stays even when it is left empty.
        let (alone, there) = (dir.path().join("alone"), dir.path().join("there"));
        write(&alone.join("one.bin"), b"1");
        moved(&alone, &there, &paths(&["one.bin"]), false, &MoveProgress::default()).unwrap();
        assert!(alone.exists());
    }

    #[test]
    fn to_another_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("old"), dir.path().join("new"));
        // Data, then a long stretch of nothing, then data, then nothing to the end.
        let mut big = vec![7u8; COPY_BUF + 123];
        big.extend(vec![0u8; 3 * COPY_BUF]);
        big.extend(b"the end of what is there");
        big.extend(vec![0u8; COPY_BUF / 2]);
        write(&from.join("big.bin"), &big);
        write(&from.join("sub/small.bin"), b"small");
        write(&from.join("empty.bin"), b"");
        let files = paths(&["big.bin", "sub/small.bin", "empty.bin"]);
        let progress = MoveProgress::default();

        let (mut report, leftovers) = move_files_by(&from, &to, &files, true, false, &progress, other_disk(&from)).unwrap();
        // The copies are whole, and the originals are there until they are cleared away.
        assert_eq!(std::fs::read(to.join("sub/small.bin")).unwrap(), b"small");
        assert!(from.join("big.bin").exists() && from.join("sub/small.bin").exists());
        report.left_behind = leftovers.clear();
        assert!(report.copied && report.left_behind.is_empty());
        assert_eq!((report.moved_files, report.moved_bytes), (3, big.len() as u64 + 5));
        assert_eq!(std::fs::read(to.join("big.bin")).unwrap(), big, "the same bytes, holes and all");
        assert_eq!(std::fs::read(to.join("sub/small.bin")).unwrap(), b"small");
        assert_eq!(std::fs::read(to.join("empty.bin")).unwrap(), b"");
        assert!(!from.exists());
        assert!(!unfinished(&to.join("big.bin")).exists());
        assert_eq!(progress.moved_bytes.load(Ordering::Relaxed), big.len() as u64 + 5);
    }

    #[test]
    fn nothing_is_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("old"), dir.path().join("new"));
        write(&from.join("a.bin"), b"ours");
        write(&from.join("b.bin"), b"ours too");
        write(&to.join("b.bin"), b"somebody's");
        let err = moved(&from, &to, &paths(&["a.bin", "b.bin"]), true, &MoveProgress::default()).unwrap_err();
        assert!(err.to_string().contains("is there already"), "{err:#}");
        assert_eq!(std::fs::read(from.join("a.bin")).unwrap(), b"ours", "nothing was moved");
        assert!(!to.join("a.bin").exists());
        assert_eq!(std::fs::read(to.join("b.bin")).unwrap(), b"somebody's");

        // The same folder, and a folder that is one of the files, are no place to move to.
        assert!(moved(&from, &from, &paths(&["a.bin"]), true, &MoveProgress::default()).is_err());
        assert!(moved(&from, &from.join("a.bin/inside"), &paths(&["a.bin"]), true, &MoveProgress::default()).is_err());
        // A folder inside the torrent's own is one.
        moved(&from, &from.join("inside"), &paths(&["a.bin"]), false, &MoveProgress::default()).unwrap();
        assert!(from.join("inside/a.bin").exists());
    }

    #[test]
    fn files_moved_by_hand_before() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("old"), dir.path().join("new"));
        write(&to.join("a.bin"), b"moved by hand");
        write(&to.join("sub/b.bin"), b"this one too");
        write(&from.join("c.bin"), b"left behind");
        // Whose they are nobody has said: nothing is moved, and it is said how many there are.
        let files = paths(&["a.bin", "sub/b.bin", "c.bin"]);
        let err = move_files(&from, &to, &files, true, false, &MoveProgress::default()).unwrap_err();
        assert_eq!(err.downcast_ref::<FoundFiles>(), Some(&FoundFiles(2)));
        assert!(from.join("c.bin").exists() && !to.join("c.bin").exists());
        // Said to be the torrent's: taken, and the rest moved to them.
        let report = moved(&from, &to, &paths(&["a.bin", "sub/b.bin", "c.bin"]), true, &MoveProgress::default()).unwrap();
        assert_eq!((report.found_files, report.moved_files), (2, 1));
        assert_eq!(std::fs::read(to.join("a.bin")).unwrap(), b"moved by hand");
        assert_eq!(std::fs::read(to.join("c.bin")).unwrap(), b"left behind");
    }

    #[test]
    fn a_move_that_fails_is_undone() {
        // Renames: the third file cannot go where a file stands in its folder's place.
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("old"), dir.path().join("new"));
        write(&from.join("a.bin"), b"a");
        write(&from.join("sub/b.bin"), b"b");
        write(&from.join("blocked/c.bin"), b"c");
        write(&to.join("blocked"), b"a file, not a folder");
        let files = paths(&["a.bin", "sub/b.bin", "blocked/c.bin"]);
        let progress = MoveProgress::default();
        moved(&from, &to, &files, true, &progress).unwrap_err();
        for (file, bytes) in [("a.bin", b"a"), ("sub/b.bin", b"b"), ("blocked/c.bin", b"c")] {
            assert_eq!(std::fs::read(from.join(file)).unwrap(), bytes, "{file} is back");
        }
        assert!(!to.join("a.bin").exists() && !to.join("sub").exists());
        assert_eq!(progress.moved_bytes.load(Ordering::Relaxed), 0);

        // Copies: the same, and the originals were never touched.
        let (from, to) = (dir.path().join("old"), dir.path().join("far"));
        write(&to.join("blocked"), b"a file, not a folder");
        move_files_by(&from, &to, &files, true, false, &MoveProgress::default(), other_disk(&from)).unwrap_err();
        assert_eq!(std::fs::read(from.join("sub/b.bin")).unwrap(), b"b");
        assert!(!to.join("a.bin").exists() && !to.join("sub").exists());
        assert!(to.join("blocked").exists(), "what was there before stays");
    }

    #[test]
    fn called_off() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("old"), dir.path().join("new"));
        write(&from.join("a.bin"), &vec![1u8; 3 * COPY_BUF]);
        write(&from.join("b.bin"), b"b");
        let files = paths(&["a.bin", "b.bin"]);
        let progress = MoveProgress::default();
        // Called off when the first megabyte has gone over.
        let err = move_files_by(&from, &to, &files, true, false, &progress, |a, b| {
            if a.starts_with(&from) != b.starts_with(&from) {
                progress.cancel();
                Err(std::io::ErrorKind::CrossesDevices.into())
            } else {
                std::fs::rename(a, b)
            }
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("called off"), "{err:#}");
        assert_eq!(std::fs::read(from.join("a.bin")).unwrap().len(), 3 * COPY_BUF);
        assert!(from.join("b.bin").exists());
        assert!(!to.exists(), "nothing is left at the new place: {:?}", std::fs::read_dir(&to).map(|d| d.count()));
    }
}
