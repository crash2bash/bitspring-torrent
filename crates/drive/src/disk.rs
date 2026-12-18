//! The disk: where pieces are written and read back for peers, on a thread of its own,
//! and the journal of what has been written.
//!
//! A piece is in memory, block by block, until all of it has come. It is hashed there,
//! on one of a few threads that do nothing else and are every torrent's, and written in
//! one go if it is right: nothing is ever read back from the disk to be checked. What is
//! written is then written down, in a journal beside the torrent, once the files
//! themselves are safely on the disk: after a crash the journal is believed, and nothing
//! is checked again.
//!
//! Everything but the hashing goes through the one thread in the order it was asked, a
//! piece that is hashed coming to it when it is: so a block read for a peer is never read
//! before the piece it is of has been written, which is asked when it is known to be right.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use tokio::sync::oneshot;
use torrent_core::{
    BLOCK, Bitfield, Layout, hash,
    ids::{Sha1Digest, Sha256Digest},
    metainfo::{self, Info},
    picker::PeerKey,
    torrent::Checked,
    wire::{BlockRequest, HashRequest},
};

use crate::{
    limit::{Behind, DISK_BEHIND},
    storage,
};

/// A block as it came from a peer: the message it came in, and where in it the block is.
/// Kept as it came, so that a block is not copied until its piece is put together to be
/// written.
pub(crate) struct Held {
    pub frame: Vec<u8>,
    pub at: usize,
}

impl Held {
    pub fn bytes(&self) -> &[u8] {
        &self.frame[self.at..]
    }
}

/// Something for the disk to do.
pub(crate) enum Job {
    /// Hash a piece all of whose blocks are here, in order, and keep them.
    Check { piece: u32, blocks: Vec<Held> },
    /// A piece that was hashed elsewhere, and what is wrong with it, if anything: to
    /// be kept as one that was hashed here is. Nobody but the disk asks this of itself.
    Hashed { piece: u32, blocks: Vec<Held>, wrong: Option<Checked> },
    /// The piece that was checked is wrong in these blocks and no others: let go of
    /// them, and keep the rest until they have come again ([`Job::Mended`]).
    Keep { piece: u32, but: Vec<u32> },
    /// The blocks that came again of a piece the rest of which was kept, each where
    /// it is in the piece: hash it of those and what was kept, and keep it.
    Mended { piece: u32, blocks: Vec<Option<Held>> },
    /// The piece that was checked is right: write it.
    Save { piece: u32 },
    /// The piece that was checked is wrong, or wanted no more: let go of it,
    /// remembering if asked what each block was, to tell later which of them were wrong.
    Discard { piece: u32, remember: bool },
    /// Read a block a peer asked for.
    Read { peer: PeerKey, request: BlockRequest },
    /// Read these pieces, which are here, and hash every block of them: a peer asked
    /// for hashes of blocks, which nobody keeps.
    Leaves { peer: PeerKey, request: HashRequest, pieces: Range<u32> },
    /// Which files are wanted has changed: `apart` says of each whether it is not.
    /// `answer` hears when what was kept apart of those wanted now is in them.
    Choose { apart: Vec<bool>, answer: oneshot::Sender<Result<(), String>> },
    /// The torrent's files are to be kept in another folder from now on, and those
    /// there are, taken there. [`Done::Moved`] says how it went.
    /// `carried` is how far it has come, for whoever asks meanwhile.
    Move { to: PathBuf, answer: oneshot::Sender<Result<Vec<PathBuf>, String>>, carried: Arc<Carried> },
    /// Read bytes of a piece that is here for whoever reads a file of the torrent, and
    /// give them to it: asked after the piece was asked to be written, never before.
    Give { piece: u32, begin: u32, length: u32, answer: oneshot::Sender<io::Result<Vec<u8>>> },
}

/// What reading all of a torrent's files against its hashes came to: what is here, and
/// how that is other than what was written down as here before the reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Somebody asked for it (`Handle::recheck`); else it is how the torrent was begun
    /// ([`Start::Check`]).
    pub asked: bool,
    /// When it was done.
    pub finished: SystemTime,
    /// How long the reading took.
    pub took: Duration,
    /// Bytes held against the hashes, of files wanted or not: those of every piece
    /// that could be read whole, right or not. All of the torrent's, but for the
    /// pieces with a byte in a file that is not there or is cut short.
    pub hashed: u64,
    pub pieces: u32,
    /// Pieces that are here and whole.
    pub good: u32,
    /// Pieces that were written down as here and are not: spoiled, or gone with their
    /// file. Those of them that are wanted are fetched again.
    pub lost: u32,
    pub lost_bytes: u64,
    /// Pieces that are here and whole and were not written down as here: a file put
    /// where the torrent's files go, by somebody else. All that is here, of a torrent
    /// nothing was written down of.
    pub found: u32,
    pub found_bytes: u64,
    /// The files that lost something, by their numbers in the torrent, and how many
    /// bytes of each are in the pieces that were lost: more than were spoiled, a piece
    /// being lost whole.
    pub lost_files: Vec<(usize, u64)>,
}

impl Check {
    fn of(info: &Info, before: &Bitfield, have: &Bitfield, hashed: u64, took: Duration) -> Check {
        let layout = &info.layout;
        let bytes =
            |pieces: &mut dyn Iterator<Item = u32>| pieces.map(|piece| u64::from(layout.piece_len(piece))).sum();
        let lost = || before.ones().filter(|piece| !have.get(*piece));
        let found = || have.ones().filter(|piece| !before.get(*piece));
        let mut lost_in: BTreeMap<usize, u64> = BTreeMap::new();
        for piece in lost() {
            for slice in layout.slices(piece, 0, layout.piece_len(piece)) {
                // Filler between files is nobody's to miss.
                if info.files.get(slice.file).is_some_and(|file| !file.padding) {
                    *lost_in.entry(slice.file).or_default() += u64::from(slice.length);
                }
            }
        }
        Check {
            asked: false,
            finished: SystemTime::now(),
            took,
            hashed,
            pieces: have.len(),
            good: have.count(),
            lost: lost().count() as u32,
            lost_bytes: bytes(&mut lost()),
            found: found().count() as u32,
            found_bytes: bytes(&mut found()),
            lost_files: lost_in.into_iter().collect(),
        }
    }
}

/// Something the disk did.
pub(crate) enum Done {
    Checked {
        piece: u32,
        result: Checked,
    },
    Read {
        peer: PeerKey,
        request: BlockRequest,
        data: Vec<u8>,
    },
    /// The hashes of the blocks of the pieces that were to be read for a peer, in
    /// their order; or none, where a piece is not on the disk what the torrent says
    /// it is, and its blocks' hashes would prove nothing to anybody.
    Leaves {
        peer: PeerKey,
        request: HashRequest,
        leaves: Option<Vec<Sha256Digest>>,
    },
    /// The files are being read to find what of the torrent is here: so many pieces
    /// have been, of so many.
    Checking {
        done: u32,
        of: u32,
    },
    /// The torrent's files were taken to another folder, or were not and are where
    /// they were: `answer` is to hear which, once whoever has the torrent knows. Of
    /// those that were, the ones that could not be taken away from where they were.
    Moved {
        to: PathBuf,
        result: Result<Vec<PathBuf>, String>,
        answer: oneshot::Sender<Result<Vec<PathBuf>, String>>,
    },
    /// The disk would not: nothing more is to be asked of it.
    Failed(String),
    /// The disk could not begin on what it was asked, there being no thread to be
    /// had for it: nothing more is to be asked of it. This is said on the thread of
    /// whoever asked, which may be one that is not to wait for anything.
    Unbegun(String),
}

/// Why a torrent's files were not taken to another folder.
enum NotMoved {
    /// And every one of them is where it was.
    Refused(io::Error),
    /// And nothing more can be made of them as they are: what was written could not
    /// be made safe, or they could not all be put back, and are some in the one
    /// folder and some in the other.
    Failed(io::Error),
}

/// How a file came to be in another folder.
#[derive(Clone, Copy)]
enum Gone {
    /// It was given a second name, there.
    Named,
    /// It was written anew, there.
    Anew,
    /// It was given the new name in place of the old.
    Renamed,
}

/// How far a move of a torrent's files has come.
#[derive(Debug, Default)]
pub(crate) struct Carried {
    /// The bytes of the files that are where they are to be.
    pub done: AtomicU64,
    /// Of how many: all of the files there are to take, however each is taken.
    pub of: AtomicU64,
    /// Whoever asked for it would have it given up: the files stay where they were.
    pub off: AtomicBool,
}

/// What is said of a move that was given up.
const GIVEN_UP: &str = "the move was given up";
/// What a move is refused with where the disk it is to go to has not the room: so
/// many bytes are to be written there, this, and the room there is.
const NO_ROOM: &str = " bytes are to be written there, and there is room for ";

/// Of a move that was refused ([`crate::Handle::move_to`]), what it would take on the
/// disk it was to go to and what that disk has, bytes, where it was refused for that.
pub fn no_room(why: &str) -> Option<(u64, u64)> {
    let (before, room) = why.split_once(NO_ROOM)?;
    let needed = before.rsplit(' ').next()?.parse().ok()?;
    Some((needed, room.trim().parse().ok()?))
}

/// How a file is given a second name, and how one name in place of another where no
/// file can have two: neither ever in the place of something that is there. And how
/// much room there is on the disk a folder is on, and in how much at a time it is
/// given out, if the system says.
struct How<'a> {
    link: &'a dyn Fn(&Path, &Path) -> io::Result<()>,
    rename: &'a dyn Fn(&Path, &Path) -> io::Result<()>,
    room: &'a dyn Fn(&Path) -> Option<(u64, u64)>,
}

impl How<'_> {
    /// As the system does it.
    const SYSTEM: How<'static> = How { link: &|old, new| fs::hard_link(old, new), rename: &renamed, room: &room_at };
}

/// How many bytes can be written on the disk a folder is on, by one who is nobody in
/// particular; nothing where the system has no way to be asked that is here.
fn room_at(folder: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        let said = rustix::fs::statvfs(folder).ok()?;
        Some((said.f_bavail.saturating_mul(said.f_frsize), said.f_frsize))
    }
    #[cfg(windows)]
    {
        crate::windows::room(folder)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = folder;
        None
    }
}

/// How much of a disk a file takes: what is empty in it takes none, where the system
/// says how much is not. A small file that is said to take nothing is kept among the
/// names, as some disks keep them, and takes what it is long. On a disk that gives
/// itself out `unit` bytes at a time it takes whole ones of those: a byte takes one.
fn on_disk(path: &Path, unit: u64) -> u64 {
    if let Some((storage, within)) = storage::through(path) {
        let is = storage.length(&within).ok().flatten().unwrap_or(0);
        return is.div_ceil(unit.max(1)).saturating_mul(unit.max(1));
    }
    let Ok(is) = fs::metadata(path) else { return 0 };
    #[cfg(unix)]
    let taken = {
        const AMONG_THE_NAMES: u64 = 4096;
        match std::os::unix::fs::MetadataExt::blocks(&is).saturating_mul(512) {
            0 if is.len() <= AMONG_THE_NAMES => is.len(),
            taken => is.len().min(taken),
        }
    };
    // The same of a file on Windows, which is asked of it open: one that will not
    // open takes what it is long.
    #[cfg(windows)]
    let taken = {
        const AMONG_THE_NAMES: u64 = 4096;
        match File::open(path).ok().and_then(|file| crate::windows::taken(&file)) {
            Some((0, _)) if is.len() <= AMONG_THE_NAMES => is.len(),
            Some((taken, _)) => is.len().min(taken),
            None => is.len(),
        }
    };
    #[cfg(not(any(unix, windows)))]
    let taken = is.len();
    taken.div_ceil(unit.max(1)).saturating_mul(unit.max(1))
}

/// Takes one file to where it is to be: by a second name, or written anew where the
/// disk is another, or by the new name in place of the old where no file has two.
/// Before one is written anew `room` is asked whether there is room for it, and
/// `written` is how many bytes of it are there.
fn taken(
    old: &Path,
    new: &Path,
    how: &How<'_>,
    room: &mut dyn FnMut() -> io::Result<()>,
    written: &AtomicU64,
    off: &AtomicBool,
) -> io::Result<Gone> {
    use io::ErrorKind::{AlreadyExists, CrossesDevices, Unsupported};
    let mut anew = || room().and_then(|()| anew(old, new, written, off)).map(|_| Gone::Anew);
    match (how.link)(old, new) {
        Ok(()) => Ok(Gone::Named),
        // Something came to be there since it was looked at: it is not ours.
        Err(error) if error.kind() == AlreadyExists => Err(error),
        Err(error) if error.kind() == CrossesDevices => anew(),
        // A disk that gives a file no second name.
        Err(_) => match (how.rename)(old, new) {
            Ok(()) => Ok(Gone::Renamed),
            Err(error) if matches!(error.kind(), CrossesDevices | Unsupported) => anew(),
            Err(error) => Err(error),
        },
    }
}

/// Gives a file another name in place of the one it has, and never the name of
/// something that is there: asked of the system as one thing. Where it cannot be
/// asked so it is not done at all (`Unsupported`), looking first and renaming after
/// being no way to be sure: the file is written anew instead.
fn renamed(old: &Path, new: &Path) -> io::Result<()> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        use rustix::{
            fs::{CWD, RenameFlags, renameat_with},
            io::Errno,
        };
        match renameat_with(CWD, old, CWD, new, RenameFlags::NOREPLACE) {
            Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => Err(io::ErrorKind::Unsupported.into()),
            done => Ok(done?),
        }
    }
    #[cfg(windows)]
    {
        crate::windows::renamed(old, new)
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android", windows)))]
    {
        let _ = (old, new);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// How much of a file is read at once when it is written anew.
const ANEW_AT_ONCE: usize = 1 << 20;
/// What is nothing but zeros for so long, in a file written anew, is not written.
const EMPTY_FOR: usize = 64 * 1024;
/// How much of what is read is looked at at a time, to see whether it is anything.
const LOOKED_AT: usize = 4096;

/// The system does not say where there is something in a file, or what it says is
/// not to be gone by.
struct Unsaid;

/// Where, from `at` on, there next is something in a file that the disk keeps what
/// is empty of as nothing, or that there is nothing more to its end: asked of the
/// system, which knows without reading it. The file is left there to be read from.
fn something_from(file: &File, at: u64) -> Result<Option<u64>, Unsaid> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    match rustix::fs::seek(file, rustix::fs::SeekFrom::Data(at)) {
        Ok(there) if there >= at => Ok(Some(there)),
        Err(rustix::io::Errno::NXIO) => Ok(None),
        _ => Err(Unsaid),
    }
    #[cfg(windows)]
    match crate::windows::something_from(file, at) {
        Some(Some(there)) => {
            let mut left = file;
            left.seek(SeekFrom::Start(there)).map(|_| Some(there)).map_err(|_| Unsaid)
        }
        Some(None) => Ok(None),
        None => Err(Unsaid),
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android", windows)))]
    {
        let _ = (file, at);
        Err(Unsaid)
    }
}

/// Whether a disk keeps some of a file as nothing: it takes less than it is long.
fn has_what_is_empty(file: &File) -> bool {
    #[cfg(unix)]
    {
        let taken = |is: &fs::Metadata| std::os::unix::fs::MetadataExt::blocks(is).saturating_mul(512);
        file.metadata().is_ok_and(|is| taken(&is) < is.len())
    }
    #[cfg(windows)]
    {
        crate::windows::taken(file).is_some_and(|(taken, long)| taken < long)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        false
    }
}

/// Leaves so much of a file that is being written as nothing, the next of it being
/// at `next`: passed over if it is long, and written as the zeros it is if not. How
/// many were written is what is given.
fn left_empty(into: &mut File, empty: u64, next: u64) -> io::Result<u64> {
    static NOTHING: [u8; EMPTY_FOR] = [0; EMPTY_FOR];
    match usize::try_from(empty) {
        Ok(0) => Ok(0),
        Ok(short) if short < EMPTY_FOR => into.write_all(&NOTHING[..short]).map(|()| empty),
        _ => into.seek(SeekFrom::Start(next)).map(|_| 0),
    }
}

/// Writes what is in one file into another that has nothing in it. What is nothing
/// but zeros for long enough is not written but passed over, wherever in the file it
/// lies, and reads as zeros all the same: so a file with half of it still to come
/// takes no more of the new disk than it did of the old. It is looked at 4 KiB at a
/// time, as disks keep it: long enough is 64 KiB of those that are nothing at all.
/// Nor is it read, where the disk it is on keeps it as nothing and the system says
/// where that is, but for what of it a reading that began at something runs on
/// into: so such a file is little longer in the writing than what is in it. `written` is told of
/// every byte that is there, written or not; how many were written is what is given.
/// It is given up when `off` says so, between one reading and the next.
fn copied(mut from: &File, into: &mut File, written: &AtomicU64, off: &AtomicBool) -> io::Result<u64> {
    let mut read = vec![0; ANEW_AT_ONCE];
    let mut put = 0u64;
    // How far into the file this has come, and how much just before that is nothing
    // and has been neither written nor passed over yet.
    let (mut at, mut empty) = (0u64, 0u64);
    let mut asked = has_what_is_empty(from);
    loop {
        if off.load(Ordering::Relaxed) {
            return Err(io::Error::other(GIVEN_UP));
        }
        if asked {
            // With nothing more to its end there is nothing more to read, and it
            // is not read: the file was left where it was, not at its end.
            let (there, more) = match something_from(from, at) {
                Ok(Some(there)) => (there, true),
                Ok(None) => (from.metadata()?.len().max(at), false),
                Err(Unsaid) => {
                    asked = false;
                    (from.seek(SeekFrom::Start(at))?, true)
                }
            };
            empty += there - at;
            written.fetch_add(there - at, Ordering::Release);
            at = there;
            if !more {
                break;
            }
        }
        // As much as there is room for, or all there is.
        let mut length = 0;
        while length < read.len() {
            match from.read(&mut read[length..]) {
                Ok(0) => break,
                Ok(more) => length += more,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        if length == 0 {
            break;
        }
        // What is something is written as one, with whatever short nothing lies in
        // it; a long nothing ends it, and is counted on into the next reading.
        let (mut begun, mut ends) = (None, 0);
        for (nth, part) in read[..length].chunks(LOOKED_AT).enumerate() {
            let begins = nth * LOOKED_AT;
            if part.iter().all(|byte| *byte == 0) {
                empty += part.len() as u64;
                continue;
            }
            if begun.is_none() || empty >= EMPTY_FOR as u64 {
                if let Some(begun) = begun {
                    into.write_all(&read[begun..ends])?;
                    put += (ends - begun) as u64;
                }
                put += left_empty(into, empty, at + begins as u64)?;
                begun = Some(begins);
            }
            (empty, ends) = (0, begins + part.len());
        }
        if let Some(begun) = begun {
            into.write_all(&read[begun..ends])?;
            put += (ends - begun) as u64;
        }
        at += length as u64;
        written.fetch_add(length as u64, Ordering::Release);
    }
    // What is empty at its end is its all the same: it is as long as it was.
    if empty > 0 {
        into.set_len(at)?;
    }
    Ok(put)
}

/// Writes a file anew under another name, which nothing has, for whom the old one
/// was for and nobody else, and makes it safe. `written` is told how far it has come;
/// given up when `off` says so, nothing of it is left there.
fn anew(old: &Path, new: &Path, written: &AtomicU64, off: &AtomicBool) -> io::Result<u64> {
    anew_of(File::open(old)?, new, written, off)
}

/// As [`anew`], of a file that is open already: what is written is what that one is,
/// whatever is by its name by now.
fn anew_of(from: File, new: &Path, written: &AtomicU64, off: &AtomicBool) -> io::Result<u64> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut into = options.open(new)?;
    thin(&into);
    let like = |into: &File| match cfg!(unix) {
        true => into.set_permissions(from.metadata()?.permissions()),
        false => Ok(()),
    };
    let done = like(&into).and_then(|()| copied(&from, &mut into, written, off));
    // As long as it was, whatever of it was passed over: or it is not what it was,
    // and the old one is not to be taken away for it.
    let done = done.and_then(|put| match (from.metadata(), into.metadata()) {
        (Ok(was), Ok(is)) if was.len() == is.len() => Ok(put),
        _ => Err(io::Error::other("a file written anew is not as long as it was")),
    });
    let done = done.and_then(|put| into.sync_all().map(|()| put));
    done.map_err(|error| {
        // Half of it there is nothing there; and it is ours, having been made here.
        // If it will not go it is in the way of the next that is tried, and is said.
        drop(into);
        match fs::remove_file(new) {
            Err(left) if left.kind() != io::ErrorKind::NotFound => {
                let what = format!("{error}; and what was written of it could not be taken away: {left}");
                io::Error::new(error.kind(), what)
            }
            _ => error,
        }
    })
}

/// The names in a folder are made safe, where the system has a way to ask for that.
/// A disk that has none, or a folder that may not be opened, is no less used for
/// it; one that says it could not is believed.
fn made_safe(folder: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Ok(folder) = File::open(folder) {
        use io::ErrorKind::{InvalidInput, PermissionDenied, Unsupported};
        match folder.sync_all() {
            Err(error) if !matches!(error.kind(), InvalidInput | PermissionDenied | Unsupported) => return Err(error),
            _ => {}
        }
    }
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

/// The folder a torrent's files are straight in, of those kept in a folder.
fn root(dir: &Path, info: &Info, folder: Folder) -> PathBuf {
    let straight = info.single_file || folder == Folder::Own;
    if straight { dir.to_owned() } else { dir.join(metainfo::sanitise(&info.name)) }
}

/// Whether a part of the way to a file is one to go by: a name, and nothing that
/// leads out of the folder it is in.
fn safe_part(part: &String) -> bool {
    !part.is_empty() && part != "." && part != ".." && !part.contains(['/', '\\', '\0'])
}

/// The names a torrent's files are by, of those that are not by their own: of each,
/// by its number, the way to it from the folder the torrent's files are in. A file
/// that whoever has it gave another name, or put in another folder among them, is
/// the torrent's file still: it is known by what is in it ([`found_again`]), and is
/// read and written where it is, by the name it has.
pub(crate) type Names = BTreeMap<usize, Vec<String>>;

/// Whether a part of the way to a file that was found by another name is one to go
/// by: as [`safe_part`], and one name to the system this is, which a drive is not,
/// nor a device.
fn name_to_go_by(part: &String) -> bool {
    use std::path::Component;
    let mut parts = Path::new(part).components();
    let one_name =
        matches!((parts.next(), parts.next()), (Some(Component::Normal(name)), None) if name == part.as_str());
    // What Windows has no file by: asked of the name as it is, and not of how long
    // a name a torrent may give a file, which is another matter.
    let to_windows = || {
        let in_a_name = |c: char| !c.is_control() && !"<>:\"/\\|?*".contains(c);
        part.chars().all(in_a_name) && !part.ends_with(['.', ' ']) && !metainfo::is_device(part)
    };
    safe_part(part) && one_name && (!cfg!(windows) || to_windows())
}

/// What a file that is not all here yet has after its name, where that is asked for
/// ([`Disk::open_marking`]): so that whoever looks in the folder sees which files are
/// whole, and nothing takes half a file for the file. It is a name the file goes by
/// ([`Names`]), written down with the others, and whatever looks for a torrent's files
/// finds it by that.
pub const UNFINISHED: &str = ".!bst";

/// The longest a name may be for most disks to keep a file by it, in bytes.
const LONGEST_NAME: usize = 255;

/// Whether a file goes by the name of one that is not all here yet.
fn marked(way: &[String]) -> bool {
    way.last().is_some_and(|name| name.len() > UNFINISHED.len() && name.ends_with(UNFINISHED))
}

/// The way to a file with that after its name: none, where no file could be by it.
fn with_mark(way: &[String]) -> Option<Vec<String>> {
    let (name, before) = way.split_last()?;
    let name = format!("{name}{UNFINISHED}");
    let fits = name.len() <= LONGEST_NAME && name_to_go_by(&name);
    fits.then(|| before.iter().cloned().chain([name]).collect())
}

/// And without it.
fn without_mark(way: &[String]) -> Vec<String> {
    let mut way = way.to_vec();
    if let Some(name) = way.last_mut().filter(|name| name.len() > UNFINISHED.len() && name.ends_with(UNFINISHED)) {
        name.truncate(name.len() - UNFINISHED.len());
    }
    way
}

/// A file goes by this from now on: which is nothing written down of it, where it is
/// its own name.
fn goes_by(names: &mut Names, file: usize, way: Vec<String>, own: &[String]) {
    match way == own {
        true => drop(names.remove(&file)),
        false => drop(names.insert(file, way)),
    }
}

/// Whether anything is by a name: a file, or whatever else.
fn is_there(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// A file as it is by another name in the folder it is in.
fn beside(path: &Path, way: &[String]) -> Option<PathBuf> {
    Some(path.with_file_name(way.last()?))
}

/// Gives a file another name in the folder it is in, and never that of something
/// that is there ([`renamed`]). Where the disk cannot be asked for the two as one
/// thing it is looked first and renamed after: it is the torrent's own file under a
/// name of the torrent's making, and writing all of it anew for the sake of a name
/// would be worse than the moment between the two.
fn given_the_name(old: &Path, new: &Path) -> io::Result<()> {
    match renamed(old, new) {
        Err(error) if error.kind() == io::ErrorKind::Unsupported => match is_there(new) {
            true => Err(io::ErrorKind::AlreadyExists.into()),
            false => fs::rename(old, new),
        },
        done => done,
    }
}

/// Writes the names down that files go by, or that none goes by another than its own.
fn names_kept(journal: &Path, names: &Names) -> io::Result<()> {
    match names.is_empty() {
        true => gone_from(&names_path(journal)),
        false => names_to(&names_path(journal), names, None),
    }
}

/// Where they are written down, beside the journal.
pub(crate) fn names_path(journal: &Path) -> PathBuf {
    journal.with_extension("names")
}

/// Where names files were found by are written down, until the files have been read
/// and are known to be the torrent's ([`name`]).
pub(crate) fn found_path(journal: &Path) -> PathBuf {
    journal.with_extension("found")
}

/// Where it is written down what was found and was not the torrent's, when it was
/// read: a file, or a folder. It is not found again.
pub(crate) fn not_path(journal: &Path) -> PathBuf {
    journal.with_extension("not")
}

/// Names as they are written down in a file, and the folder that is said with them:
/// the one files were found in, which is another than the torrent's files were in.
/// Nothing, of a file that is not there. What cannot be made out is not a name.
fn names_in(at: &Path) -> io::Result<Option<(Names, Option<PathBuf>)>> {
    let bytes = match fs::read(at) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let (mut names, mut folder) = (Names::new(), None);
    for entry in bytes.split(|byte| *byte == 0) {
        if let Some(path) = entry.strip_prefix(IN_FOLDER) {
            folder = path_of(path);
            continue;
        }
        let Ok(entry) = std::str::from_utf8(entry) else { continue };
        let mut parts = entry.split('/');
        let Some(Ok(file)) = parts.next().map(str::parse::<usize>) else { continue };
        let way: Vec<String> = parts.map(str::to_owned).collect();
        if !way.is_empty() && way.iter().all(name_to_go_by) {
            names.insert(file, way);
        }
    }
    Ok(Some((names, folder)))
}

/// What is written before the folder files were found in, with their names.
const IN_FOLDER: &[u8] = b"folder:";

/// A path as it is written down, and one that was.
fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec();
    #[cfg(not(unix))]
    return path.to_string_lossy().into_owned().into_bytes();
}

fn path_of(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    return Some(PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes)));
    #[cfg(not(unix))]
    return std::str::from_utf8(bytes).ok().map(PathBuf::from);
}

/// Writes names down in a file, whole or not at all: as the journal is, made and
/// never opened, and put in place of what was there.
fn names_to(at: &Path, names: &Names, folder: Option<&Path>) -> io::Result<()> {
    let mut bytes = Vec::new();
    if let Some(folder) = folder {
        bytes.extend(IN_FOLDER);
        bytes.extend(path_bytes(folder));
        bytes.push(0);
    }
    for (file, way) in names {
        bytes.extend(format!("{file}/{}", way.join("/")).into_bytes());
        bytes.push(0);
    }
    whole_to(at, &bytes)
}

fn whole_to(at: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut fresh = at.to_owned().into_os_string();
    fresh.push("-new");
    let fresh = PathBuf::from(fresh);
    let _ = fs::remove_file(&fresh);
    let mut file = OpenOptions::new().write(true).create_new(true).open(&fresh)?;
    file.write_all(bytes)?;
    file.sync_data()?;
    drop(file);
    fs::rename(&fresh, at)?;
    at.parent().map_or(Ok(()), made_safe)
}

fn gone_from(at: &Path) -> io::Result<()> {
    match fs::remove_file(at) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => at.parent().map_or(Ok(()), made_safe),
    }
}

/// What was found and was not the torrent's ([`not_path`]). That it cannot be read
/// is nothing written down.
fn not_them(journal: &Path) -> Vec<PathBuf> {
    let bytes = fs::read(not_path(journal)).unwrap_or_default();
    bytes.split(|byte| *byte == 0).filter(|said| !said.is_empty()).filter_map(path_of).collect()
}

/// Writes down that these were found and were not the torrent's.
fn never_again(journal: &Path, these: &[PathBuf]) -> io::Result<()> {
    let mut all = not_them(journal);
    all.extend(these.iter().map(|path| real(path)));
    all.sort();
    all.dedup();
    let mut bytes = Vec::new();
    for path in all {
        bytes.extend(path_bytes(&path));
        bytes.push(0);
    }
    whole_to(&not_path(journal), &bytes)
}

/// A file or a folder by the one name the system knows it by, however it was come
/// to: of one that is not there, as the folder it would be in is known.
fn real(path: &Path) -> PathBuf {
    let in_its_folder = || Some(fs::canonicalize(path.parent()?).ok()?.join(path.file_name()?));
    fs::canonicalize(path).ok().or_else(in_its_folder).unwrap_or_else(|| path.to_owned())
}

/// The names written down, if any are. What of them cannot be made out is not a
/// name: the file is looked for by its own. That they could not be read is said,
/// and is not taken for there being none, which would be files taken for gone.
pub(crate) fn names(journal: &Path) -> io::Result<Names> {
    Ok(names_in(&names_path(journal))?.map(|(names, _)| names).unwrap_or_default())
}

/// The names files were found by and have not been read by yet ([`name`]), and the
/// folder they were found in, if it is another than they were kept in.
fn found(journal: &Path) -> io::Result<Option<(Names, Option<PathBuf>)>> {
    names_in(&found_path(journal))
}

/// Writes down the names files were found by, all of them, and the folder they
/// were found in where that is another than they were kept in, which is the one
/// whoever asks keeps them in from now: to be gone by once the files have been
/// read, and are known to be the torrent's. Until then they are gone by only to
/// read: a file found by what two pieces of it are is not known to be all it was,
/// and is not written to, nor taken away as the torrent's. That the torrent's
/// files are to be read is written down with them ([`mark_unread`]).
///
/// Names found for files in a folder that was found, and is not read yet, are of
/// files in that folder still: it is not for them that it is the torrent's.
pub(crate) fn name(journal: &Path, names: &Names, folder: Option<&Path>) -> io::Result<()> {
    if !names.values().all(|way| !way.is_empty() && way.iter().all(name_to_go_by)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a file's name is not one to write to"));
    }
    let folder = match folder {
        Some(folder) => Some(real(folder)),
        None => found(journal)?.and_then(|(_, folder)| folder),
    };
    mark_unread(journal)?;
    names_to(&found_path(journal), names, folder.as_deref())
}

/// What was found of a torrent and is not read yet, for where its files are kept.
enum Pending {
    Nothing,
    /// What is written down is of names no file is by now, or of another folder
    /// than this: there is nothing in it to go by, here.
    Over,
    /// The names to read by; whether this is the folder that was found; and whether
    /// it was read, and was not the torrent's.
    Here {
        by: Names,
        folder: bool,
        refused: bool,
    },
}

/// What was found of a torrent and is not read yet ([`name`]), as it is where its
/// files are kept now, which is for whoever has the torrent to say, and may be
/// somewhere else since: a file that is not by the name it was found by is by
/// the one it was kept by, as far as this knows; and a folder that is not the one
/// that was found is whatever folder it is.
fn pending(dir: &Path, info: &Info, folder: Folder, journal: &Path, kept_by: &Names) -> io::Result<Pending> {
    let Some((found, found_in)) = found(journal)? else { return Ok(Pending::Nothing) };
    let real_dir = real(dir);
    let in_folder = found_in.is_some_and(|found_in| found_in == real_dir);
    let root = root(dir, info, folder);
    let mut by = found.clone();
    let named: BTreeSet<usize> = found.keys().chain(kept_by.keys()).copied().collect();
    for file in named {
        if found.get(&file) == kept_by.get(&file) {
            continue;
        }
        let way = found.get(&file).or_else(|| info.files.get(file).map(|is| &is.path));
        let there = way.is_some_and(|way| {
            let at = way.iter().fold(root.clone(), |path, part| path.join(part));
            storage::file_at(&at).unwrap_or_else(|| fs::symlink_metadata(&at).is_ok_and(|is| is.is_file()))
        });
        if !there {
            match kept_by.get(&file) {
                Some(way) => drop(by.insert(file, way.clone())),
                None => drop(by.remove(&file)),
            }
        }
    }
    if !in_folder && by == *kept_by {
        return Ok(Pending::Over);
    }
    let refused = in_folder && not_them(journal).contains(&real_dir);
    Ok(Pending::Here { by, folder: in_folder, refused })
}

/// What tells a file from another that has taken its name since: how long it is,
/// when it was last written, and which file of its disk it is where that is said.
type Mark = (u64, Option<std::time::SystemTime>, (u64, u64));

/// Whether the journals are kept under the folder a torrent's files are in: asked of
/// the file system and not of the names, which may be spelt two ways for one folder.
/// Not so of a folder that is not there.
fn kept_under(dir: &Path, journal: &Path) -> io::Result<bool> {
    let Some(kept_in) = journal.parent() else { return Ok(false) };
    // What is kept of a torrent is kept by name, and nothing is, in a storage.
    if storage::in_storage(dir) || storage::in_storage(journal) {
        return Ok(storage::in_storage(journal));
    }
    match (fs::canonicalize(kept_in), fs::canonicalize(dir)) {
        (Ok(kept_in), Ok(dir)) => Ok(kept_in.starts_with(dir)),
        (Err(error), _) | (_, Err(error)) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(false),
    }
}

/// Something kept apart: of which piece, in which file, and where it is kept.
type Apart = (u32, usize, PathBuf);

/// What is kept apart in a folder beside a journal, by its names: of which piece, in
/// which file, and where. A name that leads to a folder somewhere else is no folder
/// of ours, and nothing is looked for there.
fn kept_apart(parts: &Path) -> io::Result<(Vec<Apart>, bool)> {
    match fs::symlink_metadata(parts) {
        Ok(there) if there.is_dir() => {}
        Ok(_) => return Ok((Vec::new(), true)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), false)),
        Err(error) => return Err(error),
    }
    let (mut kept, mut else_there) = (Vec::new(), false);
    for entry in fs::read_dir(parts)? {
        let entry = entry?;
        let name = entry.file_name();
        let named = name.to_str().and_then(|name| name.split_once('.'));
        match named.map(|(piece, file)| (piece.parse(), file.parse())) {
            Some((Ok(piece), Ok(file))) => kept.push((piece, file, entry.path())),
            _ => else_there = true,
        }
    }
    Ok((kept, else_there))
}

