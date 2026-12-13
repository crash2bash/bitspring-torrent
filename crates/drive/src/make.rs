//! Making a torrent of a file or a folder that is on the disk.
//!
//! The core's `make` says what a torrent is made of and hashes what it is fed; here
//! the folder is gone through and the files are read. Every file under the folder is
//! one of the torrent's, by the name it has, in the order of their names: but not
//! what is only a way to somewhere else (a link is not followed, and what it leads to
//! is somebody else's to give out), and not what is hidden, unless that is asked for.
//!
//! A folder may be written to by others while it is read. Every file is opened from
//! the folder that was named and down, each name on the way under the folder that is
//! open before it, and none of them gone through if it is a link: a link put in the
//! place of a file, or of a folder on the way to one, between the listing and the
//! reading, stops the making, and nothing of where it led is in any torrent.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

use torrent_core::{
    hash,
    make::{Maker, Plan},
    metainfo::{Limits, Metainfo},
};

use crate::disk::{Made, hashed_elsewhere, hasher_threads};

/// So much is read at a time by a thread that hashes what it reads, and whoever
/// asked for the torrent is told how far it is no oftener than for so much.
const AT_ONCE: usize = 1 << 20;
/// So much of the files is held at the most, read and not hashed yet.
const IN_THE_AIR: usize = 64 << 20;
/// How long a piece's hash is waited for before whoever asked for the torrent is
/// asked whether to go on.
const ASKED_EVERY: Duration = Duration::from_millis(50);

/// How a torrent is to be made, beyond what is in the files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Making {
    /// Bytes in a piece: a power of two and no less than 16 KiB, or nought for it to be
    /// chosen by how much there is.
    pub piece_length: u32,
    /// Peers are to be looked for at its trackers and nowhere else.
    pub private: bool,
    /// A word some trackers have put in, to make their copy a torrent of its own.
    pub source: Option<String>,
    /// Trackers in tiers, in the order to try them.
    pub trackers: Vec<Vec<String>>,
    /// Web servers that have the files.
    pub web_seeds: Vec<String>,
    pub comment: Option<String>,
    pub created_by: Option<String>,
    /// Seconds since 1970.
    pub creation_date: Option<i64>,
    /// Files and folders whose names begin with a dot are taken as well: they are what
    /// programs leave about for themselves, and are left out unless this is said.
    pub hidden: bool,
    /// A torrent of the second version only (BEP 52): each file with a tree of hashes
    /// of its own, so that the same file is the same in every torrent it is in, and a
    /// wrong block is known for what it is. Those that know the first version alone
    /// cannot read it.
    pub second_version: bool,
    /// A torrent of both versions at once, which those that know either can read:
    /// the same files said both ways, and filler in the list of the first version so
    /// that a piece is the same bytes by both. Whatever `second_version` says.
    pub both_versions: bool,
}

/// Makes a torrent of the file or folder at `path`: the bytes of its file, and the
/// torrent as it is read from them.
///
/// `progress` is told how many bytes have been hashed, of how many, a megabyte at a
/// time, and says whether to go on. It is asked so with as many as it last heard of
/// too, where a disk or those that hash are waited for.
///
/// This reads all of the files: not for a thread that has anything else to do. It
/// reads, and the pieces are hashed by the threads that hash pieces for every torrent
/// there is, several at once; where pieces are longer than 32 MiB, by this one, and
/// by this one the blocks of a torrent of the second version, or of both.
pub fn make(path: &Path, making: Making, progress: impl FnMut(u64, u64) -> bool) -> io::Result<(Vec<u8>, Metainfo)> {
    let trees = making.second_version || making.both_versions;
    let (mut maker, found, single_file) = begun(path, making)?;
    let way = if single_file { None } else { Some(Way::from(path)?) };
    let mut reading = Reading { path, found: &found, way, next: 0, open: None };
    // The files with nothing in them that come first, or are all there is.
    reading.settle()?;
    let mut told = Told { progress, size: maker.size(), last: 0, asked: Instant::now() };
    // As many pieces as may be read and not hashed yet: those that hash have twice
    // as many as they are to take from, and no more is held than a disk reads ahead.
    let ahead = (IN_THE_AIR / maker.piece_length() as usize).min(2 * hasher_threads());
    // One of the second version is hashed a block at a time into the trees of its
    // files, which is done where the files are fed; and so one of both.
    match ahead < 2 || trees {
        true => here(&mut maker, &mut reading, &mut told)?,
        false => elsewhere(&mut maker, &mut reading, &mut told, ahead)?,
    }
    maker.finish().map_err(bad)
}

