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
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

use torrent_core::{
    make::{Maker, Plan},
    metainfo::{Limits, Metainfo},
};

/// So much of a file is read at a time.
const AT_ONCE: usize = 1 << 20;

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
}

/// Makes a torrent of the file or folder at `path`: the bytes of its file, and the
/// torrent as it is read from them.
///
/// `progress` is told how many bytes have been hashed, of how many, a megabyte at a
/// time, and says whether to go on.
///
/// This reads all of the files: not for a thread that has anything else to do.
pub fn make(
    path: &Path,
    making: Making,
    mut progress: impl FnMut(u64, u64) -> bool,
) -> io::Result<(Vec<u8>, Metainfo)> {
    let bad = |what: String| io::Error::new(io::ErrorKind::InvalidInput, what);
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
        piece_length: making.piece_length,
        private: making.private,
        source: making.source,
        trackers: making.trackers,
        web_seeds: making.web_seeds,
        comment: making.comment,
        created_by: making.created_by,
        creation_date: making.creation_date,
    };
    let mut maker = Maker::new(plan, &limits).map_err(|error| bad(error.to_string()))?;
    let mut buffer = vec![0; AT_ONCE];
    let mut way = if single_file { None } else { Some(Way::from(path)?) };
    for Found { parts, length } in &found {
        let at = match single_file {
            true => path.to_owned(),
            false => parts.iter().fold(path.to_owned(), |at, part| at.join(part)),
        };
        let changed = || changed(&at);
        let mut file = match &mut way {
            Some(way) => way.file(parts, &at)?,
            None => File::open(&at)?,
        };
        let mut left = *length;
        while left > 0 {
            let want = buffer.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let read = file.read(&mut buffer[..want])?;
            if read == 0 {
                return Err(changed());
            }
            maker.feed(&buffer[..read]).map_err(|error| bad(error.to_string()))?;
            left -= read as u64;
            if !progress(maker.fed(), maker.size()) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "making the torrent was called off"));
            }
        }
        // As long as it was when it was listed, and still: the lengths are in the
        // torrent, and one that is wrong puts every file after it in the wrong place.
        if file.metadata()?.len() != *length {
            return Err(changed());
        }
    }
    maker.finish().map_err(|error| bad(error.to_string()))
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
    use torrent_core::hash;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("torrent-drive-make-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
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
        assert_eq!(told, [(20_000, 50_007), (50_000, 50_007), (50_007, 50_007)]);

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