/// Whether every folder between a folder and a file under it is a folder, and none a
/// name that leads to one somewhere else.
fn under_its_own_folders(dir: &Path, path: &Path) -> bool {
    let Ok(below) = path.strip_prefix(dir) else { return false };
    let mut at = dir.to_owned();
    let mut names = below.components().peekable();
    while let Some(name) = names.next() {
        if names.peek().is_none() {
            break;
        }
        at.push(name);
        if !fs::symlink_metadata(&at).is_ok_and(|there| there.is_dir()) {
            return false;
        }
    }
    true
}

/// Takes away the files of a torrent that are kept in a folder, and the folders
/// that are left with nothing in them: those under the folder, and never the folder.
/// Says which of the files are there still. Before anything that is kept of the
/// torrent beside its journal is taken away: it is what says which files are its.
///
/// A torrent names its files, and a name is no more than that: what is under one
/// may have been there before, and be somebody's. So a file is taken away only if
/// the torrent has something in it: a piece written down as here, which is one that
/// was written there or was read there and found right, and is not kept apart. One
/// of nothing is taken away where there is nothing in it. Any other is left, and
/// said to be there still.
///
/// A file that was never written is not there to take; a folder where a file would
/// be is not the torrent's, and stays with whatever is in it; so does a name that
/// leads somewhere else, which the torrent did not make, with what it leads to; and
/// a file under a folder that is such a name, the folder being whoever's made it
/// so. That
/// is looked at and then acted on, which is two things: whoever can make a link in
/// these folders between the two can have a file of that name taken away elsewhere.
/// Whatever else is in the torrent's folders is somebody's, and a folder with
/// something in it stays.
pub(crate) fn take_away(
    dir: &Path,
    info: &Info,
    journal: &Path,
    id: &[u8; 20],
    folder: Folder,
) -> io::Result<Vec<PathBuf>> {
    // Where a torrent's names could be those of what is kept of torrents, none is
    // gone by: such a torrent was never opened either.
    if kept_under(dir, journal)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "journals are kept inside the folder the torrent's files are in: none of its files is taken away",
        ));
    }
    // What is kept apart is read through a name that leads to a folder somewhere
    // else, where it is one, and is not looked for there by this: so what the
    // torrent has in its files is not known, and none is taken away.
    let parts = journal.with_extension("parts");
    if fs::symlink_metadata(&parts).is_ok_and(|there| !there.is_dir()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "what is kept apart of the torrent is not in a folder of its own: none of its files is taken away",
        ));
    }
    // Files in a folder that was found, and not read since, or read and found not
    // to be the torrent's, are not known to be its files: what is written down is
    // of the files it had, and none is taken away for it. Those that are there are
    // said to be there still.
    let kept_by = names(journal)?;
    if matches!(pending(dir, info, folder, journal, &kept_by)?, Pending::Here { folder: true, .. }) {
        let places = Files::places(dir, info, folder, &kept_by)?;
        let there = |path: &PathBuf| storage::file_at(path).unwrap_or_else(|| fs::symlink_metadata(path).is_ok());
        return Ok(places.into_iter().flatten().filter(there).collect());
    }
    let have = Journal::read(journal, id, info.piece_count());
    let apart: BTreeSet<(u32, usize)> =
        kept_apart(&parts)?.0.into_iter().map(|(piece, file, _)| (piece, file)).collect();
    let mut left = Vec::new();
    // The folder it was added to, as whoever opens the files there is asked for it.
    let under = storage::through(dir).map(|(_, under)| under);
    for (file, path) in Files::places(dir, info, folder, &names(journal)?)?.into_iter().enumerate() {
        let Some(path) = path else { continue };
        let length = info.layout.files().get(file).map_or(0, |extent| extent.length);
        let has = |piece: u32| have.get(piece) && !apart.contains(&(piece, file));
        let has_some = length == 0 || info.layout.pieces_of(file).any(has);
        // In a storage: a file that is there, no longer than the torrent says it is
        // and with something of the torrent's in it, is taken away by whoever opens
        // the files there.
        if let Some((storage, within)) = storage::through(&path) {
            match storage.length(&within) {
                Ok(None) => {}
                Ok(Some(is)) if is <= length && has_some && storage.remove(&within).is_ok() => {
                    // And the folders that leaves with nothing in them: those under
                    // the folder the torrent was added to, and never that one.
                    let mut folder = within.parent();
                    while let Some(empty) =
                        folder.filter(|folder| under.as_deref().is_some_and(|under| under != *folder))
                    {
                        if !under.as_deref().is_some_and(|under| empty.starts_with(under))
                            || storage.remove_empty(empty).is_err()
                        {
                            break;
                        }
                        folder = empty.parent();
                    }
                }
                Ok(Some(_)) | Err(_) => left.push(path),
            }
            continue;
        }
        let there = match fs::symlink_metadata(&path) {
            Ok(there) => there,
            // Not there, or under what is no folder: nothing of the torrent's.
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => continue,
            Err(_) => {
                left.push(path);
                continue;
            }
        };
        // A file, which is all the torrent makes: and no longer than the torrent
        // says it is, which nothing it wrote is.
        let ours = there.is_file() && there.len() <= length && has_some;
        if !ours || !under_its_own_folders(dir, &path) || fs::remove_file(&path).is_err() {
            left.push(path);
            continue;
        }
        // One with something in it is not taken away by this, nor one that is not there.
        let mut folder = path.parent();
        while let Some(empty) = folder.filter(|folder| *folder != dir && folder.starts_with(dir)) {
            if fs::remove_dir(empty).is_err() {
                break;
            }
            folder = empty.parent();
        }
    }
    Ok(left)
}

/// Takes away what was kept apart of a torrent's pieces beside its journal: the
/// files that are named as those are, and the folder if nothing else is in it. A
/// folder that is not there is nothing kept, and one that is a name for another is
/// not gone into.
pub(crate) fn take_parts_away(journal: &Path) -> io::Result<()> {
    let parts = journal.with_extension("parts");
    let (kept, else_there) = kept_apart(&parts)?;
    for (_, _, path) in &kept {
        fs::remove_file(path)?;
    }
    match else_there || fs::symlink_metadata(&parts).is_err() {
        true => Ok(()),
        false => fs::remove_dir(&parts),
    }
}

fn mark(path: &Path) -> io::Result<Mark> {
    let is = fs::symlink_metadata(path)?;
    #[cfg(unix)]
    let which = (std::os::unix::fs::MetadataExt::dev(&is), std::os::unix::fs::MetadataExt::ino(&is));
    // (A disk that has no number for a file has none each time it is asked.)
    #[cfg(windows)]
    let which = crate::windows::which_at(path)?.unwrap_or((0, 0));
    #[cfg(not(any(unix, windows)))]
    let which = (0, 0);
    Ok((is.len(), is.modified().ok(), which))
}

/// Has the disk keep what is not written of a file as nothing, where a disk does
/// not unless it is asked (Windows): or a file written at its end first is filled
/// with zeros up to there before the write comes back, however long that is. A disk
/// that cannot is written to as it can be.
fn thin(file: &File) {
    #[cfg(windows)]
    let _ = crate::windows::sparse(file);
    #[cfg(not(windows))]
    let _ = file;
}

/// Has the disk set aside all a file will be long, in one place where it can, and
/// makes the file that long: a file that grows as its pieces come, in whatever order
/// they do, is in as many places on a disk that turns as there were pieces, and
/// there may be no room for the last of it when it comes. A disk that cannot set
/// room aside has the file made as long as it will be all the same; one that has
/// no room says so now. Nothing, of a file that is as long already.
///
/// On Windows the file is made as long, and not as one whose unwritten parts are
/// nothing: the system keeps the room for it, and fills with zeros all that comes
/// before what is written far into it, when that is written.
fn set_aside(file: &File, length: u64) -> io::Result<()> {
    let is = file.metadata()?.len();
    if is >= length {
        return Ok(());
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        let Ok(to) = libc::off_t::try_from(length) else { return file.set_len(length) };
        // SAFETY: a call that takes numbers, on a file that is open here.
        if unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, to) } == 0 {
            return Ok(());
        }
        let why = io::Error::last_os_error();
        if why.raw_os_error() == Some(libc::ENOSPC) {
            return Err(why);
        }
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::os::fd::AsRawFd;
        let Ok(more) = libc::off_t::try_from(length - is) else { return file.set_len(length) };
        let mut asked = libc::fstore_t {
            fst_flags: libc::F_ALLOCATECONTIG | libc::F_ALLOCATEALL,
            fst_posmode: libc::F_PEOFPOSMODE,
            fst_offset: 0,
            fst_length: more,
            fst_bytesalloc: 0,
        };
        // In one place if there is one, and in as many as it takes if not.
        // SAFETY: the system is given what it asks for and writes only in it.
        let mut done = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut asked) };
        if done == -1 {
            asked.fst_flags = libc::F_ALLOCATEALL;
            // SAFETY: as above.
            done = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut asked) };
        }
        if done == -1 {
            let why = io::Error::last_os_error();
            if why.raw_os_error() == Some(libc::ENOSPC) {
                return Err(why);
            }
        }
    }
    file.set_len(length)
}

/// How often it is said how far the reading of a torrent's files has come.
const TOLD_EVERY: Duration = Duration::from_millis(250);

/// How a torrent's files are taken when it is added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Start {
    /// What the journal says is here is here; with no journal, nothing is.
    #[default]
    Journal,
    /// Whatever is in the files is read and hashed, and the journal written anew: for
    /// files that came from somewhere else.
    Check,
    /// As [`Start::Check`], and not waited for: the torrent is added at once, and its
    /// files are read behind it, with nobody connected until they have been. How far
    /// that has come is said as it goes, and what it came to when it is done; and if
    /// the files cannot be opened, that is said by the torrent, which stands still,
    /// and not by the adding of it.
    CheckInBackground,
}

/// Where in the folder given a torrent of many files has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Folder {
    /// In a folder of the torrent's name there, as a torrent means it: so many
    /// torrents may be given one folder, and none is among another's files.
    #[default]
    Named,
    /// Straight in it: for whoever gives each torrent a folder of its own, by
    /// whatever name, or has its files so from a client that kept them so. A torrent
    /// that is one file has that file in the folder given either way; one that is a
    /// folder with one file in it is a folder, and goes by this as any other.
    Own,
}

/// How often what was written is made safe and written down.
const FLUSH_EVERY: Duration = Duration::from_secs(1);
/// Or after this many pieces, whichever comes first.
const FLUSH_AFTER: usize = 256;
/// How long a disk that is asked nothing keeps the thread that does its work, and its
/// files open. It rests after that, with neither, until it is asked something: a
/// torrent that stands still, as most of many do, costs no thread and no open file.
const REST_AFTER: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(5) };
/// The most files kept open at once.
const MOST_OPEN: usize = 64;

#[cfg(unix)]
fn write_at(file: &File, bytes: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, offset)
}

#[cfg(unix)]
fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, bytes, offset)
}

#[cfg(windows)]
fn write_at(file: &File, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let written = std::os::windows::fs::FileExt::seek_write(file, bytes, offset)?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[written..];
        offset += written as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn read_at(file: &File, mut bytes: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let read = std::os::windows::fs::FileExt::seek_read(file, bytes, offset)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        bytes = &mut bytes[read..];
        offset += read as u64;
    }
    Ok(())
}

/// The files of a torrent under the folder it is kept in.
///
/// One file means one file: a file that is not wanted is not written to, and not made.
/// A piece that holds the end of a wanted file holds the beginning of the next as
/// well, wanted or not, and is not whole without it; what it holds of a file that is
/// not wanted is kept apart, in a folder beside the journal, and read from there when
/// the piece is read. When the file is wanted after all, it is put where it belongs.
struct Files {
    layout: Arc<Layout>,
    /// The folder they are kept in, and where in it.
    dir: PathBuf,
    folder: Folder,
    /// Whoever opens them, where the folder is not reached by name: the one that
    /// did when these were first looked at, and no other for as long as they are
    /// kept here, so that no piece is written half by one and half by another.
    bound: Option<storage::Bound>,
    /// Where each file is; nowhere for the filler between files, which is never written.
    paths: Vec<Option<PathBuf>>,
    /// The names of those that are not by their own, which they keep wherever the
    /// torrent's files are taken.
    names: Names,
    open: HashMap<usize, File>,
    /// Of each file, whether it has been open since the disk was.
    was_open: Vec<bool>,
    /// Of each file, whether its disk has been asked to keep what is not written of
    /// it as nothing ([`thin`]): once, before the first that is written to it, and
    /// not of a file that is only read, which is as whoever has it left it.
    #[cfg(windows)]
    thinned: Vec<bool>,
    /// All a file will be long is set aside for it before the first of it is written
    /// ([`set_aside`]), and of each file, whether that was done since the disk was open.
    whole: bool,
    set_aside: Vec<bool>,
    /// Files written to since they were last made safe.
    dirty: BTreeSet<usize>,
    /// Of each file, whether it is not wanted.
    apart: Vec<bool>,
    /// Where what is kept apart is kept: a file for each piece's part of each file.
    parts: PathBuf,
    /// What is kept there: of which piece, in which file.
    parted: BTreeSet<(u32, usize)>,
    /// The pieces that are here, and of each file, how many of its pieces are not:
    /// as it was when the disk was opened ([`Files::settle`]) and what was written
    /// since ([`Files::came`]).
    had: Bitfield,
    missing: Vec<u32>,
    /// Files that are all here since, and go by the name of one that is not, still
    /// ([`UNFINISHED`]): to be given their own ([`Files::finish`]).
    done: BTreeSet<usize>,
}