/// What a torrent of the file or folder at `path` is begun with: its files found,
/// none of them read, and whether it is the one file.
fn begun(path: &Path, making: Making) -> io::Result<(Maker, Vec<Found>, bool)> {
    let name = path.file_name().and_then(|name| name.to_str());
    let name = name.ok_or_else(|| bad(format!("{} has no name a torrent can have", path.display())))?.to_owned();
    // What was named is what is meant, link or not; what is under it is another matter.
    let single_file = fs::metadata(path)?.is_file();
    let limits = Limits::default();
    let found = match single_file {
        true => vec![Found { parts: vec![name.clone()], length: fs::metadata(path)?.len() }],
        false => listed(path, making.hidden, limits.max_files)?,
    };
    let plan = Plan {
        name,
        files: found.iter().map(|found| (found.parts.clone(), found.length)).collect(),
        single_file,
        second_version: making.second_version,
        both_versions: making.both_versions,
        piece_length: making.piece_length,
        private: making.private,
        source: making.source,
        trackers: making.trackers,
        web_seeds: making.web_seeds,
        comment: making.comment,
        created_by: making.created_by,
        creation_date: making.creation_date,
    };
    Ok((Maker::new(plan, &limits).map_err(bad)?, found, single_file))
}

/// What there is to make a torrent of at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measured {
    /// What the torrent would go by: the name of the file, or of the folder.
    pub name: String,
    /// Bytes in all of its files.
    pub size: u64,
    /// How many files.
    pub files: usize,
    /// Bytes in a piece: as was said, or as it would be chosen by how much there is.
    pub piece_length: u32,
}

/// What there is to make a torrent of at `path`, a file or a folder, were it made so
/// ([`make`]): found, and none of it read. What cannot be made a torrent of is said
/// here as it would be there, by its names and by how much there is; that a file of
/// it cannot be opened is found by the making, when it is opened, as that it has
/// changed is. It is begun as the making is, which is room for as many hashes as
/// there would be pieces: a few thousand where the length of a piece is left to be
/// chosen, and no more in any case than a torrent may have.
pub fn measure(path: &Path, making: &Making) -> io::Result<Measured> {
    let (maker, found, _) = begun(path, making.clone())?;
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_owned();
    let size = found.iter().map(|found| found.length).sum();
    Ok(Measured { name, size, files: found.len(), piece_length: maker.piece_length() })
}

fn bad(what: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.to_string())
}

/// Whoever asked for the torrent: told how far the making is, and asked whether to
/// go on with it.
struct Told<P> {
    progress: P,
    size: u64,
    /// How much was hashed when it was last told, and when that was.
    last: u64,
    asked: Instant,
}

impl<P: FnMut(u64, u64) -> bool> Told<P> {
    /// With `fed` bytes hashed: told when that is a megabyte more than it last heard
    /// of, or all there is, or `anyway`.
    fn go_on(&mut self, fed: u64, anyway: bool) -> io::Result<()> {
        if !anyway && fed != self.size && fed - self.last < AT_ONCE as u64 {
            return Ok(());
        }
        (self.last, self.asked) = (fed, Instant::now());
        match (self.progress)(fed, self.size) {
            true => Ok(()),
            false => Err(io::Error::new(io::ErrorKind::Interrupted, "making the torrent was called off")),
        }
    }

    /// Nothing more is hashed, and something was waited for: asked whether to go on,
    /// if it was not for some time.
    fn waited(&mut self, fed: u64) -> io::Result<()> {
        match self.asked.elapsed() >= ASKED_EVERY {
            true => self.go_on(fed, true),
            false => Ok(()),
        }
    }
}

/// The files are read and hashed by this thread, a megabyte at a time: where pieces
/// are so long that two of them are more than is held at once.
fn here<P>(maker: &mut Maker, reading: &mut Reading, told: &mut Told<P>) -> io::Result<()>
where
    P: FnMut(u64, u64) -> bool,
{
    let mut buffer = vec![0; AT_ONCE];
    while maker.fed() < maker.size() {
        let want = buffer.len().min(usize::try_from(maker.size() - maker.fed()).unwrap_or(usize::MAX));
        reading.fill(&mut buffer[..want])?;
        maker.feed(&buffer[..want]).map_err(bad)?;
        told.go_on(maker.fed(), false)?;
    }
    Ok(())
}