impl Files {
    /// Where each file of a torrent is, kept in a folder: by its own name, or by the
    /// one it was found by since ([`Names`]).
    fn places(dir: &Path, info: &Info, folder: Folder, names: &Names) -> io::Result<Vec<Option<PathBuf>>> {
        let root = root(dir, info, folder);
        let mut paths = Vec::with_capacity(info.files.len());
        for (index, file) in info.files.iter().enumerate() {
            if file.padding || file.symlink.is_some() {
                paths.push(None);
                continue;
            }
            // The names were made safe where the torrent was read. A second look costs
            // nothing, and what it guards is every other file on the disk.
            let way = names.get(&index).unwrap_or(&file.path);
            if way.is_empty() || !way.iter().all(safe_part) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "a file's name is not one to write to"));
            }
            paths.push(Some(way.iter().fold(root.clone(), |path, part| path.join(part))));
        }
        if paths.len() != info.layout.files().len() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the torrent's files and its pieces disagree"));
        }
        Ok(paths)
    }

    fn new(dir: &Path, info: &Info, parts: &Path, apart: &[bool], folder: Folder) -> io::Result<Files> {
        let mut files = Files {
            layout: Arc::new(info.layout.clone()),
            dir: dir.to_owned(),
            folder,
            bound: storage::Bound::of(dir),
            paths: Vec::new(),
            names: names(&parts.with_extension("names"))?,
            open: HashMap::new(),
            was_open: Vec::new(),
            #[cfg(windows)]
            thinned: Vec::new(),
            whole: false,
            set_aside: Vec::new(),
            dirty: BTreeSet::new(),
            apart: Vec::new(),
            parts: parts.to_owned(),
            parted: BTreeSet::new(),
            had: Bitfield::new(0),
            missing: Vec::new(),
            done: BTreeSet::new(),
        };
        files.paths = Files::places(dir, info, folder, &files.names)?;
        reached_as_one(dir, &files.paths)?;
        files.apart = files.said_apart(apart);
        files.was_open = vec![false; files.paths.len()];
        files.set_aside = vec![false; files.paths.len()];
        #[cfg(windows)]
        {
            files.thinned = vec![false; files.paths.len()];
        }
        // What was kept apart before: each by its name, if it is as long as it should
        // be. Anything else in the folder is nothing of ours to read.
        // No such folder is nothing kept. One that cannot be read is not that: taken
        // for it, pieces that are here would be written down as gone, and what is
        // kept of them thrown away the next time for being of pieces that are not.
        let kept = match fs::read_dir(parts) {
            Ok(kept) => Some(kept),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        for entry in kept.into_iter().flatten() {
            let entry = entry?;
            let name = entry.file_name();
            let named = name.to_str().and_then(|name| name.split_once('.'));
            let Some((Ok(piece), Ok(file))) = named.map(|(piece, file)| (piece.parse(), file.parse())) else {
                continue;
            };
            let length = files.part_of(piece, file).map(|(_, length)| u64::from(length));
            if length.is_some() && Some(entry.metadata()?.len()) == length {
                files.parted.insert((piece, file));
            }
        }
        Ok(files)
    }

    /// Whoever opens the file at a path, where it is not opened by its name, and
    /// the part of the path it is asked for by.
    fn through(&self, path: &Path) -> Option<(Arc<dyn storage::Storage>, PathBuf)> {
        self.bound.as_ref()?.through(path)
    }

    /// The files are gone by these names from now on.
    fn go_by(&mut self, info: &Info, names: Names) -> io::Result<()> {
        let places = Files::places(&self.dir, info, self.folder, &names)?;
        reached_as_one(&self.dir, &places)?;
        self.paths = places;
        self.names = names;
        self.open.clear();
        self.was_open = vec![false; self.paths.len()];
        self.set_aside = vec![false; self.paths.len()];
        #[cfg(windows)]
        {
            self.thinned = vec![false; self.paths.len()];
        }
        Ok(())
    }

    /// Says of files that were found, now that they have been read, whether they are
    /// the torrent's: by the names they were found by, or in the folder they were
    /// found in. A file is, if every piece that was written down as here and has
    /// bytes in it is here: but for a piece that has bytes in a file that is not
    /// there, which says nothing of this one. So a file that is the torrent's all
    /// but its end, which is of a piece it has with the next file, is not taken for
    /// it, and is not written over there. One that is not the torrent's is not gone
    /// by: it is somebody's, like it as far as was looked, and stays as it is; the
    /// torrent's file is gone, and what it had of it. Where it is the folder that
    /// was found, and a file in it is not the torrent's, the folder is not: nothing
    /// is written down or made there, and it is said ([`NOT_THEM`]) for as long as
    /// the torrent is kept there. What was not the torrent's is written down, and is
    /// not found again.
    ///
    /// A piece that could not be read says nothing either way: that is said, and
    /// what was found is to be read another time.
    #[allow(clippy::too_many_arguments)]
    fn found_to_be(
        &mut self,
        info: &Info,
        journal: &Path,
        before: &Bitfield,
        have: &mut Bitfield,
        by: Names,
        kept_by: Names,
        in_folder: bool,
    ) -> io::Result<()> {
        let layout = self.layout.clone();
        // Whether what a piece has of a file is on the disk to be read: of one that
        // is nothing on a disk, it is all there is of it.
        let bound = self.bound.clone();
        let is_file = |path: &Path| match bound.as_ref().and_then(|bound| bound.through(path)) {
            Some((storage, within)) => storage.length(&within).is_ok_and(|is| is.is_some()),
            None => path.is_file(),
        };
        let there = |files: &Files, piece: u32, file: usize| match files.paths[file].as_deref() {
            Some(path) => files.parted.contains(&(piece, file)) || is_file(path),
            None => true,
        };
        let found: Vec<usize> = (0..self.paths.len())
            .filter(|file| in_folder || by.get(file) != kept_by.get(file))
            .filter(|file| self.paths[*file].as_deref().is_some_and(is_file))
            .collect();
        let (mut wrong, mut bytes) = (Vec::new(), Vec::new());
        for file in found {
            for piece in layout.pieces_of(file) {
                if !before.get(piece) || have.get(piece) {
                    continue;
                }
                let length = layout.piece_len(piece);
                let mut files_of = layout.slices(piece, 0, length).filter(|slice| slice.length > 0);
                if !files_of.all(|slice| there(self, piece, slice.file)) {
                    continue;
                }
                // Read again, to tell what is not the torrent's from what was not read.
                bytes.resize(length as usize, 0);
                match self.read(piece, 0, &mut bytes) {
                    Ok(()) if right_as_read(info, piece, &bytes) => {
                        have.set(piece, true);
                    }
                    Ok(()) => {
                        wrong.push(file);
                        break;
                    }
                    // Not as long as what was written down of it goes.
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                        wrong.push(file);
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if in_folder && !wrong.is_empty() {
            // What was found stays written down: it is by that, and this, that
            // nothing is done in the folder while the torrent is kept there.
            never_again(journal, std::slice::from_ref(&self.dir))?;
            return Err(io::Error::other(NOT_THEM));
        }
        let (mut now, mut not) = (by, Vec::new());
        for file in &wrong {
            not.extend(self.paths[*file].clone());
            match kept_by.get(file) {
                Some(way) => drop(now.insert(*file, way.clone())),
                None => drop(now.remove(file)),
            }
            // What was read of it was read of a file that is not the torrent's.
            for piece in layout.pieces_of(*file) {
                have.set(piece, false);
            }
        }
        if !not.is_empty() {
            never_again(journal, &not)?;
            self.go_by(info, now.clone())?;
        }
        match now.is_empty() {
            true => gone_from(&names_path(journal))?,
            false => names_to(&names_path(journal), &now, None)?,
        }
        gone_from(&found_path(journal))
    }

    /// Goes by the names the files are there by, of those that are not there by the
    /// name written down and are by the other of the two a file may have: its own, and
    /// that of one that is not all here yet ([`UNFINISHED`]). A file is given the one
    /// and then it is written down, or the other way about, and a run may end between
    /// the two: so one written down as not all here is looked for by its own. With
    /// `either`, one by its own is looked for by the other as well, which is for when
    /// the files are read anyway: files left by a torrent that was taken away are
    /// found so, when it is added again.
    fn as_they_are(&mut self, info: &Info, either: bool) -> io::Result<()> {
        // Whoever opens the files of a storage gives none another name.
        if self.bound.is_some() {
            return Ok(());
        }
        let mut names = self.names.clone();
        for (index, path) in self.paths.iter().enumerate() {
            let (Some(path), Some(file)) = (path, info.files.get(index)) else { continue };
            // A file the torrent itself names so is by its own name, whatever that is.
            if marked(&file.path) {
                continue;
            }
            let way = names.get(&index).unwrap_or(&file.path);
            let other = match marked(way) {
                true => Some(without_mark(way)),
                false if either => with_mark(way),
                false => None,
            };
            let Some(other) = other.filter(|_| !is_there(path)) else { continue };
            if beside(path, &other).is_some_and(|other| is_there(&other)) {
                goes_by(&mut names, index, other, &file.path);
            }
        }
        if names != self.names {
            self.go_by(info, names)?;
        }
        Ok(())
    }

    /// Counts what is not here of each file, and with `mark` has every file that is
    /// not all here go by a name that says so ([`UNFINISHED`]); without, and of those
    /// that are all here, by the name it would have had. Those that are there are
    /// given the name, and those that are not are made by it when they are. One that
    /// will not take it, as when something is by that name already, stays as it is.
    ///
    /// That a file is to go by the name is written down before it is given it, and
    /// that it goes by its own, after: whatever happens between, it is written down
    /// as not all here and looked for by both ([`Files::as_they_are`]).
    fn settle(&mut self, info: &Info, journal: &Path, have: &Bitfield, mark: bool) -> io::Result<()> {
        self.had = have.clone();
        let not_here = |file: usize| self.layout.pieces_of(file).filter(|piece| !have.get(*piece)).count() as u32;
        self.missing = (0..self.paths.len()).map(not_here).collect();
        self.done.clear();
        if self.bound.is_some() {
            return Ok(());
        }
        let mut written = names(journal)?;
        let mut names = self.names.clone();
        let (mut to_mark, mut to_clear) = (Vec::new(), Vec::new());
        for (index, path) in self.paths.iter().enumerate() {
            let (Some(path), Some(file)) = (path, info.files.get(index)) else { continue };
            if marked(&file.path) {
                continue;
            }
            let way = names.get(&index).unwrap_or(&file.path);
            match (marked(way), mark && self.missing[index] > 0) {
                (true, false) => to_clear.push((index, path.clone(), without_mark(way))),
                (false, true) => to_mark.extend(with_mark(way).map(|with| (index, path.clone(), with, way.clone()))),
                _ => {}
            }
        }
        if !to_mark.is_empty() {
            for (index, _, with, _) in &to_mark {
                names.insert(*index, with.clone());
            }
            names_kept(journal, &names)?;
            written = names.clone();
        }
        for (index, old, with, was) in to_mark {
            let taken = !is_there(&old) || beside(&old, &with).is_some_and(|new| given_the_name(&old, &new).is_ok());
            if !taken {
                goes_by(&mut names, index, was, &info.files[index].path);
            }
        }
        for (index, old, plain) in to_clear {
            if !is_there(&old) || beside(&old, &plain).is_some_and(|new| given_the_name(&old, &new).is_ok()) {
                goes_by(&mut names, index, plain, &info.files[index].path);
            }
        }
        if names != written {
            names_kept(journal, &names)?;
        }
        if names != self.names {
            self.go_by(info, names)?;
        }
        Ok(())
    }

    /// A piece was written that was not here: and the files that are all here by
    /// it are to be given their own names, if they go by another.
    fn came(&mut self, piece: u32) {
        if piece >= self.had.len() || self.had.get(piece) {
            return;
        }
        self.had.set(piece, true);
        let mut last = None;
        for slice in self.layout.slices(piece, 0, self.layout.piece_len(piece)).filter(|slice| slice.length > 0) {
            if last.replace(slice.file) == Some(slice.file) {
                continue;
            }
            let Some(missing) = self.missing.get_mut(slice.file) else { continue };
            *missing = missing.saturating_sub(1);
            if *missing == 0 && self.names.get(&slice.file).is_some_and(|way| marked(way)) {
                self.done.insert(slice.file);
            }
        }
    }

    /// Gives the files that are all here their own names, of those that went by the
    /// name of one that is not ([`UNFINISHED`]), and writes down that they go by them:
    /// asked when the pieces that made them whole are written down, and not before,
    /// so that a file by its own name is one the journal has all of. One that will
    /// not be renamed, as a file somebody else has open on Windows will not, is tried
    /// again the next time.
    fn finish(&mut self, info: &Info, journal: &Path) -> io::Result<()> {
        if self.done.is_empty() {
            return Ok(());
        }
        let mut names = self.names.clone();
        let mut places = Vec::new();
        for index in std::mem::take(&mut self.done) {
            let (Some(Some(old)), Some(file)) = (self.paths.get(index), info.files.get(index)) else { continue };
            let Some(way) = names.get(&index).filter(|way| marked(way)) else { continue };
            let plain = without_mark(way);
            let Some(new) = beside(old, &plain) else { continue };
            // Not through a file that is open by the name it is to lose.
            self.open.remove(&index);
            if is_there(old) && given_the_name(old, &new).is_err() {
                self.done.insert(index);
                continue;
            }
            goes_by(&mut names, index, plain, &file.path);
            places.push((index, new));
        }
        if places.is_empty() {
            return Ok(());
        }
        // The files are where they are said to be from here on, whether or not that
        // can be written down: if it cannot, the next to open them finds them so.
        for (index, new) in places {
            self.paths[index] = Some(new);
        }
        self.names = names;
        names_kept(journal, &self.names)
    }

    /// Of each file whether it is kept apart, from what was said: one nothing was said
    /// of is wanted, and what is nowhere on the disk anyway is not kept anywhere else.
    fn said_apart(&self, said: &[bool]) -> Vec<bool> {
        (0..self.paths.len()).map(|file| self.paths[file].is_some() && said.get(file) == Some(&true)).collect()
    }

    /// What a piece has of a file: where in the file it begins, and how long it is.
    /// From where the two are, and not by going through the files of the piece, which
    /// may be very many and each be asked about.
    fn part_of(&self, piece: u32, file: usize) -> Option<(u64, u32)> {
        let extent = self.layout.files().get(file)?;
        if piece >= self.layout.piece_count() {
            return None;
        }
        let begins = u64::from(piece) * u64::from(self.layout.piece_length());
        let ends = begins + u64::from(self.layout.piece_len(piece));
        let (from, to) = (begins.max(extent.offset), ends.min(extent.offset + extent.length));
        (from < to).then(|| (from - extent.offset, (to - from) as u32))
    }

    fn part_path(&self, piece: u32, file: usize) -> PathBuf {
        self.parts.join(format!("{piece}.{file}"))
    }

    /// Keeps a piece's part of a file that is not wanted, safe before this returns: a
    /// piece is written down as here only once all of it is.
    fn keep_apart(&mut self, piece: u32, file: usize, bytes: &[u8]) -> io::Result<()> {
        fs::create_dir_all(&self.parts)?;
        let path = self.part_path(piece, file);
        // Made, never opened: whatever is in its place is not written through.
        let _ = fs::remove_file(&path);
        let mut part = OpenOptions::new().write(true).create_new(true).open(&path)?;
        part.write_all(bytes)?;
        part.sync_data()?;
        // And that it is there at all, where a folder can be made safe: it cannot
        // everywhere, and a piece whose part is gone after all is not believed here.
        if let Ok(folder) = File::open(&self.parts) {
            let _ = folder.sync_all();
        }
        self.parted.insert((piece, file));
        Ok(())
    }

    /// Which files are wanted has changed. What was kept apart of one that is wanted
    /// now is put where it belongs, and made safe there before it is let go of here.
    fn choose(&mut self, apart: &[bool]) -> io::Result<()> {
        self.apart = self.said_apart(apart);
        let back: Vec<(u32, usize)> = self.parted.iter().filter(|(_, file)| !self.apart[*file]).copied().collect();
        for (piece, index) in &back {
            let Some((begins, length)) = self.part_of(*piece, *index) else { continue };
            let bytes = fs::read(self.part_path(*piece, *index))?;
            if bytes.len() != length as usize {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "what was kept of a file is not what was kept"));
            }
            if let Some(file) = self.file(*index, true)? {
                write_at(file, &bytes, begins)?;
                self.dirty.insert(*index);
            }
        }
        self.sync()?;
        for (piece, index) in back {
            let _ = fs::remove_file(self.part_path(piece, index));
            self.parted.remove(&(piece, index));
        }
        self.make_empty()
    }

    /// What is kept apart of pieces that are not here is nothing: it goes.
    fn keep_only(&mut self, have: &Bitfield) {
        let gone: Vec<(u32, usize)> = self.parted.iter().filter(|(piece, _)| !have.get(*piece)).copied().collect();
        for (piece, file) in gone {
            let _ = fs::remove_file(self.part_path(piece, file));
            self.parted.remove(&(piece, file));
        }
    }

    /// The file, opened. `None` for filler. A file that is not there is made if `create`.
    fn file(&mut self, index: usize, create: bool) -> io::Result<Option<&File>> {
        let Some(Some(path)) = self.paths.get(index) else { return Ok(None) };
        if !self.open.contains_key(&index) {
            if self.open.len() >= MOST_OPEN {
                // Whatever was written through them stays to be made safe: by the file's
                // name, when the time comes.
                self.open.clear();
            }
            // One that was open before and is not there now was taken away: made
            // anew it would be as long as what is written to it next, and all that
            // was written to it before would be taken for being in it still.
            let was_open = self.was_open.get(index) == Some(&true);
            let make = create && !was_open;
            // By whoever opens the files there, where the folder is not reached by name.
            let through = self.bound.as_ref().and_then(|bound| bound.through(path));
            let both = match &through {
                Some((storage, within)) => storage.open(within, true, make),
                None => {
                    if make && let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    OpenOptions::new().read(true).write(true).create(make).truncate(false).open(path)
                }
            };
            // A file that may only be read can still be given to peers.
            let file = match both {
                Err(error) if !create && error.kind() == io::ErrorKind::PermissionDenied => match &through {
                    Some((storage, within)) => storage.open(within, false, false)?,
                    None => File::open(path)?,
                },
                Err(error) if create && was_open && error.kind() == io::ErrorKind::NotFound => {
                    let why = format!("{FILE_GONE}: {}", path.display());
                    return Err(io::Error::new(io::ErrorKind::NotFound, why));
                }
                other => other?,
            };
            if let Some(was_open) = self.was_open.get_mut(index) {
                *was_open = true;
            }
            self.open.insert(index, file);
        }
        // All it will be long is set aside for it before the first of it is written,
        // where that is wanted: once for each time it is opened to be written to,
        // which is nothing for one that is as long already.
        if create
            && self.whole
            && let Some(done) = self.set_aside.get_mut(index).filter(|done| !**done)
            && let Some(file) = self.open.get(&index)
        {
            set_aside(file, self.layout.files()[index].length)?;
            *done = true;
        }
        // It is to be written to, wherever in it: which is not to be the writing
        // of all that comes before. (Not of one that is set aside whole: its disk
        // is to keep all of it for it.)
        #[cfg(windows)]
        if create
            && !self.whole
            && let Some(thinned) = self.thinned.get_mut(index).filter(|thinned| !**thinned)
            && let Some(file) = self.open.get(&index)
        {
            thin(file);
            *thinned = true;
        }
        Ok(self.open.get(&index))
    }

    fn write(&mut self, piece: u32, bytes: &[u8]) -> io::Result<()> {
        let layout = self.layout.clone();
        let mut from = 0;
        for slice in layout.slices(piece, 0, bytes.len() as u32) {
            let part = &bytes[from..from + slice.length as usize];
            from += slice.length as usize;
            if self.apart[slice.file] {
                // All of the piece is written at once, so this is all it has of the file.
                self.keep_apart(piece, slice.file, part)?;
            } else if let Some(file) = self.file(slice.file, true)? {
                write_at(file, part, slice.offset)?;
                self.dirty.insert(slice.file);
            }
        }
        Ok(())
    }

    /// Reads `out.len()` bytes of a piece from `begin`. Filler is zeros.
    fn read(&mut self, piece: u32, begin: u32, out: &mut [u8]) -> io::Result<()> {
        let layout = self.layout.clone();
        let mut from = 0;
        for slice in layout.slices(piece, begin, out.len() as u32) {
            let part = &mut out[from..from + slice.length as usize];
            from += slice.length as usize;
            if self.parted.contains(&(piece, slice.file)) {
                let begins = self.part_of(piece, slice.file).map_or(slice.offset, |(begins, _)| begins);
                read_at(&File::open(self.part_path(piece, slice.file))?, part, slice.offset - begins)?;
                continue;
            }
            match self.file(slice.file, false)? {
                Some(file) => read_at(file, part, slice.offset)?,
                None => part.fill(0),
            }
        }
        if from == out.len() { Ok(()) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
    }

    /// Makes what was written safe: on the disk, and not only on its way there.
    fn sync(&mut self) -> io::Result<()> {
        for index in std::mem::take(&mut self.dirty) {
            if let Some(file) = self.file(index, false)? {
                file.sync_data()?;
            }
        }
        Ok(())
    }

    /// Takes the files there are to another folder, where they are kept from now on;
    /// those there are not yet are made there when they are. Nothing that is there
    /// already is written over or into: with something where any of the torrent's
    /// files would be, nothing is moved.
    ///
    /// Each file is first given a second name, where it is to be, or is written anew
    /// there and made safe where the disk is another; only when all of them are there
    /// are they taken away from where they were. Until then they are where they were,
    /// all of them, and if one will not go, what was made of the others is unmade.
    /// On a disk that gives a file no second name, it is given the new in place of
    /// the old, and the old back again should a later one fail.
    ///
    /// Gives the files that could not be taken away from where they were, though
    /// they are where they are to be as well. `carried` is told how far it has come;
    /// and before the first file is written anew the disk it goes to is asked whether
    /// it has room for it and those after it, where it can be asked.
    fn move_to(&mut self, info: &Info, to: &Path, how: &How<'_>, carried: &Carried) -> Result<Vec<PathBuf>, NotMoved> {
        let places = Files::places(to, info, self.folder, &self.names).map_err(NotMoved::Refused)?;
        reached_as_one(to, &places).map_err(NotMoved::Refused)?;
        // What was written is made safe where it is, and nothing is held open by
        // the name it is about to lose. What cannot be made safe is the disk's
        // failing, here as anywhere: it is not written down as safe after.
        self.sync().map_err(NotMoved::Failed)?;
        self.open.clear();
        let refused = |kind, what: String| NotMoved::Refused(io::Error::new(kind, what));
        // Whether something is there, and whether it is a file. Not being let look
        // is not there being nothing.
        let at = |path: &Path| match fs::symlink_metadata(path) {
            Ok(is) => Ok(Some(is.is_file())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(refused(error.kind(), format!("{}: {error}", path.display()))),
        };
        let mut moves = Vec::new();
        for (old, new) in self.paths.iter().zip(&places).filter_map(|(old, new)| old.as_ref().zip(new.as_ref())) {
            if old == new {
                continue;
            }
            // In the way of any of them, of those still to be made as well: what
            // comes of such a file would be written into what is there.
            if at(new)?.is_some() {
                return Err(refused(io::ErrorKind::AlreadyExists, format!("{} is in the way", new.display())));
            }
            match at(old)? {
                Some(true) => moves.push((old, new)),
                // A folder by a file's name would be taken with all that is in it.
                Some(false) => {
                    return Err(refused(io::ErrorKind::InvalidInput, format!("{} is not a file", old.display())));
                }
                None => {}
            }
        }
        let length = |path: &Path| fs::metadata(path).map_or(0, |is| is.len());
        // Of how many before how far: whoever reads the one after the other never has
        // something of nothing.
        carried.of.store(moves.iter().map(|(old, _)| length(old)).sum(), Ordering::Relaxed);
        carried.done.store(0, Ordering::Release);
        let mut gone: Vec<(&PathBuf, &PathBuf, Gone, Mark)> = Vec::new();
        let mut failed = None;
        let mut asked_of_room = false;
        for (at, (old, new)) in moves.iter().copied().enumerate() {
            // Given up: no more of them are taken, and what was made of those
            // before is unmade, as it is when one will not go.
            if carried.off.load(Ordering::Relaxed) {
                failed = Some(io::Error::other(GIVEN_UP));
                break;
            }
            let (before, all_of_it) = (carried.done.load(Ordering::Relaxed), length(old));
            // Asked once, of the first that is written anew, for it and all after
            // it: they go where it goes. Each takes whole ones of what that disk
            // gives itself out in. A disk that says nothing is not held to it.
            let mut room = || {
                if std::mem::replace(&mut asked_of_room, true) {
                    return Ok(());
                }
                let Some((room, unit)) = new.parent().and_then(|folder| (how.room)(folder)) else { return Ok(()) };
                let needed: u64 = moves[at..].iter().map(|(old, _)| on_disk(old, unit)).sum();
                if room < needed {
                    let what = format!("{needed}{NO_ROOM}{room}");
                    return Err(io::Error::new(io::ErrorKind::StorageFull, what));
                }
                Ok(())
            };
            let made = new.parent().map_or(Ok(()), fs::create_dir_all);
            // What it is now: it is not taken away later if it is another by then.
            let taken = made
                .and_then(|()| mark(old))
                .and_then(|was| Ok((taken(old, new, how, &mut room, &carried.done, &carried.off)?, was)));
            // However it went there, all of it is there now.
            if taken.is_ok() {
                carried.done.store(before + all_of_it, Ordering::Release);
            }
            match taken {
                Ok((went, was)) => gone.push((old, new, went, was)),
                Err(error) => {
                    let what = format!("{} to {}: {error}", old.display(), new.display());
                    failed = Some(io::Error::new(error.kind(), what));
                    break;
                }
            }
        }
        // All of them are there. Their names there are made safe, as far as the
        // system will, before any is taken away from where it was; a disk that says
        // it could not is one they are not left on alone.
        if failed.is_none() {
            let mut folders: BTreeSet<&Path> = BTreeSet::new();
            for (_, new, ..) in &gone {
                let mut folder = new.parent();
                while let Some(under) = folder.filter(|folder| folder.starts_with(to) && folders.insert(folder)) {
                    folder = under.parent();
                }
            }
            failed = folders.into_iter().rev().try_for_each(made_safe).err();
        }
        // Given up while the last of them was made safe: nothing has been taken
        // away from where it was yet, and nothing is.
        if failed.is_none() && carried.off.load(Ordering::Relaxed) {
            failed = Some(io::Error::other(GIVEN_UP));
        }
        if let Some(failed) = failed {
            // Unmade, the last first. What was made is ours to take away; a name
            // given in place of the old is given back, if nothing has its place.
            for (old, new, went, _) in gone.into_iter().rev() {
                let back = match went {
                    Gone::Named | Gone::Anew => fs::remove_file(new),
                    Gone::Renamed => (how.rename)(new, old),
                };
                if let Err(error) = back {
                    let what = format!("{failed}; and {} could not be put back: {error}", old.display());
                    return Err(NotMoved::Failed(io::Error::new(error.kind(), what)));
                }
            }
            return Err(NotMoved::Refused(failed));
        }
        // What is left where they were is taken away: the files, unless another has
        // one's name by now, and the folders with nothing in them, up to the folder
        // the torrent was kept in and not that.
        let mut left = Vec::new();
        for (old, _, went, was) in &gone {
            if !matches!(went, Gone::Renamed) && (mark(old).ok() != Some(*was) || fs::remove_file(old).is_err()) {
                left.push((*old).clone());
            }
            let mut folder = old.parent();
            while let Some(empty) = folder.filter(|folder| *folder != self.dir && folder.starts_with(&self.dir)) {
                if fs::remove_dir(empty).is_err() {
                    break;
                }
                folder = empty.parent();
            }
        }
        (self.dir, self.paths) = (to.to_owned(), places);
        Ok(left)
    }

    /// The folder the files are in is gone to by another name from now on.
    fn known_as(&mut self, info: &Info, to: &Path) -> io::Result<()> {
        let places = Files::places(to, info, self.folder, &self.names)?;
        reached_as_one(to, &places)?;
        self.open.clear();
        (self.dir, self.paths) = (to.to_owned(), places);
        Ok(())
    }

    /// Whether not one of the torrent's files is where it is kept: as a file that
    /// can be read, which a link to nowhere or a folder by its name is not. Not
    /// being let look is not there being nothing, and is said as it is.
    fn none_there(&self) -> io::Result<bool> {
        none_of(&self.paths, &|path| self.through(path))
    }

    /// Whether any of these pieces has something of it in one of the torrent's
    /// files: not in the filler between them alone, which is in no file, nor only
    /// in what is kept apart of files that are not wanted.
    fn written_in(&self, have: &Bitfield) -> bool {
        (0..have.len()).filter(|piece| have.get(*piece)).any(|piece| {
            let mut slices = self.layout.slices(piece, 0, self.layout.piece_len(piece));
            slices.any(|slice| {
                let in_a_file = self.paths.get(slice.file).is_some_and(Option::is_some);
                in_a_file && slice.length > 0 && !self.parted.contains(&(piece, slice.file))
            })
        })
    }

    /// Files of nothing are files all the same, and no piece will ever make them.
    fn make_empty(&mut self) -> io::Result<()> {
        for index in 0..self.paths.len() {
            if self.layout.files()[index].length == 0 && !self.apart[index] {
                self.file(index, true)?;
            }
        }
        Ok(())
    }

    /// Takes out of `have` every piece that reaches past the end of a file as it is: a
    /// file that is gone or was cut short does not hold what the journal says it does.
    /// One that whoever opens the files there could not say the length of is neither:
    /// that is said, and nothing is taken for gone by it, `have` being whoever
    /// asked's to throw away.
    fn believe(&self, have: &mut Bitfield) -> io::Result<()> {
        for (index, path) in self.paths.iter().enumerate() {
            let Some(path) = path else { continue };
            let extent = self.layout.files()[index];
            // A file that nothing written down is in is not asked after: what is
            // kept apart of it is beside the journal, and how long it is says
            // nothing of that.
            let in_it = |piece: u32| have.get(piece) && !self.parted.contains(&(piece, index));
            if !self.layout.pieces_of(index).any(in_it) {
                continue;
            }
            let length = match self.through(path) {
                Some((storage, within)) => storage.length(&within)?.unwrap_or(0),
                None => fs::metadata(path).map_or(0, |meta| meta.len()),
            };
            if length >= extent.length {
                continue;
            }
            for piece in self.layout.pieces_of(index) {
                if !have.get(piece) {
                    continue;
                }
                // What a piece has of the file may be kept somewhere else.
                if self.parted.contains(&(piece, index)) {
                    continue;
                }
                let mut slices = self.layout.slices(piece, 0, self.layout.piece_len(piece));
                if slices.any(|slice| slice.file == index && slice.offset + u64::from(slice.length) > length) {
                    have.set(piece, false);
                }
            }
        }
        Ok(())
    }
}

/// Whether not one of these is there, as a file that can be read.
fn none_of(paths: &[Option<PathBuf>], through: &dyn Fn(&Path) -> Option<Through>) -> io::Result<bool> {
    for path in paths.iter().flatten() {
        if let Some((storage, within)) = through(path) {
            if storage.length(&within)?.is_some() {
                return Ok(false);
            }
            continue;
        }
        match fs::metadata(path) {
            Ok(is) if is.is_file() => return Ok(false),
            Ok(_) => {}
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Whoever opens a file that is not opened by its name, and what it is asked for by.
type Through = (Arc<dyn storage::Storage>, PathBuf);

/// Says so if a torrent kept in a folder would have a file somewhere that is
/// reached another way than the folder is: by the name of a storage that is under
/// a folder reached by name, or by a path that is under one. Its files are all
/// opened by name or all by one storage, and such a file would be neither.
fn reached_as_one(dir: &Path, paths: &[Option<PathBuf>]) -> io::Result<()> {
    if storage::in_storage(dir) || !paths.iter().flatten().any(|path| storage::in_storage(path)) {
        return Ok(());
    }
    let why = "a file of the torrent would be under a name a storage is known by, in a folder that is under none";
    Err(io::Error::new(io::ErrorKind::InvalidInput, why))
}

/// Whether not one of a torrent's files is where it would be kept in a folder: as
/// [`Disk::open`] asks it of a torrent with pieces written down, for whoever knows by
/// something else that a torrent had files there ([`crate::Add::had`]).
///
/// By the names they were found by, of files that were and have not been read yet
/// ([`name`]): it is by those that they are read.
pub(crate) fn none_there(dir: &Path, info: &Info, folder: Folder, journal: &Path) -> io::Result<bool> {
    let kept_by = names(journal)?;
    let by = match pending(dir, info, folder, journal, &kept_by)? {
        Pending::Here { by, .. } => by,
        Pending::Nothing | Pending::Over => kept_by,
    };
    none_of(&Files::places(dir, info, folder, &by)?, &storage::through)
}

/// Makes the folder a torrent's files go in and the one its journal is kept in, and
/// says so if the second is anywhere under the first: before anything of the torrent
/// is put in either.
pub(crate) fn kept_elsewhere(dir: &Path, journal: &Path) -> io::Result<()> {
    let Some(kept_in) = journal.parent() else { return Ok(()) };
    // A storage makes the folders its files are in as it makes the files.
    if !storage::in_storage(dir) {
        fs::create_dir_all(dir)?;
    }
    fs::create_dir_all(kept_in)?;
    if kept_under(dir, journal)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "journals are kept inside the folder the torrent's files go in: they are to be kept somewhere else",
        ));
    }
    Ok(())
}

/// Where it is written down, beside a torrent's journal, that files were put where its
/// own go and have not been read against its hashes yet: by whoever put them there,
/// before the first of them, and until they have been read. A run that ends between
/// the two leaves it, and the next reads them and does not fetch over them.
pub(crate) fn unread_mark(journal: &Path) -> PathBuf {
    journal.with_extension("unread")
}

/// Writes that down ([`unread_mark`]), so that it is there whatever happens next. A
/// new file by that name, or the one that is there from a run before: nothing that
/// is by the name is opened to be written to, whatever it is.
pub(crate) fn mark_unread(journal: &Path) -> io::Result<()> {
    let mark = unread_mark(journal);
    match OpenOptions::new().write(true).create_new(true).open(&mark) {
        Ok(made) => made.sync_all()?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(&mark)?.is_file() {
                return Err(error);
            }
        }
        Err(error) => return Err(error),
    }
    mark.parent().map_or(Ok(()), made_safe)
}

/// Whether nothing of a torrent is here: no piece written down, and not one of its
/// files where it would be kept.
pub(crate) fn nothing_yet(dir: &Path, journal: &Path, info: &Info, id: &[u8; 20], folder: Folder) -> io::Result<bool> {
    Ok(Journal::read(journal, id, info.piece_count()).none() && none_there(dir, info, folder, journal)?)
}

/// Where each file of a torrent is, kept in a folder: nowhere, of the filler between
/// files and of a link.
pub(crate) fn places(dir: &Path, info: &Info, folder: Folder, journal: &Path) -> io::Result<Vec<Option<PathBuf>>> {
    Files::places(dir, info, folder, &names(journal)?)
}

// ---- What is here already ----

/// A file of a torrent that is the same bytes as a file that is here already, as far
/// as was looked: another torrent's, which has it whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Like {
    /// Which of the torrent's files, by its place among them.
    pub file: usize,
    /// The file that is here.
    pub at: PathBuf,
}

/// The first and the last of a torrent's pieces that are all in one of its files, and
/// where in the file each begins: what a file of the same length is held against, to
/// say whether it is that file. None, of a file with no piece to itself.
fn pieces_all_in(info: &Info, file: usize) -> Option<[(u32, u64); 2]> {
    let layout = &info.layout;
    let all_in = |piece: u32| {
        let length = layout.piece_len(piece);
        let mut slices = layout.slices(piece, 0, length).filter(|slice| slice.length > 0);
        match (slices.next(), slices.next()) {
            (Some(only), None) if only.file == file && only.length == length => Some((piece, only.offset)),
            _ => None,
        }
    };
    let pieces = layout.pieces_of(file);
    Some([pieces.clone().take(2).find_map(all_in)?, pieces.rev().take(2).find_map(all_in)?])
}

/// As [`pieces_all_in`], of the pieces that are here: what a file that is not all
/// here is held against, of which the first piece or the last may be one that never
/// came. None, of a file with no piece to itself that is here.
fn pieces_had_in(info: &Info, file: usize, have: &Bitfield) -> Option<[(u32, u64); 2]> {
    let [(first, begins), (last, _)] = pieces_all_in(info, file)?;
    let step = u64::from(info.layout.piece_length());
    let at = |piece: u32| (piece, begins + u64::from(piece - first) * step);
    let mut had = (first..=last).filter(|piece| have.get(*piece));
    let one = had.next()?;
    Some([at(one), at(had.next_back().unwrap_or(one))])
}

/// The lengths of those of a torrent's files that another file could be found to be
/// the same bytes as: wanted, and with a piece to themselves. In order, each once.
pub(crate) fn lengths_to_look_for(info: &Info, apart: &[bool]) -> Vec<u64> {
    let looked_for = |file: &usize| {
        let its_own = info.files.get(*file).is_some_and(|is| !is.padding && is.symlink.is_none());
        its_own && apart.get(*file) != Some(&true) && pieces_all_in(info, *file).is_some()
    };
    let mut lengths: Vec<u64> =
        (0..info.layout.files().len()).filter(looked_for).map(|file| info.layout.files()[file].length).collect();
    lengths.sort_unstable();
    lengths.dedup();
    lengths
}

/// A file by its name, itself: not what a link by that name leads to, nor anything
/// but a file, and as long as it is to be. Open, so that what is looked at is what is
/// taken, whatever is by the name after.
fn opened_itself(path: &Path, length: u64) -> io::Result<File> {
    opened_itself_as(path, length..=length)
}

/// As [`opened_itself`], of a file that may be as long as any of these: one that did
/// not all come is as long as what came of it.
fn opened_itself_as(path: &Path, lengths: std::ops::RangeInclusive<u64>) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    // (Nor is what is no file waited for, as a pipe by that name would be for
    // somebody to write to it.)
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    // (The link itself is opened, on Windows, and is then seen to be no file.)
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0020_0000);
    let file = options.open(path)?;
    let is = file.metadata()?;
    if !is.is_file() || !lengths.contains(&is.len()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not the file it was taken for"));
    }
    Ok(file)
}

/// How long a file of a torrent is at the least, with these pieces of it here: as far
/// as the last of them goes in it. Files are not made longer than what is written.
fn at_least_as_long(info: &Info, file: usize, have: &Bitfield) -> u64 {
    let layout = &info.layout;
    let Some(last) = layout.pieces_of(file).rev().find(|piece| have.get(*piece)) else { return 0 };
    let in_it = layout.slices(last, 0, layout.piece_len(last)).filter(|slice| slice.file == file);
    in_it.map(|slice| slice.offset + u64::from(slice.length)).max().unwrap_or(0)
}

/// How many files of its length one file is held against, at the most: those by its
/// own name first, then those after the one found last. A torrent of many files of
/// one length (an archive in parts) and another like it are a file for a file, in
/// order; held each against all, they would be read as many times over as there are.
const MOST_HELD_AGAINST: usize = 16;