/// The files are read by this thread, a piece at a time and in their order, which is
/// the order a disk gives them fastest in, and every piece is hashed by the threads
/// that hash pieces for every torrent there is: `ahead` of them at the most read and
/// not hashed yet. They are done in whatever order, and the torrent has their hashes
/// in the order of the pieces.
fn elsewhere<P>(maker: &mut Maker, reading: &mut Reading, told: &mut Told<P>, ahead: usize) -> io::Result<()>
where
    P: FnMut(u64, u64) -> bool,
{
    let (size, piece_length) = (maker.size(), u64::from(maker.piece_length()));
    let (found_out, found) = mpsc::channel::<Made>();
    // Those hashed before one that comes before them, and which piece is waited for.
    let (mut done, mut next) = (BTreeMap::new(), 0u32);
    // One piece more is hashed: what it was read into, for the next to be read into.
    // Waited for, or only if there is one already.
    let mut hashed = |wait: bool| -> io::Result<Option<Vec<u8>>> {
        let nobody = || io::Error::other("nobody hashes any more");
        let (piece, hash, bytes) = loop {
            match (wait, found.recv_timeout(if wait { ASKED_EVERY } else { Duration::ZERO })) {
                (_, Ok(made)) => break made,
                (_, Err(mpsc::RecvTimeoutError::Disconnected)) => return Err(nobody()),
                // Those that hash may have much to hash before it, of other
                // torrents: whoever asked may call it off meanwhile.
                (true, Err(mpsc::RecvTimeoutError::Timeout)) => told.go_on(maker.fed(), true)?,
                // And while a disk is waited for, which may be as long.
                (false, Err(mpsc::RecvTimeoutError::Timeout)) => {
                    told.waited(maker.fed())?;
                    return Ok(None);
                }
            }
        };
        done.insert(piece, hash);
        while let Some(hash) = done.remove(&next) {
            maker.hashed(hash).map_err(bad)?;
            next += 1;
            told.go_on(maker.fed(), false)?;
        }
        Ok(Some(bytes))
    };
    let mut spare: Vec<Vec<u8>> = Vec::new();
    let (mut waiting, mut piece, mut at) = (0, 0u32, 0u64);
    while at < size {
        while waiting >= ahead {
            spare.extend(hashed(true)?);
            waiting -= 1;
        }
        let length = (size - at).min(piece_length);
        let mut bytes = spare.pop().unwrap_or_default();
        bytes.resize(length as usize, 0);
        // A megabyte at a time, and what is hashed meanwhile heard of between: a long
        // piece is long in the reading, on a slow disk, and whoever asked is not left
        // without a word for that long, nor unable to call it off.
        for part in bytes.chunks_mut(AT_ONCE) {
            reading.fill(part)?;
            while let Some(back) = hashed(false)? {
                spare.push(back);
                waiting -= 1;
            }
        }
        // By this thread, where there is none to do it: and heard of as the others are.
        if let Err(bytes) = hashed_elsewhere(piece, bytes, &found_out) {
            let _ = found_out.send((piece, hash::sha1(&bytes), bytes));
        }
        (waiting, piece, at) = (waiting + 1, piece + 1, at + length);
    }
    for _ in 0..waiting {
        hashed(true)?;
    }
    Ok(())
}

/// The files a torrent is made of, as the one run of bytes its pieces are cut from.
struct Reading<'a> {
    /// What was named: the file, or the folder the files are under.
    path: &'a Path,
    found: &'a [Found],
    /// The folders gone by on the way to a file, where it is a folder that was named.
    way: Option<Way>,
    /// Which of the files is opened next.
    next: usize,
    /// The file that is being read: how much of it is yet to be read, how long it was
    /// when it was listed, and where it is.
    open: Option<(File, u64, u64, PathBuf)>,
}

impl Reading<'_> {
    /// Goes on to the file that has the byte that comes next, if any has. One that is
    /// read to where it was listed to end is to end there, and still: the lengths are
    /// in the torrent, and one that is wrong puts every file after it in the wrong
    /// place. So with one that has nothing in it.
    fn settle(&mut self) -> io::Result<()> {
        loop {
            match &self.open {
                Some((_, left, _, _)) if *left > 0 => return Ok(()),
                Some((file, _, length, at)) => {
                    if file.metadata()?.len() != *length {
                        return Err(changed(at));
                    }
                    self.open = None;
                }
                None => {
                    let Some(Found { parts, length }) = self.found.get(self.next) else {
                        return Ok(());
                    };
                    self.next += 1;
                    let (at, file) = match &mut self.way {
                        Some(way) => {
                            let at = parts.iter().fold(self.path.to_owned(), |at, part| at.join(part));
                            let file = way.file(parts, &at)?;
                            (at, file)
                        }
                        None => (self.path.to_owned(), File::open(self.path)?),
                    };
                    self.open = Some((file, *length, *length, at));
                }
            }
        }
    }

    /// Fills `into` with the bytes that come next, from as many files as it takes.
    fn fill(&mut self, mut into: &mut [u8]) -> io::Result<()> {
        while !into.is_empty() {
            self.settle()?;
            let Some((file, left, _, at)) = &mut self.open else {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "no more of the files to read"));
            };
            let want = into.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
            let read = file.read(&mut into[..want])?;
            if read == 0 {
                return Err(changed(at));
            }
            *left -= read as u64;
            into = &mut std::mem::take(&mut into)[read..];
        }
        self.settle()
    }
}