/// Which of a torrent's files are the same bytes as one of the files that are `here`,
/// each given with its length: as far as the first and the last piece that is all in
/// the file say, by the torrent's own hashes. That is not all of it, and what is put
/// in the torrent's place for this is read through after as any file found there is:
/// this says which are worth that. No file that is here is taken for two of the
/// torrent's. Given up when `off` says so, with nothing found.
pub(crate) fn alike(info: &Info, apart: &[bool], here: &[(u64, PathBuf)], off: &AtomicBool) -> Vec<Like> {
    let (mut like, mut bytes) = (Vec::new(), Vec::new());
    let mut taken = vec![false; here.len()];
    // Those that are here, by their length, in the order they were said: and how far
    // into each length's the last one found was. And by their length and name.
    let mut of_length: HashMap<u64, (Vec<usize>, usize)> = HashMap::new();
    let mut named: HashMap<(u64, &std::ffi::OsStr), Vec<usize>> = HashMap::new();
    for (nth, (length, at)) in here.iter().enumerate() {
        of_length.entry(*length).or_default().0.push(nth);
        if let Some(name) = at.file_name() {
            named.entry((*length, name)).or_default().push(nth);
        }
    }
    for (file, extent) in info.layout.files().iter().enumerate() {
        if off.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let Some(is) = info.files.get(file).filter(|is| !is.padding && is.symlink.is_none()) else { continue };
        if apart.get(file) == Some(&true) {
            continue;
        }
        let Some(looked_at) = pieces_all_in(info, file) else { continue };
        let Some((of_its_length, last)) = of_length.get_mut(&extent.length) else { continue };
        let named_so: &[usize] = match is.path.last() {
            Some(name) => named.get(&(extent.length, std::ffi::OsStr::new(name))).map_or(&[], Vec::as_slice),
            None => &[],
        };
        // Those by its name, then those after the one found last, around to it.
        let after = (0..of_its_length.len()).map(|step| of_its_length[(*last + step) % of_its_length.len()]);
        let (mut held_against, mut found) = (0, None);
        for nth in named_so.iter().copied().chain(after.filter(|nth| !named_so.contains(nth))) {
            if taken[nth] {
                continue;
            }
            if held_against == MOST_HELD_AGAINST {
                break;
            }
            held_against += 1;
            if is_like(info, &here[nth].1, extent.length..=extent.length, looked_at, &mut bytes).unwrap_or(false) {
                found = Some(nth);
                break;
            }
        }
        if let Some(found) = found {
            taken[found] = true;
            // (They are in order, each length's: where this one is among them.)
            *last = of_its_length.binary_search(&found).map_or(*last, |place| place + 1);
            like.push(Like { file, at: here[found].1.clone() });
        }
    }
    like
}

/// Whether a file is the same bytes as a torrent's, as far as two pieces of it say,
/// each given with where in the file it begins: the file itself, and as long as one
/// of these lengths ([`opened_itself_as`]).
fn is_like(
    info: &Info,
    at: &Path,
    as_long: std::ops::RangeInclusive<u64>,
    looked_at: [(u32, u64); 2],
    bytes: &mut Vec<u8>,
) -> io::Result<bool> {
    let from = opened_itself_as(at, as_long)?;
    for (piece, begins) in looked_at {
        bytes.resize(info.layout.piece_len(piece) as usize, 0);
        read_at(&from, bytes, begins)?;
        if !right_as_read(info, piece, bytes) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Which of a torrent's files that are `gone` are among the files that are `here`,
/// each given with its length and in the order of their lengths: as [`alike`], by
/// the first and the last of the pieces that are here and all in the file
/// ([`pieces_had_in`]), of a file that need not be whole, and is then as long as
/// what was written of it ([`at_least_as_long`]). Each that is here is here once,
/// whichever of the torrent's files it may be one of, and is taken for one.
fn those_gone(info: &Info, gone: &[bool], here: &[(u64, PathBuf)], off: &AtomicBool, have: &Bitfield) -> Vec<Like> {
    let (mut like, mut bytes) = (Vec::new(), Vec::new());
    let mut taken = vec![false; here.len()];
    let mut named: HashMap<&std::ffi::OsStr, Vec<usize>> = HashMap::new();
    for (nth, (_, at)) in here.iter().enumerate() {
        if let Some(name) = at.file_name() {
            named.entry(name).or_default().push(nth);
        }
    }
    // Where among them the one found last was: the next is looked for after it.
    let mut last = 0;
    for (file, extent) in info.layout.files().iter().enumerate() {
        if off.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let Some(is) = info.files.get(file).filter(|is| !is.padding && is.symlink.is_none()) else { continue };
        if gone.get(file) != Some(&true) {
            continue;
        }
        let Some(looked_at) = pieces_had_in(info, file, have) else { continue };
        let as_long = at_least_as_long(info, file, have)..=extent.length;
        // Those that are as long as it may be: they are next to each other.
        let from = here.partition_point(|(length, _)| length < as_long.start());
        let to = here.partition_point(|(length, _)| length <= as_long.end());
        if from >= to {
            continue;
        }
        let named_so: &[usize] = match is.path.last() {
            Some(name) => named.get(std::ffi::OsStr::new(name)).map_or(&[], Vec::as_slice),
            None => &[],
        };
        // Those by its name, then those after the one found last, around to it.
        let begun = if (from..to).contains(&last) { last } else { from };
        let after = (0..to - from).map(|step| from + (begun - from + step) % (to - from));
        let by_its_name = named_so.iter().copied().filter(|nth| (from..to).contains(nth));
        let (mut held_against, mut found) = (0, None);
        for nth in by_its_name.chain(after.filter(|nth| !named_so.contains(nth))) {
            if taken[nth] {
                continue;
            }
            if held_against == MOST_HELD_AGAINST {
                break;
            }
            held_against += 1;
            if is_like(info, &here[nth].1, as_long.clone(), looked_at, &mut bytes).unwrap_or(false) {
                found = Some(nth);
                break;
            }
        }
        if let Some(found) = found {
            (taken[found], last) = (true, found + 1);
            like.push(Like { file, at: here[found].1.clone() });
        }
    }
    like
}

// ---- Files that are not where they were ----

/// Which of a torrent's files are gone from where they are kept: wanted, with
/// something in them, not there by the names they are kept by, and with pieces
/// written down. With the names, where each would be, what is written down, and
/// which are there.
struct NotThere {
    was: Names,
    places: Vec<Option<PathBuf>>,
    have: Bitfield,
    there: Vec<bool>,
    gone: Vec<bool>,
}

/// Nothing, where none is gone.
fn gone(
    dir: &Path,
    journal: &Path,
    info: &Info,
    id: &[u8; 20],
    folder: Folder,
    apart: &[bool],
) -> io::Result<Option<NotThere>> {
    let was = names(journal)?;
    let places = Files::places(dir, info, folder, &was)?;
    let have = Journal::read(journal, id, info.piece_count());
    if have.none() {
        return Ok(None);
    }
    let layout = &info.layout;
    let (mut there, mut gone) = (vec![false; places.len()], vec![false; places.len()]);
    for (file, place) in places.iter().enumerate() {
        let Some(place) = place else { continue };
        match (storage::through(place), fs::metadata(place)) {
            (Some((storage, within)), _) => there[file] = storage.length(&within)?.is_some(),
            (None, Ok(is)) => there[file] = is.is_file(),
            (None, Err(error)) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {}
            (None, Err(error)) => return Err(error),
        }
        let wanted = apart.get(file) != Some(&true) && layout.files()[file].length > 0;
        gone[file] = !there[file] && wanted && layout.pieces_of(file).any(|piece| have.get(piece));
    }
    Ok(gone.contains(&true).then_some(NotThere { was, places, have, there, gone }))
}

/// Whether a file of a torrent is gone from where it is kept, as [`found_again`]
/// has it: one look at each, for whoever would know whether there is anything to
/// look for.
pub(crate) fn any_gone(
    dir: &Path,
    journal: &Path,
    info: &Info,
    id: &[u8; 20],
    folder: Folder,
    apart: &[bool],
) -> io::Result<bool> {
    Ok(gone(dir, journal, info, id, folder, apart)?.is_some())
}

/// What was found of a torrent's files that were not where they are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The folder they are all in now, where that is another than they were kept in.
    pub folder: Option<PathBuf>,
    /// The names they are by now, of those that are not by their own: every one of
    /// them, those that were so before as well, each the way from the folder.
    pub names: Vec<(usize, PathBuf)>,
    /// How many of the files that were gone were found.
    pub files: usize,
}

/// The most that is looked at, files and folders, where gone files are looked for.
const MOST_LOOKED_AT: usize = 20_000;
/// How far under the folder they are looked for: of a torrent that is one file,
/// which is kept among whatever else is in the folder, and of one that has its own.
const AS_DEEP_AS: (usize, usize) = (3, 16);
/// How many of a torrent's files a folder is held against, the longest of them, to
/// be taken for the torrent's folder by another name.
const HELD_FOR_A_FOLDER: usize = 4;

/// Says every file under a folder, with how long it is: not what a link leads to,
/// nor what is under a folder that is passed over.
fn files_under(
    folder: &Path,
    deep: usize,
    most: &mut usize,
    passed_over: &impl Fn(&Path) -> bool,
    said: &mut impl FnMut(PathBuf, u64),
) {
    let Ok(entries) = fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        if *most == 0 {
            return;
        }
        *most -= 1;
        let (Ok(kind), path) = (entry.file_type(), entry.path()) else { continue };
        if kind.is_dir() && deep > 0 && !passed_over(&path) {
            files_under(&path, deep - 1, most, passed_over, said);
        } else if kind.is_file()
            && let Ok(is) = entry.metadata()
        {
            said(path, is.len());
        }
    }
}

/// Looks for files of a torrent that are not where they are kept, and have pieces
/// written down: they are somewhere, if nobody took them away, and a file is known
/// by what is in it, whatever it is called. They are looked for under the folder the
/// torrent's files are in, by how long they are, and held against the torrent's own
/// hashes ([`alike`]) of pieces that are here, which need not be all of the file; and where not one of them is there, of a torrent that has a
/// folder of its own, the folders beside it are looked at for one that has them, as
/// the same folder by another name does. Nothing is looked at anywhere else: what
/// is in the folders around is not this torrent's to go through. Not a file that is
/// another torrent's own (`not`: a file, or a folder with all that is in it; asked
/// for only where something is gone).
///
/// This writes nothing: what it found is for whoever asked to go by ([`name`]),
/// and the files are read through before they are believed. `None` where nothing is
/// gone, or nothing was found. That the files could not be looked at is said.
#[allow(clippy::too_many_arguments)]
pub(crate) fn found_again(
    dir: &Path,
    journal: &Path,
    info: &Info,
    id: &[u8; 20],
    folder: Folder,
    apart: &[bool],
    not: impl FnOnce() -> Vec<PathBuf>,
    off: &AtomicBool,
) -> io::Result<Option<Found>> {
    // Files are looked for by going through folders, name by name, and a storage
    // that is not reached by name has none to go through: nothing is found there,
    // and whoever opens the files there is not asked of each for that.
    if storage::in_storage(dir) {
        return Ok(None);
    }
    let Some(NotThere { was, places, have, there, gone }) = gone(dir, journal, info, id, folder, apart)? else {
        return Ok(None);
    };
    let layout = &info.layout;
    let as_ways = |names: &Names| names.iter().map(|(file, way)| (*file, way.iter().collect())).collect();
    // Asked only now that something is gone: it may be much to find out. With what
    // was found before and was not the torrent's. Each by the one name the system
    // knows it by: a folder may be come to by two.
    let not: Vec<PathBuf> = not().into_iter().map(|path| real(&path)).chain(not_them(journal)).collect();
    let others = |path: &Path| not.iter().any(|other| path.starts_with(other));
    let root = root(dir, info, folder);
    let real_root = real(&root);
    let really = |path: &Path| path.strip_prefix(&root).map_or_else(|_| path.to_owned(), |way| real_root.join(way));
    // Under the folder they are kept in: by other names, or in other folders there.
    // Each that is gone is as long as what was written of it at the least, and as
    // it is whole at the most: how long a file that is one of them may be, then,
    // in order and with no two that have a length between them.
    let mut as_long: Vec<(u64, u64)> = Vec::new();
    {
        let mut each: Vec<(u64, u64)> = (0..gone.len())
            .filter(|file| gone[*file])
            .map(|file| (at_least_as_long(info, file, &have), layout.files()[file].length))
            .collect();
        each.sort_unstable();
        for (least, whole) in each {
            match as_long.last_mut() {
                Some((_, most)) if least <= *most => *most = whole.max(*most),
                _ => as_long.push((least, whole)),
            }
        }
    }
    let may_be = |length: u64| {
        let after = as_long.partition_point(|(least, _)| *least <= length);
        after > 0 && length <= as_long[after - 1].1
    };
    // Each of them once, whichever of the torrent's files it may be.
    let mut here = Vec::new();
    {
        let its_own: BTreeSet<&Path> =
            places.iter().zip(&there).filter(|(_, there)| **there).filter_map(|(place, _)| place.as_deref()).collect();
        let (deep, mut most) = (if info.single_file { AS_DEEP_AS.0 } else { AS_DEEP_AS.1 }, MOST_LOOKED_AT);
        files_under(&root, deep, &mut most, &|path| others(&really(path)), &mut |path, length| {
            if may_be(length) && !its_own.contains(path.as_path()) && !others(&really(&path)) {
                here.push((length, path));
            }
        });
    }
    here.sort();
    let mut names = was.clone();
    let mut files = 0;
    for Like { file, at } in those_gone(info, &gone, &here, off, &have) {
        let Ok(way) = at.strip_prefix(&root) else { continue };
        let way: Option<Vec<String>> = way.iter().map(|part| part.to_str().map(str::to_owned)).collect();
        let Some(way) = way.filter(|way| !way.is_empty() && way.iter().all(name_to_go_by)) else { continue };
        files += 1;
        match info.files.get(file).is_some_and(|is| is.path == way) {
            // By its own name again, where it was by another.
            true => drop(names.remove(&file)),
            false => drop(names.insert(file, way)),
        }
    }
    if files > 0 {
        return Ok(Some(Found { folder: None, names: as_ways(&names), files }));
    }
    // Not one of them where they were kept, of a torrent with a folder of its own:
    // the folder may be by another name, beside where it was.
    if info.single_file || folder != Folder::Own || there.contains(&true) {
        return Ok(None);
    }
    let Some(beside) = dir.parent() else { return Ok(None) };
    let mut held: Vec<usize> =
        (0..gone.len()).filter(|file| gone[*file] && pieces_had_in(info, *file, &have).is_some()).collect();
    held.sort_by_key(|file| std::cmp::Reverse(layout.files()[*file].length));
    held.truncate(HELD_FOR_A_FOLDER);
    let way_of = |file: usize| places[file].as_deref().and_then(|place| place.strip_prefix(dir).ok());
    if held.is_empty() {
        return Ok(None);
    }
    let Ok(entries) = fs::read_dir(beside) else { return Ok(None) };
    let (real_beside, real_dir) = (real(beside), real(dir));
    let really = |path: &Path| path.file_name().map_or_else(|| path.to_owned(), |name| real_beside.join(name));
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .take(MOST_LOOKED_AT)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        // Not where they were, nor a folder that is another torrent's or has one's files.
        .filter(|path| {
            let real = really(path);
            real != real_dir && !others(&real) && !not.iter().any(|other| other.starts_with(&real))
        })
        .collect();
    folders.sort();
    // A file of it there, as long as it is, with nothing but folders on the way to
    // it: no name that leads to a folder somewhere else.
    let there = |at: &Path, file: usize| {
        let path = way_of(file).map(|way| at.join(way))?;
        let lengths = at_least_as_long(info, file, &have)..=layout.files()[file].length;
        let as_long = fs::symlink_metadata(&path).is_ok_and(|is| is.is_file() && lengths.contains(&is.len()));
        (as_long && under_its_own_folders(at, &path)).then_some(path)
    };
    // And no name on the way to any of its files that leads to a folder somewhere
    // else, nor where a file of it would be anything that is no file, as a name
    // that leads to one somewhere else: what is read by it, and written, would be
    // there. Of every file of the torrent, and not only those it is held against.
    let links_away = |at: &Path| {
        (0..places.len()).filter_map(way_of).any(|way| {
            let mut on_the_way = at.to_owned();
            let mut parts = way.components().peekable();
            while let Some(part) = parts.next() {
                on_the_way.push(part);
                let last = parts.peek().is_none();
                match fs::symlink_metadata(&on_the_way) {
                    Ok(is) if (last && is.is_file()) || (!last && is.is_dir()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    _ => return true,
                }
            }
            false
        })
    };
    let mut bytes = Vec::new();
    for at in folders {
        if off.load(Ordering::Relaxed) {
            break;
        }
        // Each of those it is held against, where it would be gone by: there, to
        // begin with, which is one look at each and all that is asked of most
        // folders. Then every way in it, and then what is in the files.
        if !held.iter().all(|file| there(&at, *file).is_some()) || links_away(&at) {
            continue;
        }
        let mut is_it = |file: &usize| {
            let (Some(path), Some(looked_at)) = (there(&at, *file), pieces_had_in(info, *file, &have)) else {
                return false;
            };
            let as_long = at_least_as_long(info, *file, &have)..=layout.files()[*file].length;
            is_like(info, &path, as_long, looked_at, &mut bytes).unwrap_or(false)
        };
        if !held.iter().all(&mut is_it) {
            continue;
        }
        let files = (0..gone.len()).filter(|file| gone[*file] && there(&at, *file).is_some()).count();
        return Ok(Some(Found { folder: Some(at), names: as_ways(&was), files }));
    }
    Ok(None)
}

/// Has a file be there by another name as well, with no more of the disk taken for it
/// and nothing read or written: where the disk it is on can keep one file's bytes for
/// two, each going its own way from the first byte written to either. Of a file that
/// is open, so it is that file and no other. Nothing is there by the new name if it
/// cannot.
#[cfg(target_vendor = "apple")]
fn cloned(from: &File, new: &Path) -> io::Result<()> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    let new = std::ffi::CString::new(new.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: the file is open for as long as the call is, and the name is a string
    // that ends in a zero and is there as long; the call keeps neither.
    match unsafe { libc::fclonefileat(from.as_raw_fd(), libc::AT_FDCWD, new.as_ptr(), 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn cloned(from: &File, new: &Path) -> io::Result<()> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let into = OpenOptions::new().write(true).create_new(true).mode(0o600).open(new)?;
    // SAFETY: both files are open for as long as the call is, which is told of them
    // by their numbers and keeps neither.
    let done = match unsafe { libc::ioctl(into.as_raw_fd(), libc::FICLONE as _, from.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    };
    if done.is_err() {
        // Made here, and with nothing in it.
        drop(into);
        let _ = fs::remove_file(new);
    }
    done
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
fn cloned(_from: &File, _new: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Puts files that are here already where a torrent's own files go, each by the name
/// the torrent has for it: as another name for the same bytes where the disk can do
/// that, and written anew where it cannot. Not where anything is by that name: nothing
/// is written over. Nor of a file that is not wanted, nor of one that is by now no
/// file, or not as long as the torrent's is. Says how many it put there; one that
/// cannot be put there is not, and is fetched as it would have been. Given up when
/// `off` says so.
///
/// What is put there is the torrent's own from then, to write to as it will: nothing
/// it does to it is done to the file it was taken from.
pub(crate) fn bring(
    dir: &Path,
    info: &Info,
    folder: Folder,
    journal: &Path,
    apart: &[bool],
    like: &[Like],
    off: &AtomicBool,
) -> io::Result<usize> {
    let places = Files::places(dir, info, folder, &names(journal)?)?;
    let called_off = || io::Error::new(io::ErrorKind::Interrupted, "the reading of the torrent's files was called off");
    let mut brought = 0;
    for Like { file, at } in like {
        if off.load(Ordering::Relaxed) {
            return Err(called_off());
        }
        let (Some(Some(to)), Some(extent)) = (places.get(*file), info.layout.files().get(*file)) else { continue };
        // A file is put there by a name, and in a storage there is none to put it by.
        if apart.get(*file) == Some(&true) || storage::in_storage(to) || fs::symlink_metadata(to).is_ok() {
            continue;
        }
        if to.parent().is_some_and(|parent| fs::create_dir_all(parent).is_err()) {
            continue;
        }
        let Ok(from) = opened_itself(at, extent.length) else { continue };
        let there = match cloned(&from, to) {
            Ok(()) => Ok(()),
            Err(_) => anew_of(from, to, &AtomicU64::new(0), off).map(drop),
        };
        // A file of its own, as long as it is to be. What is there and is not that
        // is not what was put there, whoever put it: it is left, and not counted.
        let there = there.and_then(|()| match fs::symlink_metadata(to) {
            Ok(is) if is.is_file() && is.len() == extent.length => Ok(()),
            _ => Err(io::Error::other("what is there is not the file that was put there")),
        });
        // The torrent writes to what is its own, whoever might not to what it was.
        #[cfg(unix)]
        let there = there.and_then(|()| {
            use std::os::unix::fs::PermissionsExt;
            let mut may = fs::metadata(to)?.permissions();
            may.set_mode(may.mode() | 0o600);
            fs::set_permissions(to, may)
        });
        match there {
            Ok(()) => brought += 1,
            Err(_) if off.load(Ordering::Relaxed) => return Err(called_off()),
            Err(_) => {}
        }
    }
    Ok(brought)
}

// ---- The journal ----

/// What is said of a file that was written to and is not there to be written to again.
const FILE_GONE: &str = "a file of the torrent is gone from where it was written";

/// What is said of a torrent that has pieces written down and none of its files.
pub(crate) const FILES_GONE: &str =
    "pieces of the torrent are written down as here, and none of its files is where they were kept";

/// What is said of a torrent whose files were found by other names, and have not been
/// read since: nothing of them is believed until they have been.
const FOUND_UNREAD: &str = "files of the torrent were found by other names, and are to be read before anything else";

/// What is said of a torrent whose files were found in another folder, and were read,
/// and are not its files: nothing was written there, and the folder is not found again.
pub(crate) const NOT_THEM: &str = "the files that were found in another folder are not the torrent's";

/// What is said of a torrent that is said to have had files, and has none of them.
pub(crate) const FILES_AWAY: &str = "the torrent had files where they were kept, and none of its files is there";

const MAGIC: &[u8; 8] = b"BSTJRNL1";
const HEADER: usize = 32;

/// The pieces that have been written, one after another as they were, in a file that is
/// only ever added to.
///
/// A piece is written down after its bytes are safe in the files, never before: what the
/// journal says is here is here. Each entry carries a check of itself, because a crash
/// can leave a file longer than what was written to it, and what fills the rest is
/// zeros or rubbish and must not read as "piece 0 is here".
struct Journal {
    /// Open to be added to; or not, while the disk rests, and opened again when
    /// there is something to add.
    file: Option<File>,
    path: PathBuf,
    /// How long it is, as it was left; and which file it is, by what the disk it is
    /// on knows it by, if that disk knows a file by anything.
    length: u64,
    which: Option<(u64, u64)>,
    salt: u32,
    pending: Vec<u32>,
}

/// Which file one is, by what stays the same of it whatever it is called and
/// whatever is put where it was: its number on the disk it is on. Where there is no
/// such thing to be asked, a journal is not closed while its disk rests
/// ([`Worker::rest`]), and is never to be known again. With it, by how many names
/// the file is there.
fn which(file: &File) -> Option<((u64, u64), u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let is = file.metadata().ok()?;
        Some(((is.dev(), is.ino()), is.nlink()))
    }
    #[cfg(windows)]
    {
        crate::windows::which(file)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        None
    }
}

fn entry(piece: u32, salt: u32) -> [u8; 8] {
    let check = (piece ^ salt).wrapping_mul(0x9E37_79B9).rotate_left(13) ^ 0xA5A5_5A5A;
    let mut entry = [0; 8];
    entry[..4].copy_from_slice(&piece.to_le_bytes());
    entry[4..].copy_from_slice(&check.to_le_bytes());
    entry
}

fn header(id: &[u8; 20], pieces: u32) -> [u8; HEADER] {
    let mut header = [0; HEADER];
    header[..8].copy_from_slice(MAGIC);
    header[8..28].copy_from_slice(id);
    header[28..].copy_from_slice(&pieces.to_le_bytes());
    header
}

impl Journal {
    fn salt(id: &[u8; 20]) -> u32 {
        u32::from_le_bytes([id[0], id[1], id[2], id[3]])
    }

    /// What the journal at `path` says is here: nothing if there is none, or it is of
    /// another torrent. It is read up to the first entry that is not one.
    fn read(path: &Path, id: &[u8; 20], pieces: u32) -> Bitfield {
        let mut have = Bitfield::new(pieces);
        let mut bytes = Vec::new();
        if File::open(path).and_then(|mut file| file.read_to_end(&mut bytes)).is_err() {
            return have;
        }
        let Some((head, entries)) = bytes.split_first_chunk::<HEADER>() else { return have };
        if *head != header(id, pieces) {
            return have;
        }
        let salt = Journal::salt(id);
        for found in entries.as_chunks::<8>().0 {
            let piece = u32::from_le_bytes([found[0], found[1], found[2], found[3]]);
            if piece >= pieces || *found != entry(piece, salt) {
                break;
            }
            have.set(piece, true);
        }
        have
    }

    /// The journal as it was left, to be added to, where it says just what is here:
    /// each piece once, and nothing after. Nothing is written for it, and nothing
    /// made safe, which is the most of what it costs to open the disk of a torrent
    /// whose files are as they were left: and a phone's system stops what it will,
    /// and has it all started again, torrent after torrent.
    ///
    /// It is the file itself that is read, and not what a name in its place leads
    /// to; and it is not open after: it is opened when there is something to add,
    /// if it is that very file still, and as long ([`Journal::write_down`]). So
    /// only where a file can be known again ([`which`]).
    fn as_left(path: &Path, id: &[u8; 20], have: &Bitfield) -> Option<Journal> {
        // To be added to, as it will be: one that cannot be is written anew, as one
        // by more names than this is, which is somebody's copy of it as well.
        let mut options = OpenOptions::new();
        options.read(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
        // (The link itself is opened, on Windows, and is then seen to be no file.)
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0020_0000);
        let mut file = options.open(path).ok()?;
        file.metadata().ok().filter(|is| is.is_file())?;
        let (which, 1) = which(&file)? else { return None };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        let (salt, entries) = (Journal::salt(id), bytes.get(HEADER..)?);
        if bytes[..HEADER] != header(id, have.len()) || entries.len() != 8 * have.count() as usize {
            return None;
        }
        // As many as are here, each of them here, and none twice: all of them, then.
        let mut said = Bitfield::new(have.len());
        for found in entries.as_chunks::<8>().0 {
            let piece = u32::from_le_bytes([found[0], found[1], found[2], found[3]]);
            if piece >= have.len() || *found != entry(piece, salt) || !have.get(piece) || said.get(piece) {
                return None;
            }
            said.set(piece, true);
        }
        let (length, which) = (bytes.len() as u64, Some(which));
        Some(Journal { file: None, path: path.to_owned(), length, which, salt, pending: Vec::new() })
    }

    /// Writes the journal anew with what is here and nothing else, in place of the old one
    /// all at once, and leaves it open to be added to.
    fn begin(path: &Path, id: &[u8; 20], have: &Bitfield) -> io::Result<Journal> {
        let salt = Journal::salt(id);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut bytes = header(id, have.len()).to_vec();
        for piece in have.ones() {
            bytes.extend(entry(piece, salt));
        }
        let fresh = path.with_extension("new");
        // One left by a crash goes; and the new one is made, never opened: whatever is
        // put in its place meanwhile, a link to somewhere else included, is refused.
        let _ = fs::remove_file(&fresh);
        let mut file = OpenOptions::new().write(true).create_new(true).open(&fresh)?;
        file.write_all(&bytes)?;
        file.sync_data()?;
        drop(file);
        fs::rename(&fresh, path)?;
        let file = OpenOptions::new().append(true).open(path)?;
        let (which, length) = (which(&file).map(|(which, _)| which), bytes.len() as u64);
        Ok(Journal { file: Some(file), path: path.to_owned(), length, which, salt, pending: Vec::new() })
    }

    /// Writes down the pieces waiting to be. Their bytes must be safe already.
    fn write_down(&mut self) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let bytes: Vec<u8> = self.pending.drain(..).flat_map(|piece| entry(piece, self.salt)).collect();
        let file = match &mut self.file {
            Some(file) => file,
            // Opened again where it was left, if what is opened is the file that was
            // left: that very one, and as long. It is asked of what was opened, not
            // of what is there by its name, which may be something else by the time
            // it is opened; and a link by its name is not gone through at all.
            // Whatever else is in its place is not added to.
            closed => {
                let other =
                    || io::Error::new(io::ErrorKind::InvalidData, "the torrent's journal is not as it was left");
                if !fs::symlink_metadata(&self.path)?.is_file() {
                    return Err(other());
                }
                let file = OpenOptions::new().append(true).open(&self.path)?;
                let is = file.metadata()?;
                let which = which(&file).map(|(which, _)| which);
                if !is.is_file() || is.len() != self.length || which.is_none() || which != self.which {
                    return Err(other());
                }
                closed.insert(file)
            }
        };
        file.write_all(&bytes)?;
        file.sync_data()?;
        self.length += bytes.len() as u64;
        Ok(())
    }
}

// ---- The thread ----

/// The disk of one torrent. Dropping it has everything it was asked done and made
/// safe; [`Disk::close`] waits for that.
///
/// Its work is done by a thread of its own, for as long as there is any: asked
/// nothing for a while ([`REST_AFTER`]) it rests, with no thread and no file open,
/// and has a thread again when it is asked something.
pub(crate) struct Disk {
    jobs: Option<Jobs>,
    shared: Arc<Shared>,
    info: Arc<Info>,
    /// How much it has been given and has not written or let go of yet is counted
    /// here, for whoever would give it more; and what it is called there.
    behind: (Arc<Behind>, u64),
}

/// Where a disk is given its work, by whoever has any for it: which has it done, if
/// the disk rests.
#[derive(Clone)]
struct Jobs {
    to: mpsc::Sender<Job>,
    shared: Arc<Shared>,
}

impl Jobs {
    fn send(&self, job: Job) -> Result<(), mpsc::SendError<Job>> {
        self.to.send(job)?;
        Shared::wake(&self.shared);
        Ok(())
    }
}

/// A disk's work as it stands from one thing it is asked to the next: what the
/// thread that does it has, and what is put by while it rests.
struct Resting {
    worker: Worker,
    asked: mpsc::Receiver<Job>,
    report: Box<dyn Fn(Done) + Send>,
}

impl Drop for Resting {
    /// However it ends, nobody is held back for a disk that writes no more.
    fn drop(&mut self) {
        self.worker.behind.0.ended(self.worker.behind.1);
    }
}

/// Who does a disk's work at the moment.
enum Doing {
    /// Nobody: it rests. And whether a thread has been sent for.
    Nobody(Box<Resting>, bool),
    /// A thread of its own, or whoever closes it.
    Somebody,
    /// Nobody, ever again: it ended, so.
    Ended(Result<(), String>),
}

struct Shared {
    doing: Mutex<Doing>,
    changed: Condvar,
}

impl Shared {
    fn doing(&self) -> MutexGuard<'_, Doing> {
        self.doing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Has the work done by a thread, if the disk rests and none is coming. With
    /// no thread to be had the disk ends, and says so: what it was asked is not
    /// left to wait for something else to be asked of it.
    fn wake(shared: &Arc<Shared>) {
        let mut doing = shared.doing();
        let Doing::Nobody(_, coming @ false) = &mut *doing else { return };
        let theirs = shared.clone();
        let work = move || {
            let at = {
                let mut doing = theirs.doing();
                match std::mem::replace(&mut *doing, Doing::Somebody) {
                    Doing::Nobody(at, _) => at,
                    // Whoever closes it has the work, or it has ended.
                    other => {
                        *doing = other;
                        return;
                    }
                }
            };
            theirs.work(at, false);
        };
        let Err(error) = thread::Builder::new().name("torrent-disk".to_owned()).spawn(work) else {
            *coming = true;
            return;
        };
        let why = format!("no thread could be had for the torrent's disk: {error}");
        let at = std::mem::replace(&mut *doing, Doing::Ended(Err(why.clone())));
        drop(doing);
        shared.changed.notify_all();
        // Whoever waits for an answer of it hears there will be none, as the
        // work is let go of.
        if let Doing::Nobody(at, _) = at {
            (at.report)(Done::Unbegun(why));
        }
    }

    /// Does what the disk is asked, for as long as it is asked anything: to the end,
    /// which is when nobody is left to ask, or until it has been asked nothing for a
    /// while, if it may rest then.
    fn work(&self, mut at: Box<Resting>, to_the_end: bool) {
        /// Whoever waits for the end of work that fell over is told so.
        struct Fell<'a>(&'a Shared, bool);
        impl Drop for Fell<'_> {
            fn drop(&mut self) {
                if self.1 {
                    *self.0.doing() = Doing::Ended(Err("the disk's thread fell over".to_owned()));
                    self.0.changed.notify_all();
                }
            }
        }
        let mut fell = Fell(self, true);
        let (mut last_asked, mut next) = (Instant::now(), None);
        let ended = loop {
            let job = match next.take() {
                Some(job) => Some(job),
                None => match at.asked.recv_timeout(FLUSH_EVERY.min(REST_AFTER)) {
                    Ok(job) => Some(job),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break at.worker.flush(),
                },
            };
            if job.is_some() {
                last_asked = Instant::now();
            }
            let done = job.map(|job| at.worker.work(job)).unwrap_or(Ok(None));
            let due = at.worker.journal.pending.len() >= FLUSH_AFTER || at.worker.flushed.elapsed() >= FLUSH_EVERY;
            let done = done.and_then(|done| if due { at.worker.flush().map(|()| done) } else { Ok(done) });
            match done {
                Ok(Some(done)) => (at.report)(done),
                Ok(None) => {}
                Err(error) => break Err(error),
            }
            if !to_the_end && last_asked.elapsed() >= REST_AFTER && at.worker.journal.pending.is_empty() {
                // Its files are closed before anybody is kept waiting for it: they
                // are opened again, if it turns out there is something to do.
                at.worker.rest();
                // Whoever asks it something says so first and looks who does the
                // work after: what was asked before this is seen here, and for what
                // is asked after it a thread is sent for.
                let mut doing = self.doing();
                match at.asked.try_recv() {
                    Ok(job) => next = Some(job),
                    Err(mpsc::TryRecvError::Disconnected) => {}
                    Err(mpsc::TryRecvError::Empty) => {
                        *doing = Doing::Nobody(at, false);
                        fell.1 = false;
                        drop(doing);
                        self.changed.notify_all();
                        return;
                    }
                }
            }
        };
        let ended = ended.map_err(|error| {
            (at.report)(Done::Failed(error.to_string()));
            error.to_string()
        });
        drop(at);
        fell.1 = false;
        *self.doing() = Doing::Ended(ended);
        self.changed.notify_all();
    }
}

/// How many bytes there are in the blocks of a piece.
fn length_of(blocks: &[Held]) -> u64 {
    blocks.iter().map(|block| block.bytes().len() as u64).sum()
}

/// What is wrong with the blocks, in order, as the piece the torrent says it is; or
/// nothing. Of a torrent of the second version only, by the hash of every block and
/// what those come to in the tree of its file: and where that is not what it is to
/// be, the blocks' hashes say which of them it is, to one who knows what they are to
/// be. Of any other, by the one hash of all of it.
fn wrong(info: &Info, piece: u32, blocks: &[Held]) -> Option<Checked> {
    if info.v1_pieces.is_none() {
        let hashes: Vec<Sha256Digest> = blocks.iter().map(|block| hash::sha256(block.bytes())).collect();
        return (info.piece_is_right_v2(piece, &hashes) != Some(true)).then_some(Checked::BadOf(hashes));
    }
    let mut begin = 0;
    let placed = blocks.iter().map(|block| {
        let at = begin;
        begin += block.bytes().len() as u32;
        (at, block.bytes())
    });
    let sum = hash::sha1_of_blocks(info.layout.piece_len(piece), placed);
    (!sum.is_some_and(|sum| Some(sum) == info.piece_hash_v1(piece))).then_some(Checked::Bad)
}

/// How long the longest piece of a torrent is. Where every file begins a piece, which
/// is in one of the second version only, the first may be all of a short file and
/// say nothing of those after it, and none may be as long as pieces are said to be:
/// the longest is as long as the longest file, or as a piece. Anywhere else it is a
/// piece, or all there is.
fn longest_piece(info: &Info) -> u64 {
    let (said, all) = (u64::from(info.piece_length), info.layout.size());
    match info.v1_pieces {
        Some(_) => said.min(all),
        None => said.min(info.files.iter().map(|file| file.length).max().unwrap_or(0)),
    }
}

/// Whether these bytes are the piece the torrent says it is: as [`right`] has it, of a
/// piece that is in one stretch.
fn right_as_read(info: &Info, piece: u32, bytes: &[u8]) -> bool {
    if info.v1_pieces.is_none() {
        let hashes: Vec<Sha256Digest> = bytes.chunks(BLOCK as usize).map(hash::sha256).collect();
        return info.piece_is_right_v2(piece, &hashes) == Some(true);
    }
    info.piece_hash_v1(piece) == Some(hash::sha1(bytes))
}

/// The most threads that hash pieces, however many the machine could run at once: a
/// piece is hashed faster than most disks write it and most lines bring it.
const MOST_HASHERS: usize = 4;
/// How much of a torrent's files is in memory at once, read and not hashed yet, while
/// they are read against its hashes: and never less than a piece.
const READ_AHEAD: usize = 64 << 20;

/// How long what was found of a piece is waited for before it is looked at whether
/// the reading was called off: those that hash may have much to hash before it, of
/// other torrents.
const LOOKED_EVERY: Duration = Duration::from_millis(50);

/// How many threads hash: half as many as the machine runs at once, and four at the most.
pub(crate) fn hasher_threads() -> usize {
    thread::available_parallelism().map_or(1, |threads| threads.get() / 2).clamp(1, MOST_HASHERS)
}

/// Reads every piece of a torrent from its files and says which are as the torrent
/// says they are, and how many bytes were hashed for it. This thread reads, in the
/// order the pieces are in, which is the order a disk gives them fastest in; those
/// that hash, hash what it read, which is the slower of the two where the disk is a
/// fast one. They are the few there are for every torrent: however many are read at
/// once, no more threads hash for it.
/// `told` hears of each piece as it is come to; with `off` set, it is given up.
fn read_all(
    files: &mut Files,
    info: &Arc<Info>,
    off: &AtomicBool,
    mut told: impl FnMut(u32),
) -> io::Result<(Bitfield, u64)> {
    let pieces = info.piece_count();
    let (mut have, mut hashed) = (Bitfield::new(pieces), 0);
    let ahead = (READ_AHEAD / (longest_piece(info) as usize).max(1)).clamp(1, 2 * hasher_threads());
    let (found_out, found) = mpsc::channel::<(u32, bool, Vec<u8>)>();
    let called_off = || {
        let why = "the reading of the torrent's files was called off";
        off.load(Ordering::Relaxed).then(|| io::Error::new(io::ErrorKind::Interrupted, why))
    };
    // What was found of a piece that was to be hashed: waited for, and for no longer
    // than the reading goes on.
    let hear = || loop {
        if let Some(called_off) = called_off() {
            return Err(called_off);
        }
        match found.recv_timeout(LOOKED_EVERY) {
            Ok(found) => return Ok(found),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(io::Error::other("nobody hashes any more")),
        }
    };
    // What a piece was read into is read into again, when it has been hashed.
    let mut spare: Vec<Vec<u8>> = Vec::new();
    let mut waiting = 0;
    for piece in 0..pieces {
        told(piece);
        while waiting >= ahead {
            let (piece, right, bytes) = hear()?;
            waiting -= 1;
            have.set(piece, right);
            spare.push(bytes);
        }
        // Looked at after the waiting too: nothing more is read once it is.
        if let Some(called_off) = called_off() {
            return Err(called_off);
        }
        let mut bytes = spare.pop().unwrap_or_default();
        bytes.resize(info.layout.piece_len(piece) as usize, 0);
        if files.read(piece, 0, &mut bytes).is_err() {
            spare.push(bytes);
            continue;
        }
        hashed += bytes.len() as u64;
        // By this thread, where there is none to do it. Those that hash are begun
        // here, with the first there is to hash, and not for a reading that has none.
        let asked = match hashers() {
            None => Err(bytes),
            Some(hashers) => {
                let reading = Hashing::Read { piece, bytes, info: info.clone(), found: found_out.clone() };
                hashers.send(reading).map_err(|mpsc::SendError(unasked)| match unasked {
                    Hashing::Read { bytes, .. } => bytes,
                    Hashing::Piece { .. } | Hashing::Made { .. } => Vec::new(),
                })
            }
        };
        match asked {
            Ok(()) => waiting += 1,
            Err(bytes) => {
                have.set(piece, right_as_read(info, piece, &bytes));
                spare.push(bytes);
            }
        }
    }
    for _ in 0..waiting {
        let (piece, right, _) = hear()?;
        have.set(piece, right);
    }
    Ok((have, hashed))
}

/// Something to be hashed, and who hears whether it is right.
enum Hashing {
    /// A piece that has come, and its disk.
    Piece { piece: u32, blocks: Vec<Held>, info: Arc<Info>, jobs: Jobs },
    /// A piece read from the files, and whoever reads them: who has what it was read
    /// into back, to read the next into.
    Read { piece: u32, bytes: Vec<u8>, info: Arc<Info>, found: mpsc::Sender<(u32, bool, Vec<u8>)> },
    /// A piece of files a torrent is being made of, and whoever makes it.
    Made { piece: u32, bytes: Vec<u8>, found: mpsc::Sender<Made> },
}

/// What a piece of files a torrent is being made of came to: which piece, its hash,
/// and what it was read into back, to read the next into.
pub(crate) type Made = (u32, Sha1Digest, Vec<u8>);

/// Has a piece of files a torrent is being made of hashed by the threads that hash,
/// and `found` told what it came to. The bytes are given back where there is nobody
/// to hash them: that is for whoever has them, then.
pub(crate) fn hashed_elsewhere(piece: u32, bytes: Vec<u8>, found: &mpsc::Sender<Made>) -> Result<(), Vec<u8>> {
    let Some(hashers) = hashers() else {
        return Err(bytes);
    };
    let making = Hashing::Made { piece, bytes, found: found.clone() };
    hashers.send(making).map_err(|mpsc::SendError(unasked)| match unasked {
        Hashing::Made { bytes, .. } => bytes,
        Hashing::Piece { .. } | Hashing::Read { .. } => Vec::new(),
    })
}

/// The threads that hash pieces, for every torrent there is: half as many as the
/// machine runs at once, and four at the most. A disk writes while its pieces are hashed,
/// and several are hashed at once, which one thread that does both cannot. They are
/// begun when the first piece is to be hashed and are there from then on, waiting.
/// `None` where not one could be begun: a piece is hashed by whoever has it then.
fn hashers() -> Option<&'static mpsc::Sender<Hashing>> {
    static HASHERS: OnceLock<Option<mpsc::Sender<Hashing>>> = OnceLock::new();
    let begin = || {
        let (work, asked) = mpsc::channel::<Hashing>();
        let asked = Arc::new(Mutex::new(asked));
        let hasher = |asked: Arc<Mutex<mpsc::Receiver<Hashing>>>| {
            move || {
                loop {
                    // One of them waits for the next piece, and the others for that one.
                    let next = asked.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).recv();
                    // Whoever asked and is no more has said why, or wants it no more.
                    match next {
                        Ok(Hashing::Piece { piece, blocks, info, jobs }) => {
                            let wrong = wrong(&info, piece, &blocks);
                            let _ = jobs.send(Job::Hashed { piece, blocks, wrong });
                        }
                        Ok(Hashing::Read { piece, bytes, info, found }) => {
                            let right = right_as_read(&info, piece, &bytes);
                            let _ = found.send((piece, right, bytes));
                        }
                        Ok(Hashing::Made { piece, bytes, found }) => {
                            let _ = found.send((piece, hash::sha1(&bytes), bytes));
                        }
                        Err(_) => break,
                    }
                }
            }
        };
        let begun = (0..hasher_threads())
            .filter(|_| thread::Builder::new().name("torrent-hash".to_owned()).spawn(hasher(asked.clone())).is_ok())
            .count();
        (begun > 0).then_some(work)
    };
    HASHERS.get_or_init(begin).as_ref()
}

struct Worker {
    info: Arc<Info>,
    files: Files,
    journal: Journal,
    /// Told of every piece that is written or let go of.
    behind: (Arc<Behind>, u64),
    /// The folder the journal is kept in.
    beside: Option<PathBuf>,
    /// Pieces that were hashed and wait to be written or let go of.
    held: HashMap<u32, Vec<Held>>,
    /// Pieces that were found wrong, until it is said what becomes of them; and of
    /// those that are wrong in some of their blocks only, the others, until those have
    /// come again. None of it is counted as the disk's to write.
    kept: HashMap<u32, Vec<Option<Held>>>,
    /// For a piece that was wrong and nobody yet to blame: what each block of it was.
    remembered: HashMap<u32, Vec<[u8; 20]>>,
    whole: Vec<u8>,
    flushed: Instant,
}

impl Disk {
    /// Opens a torrent's files under `dir` and its journal at `journal`, and says what is
    /// here. `report` is called on the disk's thread with everything it does.
    ///
    /// `apart` says of each file whether it is not wanted: such a file is not written
    /// to, and what a piece shared with a wanted file has of it is kept beside the
    /// journal ([`Job::Choose`] says so later).
    ///
    /// This reads the disk, and with [`Start::Check`] all of it: not for a thread that
    /// has anything else to do. That reading is given up when `off` says so, with
    /// nothing found out and nothing written down of it.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        dir: &Path,
        journal: &Path,
        info: Arc<Info>,
        id: [u8; 20],
        start: Start,
        folder: Folder,
        apart: &[bool],
        off: &AtomicBool,
        report: impl Fn(Done) + Send + 'static,
        behind: Arc<Behind>,
    ) -> io::Result<(Disk, Bitfield, Option<Check>)> {
        Disk::open_marking(dir, journal, info, id, start, folder, apart, off, report, behind, false, false)
    }

    /// [`Disk::open`]; with `whole`, all a file will be long is set aside on its disk
    /// when the first of it is written, and it is that long from then
    /// ([`set_aside`]). Without, a file is as long as what was written of it, and
    /// takes what was.
    ///
    /// With `mark`, a file that is not all here goes by a name that says so
    /// ([`UNFINISHED`]), from when the disk is opened until the last of it is written
    /// down, and by its own from then. Without, every file goes by its own, and one
    /// that went by the other is given its own when the disk is opened.
    #[allow(clippy::too_many_arguments)]
    pub fn open_marking(
        dir: &Path,
        journal: &Path,
        info: Arc<Info>,
        id: [u8; 20],
        start: Start,
        folder: Folder,
        apart: &[bool],
        off: &AtomicBool,
        report: impl Fn(Done) + Send + 'static,
        behind: Arc<Behind>,
        whole: bool,
        mark: bool,
    ) -> io::Result<(Disk, Bitfield, Option<Check>)> {
        let mut files = Files::new(dir, &info, &journal.with_extension("parts"), apart, folder)?;
        files.whole = whole;
        let pieces = info.piece_count();
        // Names its files were found by, and not read since: they are read by those,
        // and are the torrent's from when what was written down of them is seen to be
        // in them. Not gone by before that: nor is anything, with them not read.
        let kept_by = files.names.clone();
        let found = match pending(dir, &info, folder, journal, &kept_by)? {
            Pending::Nothing => None,
            // Whoever has the torrent keeps its files somewhere else since.
            Pending::Over => {
                gone_from(&found_path(journal))?;
                None
            }
            // Read before, and not the torrent's: nothing is done here, until it is
            // kept where it was again.
            Pending::Here { refused: true, .. } => return Err(io::Error::other(NOT_THEM)),
            Pending::Here { by, folder, .. } => {
                files.go_by(&info, by.clone())?;
                // With not one of them there, there is nothing to read, and nothing
                // to say of what was found: they are away, as any that are.
                if files.none_there()? {
                    return Err(io::Error::new(io::ErrorKind::NotFound, FILES_GONE));
                }
                if start == Start::Journal {
                    return Err(io::Error::other(FOUND_UNREAD));
                }
                Some((by, folder))
            }
        };
        // Each by the name it is there by, of the two a file may have: its own, and
        // that of a file that is not all here yet.
        files.as_they_are(&info, start != Start::Journal)?;
        // Pieces written down as here, and not one of the torrent's files there:
        // they are somewhere else, as on a disk that is not there now, or were taken
        // away. Which of the two is not for this to say, and what was written down is
        // not written over with nothing for it: nothing is made where they were, and
        // whoever has the torrent is told, to put them back or have them read.
        if start == Start::Journal && files.none_there()? && files.written_in(&Journal::read(journal, &id, pieces)) {
            return Err(io::Error::new(io::ErrorKind::NotFound, FILES_GONE));
        }
        // A torrent names its own files, and may name one as the journal is named, or a
        // folder as the folder the journal is in. So the journals are not kept anywhere
        // under where torrents write; asked of the file system and not of the names,
        // which may be spelt two ways for one folder.
        kept_elsewhere(dir, journal)?;
        let mut check = None;
        let have = match start {
            Start::Journal => {
                let mut have = Journal::read(journal, &id, pieces);
                files.believe(&mut have)?;
                have
            }
            Start::Check | Start::CheckInBackground => {
                let began = Instant::now();
                // What was written down as here, to say afterwards what of it is not.
                let before = Journal::read(journal, &id, pieces);
                let mut told = Instant::now();
                let (mut have, hashed) = read_all(&mut files, &info, off, |piece| {
                    if told.elapsed() >= TOLD_EVERY {
                        told = Instant::now();
                        report(Done::Checking { done: piece, of: pieces });
                    }
                })?;
                // Called off while the last of it was read, or while it was made out
                // what the reading came to: as if before, with nothing written down.
                if off.load(Ordering::Relaxed) {
                    let why = "the reading of the torrent's files was called off";
                    return Err(io::Error::new(io::ErrorKind::Interrupted, why));
                }
                if let Some((by, in_folder)) = found {
                    files.found_to_be(&info, journal, &before, &mut have, by, kept_by, in_folder)?;
                }
                check = Some(Check::of(&info, &before, &have, hashed, began.elapsed()));
                have
            }
        };
        files.keep_only(&have);
        // Those that are not all here go by a name that says so, where that is asked.
        files.settle(&info, journal, &have, mark)?;
        // What was kept apart of a file that is wanted now goes where it belongs.
        files.choose(apart)?;
        let beside = journal.parent().map(Path::to_owned);
        // As it was left, where that is what is here: of a torrent that was not read
        // anew, and has every file it had.
        let as_left = if start == Start::Journal { Journal::as_left(journal, &id, &have) } else { None };
        let journal = match as_left {
            Some(as_left) => as_left,
            None => Journal::begin(journal, &id, &have)?,
        };
        // Behind with more waiting than so much, and never with less than two pieces:
        // a piece is hashed whole, and is not written by halves.
        let most = DISK_BEHIND.max(2 * longest_piece(&info));
        let behind = (behind.clone(), behind.begin(most));
        let mut worker = Worker {
            info: info.clone(),
            files,
            journal,
            beside,
            behind: behind.clone(),
            held: HashMap::new(),
            kept: HashMap::new(),
            remembered: HashMap::new(),
            whole: Vec::new(),
            flushed: Instant::now(),
        };
        // It rests until it is asked something: a torrent that is added and stands
        // still has no thread at all, and no file open.
        worker.rest();
        let (to, asked) = mpsc::channel();
        let resting = Box::new(Resting { worker, asked, report: Box::new(report) });
        let shared = Arc::new(Shared { doing: Mutex::new(Doing::Nobody(resting, false)), changed: Condvar::new() });
        Ok((Disk { jobs: Some(Jobs { to, shared: shared.clone() }), shared, info, behind }, have, check))
    }

    pub fn ask(&self, job: Job) {
        // A thread that is gone said why when it went.
        if let Some(jobs) = &self.jobs {
            // A piece to be hashed is so much more for the disk to have written, from
            // now until it is: counted before it is given, or it might be written
            // before it was counted.
            let given = match &job {
                Job::Check { blocks, .. } => length_of(blocks),
                Job::Mended { blocks, .. } => blocks.iter().flatten().map(|block| block.bytes().len() as u64).sum(),
                _ => 0,
            };
            self.behind.0.given(self.behind.1, given);
            // It is hashed on a thread that does nothing else, and comes to the disk's
            // when it is: which writes meanwhile. By the disk's own, where there is
            // none such.
            let job = match job {
                Job::Check { piece, blocks } => match hashers() {
                    Some(hashers) => {
                        let hashing = Hashing::Piece { piece, blocks, info: self.info.clone(), jobs: jobs.clone() };
                        match hashers.send(hashing) {
                            Ok(()) => return,
                            Err(mpsc::SendError(Hashing::Piece { piece, blocks, .. })) => Job::Check { piece, blocks },
                            Err(_) => return,
                        }
                    }
                    None => Job::Check { piece, blocks },
                },
                job => job,
            };
            if jobs.send(job).is_err() {
                self.behind.0.done(self.behind.1, given);
            }
        }
    }

    /// Waits until everything asked has been done and is safe on the disk; or says
    /// why it is not.
    pub fn close(mut self) -> Result<(), String> {
        self.jobs = None;
        let shared = self.shared.clone();
        let mut doing = shared.doing();
        loop {
            match std::mem::replace(&mut *doing, Doing::Somebody) {
                // It rests: what is left of its work, which those that hash may have
                // for it still, is done here.
                Doing::Nobody(at, _) => {
                    drop(doing);
                    shared.work(at, true);
                    doing = shared.doing();
                }
                Doing::Somebody => doing = shared.changed.wait(doing).unwrap_or_else(PoisonError::into_inner),
                Doing::Ended(ended) => {
                    *doing = Doing::Ended(ended.clone());
                    return ended;
                }
            }
        }
    }

    /// Whether nobody does its work at the moment, there being none.
    #[cfg(test)]
    fn rests(&self) -> bool {
        matches!(*self.shared.doing(), Doing::Nobody(..))
    }
}