/// A file that was found under a folder: where it is in it, and how long it is.
struct Found {
    parts: Vec<String>,
    length: u64,
}

fn changed(at: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("{} changed while it was read", at.display()))
}

/// The way from the folder that was named to the file being read: the folders on it,
/// open, each of them opened under the one before it by the name it has there, and
/// as itself. A name is gone through by nobody: whoever can write to the folder says
/// where a name leads, and may say otherwise between the listing and the reading.
#[cfg(unix)]
struct Way {
    root: File,
    folders: Vec<(String, File)>,
}

#[cfg(unix)]
impl Way {
    /// What was named is what is meant, link or not; what is under it is another matter.
    fn from(folder: &Path) -> io::Result<Way> {
        Ok(Way { root: File::open(folder)?, folders: Vec::new() })
    }

    /// Opens a file under the folder, by the names that lead to it from there. The
    /// folders that the file before it was in are open still, as far as they are
    /// this one's as well.
    fn file(&mut self, parts: &[String], at: &Path) -> io::Result<File> {
        let Some((name, folders)) = parts.split_last() else { return Err(changed(at)) };
        let same = self.folders.iter().zip(folders).take_while(|((open, _), folder)| open == *folder).count();
        self.folders.truncate(same);
        for folder in &folders[same..] {
            let under = self.folders.last().map_or(&self.root, |(_, open)| open);
            let next = beneath(under, folder, true, at)?;
            self.folders.push((folder.clone(), next));
        }
        let under = self.folders.last().map_or(&self.root, |(_, open)| open);
        let file = beneath(under, name, false, at)?;
        // Not a folder, nor a pipe or the like, put where the file was.
        if !file.metadata()?.is_file() {
            return Err(changed(at));
        }
        Ok(file)
    }
}

/// Opens what a folder that is open has under a name: that itself, and never what a
/// link there leads to.
#[cfg(unix)]
fn beneath(under: &File, name: &str, folder: bool, at: &Path) -> io::Result<File> {
    use rustix::{
        fs::{Mode, OFlags, openat},
        io::Errno,
    };
    // Not waited for, should it be a pipe by now, which nobody may ever write to.
    let kind = if folder { OFlags::DIRECTORY } else { OFlags::NONBLOCK };
    match openat(under, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | kind, Mode::empty()) {
        Ok(open) => Ok(File::from(open)),
        // A link, or no folder where there was one, or nothing at all.
        Err(Errno::LOOP | Errno::MLINK | Errno::NOTDIR | Errno::NOENT) => Err(changed(at)),
        Err(error) => Err(error.into()),
    }
}

/// Where a file cannot be opened under a folder that is open: every folder on the way
/// to it is looked at for being a folder and no link, and the file is opened as
/// itself and looked at for being a file. Between the looking and the opening a
/// folder may yet be made a link of, which is not caught here.
#[cfg(windows)]
struct Way {
    root: std::path::PathBuf,
}

#[cfg(windows)]
impl Way {
    fn from(folder: &Path) -> io::Result<Way> {
        Ok(Way { root: folder.to_owned() })
    }

    fn file(&mut self, parts: &[String], at: &Path) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        let Some((name, folders)) = parts.split_last() else { return Err(changed(at)) };
        let mut under = self.root.clone();
        for folder in folders {
            under.push(folder);
            let is_one = |is: fs::Metadata| is.is_dir() && !is.file_type().is_symlink();
            if !fs::symlink_metadata(&under).is_ok_and(is_one) {
                return Err(changed(at));
            }
        }
        under.push(name);
        // What is there is opened, and not what it leads to (FILE_FLAG_OPEN_REPARSE_POINT).
        let file = fs::OpenOptions::new().read(true).custom_flags(0x0020_0000).open(&under)?;
        if !file.metadata()?.is_file() {
            return Err(changed(at));
        }
        Ok(file)
    }
}

/// The files under a folder, each by where it is in it and how long it is, in the order
/// of their names. No more than `most`: a torrent of more is not read by anybody.
///
/// It is gone through by its names, which may lead elsewhere by the time they are
/// gone by: what is found so is names and lengths and no more, and no file is read
/// but by [`Way`], which is led nowhere.
fn listed(folder: &Path, hidden: bool, most: usize) -> io::Result<Vec<Found>> {
    let mut files = Vec::new();
    let mut to_go = vec![(folder.to_owned(), Vec::<String>::new())];
    while let Some((at, parts)) = to_go.pop() {
        for entry in fs::read_dir(&at)? {
            let entry = entry?;
            let name = entry.file_name();
            // Of the entry itself, and not of what it may lead to.
            let kind = entry.file_type()?;
            // What is left out is left out whatever it is called: only what goes in
            // the torrent needs a name that can be written in one.
            let left_out = name.as_encoded_bytes().first() == Some(&b'.') && !hidden;
            if left_out || !(kind.is_dir() || kind.is_file()) {
                continue;
            }
            let Some(name) = name.to_str() else {
                let what = format!("{} has a name that cannot be written in a torrent", entry.path().display());
                return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
            };
            let mut parts = parts.clone();
            parts.push(name.to_owned());
            if kind.is_dir() {
                to_go.push((entry.path(), parts));
            } else if kind.is_file() {
                if files.len() >= most {
                    let what = format!("more than {most} files, which is more than a torrent is read with");
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
                }
                files.push(Found { parts, length: entry.metadata()?.len() });
            }
        }
    }
    // The same torrent of the same folder, whatever order the disk gives its names in.
    files.sort_by(|one, other| one.parts.cmp(&other.parts));
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use torrent_core::{hash, merkle, metainfo::Version};

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("torrent-drive-make-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn what_a_torrent_would_be_made_of_is_measured_with_none_of_it_read() {
        let dir = scratch("measure");
        let source = dir.join("things");
        fs::create_dir_all(source.join("in")).unwrap();
        fs::write(source.join("a.bin"), vec![1u8; 70_000]).unwrap();
        fs::write(source.join("in/b.bin"), vec![2u8; 30_000]).unwrap();
        fs::write(source.join(".left-about"), vec![3u8; 500]).unwrap();
        // As it would be made, however it is to be: with what is left about or
        // without, and of both versions, with their filler, which is no file.
        for making in [
            Making::default(),
            Making { hidden: true, ..Making::default() },
            Making { piece_length: 1 << 15, both_versions: true, ..Making::default() },
        ] {
            let measured = measure(&source, &making).unwrap();
            let (_, made) = make(&source, making.clone(), |_, _| true).unwrap();
            let files: Vec<u64> = made.info.files.iter().filter(|file| !file.padding).map(|file| file.length).collect();
            let like = Measured {
                name: "things".to_owned(),
                size: files.iter().sum(),
                files: files.len(),
                piece_length: made.info.piece_length,
            };
            assert_eq!(measured, like);
            assert_eq!(measured.size, if making.hidden { 100_500 } else { 100_000 });
        }
        // A file is measured as the one file it is; and what is not there, not at all.
        let one = measure(&source.join("a.bin"), &Making::default()).unwrap();
        assert_eq!((one.name.as_str(), one.size, one.files), ("a.bin", 70_000, 1));
        assert!(measure(&dir.join("nothing"), &Making::default()).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    /// How fast a torrent is made: `cargo test --release -p torrent-drive --lib
    /// how_fast_a_torrent -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement: half a gibibyte written and read"]
    fn how_fast_a_torrent_is_made() {
        use std::io::Write;
        let dir = scratch("how-fast");
        let much: usize = 512 << 20;
        let megabyte: Vec<u8> = (0..1usize << 20).map(|at| (at * 31 % 251) as u8).collect();
        let mut file = File::create(dir.join("much.bin")).unwrap();
        for _ in 0..much >> 20 {
            file.write_all(&megabyte).unwrap();
        }
        drop(file);
        for (piece_length, second_version, both_versions) in
            [(1 << 18, false, false), (1 << 22, false, false), (1 << 22, true, false), (1 << 22, false, true)]
        {
            let making = Making { piece_length, second_version, both_versions, ..Making::default() };
            let began = std::time::Instant::now();
            let (_, torrent) = make(&dir.join("much.bin"), making, |_, _| true).unwrap();
            let took = began.elapsed();
            let pieces = torrent.info.piece_count();
            let fast = (much >> 20) as f64 / took.as_secs_f64();
            let of = match (second_version, both_versions) {
                (_, true) => " of both versions",
                (true, _) => " of the second version",
                _ => "",
            };
            println!("{pieces} pieces of {} KiB{of} in {took:.2?}: {fast:.0} MiB a second", piece_length >> 10);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn whoever_asked_is_told_a_megabyte_at_a_time_and_of_all_of_it_and_when_something_was_waited_for() {
        let (megabyte, size) = (AT_ONCE as u64, 3 * AT_ONCE as u64 + 5);
        let mut heard = Vec::new();
        let mut told = Told {
            progress: |done: u64, of: u64| {
                heard.push((done, of));
                done != 7
            },
            size,
            last: 0,
            asked: Instant::now(),
        };
        // Not of less than a megabyte more than it last heard of, but of the last.
        for fed in [100, megabyte - 1, megabyte, megabyte + 5, 2 * megabyte + 4, 2 * megabyte + megabyte / 2, size] {
            told.go_on(fed, false).unwrap();
        }
        // Of as much again when it is to be asked anyway; and when something was
        // waited for, not sooner than some time after it was last asked.
        told.go_on(size, true).unwrap();
        told.waited(size).unwrap();
        told.asked = Instant::now().checked_sub(ASKED_EVERY).unwrap();
        told.waited(size).unwrap();
        // One that says not to go on is taken at its word.
        assert_eq!(told.go_on(7, true).unwrap_err().kind(), io::ErrorKind::Interrupted);
        let all = [megabyte, 2 * megabyte + 4, size, size, size, 7].map(|done| (done, size));
        assert_eq!(heard, all);
    }

    #[test]
    fn pieces_hashed_by_other_threads_make_the_torrent_that_one_thread_makes_of_them() {
        let dir = scratch("threads");
        let folder = dir.join("much");
        fs::create_dir_all(&folder).unwrap();
        let content = |length: usize, seed: usize| (0..length).map(|at| (at * seed % 251) as u8).collect::<Vec<u8>>();
        // Files that end where no piece does, and some with nothing in them: first,
        // between the others, and last.
        let files = [
            ("0 nothing", Vec::new()),
            ("a.bin", content(1_500_001, 3)),
            ("b.bin", content(16_384, 5)),
            ("c nothing", Vec::new()),
            ("d.bin", content(2_000_003, 7)),
            ("e.bin", content(9, 11)),
            ("z nothing", Vec::new()),
        ];
        for (name, bytes) in &files {
            fs::write(folder.join(name), bytes).unwrap();
        }
        let all: Vec<u8> = files.iter().flat_map(|(_, bytes)| bytes.iter().copied()).collect();
        let size = all.len() as u64;
        // Short pieces go to the threads that hash, many at once; of pieces so long
        // that two are more than is held, the one there is here is hashed by this thread.
        for piece_length in [1usize << 14, 1 << 18, 1 << 26] {
            let mut told = Vec::new();
            let making = Making { piece_length: piece_length as u32, ..Making::default() };
            let (file, torrent) = make(&folder, making, |done, of| {
                told.push((done, of));
                true
            })
            .unwrap();
            assert_eq!(Metainfo::from_bytes(&file, &Limits::default()).unwrap(), torrent);
            let lengths: Vec<u64> = torrent.info.files.iter().map(|file| file.length).collect();
            assert_eq!(lengths, files.iter().map(|(_, bytes)| bytes.len() as u64).collect::<Vec<u64>>());
            let hashes: Vec<u8> = all.chunks(piece_length).flat_map(|piece| hash::sha1(piece).0).collect();
            assert_eq!(torrent.info.v1_pieces.as_deref(), Some(&hashes[..]), "pieces of {piece_length}");
            // Told of more each time, or of as much where something was waited for,
            // and of all of it at the last.
            assert_eq!(told.last(), Some(&(size, size)));
            assert!(told.len() >= 3 && told.windows(2).all(|pair| pair[0].0 <= pair[1].0), "{told:?}");
            // Called off when some of it is hashed, it stops there.
            let mut asked = 0;
            let making = Making { piece_length: piece_length as u32, ..Making::default() };
            let called_off = make(&folder, making, |_, _| {
                asked += 1;
                asked < 2
            });
            assert_eq!((called_off.unwrap_err().kind(), asked), (io::ErrorKind::Interrupted, 2));
        }

        // A file that is not as long as it was when it was listed stops the making,
        // whether it is shorter or longer, has nothing in it or was to have nothing.
        let listed = |lengths: [u64; 3]| {
            let names = ["a.bin", "b.bin", "c nothing"];
            let found: Vec<Found> = names
                .iter()
                .zip(lengths)
                .map(|(name, length)| Found { parts: vec![name.to_string()], length })
                .collect();
            let size: u64 = lengths.iter().sum();
            let mut reading =
                Reading { path: &folder, found: &found, way: Some(Way::from(&folder).unwrap()), next: 0, open: None };
            let mut into = vec![0; size as usize];
            reading.settle().and_then(|()| reading.fill(&mut into)).map(|()| into)
        };
        assert_eq!(listed([1_500_001, 16_384, 0]).unwrap(), all[..1_516_385]);
        for wrong in [[1_500_002, 16_384, 0], [1_500_000, 16_384, 0], [1_500_001, 16_383, 0], [1_500_001, 16_384, 1]] {
            let stopped = listed(wrong).unwrap_err();
            assert!(stopped.to_string().contains("changed"), "{wrong:?}: {stopped}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_is_made_a_torrent_of_by_the_names_of_its_files_and_what_is_in_them() {
        let dir = scratch("folder");
        let folder = dir.join("things");
        let put = |name: &str, bytes: &[u8]| {
            let at = folder.join(name);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, bytes).unwrap();
        };
        let content =
            |length: usize, seed: u8| (0..length).map(|at| (at as u8).wrapping_mul(seed)).collect::<Vec<u8>>();
        let (b, a, c) = (content(20_000, 3), content(30_000, 5), content(7, 7));
        put("b.bin", &b);
        put("sub/a.bin", &a);
        put("sub/deeper/c", &c);
        put("empty", &[]);
        put(".hidden", b"left about");
        put(".git/config", b"somebody's own");
        fs::create_dir_all(folder.join("nothing in it")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("elsewhere"), folder.join("a way out")).unwrap();
        fs::write(dir.join("elsewhere"), b"not of the torrent").unwrap();

        let mut told = Vec::new();
        let making = Making { piece_length: 16_384, comment: Some("of things".to_owned()), ..Making::default() };
        let (file, torrent) = make(&folder, making.clone(), |done, of| {
            told.push((done, of));
            true
        })
        .unwrap();
        assert_eq!(Metainfo::from_bytes(&file, &Limits::default()).unwrap(), torrent);
        let files: Vec<(String, u64)> =
            torrent.info.files.iter().map(|file| (file.path.join("/"), file.length)).collect();
        let named = |name: &str, length: u64| (name.to_owned(), length);
        assert_eq!(
            files,
            [named("b.bin", 20_000), named("empty", 0), named("sub/a.bin", 30_000), named("sub/deeper/c", 7)]
        );
        let all = [&b[..], &a[..], &c[..]].concat();
        let hashes: Vec<u8> = all.chunks(16_384).flat_map(|piece| hash::sha1(piece).0).collect();
        assert_eq!(torrent.info.v1_pieces.as_deref(), Some(&hashes[..]));
        assert_eq!((torrent.info.name.as_str(), torrent.comment.as_deref()), ("things", Some("of things")));
        assert_eq!(told.last(), Some(&(50_007, 50_007)));

        // Of the second version: the same files by the same names, each with the
        // root of the tree of its own blocks, and the pieces of the one that is
        // more than a piece beside the description.
        let second = Making { second_version: true, ..making.clone() };
        let (written, of_trees) = make(&folder, second, |_, _| true).unwrap();
        assert_eq!(Metainfo::from_bytes(&written, &Limits::default()).unwrap(), of_trees);
        let root = |bytes: &[u8]| (!bytes.is_empty()).then(|| merkle::file_root(&merkle::leaves_of(bytes)));
        let read: Vec<_> = of_trees.info.files.iter().map(|file| (file.path.join("/"), file.pieces_root)).collect();
        let named = |name: &str, bytes: &[u8]| (name.to_owned(), root(bytes));
        assert_eq!(read, [named("b.bin", &b), named("empty", &[]), named("sub/a.bin", &a), named("sub/deeper/c", &c)]);
        assert_eq!((of_trees.info.version, of_trees.info.v1_pieces.is_none()), (Version::V2, true));
        assert_eq!((of_trees.info.piece_count(), of_trees.info.v2_pieces.as_ref().map(Vec::len)), (5, Some(5)));

        // Of both versions: the list of the first with filler after each file that
        // does not end a piece but the last, the trees of the second, and the pieces
        // of the first as the files and the filler end to end make them.
        let both = Making { both_versions: true, ..making.clone() };
        let (written, of_both) = make(&folder, both, |_, _| true).unwrap();
        assert_eq!(Metainfo::from_bytes(&written, &Limits::default()).unwrap(), of_both);
        let listed: Vec<_> = of_both.info.files.iter().map(|file| (file.path.join("/"), file.padding)).collect();
        let listed: Vec<(&str, bool)> = listed.iter().map(|(name, filler)| (name.as_str(), *filler)).collect();
        let expected =
            [("b.bin", false), (".pad/12768", true), ("empty", false), ("sub/a.bin", false), (".pad/2768", true)];
        assert_eq!((&listed[..5], listed[5]), (&expected[..], ("sub/deeper/c", false)));
        let end_to_end = [&b[..], &[0; 12_768][..], &a[..], &[0; 2_768][..], &c[..]].concat();
        let hashes: Vec<u8> = end_to_end.chunks(16_384).flat_map(|piece| hash::sha1(piece).0).collect();
        assert_eq!((of_both.info.version, of_both.info.v1_pieces.as_deref()), (Version::Hybrid, Some(&hashes[..])));
        let roots: Vec<_> =
            of_both.info.files.iter().filter(|file| !file.padding).map(|file| file.pieces_root).collect();
        assert_eq!(roots, read.iter().map(|(_, root)| *root).collect::<Vec<_>>());

        // What is hidden as well, if that is asked for; and the same torrent every time.
        let with_hidden = Making { hidden: true, ..making.clone() };
        let (_, torrent) = make(&folder, with_hidden, |_, _| true).unwrap();
        let names: Vec<String> = torrent.info.files.iter().map(|file| file.path.join("/")).collect();
        assert_eq!(names, [".git/config", ".hidden", "b.bin", "empty", "sub/a.bin", "sub/deeper/c"]);
        assert_eq!(make(&folder, making.clone(), |_, _| true).unwrap().0, file);

        // A link put where a file was, after the folder was gone through, is not gone
        // through; nor is one put where a folder on the way to a file was, though by
        // its name the file is there still; nor is a pipe waited on.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let parts = |path: &str| path.split('/').map(str::to_owned).collect::<Vec<_>>();
            let open = |path: &str| Way::from(&folder).unwrap().file(&parts(path), &folder.join(path));
            let refused =
                |path: &str| open(path).map(|_| ()).map_err(|error| error.kind()) == Err(io::ErrorKind::InvalidInput);
            assert!(open("b.bin").is_ok() && open("sub/deeper/c").is_ok());
            for put_aside in ["b.bin", "sub", "sub/deeper"] {
                fs::rename(folder.join(put_aside), dir.join("kept")).unwrap();
                symlink(dir.join("kept"), folder.join(put_aside)).unwrap();
                assert!(fs::read(folder.join("b.bin")).is_ok() && fs::read(folder.join("sub/deeper/c")).is_ok());
                assert_eq!(
                    (refused("b.bin"), refused("sub/a.bin"), refused("sub/deeper/c")),
                    (put_aside == "b.bin", put_aside == "sub", put_aside != "b.bin"),
                    "{put_aside}"
                );
                fs::remove_file(folder.join(put_aside)).unwrap();
                fs::rename(dir.join("kept"), folder.join(put_aside)).unwrap();
            }
            // One way holds the folders it has gone by open, and a file after another
            // in the same folder is opened under the same.
            let mut way = Way::from(&folder).unwrap();
            assert!(
                way.file(&parts("sub/a.bin"), &folder).is_ok() && way.file(&parts("sub/deeper/c"), &folder).is_ok()
            );
            assert!(way.file(&parts("b.bin"), &folder).is_ok() && way.folders.is_empty());
            assert!(refused("sub") && refused("none such") && refused("b.bin/under a file"));
            let piped = std::process::Command::new("mkfifo").arg(folder.join("pipe")).status();
            if piped.is_ok_and(|made| made.success()) {
                assert!(refused("pipe"));
                fs::remove_file(folder.join("pipe")).unwrap();
            }
        }

        // One file is a torrent of that file, by its name.
        let (_, one) = make(&folder.join("sub/a.bin"), making.clone(), |_, _| true).unwrap();
        assert!(one.info.single_file && one.info.name == "a.bin" && one.info.files[0].length == 30_000);
        // Called off, it stops; and a folder with nothing in it is no torrent.
        let called_off = make(&folder, making.clone(), |_, _| false).unwrap_err();
        assert_eq!(called_off.kind(), io::ErrorKind::Interrupted);
        let nothing = make(&folder.join("nothing in it"), making, |_, _| true).unwrap_err();
        assert_eq!(nothing.kind(), io::ErrorKind::InvalidInput);
        fs::remove_dir_all(dir).unwrap();
    }
}