impl Worker {
    fn work(&mut self, job: Job) -> io::Result<Option<Done>> {
        match job {
            Job::Check { piece, blocks } => {
                let wrong = wrong(&self.info, piece, &blocks);
                self.work(Job::Hashed { piece, blocks, wrong })
            }
            Job::Hashed { piece, blocks, wrong } => {
                let result = wrong.clone().unwrap_or_else(|| {
                    // What is not as it was when the piece was wrong is what was wrong.
                    let was = self.remembered.remove(&piece).unwrap_or_default();
                    let differs = |(index, block): (usize, &Held)| {
                        was.get(index).filter(|was| **was != hash::sha1(block.bytes()).0).map(|_| index as u32)
                    };
                    Checked::Good { differed: blocks.iter().enumerate().filter_map(differs).collect() }
                });
                // One held under that number already is held no more.
                if let Some(was) = self.held.remove(&piece) {
                    self.behind.0.done(self.behind.1, length_of(&was));
                }
                self.kept.remove(&piece);
                match wrong {
                    // Nothing of a piece that is wrong is for the disk to write, now
                    // or when the disk has caught up: it is kept until it is said what
                    // becomes of it, and nobody is held back for it meanwhile. Held
                    // back for it, the blocks that are to mend it would never be read.
                    Some(_) => {
                        self.behind.0.done(self.behind.1, length_of(&blocks));
                        self.kept.insert(piece, blocks.into_iter().map(Some).collect());
                    }
                    None => drop(self.held.insert(piece, blocks)),
                }
                Ok(Some(Done::Checked { piece, result }))
            }
            Job::Save { piece } => {
                let Some(blocks) = self.held.remove(&piece) else { return Ok(None) };
                self.whole.clear();
                for block in &blocks {
                    self.whole.extend_from_slice(block.bytes());
                }
                let whole = std::mem::take(&mut self.whole);
                let written = self.files.write(piece, &whole);
                self.whole = whole;
                self.behind.0.done(self.behind.1, length_of(&blocks));
                written?;
                self.journal.pending.push(piece);
                self.files.came(piece);
                Ok(None)
            }
            Job::Keep { piece, but } => {
                if let Some(kept) = self.kept.get_mut(&piece) {
                    for block in but {
                        if let Some(place) = kept.get_mut(block as usize) {
                            *place = None;
                        }
                    }
                }
                Ok(None)
            }
            Job::Mended { piece, blocks } => {
                // Each block is the one that came again, or else the one that was kept:
                // of which only those that came are counted as the disk's to write.
                let mut all = self.kept.remove(&piece).unwrap_or_default();
                all.resize_with(all.len().max(blocks.len()), || None);
                let bytes = |block: &Held| block.bytes().len() as u64;
                let (mut were_kept, mut came_now) = (all.iter().flatten().map(bytes).sum::<u64>(), 0);
                for (place, came) in all.iter_mut().zip(blocks) {
                    if let Some(came) = came {
                        came_now += bytes(&came);
                        were_kept -= place.replace(came).as_ref().map_or(0, bytes);
                    }
                }
                match all.into_iter().collect::<Option<Vec<Held>>>() {
                    // All of it is the disk's to write if it is right now.
                    Some(blocks) => {
                        self.behind.0.given(self.behind.1, were_kept);
                        self.work(Job::Check { piece, blocks })
                    }
                    // The torrent counted blocks that are not here: it is told the
                    // piece is wrong, and fetches it again.
                    None => {
                        self.behind.0.done(self.behind.1, came_now);
                        Ok(Some(Done::Checked { piece, result: Checked::Bad }))
                    }
                }
            }
            Job::Discard { piece, remember } => {
                // One that was found wrong, all of it; or one that was right and is
                // wanted no more, which was the disk's to write.
                let wrong: Option<Vec<Held>> = self.kept.remove(&piece).and_then(|kept| kept.into_iter().collect());
                let right = self.held.remove(&piece);
                if let Some(blocks) = &right {
                    self.behind.0.done(self.behind.1, length_of(blocks));
                }
                if let Some(blocks) = wrong.or(right).filter(|_| remember) {
                    self.remembered.insert(piece, blocks.iter().map(|block| hash::sha1(block.bytes()).0).collect());
                }
                Ok(None)
            }
            Job::Read { peer, request } => {
                let mut data = vec![0; request.length as usize];
                self.files.read(request.piece, request.begin, &mut data)?;
                Ok(Some(Done::Read { peer, request, data }))
            }
            Job::Leaves { peer, request, pieces } => {
                // A megabyte at a time, which is so many blocks: only their hashes
                // are kept of what is read.
                let (mut leaves, mut read, mut right) = (Vec::new(), vec![0; 64 * BLOCK as usize], true);
                for piece in pieces {
                    let (length, from) = (self.info.layout.piece_len(piece), leaves.len());
                    let mut begin = 0;
                    while begin < length {
                        let now = (length - begin).min(read.len() as u32) as usize;
                        self.files.read(piece, begin, &mut read[..now])?;
                        leaves.extend(read[..now].chunks(BLOCK as usize).map(hash::sha256));
                        begin += now as u32;
                    }
                    // A file that was changed under us since it was found whole: what
                    // is in it now is not what the root is the root of.
                    right &= self.info.piece_is_right_v2(piece, &leaves[from..]) == Some(true);
                }
                Ok(Some(Done::Leaves { peer, request, leaves: right.then_some(leaves) }))
            }
            Job::Move { to, answer, carried } => {
                // The journals are not kept anywhere under where a torrent writes:
                // there no more than where it was. And where the files are is
                // nowhere to take them, by whatever name it is called.
                let looked = |to: &Path| -> io::Result<(PathBuf, bool, bool)> {
                    // Files are taken from one name to another, and in a storage
                    // there are no names to take them by.
                    if storage::in_storage(to) || self.files.bound.is_some() {
                        return Err(storage::by_name_only("the torrent's files are not taken there"));
                    }
                    // The folders made for it are named in those they are in, safely.
                    let given = std::path::absolute(to)?;
                    let had = given.ancestors().find(|at| at.exists()).map(Path::to_owned);
                    fs::create_dir_all(&given)?;
                    let made = had.and_then(|had| Some(given.strip_prefix(had).ok()?.components().count()));
                    let to = fs::canonicalize(&given)?;
                    to.ancestors().skip(1).take(made.unwrap_or(0)).try_for_each(made_safe)?;
                    let under = match &self.beside {
                        Some(beside) => fs::canonicalize(beside)?.starts_with(&to),
                        None => false,
                    };
                    let here = fs::canonicalize(&self.files.dir).is_ok_and(|here| here == to);
                    Ok((to, under, here))
                };
                let moved = match looked(&to) {
                    Ok((_, true, _)) => Err(NotMoved::Refused(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "journals are kept inside the folder the torrent's files would go in",
                    ))),
                    // Where they are, by whatever name: nothing to take anywhere.
                    Ok((at, false, true)) => {
                        self.files.known_as(&self.info, &at).map(|()| Vec::new()).map_err(NotMoved::Refused)
                    }
                    Ok((at, false, false)) => self.files.move_to(&self.info, &at, &How::SYSTEM, &carried),
                    Err(error) => Err(NotMoved::Refused(error)),
                };
                match moved {
                    // Where they are now, as the system has it and not as it was
                    // asked for: a name for that folder may be one for another later.
                    Ok(left) => Ok(Some(Done::Moved { to: self.files.dir.clone(), result: Ok(left), answer })),
                    Err(NotMoved::Refused(error)) => {
                        Ok(Some(Done::Moved { to, result: Err(error.to_string()), answer }))
                    }
                    Err(NotMoved::Failed(error)) => {
                        let _ = answer.send(Err(error.to_string()));
                        Err(error)
                    }
                }
            }
            Job::Choose { apart, answer } => {
                let chosen = self.files.choose(&apart);
                let _ = answer.send(chosen.as_ref().map(|_| ()).map_err(|error| error.to_string()));
                chosen?;
                Ok(None)
            }
            Job::Give { piece, begin, length, answer } => {
                // Whoever asked has gone elsewhere in the file, or away: nothing is read
                // for nobody, ahead of what somebody waits for.
                if answer.is_closed() {
                    return Ok(None);
                }
                let mut data = vec![0; length as usize];
                match self.files.read(piece, begin, &mut data) {
                    Ok(()) => {
                        // Whoever asked may have gone elsewhere meanwhile.
                        let _ = answer.send(Ok(data));
                        Ok(None)
                    }
                    // What a peer could not be given either: the torrent stops for it.
                    Err(error) => {
                        let _ = answer.send(Err(io::Error::new(error.kind(), error.to_string())));
                        Err(error)
                    }
                }
            }
        }
    }

    /// The files first, and only then the journal that says what is in them.
    /// Lets go of every file that is open, the journal with them: nothing waits to
    /// be written down, and what was written through them and is not safe yet is
    /// made so by their names, when the time comes.
    fn rest(&mut self) {
        self.files.open.clear();
        // The journal only where it is known again for the file it was: on a disk
        // that has no way to say so it stays open.
        if self.journal.which.is_some() {
            self.journal.file = None;
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flushed = Instant::now();
        if !self.journal.pending.is_empty() {
            self.files.sync()?;
            self.journal.write_down()?;
        }
        // And the files that are all here by what was written down go by their own
        // names from now.
        self.files.finish(&self.info, &self.journal.path)
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        self.jobs = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: [u8; 20] = [7; 20];

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("torrent-drive-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn having(pieces: u32, which: &[u32]) -> Bitfield {
        let mut have = Bitfield::new(pieces);
        for piece in which {
            have.set(*piece, true);
        }
        have
    }

    /// Three files of ten, twenty and ten bytes in pieces of sixteen: the first piece
    /// ends the first file and begins the second, the second ends that and begins the
    /// third, and the third is the rest of the third.
    fn three_files() -> (Info, Vec<u8>) {
        use torrent_core::bencode::Item;
        let all: Vec<u8> = (0..40u8).collect();
        let file = |name: &str, length: i64| {
            Item::dict([("length", Item::from(length)), ("path", Item::list([Item::from(name)]))])
        };
        let pieces: Vec<u8> = all.chunks(16).flat_map(|piece| hash::sha1(piece).0).collect();
        let info = Item::dict([
            ("files", Item::list([file("a", 10), file("b", 20), file("c", 10)])),
            ("name", Item::from("three")),
            ("piece length", Item::from(16i64)),
            ("pieces", Item::from(&pieces[..])),
        ]);
        (Info::from_bytes(&info.encode(), &Default::default()).unwrap().0, all)
    }

    #[test]
    fn files_given_other_names_and_a_folder_given_another_are_found_by_what_is_in_them() {
        use torrent_core::bencode::Item;
        let dir = scratch("found");
        // Three files of eighty, ten and sixty-four bytes in pieces of sixteen, the
        // last in a folder: the first and the last have pieces to themselves.
        let all: Vec<u8> = (0..154u8).map(|byte| byte.wrapping_mul(11) ^ 5).collect();
        let file = |path: &[&str], length: i64| {
            Item::dict([
                ("length", Item::from(length)),
                ("path", Item::list(path.iter().map(|part| Item::from(*part)))),
            ])
        };
        let pieces: Vec<u8> = all.chunks(16).flat_map(|piece| hash::sha1(piece).0).collect();
        let described = Item::dict([
            ("files", Item::list([file(&["a.bin"], 80), file(&["c.txt"], 10), file(&["in", "b.bin"], 64)])),
            ("name", Item::from("set")),
            ("piece length", Item::from(16i64)),
            ("pieces", Item::from(&pieces[..])),
        ]);
        let info = Arc::new(Info::from_bytes(&described.encode(), &Default::default()).unwrap().0);
        let (id, off, wanted) = ([7; 20], AtomicBool::new(false), [false; 3]);
        let (kept, journal) = (dir.join("files/set"), dir.join("state/set.journal"));
        fs::create_dir_all(kept.join("in")).unwrap();
        fs::write(kept.join("a.bin"), &all[..80]).unwrap();
        fs::write(kept.join("c.txt"), &all[80..90]).unwrap();
        fs::write(kept.join("in/b.bin"), &all[90..]).unwrap();
        let look = |kept: &Path, not: &[PathBuf]| {
            found_again(kept, &journal, &info, &id, Folder::Own, &wanted, || not.to_vec(), &off).unwrap()
        };
        // With nothing written down of it, nothing of it is gone from anywhere.
        fs::rename(kept.join("a.bin"), kept.join("A, as I call it.bin")).unwrap();
        assert_eq!(look(&kept, &[]), None);
        drop(Journal::begin(&journal, &id, &having(10, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9])).unwrap());
        // One by another name, beside one as long that is other bytes: found, and
        // nothing written of it for that.
        fs::write(kept.join("0 as long.bin"), [9; 80]).unwrap();
        let named =
            |names: &[(usize, &str)]| names.iter().map(|(file, way)| (*file, PathBuf::from(way))).collect::<Vec<_>>();
        let found = look(&kept, &[]).unwrap();
        assert_eq!(found, Found { folder: None, names: named(&[(0, "A, as I call it.bin")]), files: 1 });
        assert!(names(&journal).unwrap().is_empty() && !unread_mark(&journal).exists());
        assert!(any_gone(&kept, &journal, &info, &id, Folder::Own, &wanted).unwrap());
        // Not one that is another torrent's own, nor one in a folder that is.
        assert_eq!(look(&kept, &[kept.join("A, as I call it.bin")]), None);
        assert_eq!(look(&kept, std::slice::from_ref(&kept)), None);
        // Said to be gone by, it is gone by to be read, and by nothing else until it
        // has been: it is the torrent's file from when what it had of it is in it.
        let by = |found: &Found| -> Names {
            let way = |way: &PathBuf| way.iter().map(|part| part.to_str().unwrap().to_owned()).collect();
            found.names.iter().map(|(file, at)| (*file, way(at))).collect()
        };
        let open = |kept: &Path, start: Start| {
            Disk::open(kept, &journal, info.clone(), id, start, Folder::Own, &wanted, &off, |_| {}, Behind::new())
        };
        let read = |kept: &Path| {
            let (disk, have, _) = open(kept, Start::Check).unwrap();
            disk.close().unwrap();
            have.ones().collect::<Vec<_>>()
        };
        name(&journal, &by(&found), None).unwrap();
        assert!(unread_mark(&journal).exists() && names(&journal).unwrap().is_empty());
        assert!(open(&kept, Start::Journal).is_err_and(|why| why.to_string() == FOUND_UNREAD));
        assert_eq!(read(&kept), [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(look(&kept, &[]), None);
        assert!(
            !found_path(&journal).exists() && !any_gone(&kept, &journal, &info, &id, Folder::Own, &wanted).unwrap()
        );
        let places = places(&kept, &info, Folder::Own, &journal).unwrap();
        assert_eq!(places[0].as_deref(), Some(kept.join("A, as I call it.bin").as_path()));
        assert!(!none_there(&kept, &info, Folder::Own, &journal).unwrap());
        // Another put in a folder under it: found too, with the first as it was. One
        // that is too short to have a piece to itself is not known from another.
        fs::create_dir_all(kept.join("sorted/deep")).unwrap();
        fs::rename(kept.join("in/b.bin"), kept.join("sorted/deep/B.bin")).unwrap();
        fs::rename(kept.join("c.txt"), kept.join("notes.txt")).unwrap();
        let found = look(&kept, &[]).unwrap();
        assert_eq!(found.names, named(&[(0, "A, as I call it.bin"), (2, "sorted/deep/B.bin")]));
        assert_eq!((found.files, &found.folder), (1, &None));
        name(&journal, &by(&found), None).unwrap();
        // Read by the names they have: all that is in them is here, by the hashes.
        assert_eq!(read(&kept), [0, 1, 2, 3, 4, 6, 7, 8, 9]);
        // Given its own name again, it is by that: no other is kept of it.
        fs::rename(kept.join("A, as I call it.bin"), kept.join("a.bin")).unwrap();
        fs::rename(kept.join("notes.txt"), kept.join("c.txt")).unwrap();
        let found = look(&kept, &[]).unwrap();
        assert_eq!((found.names.clone(), found.files), (named(&[(2, "sorted/deep/B.bin")]), 1));
        name(&journal, &by(&found), None).unwrap();
        assert_eq!(read(&kept), [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(names(&journal).unwrap(), by(&found));

        // One as long, and like it at both ends, that is not it in between: found,
        // as far as was looked; and read, it is not the torrent's. It is not gone by,
        // nothing of it is taken for the torrent's, and it is not found again.
        let (hidden, like_it) = (dir.join("hidden.bin"), kept.join("A, or so it looks.bin"));
        fs::rename(kept.join("a.bin"), &hidden).unwrap();
        let mut nearly = all[..80].to_vec();
        nearly[32..48].fill(0);
        fs::write(&like_it, &nearly).unwrap();
        let found = look(&kept, &[]).unwrap();
        assert_eq!(found.names, named(&[(0, "A, or so it looks.bin"), (2, "sorted/deep/B.bin")]));
        name(&journal, &by(&found), None).unwrap();
        assert_eq!(read(&kept), [5, 6, 7, 8, 9]);
        assert_eq!(names(&journal).unwrap(), by(&Found { names: named(&[(2, "sorted/deep/B.bin")]), ..found }));
        assert!(fs::read(&like_it).unwrap() == nearly && !kept.join("a.bin").exists());
        drop(Journal::begin(&journal, &id, &having(10, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9])).unwrap());
        assert_eq!(look(&kept, &[]), None);
        fs::remove_file(&like_it).unwrap();
        fs::rename(&hidden, kept.join("a.bin")).unwrap();

        // One that did not all come is as long as what came of it, and is found by
        // that: and is not one that is shorter than what was written of it.
        let part = kept.join("a, what came of it.bin");
        fs::rename(kept.join("a.bin"), &hidden).unwrap();
        fs::write(&part, &all[..48]).unwrap();
        drop(Journal::begin(&journal, &id, &having(10, &[0, 1, 2])).unwrap());
        let found = look(&kept, &[]).unwrap();
        assert_eq!(found.names, named(&[(0, "a, what came of it.bin"), (2, "sorted/deep/B.bin")]));
        fs::write(&part, &all[..40]).unwrap();
        assert_eq!(look(&kept, &[]), None);
        fs::remove_file(&part).unwrap();
        fs::rename(&hidden, kept.join("a.bin")).unwrap();
        drop(Journal::begin(&journal, &id, &having(10, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9])).unwrap());

        // One that is the torrent's file but for its beginning, which is of a piece it
        // has with the file before it: found, as far as was looked, and read, it is
        // not the torrent's, with the file before it there to say so. It stays as it is.
        let (hidden_b, like_b) = (dir.join("hidden b.bin"), kept.join("B, but for its beginning.bin"));
        fs::rename(kept.join("sorted/deep/B.bin"), &hidden_b).unwrap();
        let mut nearly_b = all[90..].to_vec();
        nearly_b[..6].fill(0);
        fs::write(&like_b, &nearly_b).unwrap();
        let found = look(&kept, &[]).unwrap();
        assert_eq!(found.names, named(&[(2, "B, but for its beginning.bin")]));
        name(&journal, &by(&found), None).unwrap();
        assert_eq!(read(&kept), [0, 1, 2, 3, 4]);
        assert_eq!(names(&journal).unwrap(), by(&Found { names: named(&[(2, "sorted/deep/B.bin")]), ..found }));
        assert!(fs::read(&like_b).unwrap() == nearly_b && !found_path(&journal).exists());
        fs::remove_file(&like_b).unwrap();
        fs::rename(&hidden_b, kept.join("sorted/deep/B.bin")).unwrap();
        drop(Journal::begin(&journal, &id, &having(10, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9])).unwrap());

        // A file found by another name, and given its own again before it was read:
        // what was found is of a name no file is by, and is nothing to go by.
        fs::rename(kept.join("a.bin"), kept.join("a, for a while.bin")).unwrap();
        let found = look(&kept, &[]).unwrap();
        name(&journal, &by(&found), None).unwrap();
        assert!(open(&kept, Start::Journal).is_err_and(|why| why.to_string() == FOUND_UNREAD));
        fs::rename(kept.join("a, for a while.bin"), kept.join("a.bin")).unwrap();
        let (disk, have, _) = open(&kept, Start::Journal).unwrap();
        disk.close().unwrap();
        assert!(have.all() && !found_path(&journal).exists());

        // The folder by another name, beside others: one that has files as long by
        // the same names and is other bytes; one that is like it as far as is looked,
        // and is not it; and one with a name in it that leads into the folder itself.
        let files_in = dir.join("files");
        let (decoy, like_it, linked, now) = (
            files_in.join("a set"),
            files_in.join("b set"),
            files_in.join("linked"),
            files_in.join("the set, renamed"),
        );
        fs::create_dir_all(decoy.join("sorted/deep")).unwrap();
        fs::write(decoy.join("a.bin"), [3; 80]).unwrap();
        fs::write(decoy.join("sorted/deep/B.bin"), [3; 64]).unwrap();
        fs::create_dir_all(like_it.join("sorted/deep")).unwrap();
        fs::write(like_it.join("a.bin"), &nearly).unwrap();
        fs::write(like_it.join("sorted/deep/B.bin"), &all[90..]).unwrap();
        fs::rename(&kept, &now).unwrap();
        // And one that is it but for a file that is a name leading somewhere else.
        #[cfg(unix)]
        {
            fs::create_dir_all(&linked).unwrap();
            fs::write(linked.join("a.bin"), &all[..80]).unwrap();
            std::os::unix::fs::symlink(now.join("sorted"), linked.join("sorted")).unwrap();
            let leaf = files_in.join("leaf linked");
            fs::create_dir_all(leaf.join("sorted/deep")).unwrap();
            fs::write(leaf.join("a.bin"), &all[..80]).unwrap();
            fs::write(leaf.join("sorted/deep/B.bin"), &all[90..]).unwrap();
            std::os::unix::fs::symlink(now.join("c.txt"), leaf.join("c.txt")).unwrap();
        }
        // Found, as far as was looked, is the one that is like it: read, it is not
        // the torrent's folder, which is said, with nothing written or made there,
        // and what is written down of the torrent as it was.
        let found = look(&kept, &[]).unwrap();
        assert_eq!(found, Found { folder: Some(like_it.clone()), names: named(&[(2, "sorted/deep/B.bin")]), files: 2 });
        name(&journal, &by(&found), Some(&like_it)).unwrap();
        // Names found there since are of files in the folder that was found, still.
        name(&journal, &by(&found), None).unwrap();
        assert_eq!(super::found(&journal).unwrap().unwrap().1, Some(real(&like_it)));
        // Nor is anything there taken away as the torrent's, before it is read.
        let nothing_taken = || {
            let left = take_away(&like_it, &info, &journal, &id, Folder::Own).unwrap();
            left.len() == 2 && like_it.join("a.bin").exists() && like_it.join("sorted/deep/B.bin").exists()
        };
        assert!(nothing_taken());
        assert!(open(&like_it, Start::Check).is_err_and(|why| why.to_string() == NOT_THEM));
        assert!(fs::read(like_it.join("a.bin")).unwrap() == nearly && !like_it.join("c.txt").exists());
        assert!(Journal::read(&journal, &id, 10).all());
        // Nor after, for as long as the torrent is kept there: it is not opened
        // there, read or not, and nothing there is taken away.
        assert!(open(&like_it, Start::Journal).is_err_and(|why| why.to_string() == NOT_THEM));
        assert!(open(&like_it, Start::Check).is_err_and(|why| why.to_string() == NOT_THEM));
        assert!(nothing_taken());
        // It is not found again: the folder is, by its other name, and is read.
        let found = look(&kept, &[]).unwrap();
        assert_eq!(found, Found { folder: Some(now.clone()), names: named(&[(2, "sorted/deep/B.bin")]), files: 3 });
        // Not a folder that is another torrent's, or has a file of one in it.
        assert_eq!(look(&kept, std::slice::from_ref(&now)), None);
        assert_eq!(look(&kept, &[now.join("whatever.bin")]), None);
        name(&journal, &by(&found), Some(&now)).unwrap();
        assert_eq!(read(&now), [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert!(!found_path(&journal).exists() && names(&journal).unwrap() == by(&found));
        assert_eq!(look(&now, &[]), None);
        // What is taken away of the torrent is the files by the names they have.
        assert_eq!(take_away(&now, &info, &journal, &id, Folder::Own).unwrap(), Vec::<PathBuf>::new());
        assert!(!now.join("sorted/deep/B.bin").exists() && !now.join("a.bin").exists());

        // A torrent that is one file, kept among whatever else is in a folder: found
        // by another name, in a folder under it, and not looked for far under.
        let one: Vec<u8> = (0..100u8).map(|byte| byte.wrapping_mul(3) ^ 77).collect();
        let pieces: Vec<u8> = one.chunks(16).flat_map(|piece| hash::sha1(piece).0).collect();
        let described = Item::dict([
            ("length", Item::from(100i64)),
            ("name", Item::from("one.bin")),
            ("piece length", Item::from(16i64)),
            ("pieces", Item::from(&pieces[..])),
        ]);
        let info = Info::from_bytes(&described.encode(), &Default::default()).unwrap().0;
        let (among, journal) = (dir.join("among"), dir.join("state/one.journal"));
        fs::create_dir_all(among.join("films/old/older/oldest")).unwrap();
        drop(Journal::begin(&journal, &id, &having(7, &[0, 1, 2, 3, 4, 5, 6])).unwrap());
        let look = || found_again(&among, &journal, &info, &id, Folder::Own, &[false], Vec::new, &off).unwrap();
        assert_eq!(look(), None);
        fs::write(among.join("films/old/older/oldest/one.bin"), &one).unwrap();
        assert_eq!(look(), None);
        fs::rename(among.join("films/old/older/oldest/one.bin"), among.join("films/One (1999).bin")).unwrap();
        assert_eq!(look(), Some(Found { folder: None, names: named(&[(0, "films/One (1999).bin")]), files: 1 }));
        // One that is not all here is known by the pieces of it that are: and is not
        // the file, where a piece that is written down as here is not in it.
        let mut part = vec![0u8; 100];
        part[32..64].copy_from_slice(&one[32..64]);
        fs::write(among.join("films/One (1999).bin"), &part).unwrap();
        assert_eq!(look(), None);
        drop(Journal::begin(&journal, &id, &having(7, &[2, 3])).unwrap());
        assert_eq!(look(), Some(Found { folder: None, names: named(&[(0, "films/One (1999).bin")]), files: 1 }));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_is_here_already_is_told_from_one_as_long_and_put_where_nothing_is_and_the_file_is_wanted() {
        use torrent_core::bencode::Item;
        let dir = scratch("alike");
        // Three files of forty, eighty and forty bytes in pieces of sixteen: the
        // second has pieces to itself, from the eighth byte of it on.
        let all: Vec<u8> = (0..160u8).map(|byte| byte.wrapping_mul(7)).collect();
        let file = |name: &str, length: i64| {
            Item::dict([("length", Item::from(length)), ("path", Item::list([Item::from(name)]))])
        };
        let pieces: Vec<u8> = all.chunks(16).flat_map(|piece| hash::sha1(piece).0).collect();
        let info = Item::dict([
            ("files", Item::list([file("a", 40), file("b", 80), file("c", 40)])),
            ("name", Item::from("three")),
            ("piece length", Item::from(16i64)),
            ("pieces", Item::from(&pieces[..])),
        ]);
        let info = Info::from_bytes(&info.encode(), &Default::default()).unwrap().0;
        assert_eq!(pieces_all_in(&info, 1), Some([(3, 8), (6, 56)]));
        let wanted = [false; 3];
        assert_eq!(lengths_to_look_for(&info, &wanted), vec![40, 80]);
        assert_eq!(lengths_to_look_for(&info, &[false, true, false]), vec![40]);

        // Files that are here: the second by another name; one as long that is other
        // bytes, one that is the same but for its last piece, and a link to the right one.
        let (here, journal) = (dir.join("here"), dir.join("state/one.journal"));
        fs::create_dir_all(&here).unwrap();
        let (right, other, nearly, link) =
            (here.join("right"), here.join("other"), here.join("nearly"), here.join("link"));
        fs::write(&right, &all[40..120]).unwrap();
        fs::write(&other, vec![9u8; 80]).unwrap();
        let mut spoiled = all[40..120].to_vec();
        spoiled[70] ^= 1;
        fs::write(&nearly, &spoiled).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&right, &link).unwrap();
        let said = |paths: &[&PathBuf]| paths.iter().map(|path| (80u64, (*path).clone())).collect::<Vec<_>>();
        let off = AtomicBool::new(false);
        assert_eq!(alike(&info, &wanted, &said(&[&other, &nearly, &link]), &off), Vec::new());
        let found = alike(&info, &wanted, &said(&[&other, &nearly, &link, &right]), &off);
        assert_eq!(found, vec![Like { file: 1, at: right.clone() }]);
        // Not of a file that is not wanted; nor when it is called off.
        assert_eq!(alike(&info, &[false, true, false], &said(&[&right]), &off), Vec::new());
        assert_eq!(alike(&info, &wanted, &said(&[&right]), &AtomicBool::new(true)), Vec::new());

        // Put where the torrent's file goes, by the torrent's name for it, as a file
        // of its own: what is written to the one is not written to the other.
        let files = dir.join("files");
        let put = files.join("three").join("b");
        assert_eq!(bring(&files, &info, Folder::Named, &journal, &[false, true, false], &found, &off).unwrap(), 0);
        assert!(!put.exists());
        assert_eq!(bring(&files, &info, Folder::Named, &journal, &wanted, &found, &off).unwrap(), 1);
        assert!(fs::read(&put).unwrap() == all[40..120]);
        fs::write(&put, b"its own").unwrap();
        assert!(fs::read(&right).unwrap() == all[40..120]);
        // Nothing that is there is written over.
        assert_eq!(bring(&files, &info, Folder::Named, &journal, &wanted, &found, &off).unwrap(), 0);
        assert!(fs::read(&put).unwrap() == b"its own");
        // One that is by now a link to the file, and no file, is not taken: what is
        // put there is a file of the torrent's own or nothing.
        fs::remove_file(&put).unwrap();
        #[cfg(unix)]
        {
            assert_eq!(
                bring(&files, &info, Folder::Named, &journal, &wanted, &[Like { file: 1, at: link.clone() }], &off)
                    .unwrap(),
                0
            );
            assert!(fs::symlink_metadata(&put).is_err());
        }
        // Nor is a pipe by a file's name waited at for somebody to write to it.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let pipe = here.join("pipe");
            let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
            // SAFETY: the name is a string that ends in a zero, there for the call.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            assert!(opened_itself(&pipe, 0).is_err());
            assert_eq!(alike(&info, &wanted, &said(&[&pipe]), &off), Vec::new());
        }
        // Nor one that is not as long as it was.
        assert_eq!(
            bring(&files, &info, Folder::Named, &journal, &wanted, &[Like { file: 0, at: right.clone() }], &off)
                .unwrap(),
            0
        );
        // One that is not there to be taken is not, and nothing is left by its name.
        let gone = vec![Like { file: 1, at: here.join("gone") }];
        assert_eq!(bring(&files, &info, Folder::Named, &journal, &wanted, &gone, &off).unwrap(), 0);
        assert!(!put.exists());
        // Written anew, where the disk has no way to have one file's bytes be two's.
        anew(&right, &put, &AtomicU64::new(0), &off).unwrap();
        assert!(fs::read(&put).unwrap() == all[40..120]);

        // Many files of one length, as an archive in parts is, and as many that are
        // here: each is found by its own, in order, and none is taken for two.
        let parts: Vec<Vec<u8>> =
            (0..40u8).map(|part| (0..32u8).map(|byte| byte ^ part.wrapping_mul(37)).collect()).collect();
        let all: Vec<u8> = parts.concat();
        let pieces: Vec<u8> = all.chunks(16).flat_map(|piece| hash::sha1(piece).0).collect();
        let names: Vec<String> = (0..parts.len()).map(|part| format!("part{part:02}")).collect();
        let info = Item::dict([
            ("files", Item::list(names.iter().map(|name| file(name, 32)))),
            ("name", Item::from("parts")),
            ("piece length", Item::from(16i64)),
            ("pieces", Item::from(&pieces[..])),
        ]);
        let info = Info::from_bytes(&info.encode(), &Default::default()).unwrap().0;
        let mut here_are = Vec::new();
        for (part, bytes) in parts.iter().enumerate() {
            let at = here.join(format!("other name {part:02}"));
            fs::write(&at, bytes).unwrap();
            here_are.push((32u64, at));
        }
        // The first of them twice over, by the name of the last: taken once.
        let twin = here.join("part39");
        fs::write(&twin, &parts[0]).unwrap();
        here_are.push((32, twin));
        let found = alike(&info, &[false; 40], &here_are, &off);
        assert_eq!(found.len(), 40);
        for (part, like) in found.iter().enumerate() {
            assert_eq!((like.file, &like.at), (part, &here_are[part].1));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_set_aside_whole_is_as_long_as_it_will_be_from_the_first_of_it_that_is_written() {
        let dir = scratch("whole");
        let (info, all) = three_files();
        for whole in [false, true] {
            let files_in = dir.join(if whole { "whole" } else { "as it comes" });
            let parts = dir.join(format!("state/{whole}.parts"));
            let mut files = Files::new(&files_in, &info, &parts, &[false; 3], Folder::Named).unwrap();
            files.whole = whole;
            // The first piece is the ten bytes of the first file and six of the
            // second, which is twenty long; the third is not written to.
            files.write(0, &all[..16]).unwrap();
            let length = |name: &str| fs::metadata(files_in.join("three").join(name)).unwrap().len();
            assert_eq!((length("a"), length("b")), (10, if whole { 20 } else { 6 }));
            assert!(!files_in.join("three/c").exists());
            // What was written is what is read, whatever was set aside after it.
            let mut read = vec![0; 16];
            files.read(0, 0, &mut read).unwrap();
            assert_eq!(read, &all[..16]);
        }
        // And the disk has kept the room, where it says what a file takes of it.
        let path = dir.join("set aside");
        let file = File::create(&path).unwrap();
        set_aside(&file, 1 << 20).unwrap();
        set_aside(&file, 1 << 10).unwrap();
        assert_eq!(file.metadata().unwrap().len(), 1 << 20);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert!(std::os::unix::fs::MetadataExt::blocks(&file.metadata().unwrap()) * 512 >= 1 << 20);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_is_not_all_here_goes_by_a_name_that_says_so_and_by_its_own_when_it_is() {
        let dir = scratch("unfinished");
        let (info, all) = three_files();
        let info = Arc::new(info);
        let (said, hears) = mpsc::channel();
        let (files_in, journal) = (dir.join("files"), dir.join("state/unfinished.journal"));
        let off = AtomicBool::new(false);
        let open = |start: Start, mark: bool| {
            let said = said.clone();
            let report = move |done| drop(said.send(done));
            let (apart, behind, info) = ([false; 3], Behind::new(), info.clone());
            let (to, journal) = (&files_in, &journal);
            Disk::open_marking(to, journal, info, ID, start, Folder::Named, &apart, &off, report, behind, false, mark)
                .unwrap()
        };
        let rested = |disk: &Disk| {
            let began = Instant::now();
            while !disk.rests() {
                assert!(began.elapsed() < Duration::from_secs(30), "a disk that is asked nothing and does not rest");
                thread::sleep(Duration::from_millis(20));
            }
        };
        let written = |disk: &Disk, piece: u32| {
            let bytes = &all[piece as usize * 16..(piece as usize * 16 + 16).min(all.len())];
            disk.ask(Job::Check { piece, blocks: vec![Held { frame: bytes.to_vec(), at: 0 }] });
            match hears.recv_timeout(Duration::from_secs(30)) {
                Ok(Done::Checked { piece: checked, result: Checked::Good { .. } }) => assert_eq!(checked, piece),
                _ => panic!("nothing of a piece that was to be hashed"),
            }
            disk.ask(Job::Save { piece });
            rested(disk);
        };
        // Which of the three are there, by their own names and by the other.
        let there = || {
            let by = |name: &str| files_in.join("three").join(name).exists();
            let both = |name: &str| (by(name), by(&format!("{name}{UNFINISHED}")));
            [both("a"), both("b"), both("c")]
        };
        let marked_are = || names(&journal).unwrap().into_keys().collect::<Vec<_>>();

        // Nothing of it is here: every file is to go by the other name, and none is made.
        let (disk, have, _) = open(Start::Journal, true);
        assert!(have.none());
        assert_eq!((there(), marked_are()), ([(false, false); 3], vec![0, 1, 2]));
        // The first piece is all the first file wanted, and the beginning of the second:
        // the one goes by its own name once that is written down, the other does not.
        written(&disk, 0);
        assert_eq!((there(), marked_are()), ([(true, false), (false, true), (false, false)], vec![1, 2]));
        disk.close().unwrap();

        // A run that ended between a file being given its own name and that being
        // written down: it is found by its own, has what it had, and not being all
        // here is given the other again.
        let three = files_in.join("three");
        fs::rename(three.join(format!("b{UNFINISHED}")), three.join("b")).unwrap();
        let (disk, have, _) = open(Start::Journal, true);
        assert_eq!(have.ones().collect::<Vec<_>>(), [0]);
        assert_eq!((there(), marked_are()), ([(true, false), (false, true), (false, false)], vec![1, 2]));
        disk.close().unwrap();
        // Not asked for any more, each goes by its own; and asked for again, not.
        let (disk, have, _) = open(Start::Journal, false);
        assert_eq!(have.ones().collect::<Vec<_>>(), [0]);
        assert_eq!((there(), marked_are()), ([(true, false), (true, false), (false, false)], vec![]));
        assert!(!names_path(&journal).exists());
        disk.close().unwrap();
        let (disk, _, _) = open(Start::Journal, true);
        assert_eq!((there(), marked_are()), ([(true, false), (false, true), (false, false)], vec![1, 2]));
        // Something is by the name a file is to have: it is not written over, the
        // file stays by the name it has, and is given its own when that is free.
        fs::write(three.join("c"), b"somebody's").unwrap();
        written(&disk, 2);
        assert_eq!(there(), [(true, false), (false, true), (true, true)]);
        assert_eq!(fs::read(three.join("c")).unwrap(), b"somebody's");
        fs::remove_file(three.join("c")).unwrap();
        written(&disk, 1);
        assert_eq!((there(), marked_are()), ([(true, false); 3], vec![]));
        assert!(!names_path(&journal).exists());
        assert!(fs::read(three.join("b")).unwrap() == all[10..30] && fs::read(three.join("c")).unwrap() == all[30..]);
        disk.close().unwrap();

        // Files a torrent left when it was taken away, by the names they had, are its
        // files when it is added again and they are read: asked for or not.
        fs::remove_dir_all(dir.join("state")).unwrap();
        fs::rename(three.join("b"), three.join(format!("b{UNFINISHED}"))).unwrap();
        let (disk, have, _) = open(Start::Check, false);
        assert!(have.all());
        assert_eq!((there(), marked_are()), ([(true, false); 3], vec![]));
        disk.close().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_disk_that_is_asked_nothing_rests_and_does_what_it_is_asked_after() {
        let dir = scratch("rest");
        let (info, all) = three_files();
        let info = Arc::new(info);
        let (said, hears) = mpsc::channel();
        let (files_in, journal) = (dir.join("files"), dir.join("state/rest.journal"));
        let off = AtomicBool::new(false);
        let open = |said: mpsc::Sender<Done>| {
            let report = move |done| drop(said.send(done));
            let (apart, behind) = ([false; 3], Behind::new());
            Disk::open(
                &files_in,
                &journal,
                info.clone(),
                ID,
                Start::Journal,
                Folder::Named,
                &apart,
                &off,
                report,
                behind,
            )
        };
        // It is opened, and nobody does its work, there being none.
        let (disk, have, _) = open(said.clone()).unwrap();
        assert!(have.none() && disk.rests());
        let rested = |disk: &Disk| {
            let began = Instant::now();
            while !disk.rests() {
                assert!(began.elapsed() < Duration::from_secs(30), "a disk that is asked nothing and does not rest");
                thread::sleep(Duration::from_millis(20));
            }
        };
        // A piece is hashed and written, and read back, by a thread it has for it.
        let written = |disk: &Disk, piece: u32| {
            let bytes = &all[piece as usize * 16..(piece as usize * 16 + 16).min(all.len())];
            disk.ask(Job::Check { piece, blocks: vec![Held { frame: bytes.to_vec(), at: 0 }] });
            match hears.recv_timeout(Duration::from_secs(30)) {
                Ok(Done::Checked { piece: checked, result: Checked::Good { .. } }) => assert_eq!(checked, piece),
                _ => panic!("nothing of a piece that was to be hashed"),
            }
            disk.ask(Job::Save { piece });
            let (answer, given) = oneshot::channel();
            disk.ask(Job::Give { piece, begin: 0, length: bytes.len() as u32, answer });
            assert_eq!(given.blocking_recv().unwrap().unwrap(), bytes);
        };
        written(&disk, 0);
        // Asked nothing more, it rests: with what it wrote safe, and written down.
        rested(&disk);
        assert_eq!(Journal::read(&journal, &ID, 3).ones().collect::<Vec<_>>(), [0]);
        // And asked again, it does as it did, and adds to what is written down.
        written(&disk, 1);
        rested(&disk);
        assert_eq!(Journal::read(&journal, &ID, 3).ones().collect::<Vec<_>>(), [0, 1]);
        // Closed as it rests, it is closed; and what it had is here the next time,
        // with the journal as it was left: that very file, where one can be known.
        disk.close().unwrap();
        let was = which(&File::open(&journal).unwrap()).unwrap();
        let (disk, have, _) = open(said.clone()).unwrap();
        assert_eq!(have.ones().collect::<Vec<_>>(), [0, 1]);
        assert_eq!(which(&File::open(&journal).unwrap()).unwrap(), was);
        // A journal that is not as it was left when the disk rested is not added
        // to: the disk says so, and does no more.
        fs::write(&journal, b"something else in its place").unwrap();
        disk.ask(Job::Check { piece: 2, blocks: vec![Held { frame: all[32..].to_vec(), at: 0 }] });
        assert!(matches!(hears.recv_timeout(Duration::from_secs(30)), Ok(Done::Checked { piece: 2, .. })));
        disk.ask(Job::Save { piece: 2 });
        match hears.recv_timeout(Duration::from_secs(30)) {
            Ok(Done::Failed(why)) => assert!(why.contains("not as it was left"), "{why}"),
            _ => panic!("a journal that is something else was added to"),
        }
        assert!(disk.close().unwrap_err().contains("not as it was left"));
        assert_eq!(fs::read(&journal).unwrap(), b"something else in its place");
        // Nor is another file that is as long, and says the same: it is not the one
        // that was left.
        let (disk, have, _) = open(said.clone()).unwrap();
        assert!(have.none());
        let other = journal.with_extension("other");
        fs::write(&other, fs::read(&journal).unwrap()).unwrap();
        fs::rename(&other, &journal).unwrap();
        let as_it_was = fs::read(&journal).unwrap();
        disk.ask(Job::Check { piece: 2, blocks: vec![Held { frame: all[32..].to_vec(), at: 0 }] });
        assert!(matches!(hears.recv_timeout(Duration::from_secs(30)), Ok(Done::Checked { piece: 2, .. })));
        disk.ask(Job::Save { piece: 2 });
        match hears.recv_timeout(Duration::from_secs(30)) {
            Ok(Done::Failed(why)) => assert!(why.contains("not as it was left"), "{why}"),
            _ => panic!("another file where the journal was, was added to"),
        }
        assert!(disk.close().is_err());
        assert_eq!(fs::read(&journal).unwrap(), as_it_was);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_was_written_to_and_is_gone_is_not_made_anew() {
        let dir = scratch("gone");
        let (info, all) = three_files();
        let (said, hears) = mpsc::channel();
        let (files_in, journal) = (dir.join("files"), dir.join("state/gone.journal"));
        let (off, apart, behind) = (AtomicBool::new(false), [false; 3], Behind::new());
        let report = move |done| drop(said.send(done));
        let start = Start::Journal;
        let (disk, _, _) =
            Disk::open(&files_in, &journal, Arc::new(info), ID, start, Folder::Named, &apart, &off, report, behind)
                .unwrap();
        let check = |piece: u32| {
            let bytes = &all[piece as usize * 16..(piece as usize * 16 + 16).min(all.len())];
            disk.ask(Job::Check { piece, blocks: vec![Held { frame: bytes.to_vec(), at: 0 }] });
            assert!(matches!(
                hears.recv_timeout(Duration::from_secs(30)),
                Ok(Done::Checked { result: Checked::Good { .. }, .. })
            ));
            disk.ask(Job::Save { piece });
        };
        // The first piece is written: all of the first file, and some of the second.
        check(0);
        let (answer, given) = oneshot::channel();
        disk.ask(Job::Give { piece: 0, begin: 0, length: 16, answer });
        assert_eq!(given.blocking_recv().unwrap().unwrap(), &all[..16]);
        let began = Instant::now();
        while !disk.rests() {
            assert!(began.elapsed() < Duration::from_secs(30), "a disk that is asked nothing and does not rest");
            thread::sleep(Duration::from_millis(20));
        }
        // The second file is taken away while the disk rests, and the next piece
        // has the rest of it: it is not made anew, as long as that piece makes it,
        // with what the first piece had of it taken for being there. The disk says
        // it is gone, and does no more.
        let second = files_in.join("three/b");
        fs::remove_file(&second).unwrap();
        check(1);
        match hears.recv_timeout(Duration::from_secs(30)) {
            Ok(Done::Failed(why)) => assert!(why.contains("is gone from where it was written"), "{why}"),
            _ => panic!("a file that was gone was written to"),
        }
        assert!(disk.close().is_err() && !second.exists());
        assert_eq!(Journal::read(&journal, &ID, 3).ones().collect::<Vec<_>>(), [0]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_piece_found_wrong_is_not_the_disks_to_write_and_is_hashed_again_of_what_was_right_in_it() {
        use torrent_core::make::{Maker, Plan};
        let dir = scratch("mend");
        let block = BLOCK as usize;
        // A file of two pieces of four blocks, of a torrent of the second version.
        let content: Vec<u8> = (0..8 * block).map(|at| (at * 31 % 251) as u8).collect();
        let plan = Plan {
            name: "mend".to_owned(),
            files: vec![(vec!["a".to_owned()], content.len() as u64)],
            piece_length: 4 * BLOCK,
            second_version: true,
            ..Plan::default()
        };
        let mut maker = Maker::new(plan, &metainfo::Limits::default()).unwrap();
        maker.feed(&content).unwrap();
        let info = Arc::new(maker.finish().unwrap().1.info);
        let (said, hears) = mpsc::channel();
        let behind = Behind::new();
        let (files_in, journal) = (dir.join("files"), dir.join("state/mend.journal"));
        let off = AtomicBool::new(false);
        let report = move |done| drop(said.send(done));
        let (disk, _, _) = Disk::open(
            &files_in,
            &journal,
            info,
            ID,
            Start::Journal,
            Folder::Named,
            &[false],
            &off,
            report,
            behind.clone(),
        )
        .unwrap();
        let held = |bytes: &[u8]| Held { frame: bytes.to_vec(), at: 0 };
        let of = |piece: usize| content[piece * 4 * block..][..4 * block].chunks(block).map(held).collect::<Vec<_>>();
        let checked = || match hears.recv_timeout(Duration::from_secs(30)) {
            Ok(Done::Checked { piece, result }) => (piece, result),
            _ => panic!("nothing of a piece that was to be hashed"),
        };

        // With its second block another, the piece is wrong, and it is said what each
        // block of it hashes to. It is kept, and nobody is held back for it.
        let mut blocks = of(0);
        blocks[1] = held(&vec![9; block]);
        disk.ask(Job::Check { piece: 0, blocks });
        let right: Vec<Sha256Digest> = content[..4 * block].chunks(block).map(hash::sha256).collect();
        let (piece, Checked::BadOf(ours)) = checked() else { panic!("a piece that is wrong") };
        assert!(piece == 0 && ours[1] == hash::sha256(&vec![9; block]));
        assert!((ours[0], &ours[2..]) == (right[0], &right[2..]));
        assert_eq!(behind.stands(), (0, false));
        // That block is let go and comes again as it is to be: the piece is right, of
        // it and the three that were kept, and all of it is the disk's to write.
        disk.ask(Job::Keep { piece: 0, but: vec![1] });
        assert_eq!(behind.stands(), (0, false));
        disk.ask(Job::Mended { piece: 0, blocks: vec![None, Some(held(&content[block..2 * block])), None, None] });
        assert_eq!(checked(), (0, Checked::Good { differed: Vec::new() }));
        assert_eq!(behind.stands(), (4 * u64::from(BLOCK), false));
        disk.ask(Job::Save { piece: 0 });

        // Of two blocks let go, one that comes again is not the piece: it is wrong,
        // and nothing of it is kept.
        let mut blocks = of(1);
        blocks[0] = held(&vec![9; block]);
        disk.ask(Job::Check { piece: 1, blocks });
        assert!(matches!(checked(), (1, Checked::BadOf(_))));
        disk.ask(Job::Keep { piece: 1, but: vec![0, 2] });
        disk.ask(Job::Mended { piece: 1, blocks: vec![Some(held(&content[4 * block..5 * block]))] });
        assert_eq!(checked(), (1, Checked::Bad));
        disk.ask(Job::Discard { piece: 1, remember: false });
        disk.close().unwrap();
        assert_eq!(behind.stands(), (0, false));
        assert_eq!(fs::read(files_in.join("mend/a")).unwrap()[..4 * block], content[..4 * block]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_written_anew_is_what_it_was_and_what_is_empty_of_it_is_not_written() {
        let dir = scratch("anew");
        let (old, new) = (dir.join("old"), dir.join("new"));
        // Something at its start, a long nothing, something in the middle of that
        // which begins and ends nowhere in particular, and nothing to its end. Long
        // enough for a disk that keeps as nothing only what is long to keep it so,
        // which is when the system is asked where there is something.
        let mut content = vec![0u8; 40 * ANEW_AT_ONCE + 12_345];
        let within = 36 * ANEW_AT_ONCE + EMPTY_FOR - 2;
        content[..3].copy_from_slice(b"abc");
        content[within..within + 5].copy_from_slice(b"hello");
        let mut file = File::create(&old).unwrap();
        file.write_all(b"abc").unwrap();
        file.seek(SeekFrom::Start(within as u64)).unwrap();
        file.write_all(b"hello").unwrap();
        file.set_len(content.len() as u64).unwrap();
        file.sync_all().unwrap();
        let written = AtomicU64::new(0);
        // What is written of it is what is something in it, and little more.
        let put = anew(&old, &new, &written, &AtomicBool::new(false)).unwrap();
        assert!(fs::read(&new).unwrap() == content);
        assert_eq!(written.load(Ordering::Relaxed), content.len() as u64);
        assert!((8..=4 * LOOKED_AT as u64).contains(&put), "{put}");
        // Where the disk kept what is empty of the one as nothing, so it does of the
        // other: and that is how much room is asked for.
        if on_disk(&old, 1) < content.len() as u64 / 2 {
            assert!(on_disk(&new, 1) < content.len() as u64 / 2, "{} of {}", on_disk(&new, 1), content.len());
        }
        // Something, and then nothing to its end that the disk never wrote: it is as
        // long as it was, and no longer.
        let (old, new) = (dir.join("ends"), dir.join("ends-anew"));
        let mut content = vec![0u8; 3 * ANEW_AT_ONCE + 5];
        content[..3].copy_from_slice(b"abc");
        let file = File::create(&old).unwrap();
        (&file).write_all(b"abc").unwrap();
        file.set_len(content.len() as u64).unwrap();
        file.sync_all().unwrap();
        written.store(0, Ordering::Relaxed);
        let put = anew(&old, &new, &written, &AtomicBool::new(false)).unwrap();
        assert_eq!(fs::metadata(&new).unwrap().len(), content.len() as u64);
        assert!(fs::read(&new).unwrap() == content);
        assert_eq!((written.load(Ordering::Relaxed), put), (content.len() as u64, LOOKED_AT as u64));
        // Nothing that lies across where one reading ends and the next begins, with
        // something on both sides of it, in a file that is all on the disk: passed
        // over as it would be anywhere, all of it that is looked at as nothing.
        let (old, new) = (dir.join("across"), dir.join("across-anew"));
        let mut content = vec![9u8; 2 * ANEW_AT_ONCE + 77];
        content[ANEW_AT_ONCE - 40_000..ANEW_AT_ONCE + 40_000].fill(0);
        fs::write(&old, &content).unwrap();
        written.store(0, Ordering::Relaxed);
        let put = anew(&old, &new, &written, &AtomicBool::new(false)).unwrap();
        assert!(fs::read(&new).unwrap() == content);
        assert_eq!(written.load(Ordering::Relaxed), content.len() as u64);
        assert_eq!(put, (content.len() - 18 * LOOKED_AT) as u64);
        // One just short of long enough is written, zeros and all.
        content[ANEW_AT_ONCE - 40_000..ANEW_AT_ONCE - 8_000].fill(9);
        let (old, new) = (dir.join("short"), dir.join("short-anew"));
        fs::write(&old, &content).unwrap();
        assert_eq!(anew(&old, &new, &written, &AtomicBool::new(false)).unwrap(), content.len() as u64);
        assert!(fs::read(&new).unwrap() == content);
        // And something and nothing by turns, short and long, as they fall: it is
        // what it was, to the byte.
        let (old, new) = (dir.join("turns"), dir.join("turns-anew"));
        let (mut content, mut chance) = (Vec::new(), 0x2545_f491_4f6c_dd1du64);
        let mut next = |most: u64| {
            chance = chance.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((chance >> 33) % most) as usize + 1
        };
        while content.len() < 3 * ANEW_AT_ONCE {
            let something = next(20_000);
            content.extend((0..something).map(|at| (at % 251) as u8 + 1));
            let nothing = if next(4) == 1 { 50_000 + next(150_000) } else { next(9_000) };
            content.resize(content.len() + nothing, 0);
        }
        fs::write(&old, &content).unwrap();
        anew(&old, &new, &written, &AtomicBool::new(false)).unwrap();
        assert!(fs::read(&new).unwrap() == content);
        // One that is something to its end, one that is nothing at all, and one with
        // nothing in it; and never in the place of what is there.
        for (name, content) in [("full", vec![7u8; EMPTY_FOR + 1]), ("zeros", vec![0; 3 * EMPTY_FOR]), ("none", vec![])]
        {
            let (old, new) = (dir.join(name), dir.join(format!("{name}-anew")));
            fs::write(&old, &content).unwrap();
            anew(&old, &new, &written, &AtomicBool::new(false)).unwrap();
            assert!(fs::read(&new).unwrap() == content, "{name}");
            assert_eq!(
                anew(&old, &new, &written, &AtomicBool::new(false)).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            assert!(fs::read(&new).unwrap() == content, "{name}");
        }
        // Given up, nothing of it is left where it was being written.
        let (old, new) = (dir.join("full"), dir.join("given-up"));
        assert_eq!(anew(&old, &new, &written, &AtomicBool::new(true)).unwrap_err().to_string(), GIVEN_UP);
        assert!(old.exists() && !new.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_files_a_torrent_has_something_in_are_taken_away_and_nothing_else_that_is_there() {
        use torrent_core::bencode::Item;
        let dir = scratch("take-away");
        let file = |path: &[&str], length: i64| {
            let path = Item::list(path.iter().map(|part| Item::from(*part)));
            Item::dict([("length", Item::from(length)), ("path", path)])
        };
        // Three pieces: the first has all of `a` and the start of `b`, the second
        // the rest of `b` and the start of `c`, the third the rest of `c`.
        let named = [file(&["one", "a"], 10), file(&["one", "deep", "b"], 20), file(&["c"], 10), file(&["e"], 0)];
        let info = Item::dict([
            ("files", Item::list(named)),
            ("name", Item::from("three")),
            ("piece length", Item::from(16i64)),
            ("pieces", Item::from(&[0u8; 60][..])),
        ]);
        let info = Info::from_bytes(&info.encode(), &Default::default()).unwrap().0;
        let (files, journal) = (dir.join("files"), dir.join("state/three.journal"));
        fs::create_dir_all(dir.join("state")).unwrap();
        let at = |name: &str| files.join("three").join(name);
        let write = || {
            fs::create_dir_all(at("one/deep")).unwrap();
            for (name, length) in [("one/a", 10), ("one/deep/b", 20), ("c", 10)] {
                fs::write(at(name), vec![1; length]).unwrap();
            }
            fs::write(at("e"), b"").unwrap();
        };
        let here = |which: &[u32]| drop(Journal::begin(&journal, &ID, &having(3, which)).unwrap());
        let take = || take_away(&files, &info, &journal, &ID, Folder::Named);
        let none = Vec::<PathBuf>::new();

        // It has all its pieces. Beside its files is one that is somebody's, and
        // another beside its folder: the torrent's are gone, the one of nothing with
        // them, and the folder that is left empty; the folder with something in it
        // stays, with what is in it.
        here(&[0, 1, 2]);
        write();
        fs::write(at("one/theirs"), b"somebody's").unwrap();
        fs::write(files.join("beside"), b"somebody's").unwrap();
        assert_eq!(take().unwrap(), none);
        assert!(!at("one/a").exists() && !at("one/deep").exists() && !at("c").exists() && !at("e").exists());
        assert_eq!(fs::read(at("one/theirs")).unwrap(), b"somebody's");
        assert_eq!(fs::read(files.join("beside")).unwrap(), b"somebody's");

        // With nothing of anybody's in them, the folders go: all but the one the
        // torrent was added to, which is not the torrent's. And a second time there
        // is nothing to take, which is no failure.
        fs::remove_file(at("one/theirs")).unwrap();
        write();
        assert_eq!(take().unwrap(), none);
        assert!(!files.join("three").exists() && files.join("beside").exists());
        assert_eq!(take().unwrap(), none);

        // It has nothing: what is under its names was there before it, or is not
        // what it says, and is somebody's. All of it stays and is said to; but for
        // the file of nothing, if there is nothing in it.
        here(&[]);
        write();
        assert_eq!(take().unwrap(), [at("one/a"), at("one/deep/b"), at("c")]);
        assert!(at("one/a").exists() && at("one/deep/b").exists() && at("c").exists() && !at("e").exists());
        fs::write(at("e"), b"somebody's").unwrap();
        assert_eq!(take().unwrap(), [at("one/a"), at("one/deep/b"), at("c"), at("e")]);
        // Nor is there anything it has when its journal is another torrent's.
        drop(Journal::begin(&journal, &[8; 20], &having(3, &[0, 1, 2])).unwrap());
        assert_eq!(take().unwrap().len(), 4);

        // It has the last piece, which is in one file: that one goes.
        here(&[2]);
        assert_eq!(take().unwrap(), [at("one/a"), at("one/deep/b"), at("e")]);
        assert!(!at("c").exists());
        fs::remove_file(at("e")).unwrap();

        // It has the first, of which what is in the second file is kept apart: so
        // it has nothing in that file, though the piece is here.
        here(&[0]);
        let parts = journal.with_extension("parts");
        fs::create_dir_all(&parts).unwrap();
        fs::write(parts.join("0.1"), b"apart!").unwrap();
        assert_eq!(take().unwrap(), [at("one/deep/b")]);
        assert!(!at("one/a").exists() && at("one/deep/b").exists());
        fs::remove_dir_all(files.join("three")).unwrap();
        fs::remove_dir_all(&parts).unwrap();

        // A folder where a file would be is not the torrent's: it is said to be there
        // still, and is, with what is in it.
        here(&[0, 1, 2]);
        write();
        fs::remove_file(at("c")).unwrap();
        fs::create_dir(at("c")).unwrap();
        fs::write(at("c/theirs"), b"somebody's").unwrap();
        assert_eq!(take().unwrap(), [at("c")]);
        assert!(!at("one").exists());
        assert_eq!(fs::read(at("c/theirs")).unwrap(), b"somebody's");
        fs::remove_dir_all(at("c")).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // A name that leads somewhere else is not a file the torrent made: it
            // stays, and what it leads to.
            write();
            let elsewhere = dir.join("elsewhere");
            fs::write(&elsewhere, b"somebody's").unwrap();
            fs::remove_file(at("c")).unwrap();
            symlink(&elsewhere, at("c")).unwrap();
            assert_eq!(take().unwrap(), [at("c")]);
            assert!(!at("one").exists() && at("c").is_symlink());
            assert_eq!(fs::read(&elsewhere).unwrap(), b"somebody's");
            fs::remove_dir_all(files.join("three")).unwrap();

            // A folder that is such a name is not gone through: what is by the
            // torrent's names where it leads stays, folders and all.
            let far = dir.join("far");
            fs::create_dir_all(far.join("deep")).unwrap();
            fs::write(far.join("a"), b"somebody's").unwrap();
            fs::write(far.join("deep/b"), b"somebody's").unwrap();
            fs::create_dir_all(files.join("three")).unwrap();
            symlink(&far, at("one")).unwrap();
            fs::write(at("c"), [1; 10]).unwrap();
            assert_eq!(take().unwrap(), [at("one/a"), at("one/deep/b")]);
            assert!(far.join("a").exists() && far.join("deep/b").exists() && !at("c").exists());
            fs::remove_dir_all(files.join("three")).unwrap();
        }

        // Where the journals are kept under the folder its files are in, its names
        // could be theirs: none is gone by.
        let inside = files.join("three/state/x.journal");
        write();
        fs::create_dir_all(inside.parent().unwrap()).unwrap();
        drop(Journal::begin(&inside, &ID, &having(3, &[0, 1, 2])).unwrap());
        assert_eq!(
            take_away(&files, &info, &inside, &ID, Folder::Named).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(at("one/a").exists() && at("c").exists());

        // What was kept apart beside the journal goes by its names, and the folder
        // with it: unless something else is in it, which stays.
        fs::create_dir_all(&parts).unwrap();
        fs::write(parts.join("1.2"), b"kept apart").unwrap();
        fs::write(parts.join("theirs"), b"somebody's").unwrap();
        take_parts_away(&journal).unwrap();
        assert!(!parts.join("1.2").exists() && parts.join("theirs").exists());
        fs::remove_file(parts.join("theirs")).unwrap();
        fs::write(parts.join("0.1"), b"kept apart").unwrap();
        take_parts_away(&journal).unwrap();
        assert!(!parts.exists());
        // Nothing at all is no failure. And a name that leads to a folder somewhere
        // else is not gone into, whatever is named there as what is kept apart is;
        // nor is any file taken away then, what the torrent has in them being
        // what such a folder would say.
        take_parts_away(&journal).unwrap();
        #[cfg(unix)]
        {
            let far = dir.join("far");
            fs::write(far.join("3.4"), b"somebody's").unwrap();
            std::os::unix::fs::symlink(&far, &parts).unwrap();
            take_parts_away(&journal).unwrap();
            assert!(far.join("3.4").exists());
            assert_eq!(take().unwrap_err().kind(), io::ErrorKind::InvalidInput);
            assert!(at("one/a").exists() && at("c").exists());
            fs::remove_file(&parts).unwrap();
        }
        // A file longer than the torrent says its file is, is not one it wrote.
        fs::write(at("c"), b"longer than ten").unwrap();
        assert_eq!(take().unwrap(), [at("c")]);
        assert!(!at("one").exists() && at("c").exists());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn files_are_taken_to_another_folder_whole_or_not_at_all() {
        let dir = scratch("move");
        let (info, all) = three_files();
        let (old, new, parts) = (dir.join("old"), dir.join("new"), dir.join("state/three.parts"));
        // The last of the three is not wanted, and is not there to take.
        let mut files = Files::new(&old, &info, &parts, &[false, false, true], Folder::Named).unwrap();
        files.write(0, &all[..16]).unwrap();
        files.write(1, &all[16..32]).unwrap();
        let at = |dir: &Path, name: &str| dir.join("three").join(name);
        let read = |files: &mut Files, piece: u32, begin: u32, length: usize| {
            let mut out = vec![0; length];
            files.read(piece, begin, &mut out).map(|()| out)
        };
        let will_not = |_: &Path, _: &Path| Err(io::Error::other("it will not"));

        // Something is in the way of one of them, or of the one that is still to be
        // made, which would be written into: none is moved, and it is not touched.
        fs::create_dir_all(new.join("three")).unwrap();
        for in_the_way in ["b", "c"] {
            fs::write(at(&new, in_the_way), b"somebody's").unwrap();
            let refused = files.move_to(&info, &new, &How::SYSTEM, &Carried::default());
            assert!(matches!(refused, Err(NotMoved::Refused(error)) if error.kind() == io::ErrorKind::AlreadyExists));
            assert!(at(&old, "a").exists() && !at(&new, "a").exists());
            assert_eq!(fs::read(at(&new, in_the_way)).unwrap(), b"somebody's");
            assert_eq!(read(&mut files, 0, 0, 16).unwrap(), all[..16]);
            fs::remove_file(at(&new, in_the_way)).unwrap();
        }

        // The second will not go: what was made of the first is unmade, and they are
        // read as before. So it is when something comes to be in its way meanwhile.
        for why in [io::ErrorKind::Other, io::ErrorKind::AlreadyExists] {
            let not_the_second = |old: &Path, new: &Path| match old.ends_with("b") {
                true => Err(io::Error::from(why)),
                false => fs::hard_link(old, new),
            };
            let how = How { link: &not_the_second, rename: &will_not, ..How::SYSTEM };
            assert!(matches!(files.move_to(&info, &new, &how, &Carried::default()), Err(NotMoved::Refused(_))));
            assert!(at(&old, "a").exists() && at(&old, "b").exists() && !at(&new, "a").exists());
            assert_eq!(read(&mut files, 1, 0, 16).unwrap(), all[16..32]);
        }

        // It is given up while the second is written anew, the first being there
        // already, or before any is taken: what was made is unmade, and they are
        // where they were and read as before.
        let carried = Carried::default();
        let gives_up = |old: &Path, new: &Path| match old.ends_with("b") {
            true => {
                carried.off.store(true, Ordering::Relaxed);
                Err(io::Error::from(io::ErrorKind::CrossesDevices))
            }
            false => fs::hard_link(old, new),
        };
        let how = How { link: &gives_up, rename: &will_not, ..How::SYSTEM };
        for _ in 0..2 {
            let given_up = files.move_to(&info, &new, &how, &carried);
            assert!(matches!(given_up, Err(NotMoved::Refused(error)) if error.to_string().ends_with(GIVEN_UP)));
            assert!(at(&old, "a").exists() && at(&old, "b").exists());
            assert!(!at(&new, "a").exists() && !at(&new, "b").exists());
            assert_eq!(read(&mut files, 1, 0, 16).unwrap(), all[16..32]);
        }

        // And given up as the last of them is taken there, before any is taken away
        // from where it was.
        let carried = Carried::default();
        let at_the_last = |old: &Path, new: &Path| {
            carried.off.store(old.ends_with("b"), Ordering::Relaxed);
            fs::hard_link(old, new)
        };
        let how = How { link: &at_the_last, rename: &will_not, ..How::SYSTEM };
        let given_up = files.move_to(&info, &new, &how, &carried);
        assert!(matches!(given_up, Err(NotMoved::Refused(error)) if error.to_string().ends_with(GIVEN_UP)));
        assert!(at(&old, "a").exists() && at(&old, "b").exists() && !at(&new, "a").exists() && !at(&new, "b").exists());
        assert_eq!(read(&mut files, 1, 0, 16).unwrap(), all[16..32]);

        // To another disk, where a file cannot be given a name, and which has not the
        // room for what there is of them: nothing is written there, and it is said.
        let another_disk = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
        let no_room = |_: &Path| Some((29, 1));
        let how = How { link: &another_disk, rename: &will_not, room: &no_room };
        let refused = files.move_to(&info, &new, &how, &Carried::default());
        assert!(matches!(&refused, Err(NotMoved::Refused(error)) if error.kind() == io::ErrorKind::StorageFull));
        // And whoever asked for it can tell how much is wanted there, and how much there is.
        assert!(
            matches!(&refused, Err(NotMoved::Refused(error)) if super::no_room(&error.to_string()) == Some((30, 29)))
        );
        assert!(at(&old, "a").exists() && !at(&new, "a").exists() && !at(&new, "b").exists());
        assert_eq!(read(&mut files, 1, 0, 16).unwrap(), all[16..32]);
        // Nor with room for the bytes of them and not for the two files they are in,
        // on a disk that gives itself out in more at a time than either is long.
        let two_short = |_: &Path| Some((8191, 4096));
        let how = How { link: &another_disk, rename: &will_not, room: &two_short };
        let refused = files.move_to(&info, &new, &how, &Carried::default());
        assert!(matches!(refused, Err(NotMoved::Refused(error)) if error.kind() == io::ErrorKind::StorageFull));
        assert!(at(&old, "a").exists() && !at(&new, "a").exists());
        // With just the room, or on a disk that does not say how much it has: written
        // anew, and taken away from where it was, with the folder that has nothing in
        // it now. How far it came is all of the two, which is where it is.
        let (just, unknown) = (|_: &Path| Some((30, 1)), |_: &Path| None);
        let carried = Carried::default();
        let how = How { link: &another_disk, rename: &will_not, room: &just };
        assert_eq!(files.move_to(&info, &new, &how, &carried).ok(), Some(Vec::new()));
        assert_eq!((carried.done.load(Ordering::Relaxed), carried.of.load(Ordering::Relaxed)), (30, 30));
        assert_eq!(files.move_to(&info, &old, &How::SYSTEM, &carried).ok(), Some(Vec::new()));
        assert_eq!((carried.done.load(Ordering::Relaxed), carried.of.load(Ordering::Relaxed)), (30, 30));
        let how = How { link: &another_disk, rename: &will_not, room: &unknown };
        assert_eq!(files.move_to(&info, &new, &how, &Carried::default()).ok(), Some(Vec::new()));
        assert_eq!(
            (fs::read(at(&new, "a")).unwrap(), fs::read(at(&new, "b")).unwrap()),
            (all[..10].to_vec(), all[10..30].to_vec())
        );
        assert!(old.exists() && !old.join("three").exists() && !at(&new, "c").exists());
        assert_eq!(read(&mut files, 1, 0, 16).unwrap(), all[16..32]);
        // What is wanted after all is made where the others are now, of what was
        // kept of it and of what comes.
        files.choose(&[false, false, false]).unwrap();
        files.write(2, &all[32..]).unwrap();
        files.sync().unwrap();
        assert_eq!(fs::read(at(&new, "c")).unwrap(), all[30..]);

        // Back, by a second name each; and to where they are, which is nothing to do.
        assert_eq!(files.move_to(&info, &old, &How::SYSTEM, &Carried::default()).ok(), Some(Vec::new()));
        assert_eq!(files.move_to(&info, &old, &How::SYSTEM, &Carried::default()).ok(), Some(Vec::new()));
        assert!(at(&old, "c").exists() && !new.join("three").exists());
        assert_eq!(read(&mut files, 2, 0, 8).unwrap(), all[32..]);
        // On a disk that gives a file no second name, by the new name in place of
        // the old; and never in the place of something that is there.
        let how = How { link: &will_not, rename: &renamed, ..How::SYSTEM };
        assert_eq!(files.move_to(&info, &new, &how, &Carried::default()).ok(), Some(Vec::new()));
        assert!(at(&new, "a").exists() && at(&new, "c").exists() && !old.join("three").exists());
        fs::write(dir.join("other"), b"somebody's").unwrap();
        assert_eq!(renamed(&at(&new, "a"), &dir.join("other")).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(dir.join("other")).unwrap(), b"somebody's");

        // A folder by the name of one of its files is not taken, with all that is in it.
        fs::remove_file(at(&new, "c")).unwrap();
        fs::create_dir_all(at(&new, "c").join("somebody's")).unwrap();
        let not_a_file = files.move_to(&info, &old, &How::SYSTEM, &Carried::default());
        assert!(matches!(not_a_file, Err(NotMoved::Refused(error)) if error.kind() == io::ErrorKind::InvalidInput));
        assert!(at(&new, "a").exists() && !at(&old, "a").exists());
        fs::remove_dir_all(at(&new, "c")).unwrap();

        // One will not go, and the one before it will not come back: they are in two
        // places, and that is said for what it is.
        let went = std::cell::Cell::new(0);
        let once = |old: &Path, new: &Path| {
            went.set(went.get() + 1);
            if went.get() == 1 { fs::rename(old, new) } else { Err(io::Error::other("it will not")) }
        };
        let how = How { link: &will_not, rename: &once, ..How::SYSTEM };
        assert!(matches!(files.move_to(&info, &old, &how, &Carried::default()), Err(NotMoved::Failed(_))));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_another_took_the_name_of_is_left_and_one_written_anew_is_for_whom_it_was() {
        let dir = scratch("move-left");
        let (info, all) = three_files();
        let (old, new, parts) = (dir.join("old"), dir.join("new"), dir.join("state/three.parts"));
        let mut files = Files::new(&old, &info, &parts, &[false, false, false], Folder::Named).unwrap();
        for (piece, bytes) in all.chunks(16).enumerate() {
            files.write(piece as u32, bytes).unwrap();
        }
        let at = |dir: &Path, name: &str| dir.join("three").join(name);
        let will_not = |_: &Path, _: &Path| Err(io::Error::other("it will not"));

        // Written anew, on another disk, a file is for whom it was and nobody else.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(at(&old, "a"), fs::Permissions::from_mode(0o600)).unwrap();
            let another_disk = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
            let how = How { link: &another_disk, rename: &will_not, ..How::SYSTEM };
            assert_eq!(files.move_to(&info, &new, &how, &Carried::default()).ok(), Some(Vec::new()));
            assert_eq!(fs::metadata(at(&new, "a")).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(files.move_to(&info, &old, &How::SYSTEM, &Carried::default()).ok(), Some(Vec::new()));
        }
        // So it is on a disk where a file has no second name and none can be given
        // in place of another without taking the place of what may be there.
        let cannot_be_asked = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::Unsupported));
        let how = How { link: &will_not, rename: &cannot_be_asked, ..How::SYSTEM };
        assert_eq!(files.move_to(&info, &new, &how, &Carried::default()).ok(), Some(Vec::new()));
        assert!(at(&new, "c").exists() && !old.join("three").exists());

        // Something else takes the name of one of them while the others are taken:
        // it is not ours to take away, and is said to be left there.
        let taken_meanwhile = |old: &Path, new: &Path| {
            fs::hard_link(old, new)?;
            if old.ends_with("b") {
                fs::remove_file(old)?;
                fs::write(old, b"somebody's, and longer than it was")?;
            }
            Ok(())
        };
        let how = How { link: &taken_meanwhile, rename: &will_not, ..How::SYSTEM };
        assert_eq!(files.move_to(&info, &old, &how, &Carried::default()).ok(), Some(vec![at(&new, "b")]));
        assert_eq!(fs::read(at(&new, "b")).unwrap(), b"somebody's, and longer than it was");
        assert!(!at(&new, "a").exists() && !at(&new, "c").exists());
        assert_eq!(fs::read(at(&old, "b")).unwrap(), all[10..30]);

        // The folder they are in, by another name for it: gone to by that name after.
        files.known_as(&info, &old.join("../old")).unwrap();
        let mut out = [0; 16];
        files.read(1, 0, &mut out).unwrap();
        assert_eq!(out, all[16..32]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_longest_piece_is_as_long_as_the_files_let_it_be() {
        use torrent_core::bencode::Item;
        let read = |info: Item| Info::from_bytes(&info.encode(), &metainfo::Limits::default()).unwrap().0;
        let megabyte = 1i64 << 20;
        // Files end to end: a piece, or all there is where that is less.
        let first = |length: i64, pieces: usize| {
            read(Item::dict([
                ("length", Item::from(length)),
                ("name", Item::from("one")),
                ("piece length", Item::from(megabyte)),
                ("pieces", Item::from(vec![0u8; 20 * pieces])),
            ]))
        };
        assert_eq!((longest_piece(&first(10, 1)), longest_piece(&first(5 * megabyte, 5))), (10, 1 << 20));
        // Every file beginning a piece: the longest file, or a piece where that is
        // less, whatever the first of them is.
        let second = |lengths: &[i64]| {
            let leaf = |length: &i64| {
                Item::dict([(
                    "",
                    Item::dict([("length", Item::from(*length)), ("pieces root", Item::from(vec![1u8; 32]))]),
                )])
            };
            let tree = lengths.iter().enumerate().map(|(at, length)| (format!("file {at}"), leaf(length)));
            read(Item::dict([
                ("file tree", Item::dict(tree)),
                ("meta version", Item::from(2i64)),
                ("name", Item::from("many")),
                ("piece length", Item::from(megabyte)),
            ]))
        };
        assert_eq!(longest_piece(&second(&[100, 20_000, 7])), 20_000);
        assert_eq!(longest_piece(&second(&[100, 5 * megabyte])), 1 << 20);
    }

    #[test]
    fn every_piece_is_read_and_one_that_is_wrong_or_not_all_there_is_told_from_one_that_is_right() {
        use torrent_core::bencode::Item;
        let dir = scratch("read-all");
        // More pieces than are in memory at once, whatever the machine.
        let all: Vec<u8> = (0..4000u32).map(|at| (at * 7 % 251) as u8).collect();
        let pieces: Vec<u8> = all.chunks(16).flat_map(|piece| hash::sha1(piece).0).collect();
        let info = Item::dict([
            ("length", Item::from(4000i64)),
            ("name", Item::from("one")),
            ("piece length", Item::from(16i64)),
            ("pieces", Item::from(&pieces[..])),
        ]);
        let info = Arc::new(Info::from_bytes(&info.encode(), &Default::default()).unwrap().0);
        // What is there: a bit wrong in two pieces, and the end of it gone, from the
        // middle of a piece on.
        let mut there = all.clone();
        there[3 * 16 + 1] ^= 1;
        there[177 * 16] ^= 0x80;
        there.truncate(3900);
        let files_in = dir.join("files");
        fs::create_dir_all(&files_in).unwrap();
        fs::write(files_in.join("one"), &there).unwrap();
        let mut files = Files::new(&files_in, &info, &dir.join("state/one.parts"), &[false], Folder::Named).unwrap();
        let mut come_to = Vec::new();
        let (have, hashed) = read_all(&mut files, &info, &AtomicBool::new(false), |piece| come_to.push(piece)).unwrap();
        let right: Vec<u32> = (0..243).filter(|piece| ![3, 177].contains(piece)).collect();
        assert_eq!(have, having(250, &right));
        assert_eq!(hashed, 243 * 16, "what could not be read was not hashed");
        assert_eq!(come_to, (0..250).collect::<Vec<u32>>());
        // Given up, it says so and nothing else.
        let given_up = read_all(&mut files, &info, &AtomicBool::new(true), |_| {});
        assert_eq!(given_up.unwrap_err().kind(), io::ErrorKind::Interrupted);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_reading_of_the_files_that_is_called_off_finds_nothing_and_writes_nothing_down() {
        let dir = scratch("off");
        let (info, all) = three_files();
        let (files_in, journal) = (dir.join("files"), dir.join("state/three.journal"));
        fs::create_dir_all(files_in.join("three")).unwrap();
        for (name, bytes) in [("a", &all[..10]), ("b", &all[10..30]), ("c", &all[30..])] {
            fs::write(files_in.join("three").join(name), bytes).unwrap();
        }
        let info = Arc::new(info);
        let open = |off: bool| {
            let off = AtomicBool::new(off);
            Disk::open(
                &files_in,
                &journal,
                info.clone(),
                [7; 20],
                Start::Check,
                Folder::Named,
                &[false; 3],
                &off,
                |_| {},
                Behind::new(),
            )
        };
        assert_eq!(open(true).map(|_| ()).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!journal.exists());
        let (disk, have, check) = open(false).unwrap();
        assert_eq!(have, having(3, &[0, 1, 2]));
        disk.close().unwrap();
        assert!(journal.exists());
        // Nothing was written down of it: all that is here was found, and none lost.
        let check = check.unwrap();
        assert_eq!((check.pieces, check.good, check.hashed), (3, 3, 40));
        assert_eq!((check.found, check.found_bytes, check.lost, check.lost_bytes), (3, 40, 0, 0));
        assert!(check.lost_files.is_empty() && !check.asked);

        // The second file is spoiled in its last bytes, which are in the second piece
        // alone: that piece is lost, with what it has of the first file none and of
        // the third two bytes, and nothing is found that was not known of.
        let mut spoiled = all[10..30].to_vec();
        spoiled[18] ^= 0xff;
        fs::write(files_in.join("three/b"), &spoiled).unwrap();
        let (disk, have, check) = open(false).unwrap();
        disk.close().unwrap();
        let check = check.unwrap();
        assert_eq!(have, having(3, &[0, 2]));
        assert_eq!((check.good, check.lost, check.lost_bytes, check.found, check.found_bytes), (2, 1, 16, 0, 0));
        assert_eq!(check.lost_files, [(1, 14), (2, 2)]);
        // Read once more as it is: what was lost was written down as lost, and is not
        // lost anew.
        let (disk, _, check) = open(false).unwrap();
        disk.close().unwrap();
        let check = check.unwrap();
        assert_eq!((check.good, check.lost, check.found, check.hashed), (2, 0, 0, 40));
        // With the last file gone, the piece that is all of it and the one with two
        // bytes of it cannot be read whole, and are held against nothing: the first
        // sixteen bytes are.
        fs::remove_file(files_in.join("three/c")).unwrap();
        let (disk, have, check) = open(false).unwrap();
        disk.close().unwrap();
        let check = check.unwrap();
        assert_eq!((have, check.hashed, check.lost, check.lost_files.clone()), (having(3, &[0]), 16, 1, vec![(2, 8)]));
        fs::write(files_in.join("three/c"), &all[30..]).unwrap();
        let (disk, have, check) = open(false).unwrap();
        disk.close().unwrap();
        assert_eq!((have, check.unwrap().found), (having(3, &[0, 2]), 1));
        // And believed as it was written down, nothing is said of a reading.
        let off = AtomicBool::new(false);
        let (disk, have, check) = Disk::open(
            &files_in,
            &journal,
            info.clone(),
            [7; 20],
            Start::Journal,
            Folder::Named,
            &[false; 3],
            &off,
            |_| {},
            Behind::new(),
        )
        .unwrap();
        disk.close().unwrap();
        assert_eq!((have, check), (having(3, &[0, 2]), None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_a_piece_has_of_a_file_that_is_not_wanted_is_kept_apart_until_the_file_is() {
        let dir = scratch("apart");
        let (info, all) = three_files();
        let (files_in, parts) = (dir.join("files"), dir.join("state/three.parts"));
        let at = |name: &str| files_in.join("three").join(name);
        let mut files = Files::new(&files_in, &info, &parts, &[true, false, true], Folder::Named).unwrap();
        files.write(0, &all[..16]).unwrap();
        files.write(1, &all[16..32]).unwrap();
        files.sync().unwrap();
        // The file between is whole; the others are not there, and what the two pieces
        // have of them is beside the journal, and read from there.
        assert_eq!(fs::read(at("b")).unwrap(), all[10..30]);
        assert!(!at("a").exists() && !at("c").exists());
        assert_eq!(
            (fs::read(parts.join("0.0")).unwrap(), fs::read(parts.join("1.2")).unwrap()),
            (all[..10].to_vec(), all[30..32].to_vec())
        );
        let read = |files: &mut Files, piece: u32, begin: u32, length: usize| {
            let mut out = vec![0; length];
            files.read(piece, begin, &mut out).map(|()| out)
        };
        assert_eq!(read(&mut files, 0, 0, 16).unwrap(), all[..16]);
        assert_eq!(read(&mut files, 0, 3, 9).unwrap(), all[3..12]);
        assert_eq!(read(&mut files, 1, 13, 3).unwrap(), all[29..32]);
        assert!(read(&mut files, 2, 0, 8).is_err(), "a piece of a file that is not there");
        drop(files);

        // Looked at anew, what is kept is found by its name, if it is as long as it
        // should be: the pieces are believed, and one whose part is cut short is not.
        fs::write(parts.join("rubbish"), b"x").unwrap();
        fs::write(parts.join("2.2"), b"short").unwrap();
        fs::write(parts.join("9.9"), b"none such").unwrap();
        let mut files = Files::new(&files_in, &info, &parts, &[true, false, true], Folder::Named).unwrap();
        assert_eq!(files.parted, BTreeSet::from([(0, 0), (1, 2)]));
        let mut have = having(3, &[0, 1, 2]);
        files.believe(&mut have).unwrap();
        assert_eq!(have, having(3, &[0, 1]));
        assert_eq!(read(&mut files, 1, 0, 16).unwrap(), all[16..32]);

        // The first is wanted after all: what was kept of it is in it, and kept
        // nowhere else; the piece reads as it did. The last is as it was.
        files.choose(&[false, false, true]).unwrap();
        assert_eq!(fs::read(at("a")).unwrap(), all[..10]);
        assert!(!parts.join("0.0").exists() && parts.join("1.2").exists() && !at("c").exists());
        assert_eq!(read(&mut files, 0, 0, 16).unwrap(), all[..16]);
        // What comes of it now is written to it, and of the last still kept apart.
        files.choose(&[false, true, true]).unwrap();
        files.write(1, &all[16..32]).unwrap();
        assert_eq!(files.parted, BTreeSet::from([(1, 1), (1, 2)]));
        // A piece that turns out not to be here has nothing kept of it.
        files.keep_only(&having(3, &[0]));
        assert!(files.parted.is_empty() && !parts.join("1.2").exists() && !parts.join("1.1").exists());
        // Where they are kept cannot be gone through: that is not nothing kept, and
        // nothing is believed or written down on the strength of it.
        drop(files);
        fs::remove_dir_all(&parts).unwrap();
        fs::write(&parts, b"in the way").unwrap();
        assert!(Files::new(&files_in, &info, &parts, &[true, false, true], Folder::Named).is_err());
        fs::remove_file(&parts).unwrap();
        assert!(Files::new(&files_in, &info, &parts, &[true, false, true], Folder::Named).unwrap().parted.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_was_written_down_is_read_again() {
        let dir = scratch("journal");
        let path = dir.join("a.journal");
        assert_eq!(Journal::read(&path, &ID, 100), Bitfield::new(100), "no journal, nothing here");
        let mut journal = Journal::begin(&path, &ID, &having(100, &[3, 4])).unwrap();
        journal.pending.extend([9, 0, 99, 9]);
        journal.write_down().unwrap();
        drop(journal);
        assert_eq!(Journal::read(&path, &ID, 100), having(100, &[0, 3, 4, 9, 99]));
        // Of another torrent, or of this one with other pieces: not believed.
        assert_eq!(Journal::read(&path, &[8; 20], 100), Bitfield::new(100));
        assert_eq!(Journal::read(&path, &ID, 101), Bitfield::new(101));
        // Begun anew it holds what is here and nothing twice.
        drop(Journal::begin(&path, &ID, &having(100, &[0, 3])).unwrap());
        assert_eq!(fs::metadata(&path).unwrap().len(), HEADER as u64 + 16);
        assert_eq!(Journal::read(&path, &ID, 100), having(100, &[0, 3]));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_journal_that_says_just_what_is_here_is_taken_up_as_it_was_left() {
        let dir = scratch("as-left");
        let path = dir.join("a.journal");
        let mut journal = Journal::begin(&path, &ID, &having(100, &[5])).unwrap();
        journal.pending.push(6);
        journal.write_down().unwrap();
        drop(journal);
        let good = fs::read(&path).unwrap();
        // Nothing is written for it, and it is not open: it is added to after.
        let mut journal = Journal::as_left(&path, &ID, &having(100, &[5, 6])).unwrap();
        assert!(journal.file.is_none() && fs::read(&path).unwrap() == good);
        journal.pending.push(7);
        journal.write_down().unwrap();
        drop(journal);
        assert_eq!(Journal::read(&path, &ID, 100), having(100, &[5, 6, 7]));
        // Not one that says more than is here, or less, or other pieces; nor one of
        // another torrent, or of one with more pieces.
        fs::write(&path, &good).unwrap();
        let as_left = |id: &[u8; 20], have: Bitfield| Journal::as_left(&path, id, &have).is_some();
        assert!(as_left(&ID, having(100, &[5, 6])));
        assert!(!as_left(&ID, having(100, &[5])) && !as_left(&ID, having(100, &[5, 6, 7])));
        assert!(!as_left(&ID, having(100, &[5, 7])) && !as_left(&ID, having(100, &[])));
        assert!(!as_left(&[9; 20], having(100, &[5, 6])) && !as_left(&ID, having(101, &[5, 6])));
        // Nor one with anything after what it says, or that says a piece twice.
        let salt = Journal::salt(&ID);
        fs::write(&path, [&good[..], &[0; 8]].concat()).unwrap();
        assert!(!as_left(&ID, having(100, &[5, 6])) && !as_left(&ID, having(100, &[0, 5, 6])));
        fs::write(&path, [&good[..], &entry(5, salt)].concat()).unwrap();
        assert!(!as_left(&ID, having(100, &[5, 6])) && !as_left(&ID, having(100, &[5, 6, 7])));
        fs::write(&path, &good[..good.len() - 3]).unwrap();
        assert!(!as_left(&ID, having(100, &[5, 6])) && !as_left(&ID, having(100, &[5])));
        // Nor one that is by another name as well, which is somebody's copy of it:
        // nor one that cannot be added to.
        fs::write(&path, &good).unwrap();
        let copy = dir.join("copy.journal");
        fs::hard_link(&path, &copy).unwrap();
        assert!(!as_left(&ID, having(100, &[5, 6])));
        fs::remove_file(&copy).unwrap();
        assert!(as_left(&ID, having(100, &[5, 6])));
        let mut may = fs::metadata(&path).unwrap().permissions();
        may.set_readonly(true);
        fs::set_permissions(&path, may.clone()).unwrap();
        // (Whoever may write to anything may add to it all the same.)
        assert!(!as_left(&ID, having(100, &[5, 6])) || OpenOptions::new().append(true).open(&path).is_ok());
        #[allow(clippy::permissions_set_readonly_false)]
        may.set_readonly(false);
        fs::set_permissions(&path, may).unwrap();
        // Nor what a name in its place leads to; nor is there one where there is none.
        fs::write(&path, &good).unwrap();
        // (Where a link is not for everybody to make, it is looked at where one was.)
        let link = dir.join("b.journal");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&path, &link).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&path, &link).is_ok();
        assert!(cfg!(windows) || linked);
        assert!(!linked || Journal::read(&link, &ID, 100).ones().eq([5, 6]));
        assert!(Journal::as_left(&link, &ID, &having(100, &[5, 6])).is_none());
        assert!(Journal::as_left(&dir.join("none.journal"), &ID, &having(100, &[])).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_a_crash_left_at_the_end_of_a_journal_is_not_believed() {
        let dir = scratch("torn");
        let path = dir.join("a.journal");
        let mut journal = Journal::begin(&path, &ID, &having(100, &[5])).unwrap();
        journal.pending.push(6);
        journal.write_down().unwrap();
        drop(journal);
        let good = fs::read(&path).unwrap();
        let with = |tail: &[u8]| {
            fs::write(&path, [&good[..], tail].concat()).unwrap();
            Journal::read(&path, &ID, 100)
        };
        // A file made longer and never filled: zeros, which would be "piece 0" eight times.
        assert_eq!(with(&[0; 64]), having(100, &[5, 6]));
        // Half an entry; an entry of a piece there is none of; rubbish, and after it an
        // entry that is right and is not reached.
        assert_eq!(with(&entry(7, Journal::salt(&ID))[..5]), having(100, &[5, 6]));
        assert_eq!(with(&entry(100, Journal::salt(&ID))), having(100, &[5, 6]));
        assert_eq!(with(&[&[0xFF; 8][..], &entry(7, Journal::salt(&ID))].concat()), having(100, &[5, 6]));
        assert_eq!(with(&entry(7, Journal::salt(&ID))), having(100, &[5, 6, 7]));
        // An entry made for another torrent is not one of this.
        assert_eq!(with(&entry(7, 1)), having(100, &[5, 6]));
        fs::remove_dir_all(dir).unwrap();
    }
}
