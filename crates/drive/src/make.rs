//! Making a torrent of a file or a folder that is on the disk.
//!
//! The core's `make` says what a torrent is made of and hashes what it is fed; here
//! the folder is gone through and the files are read. Every file under the folder is
//! one of the torrent's, by the name it has, in the order of their names: but not
//! what is only a way to somewhere else (a link is not followed, and what it leads to
//! is somebody else's to give out), and not what is hidden, unless that is asked for.
//!
//! A folder may be written to by others while it is read. What is opened is held to be
//! what was listed only if the disk says it is the same thing: a file put in the place
//! of another between the listing and the reading, or a link put there to lead out of
//! the folder, stops the making, and nothing of where it led is in any torrent.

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
        true => vec![Found { parts: vec![name.clone()], length: fs::metadata(path)?.len(), known: None }],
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
    let mut maker = Maker::new(plan.clone(), &limits).map_err(|error| bad(error.to_string()))?;
    let mut buffer = vec![0; AT_ONCE];
    for Found { parts, length, known } in &found {
        let at = match single_file {
            true => path.to_owned(),
            false => parts.iter().fold(path.to_owned(), |at, part| at.join(part)),
        };
        let changed = || bad(format!("{} changed while it was read", at.display()));
        let mut file = opened(&at, *known)?;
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

/// A file that was found under a folder: where it is in it, how long it is, and what
/// the disk knows it by.
struct Found {
    parts: Vec<String>,
    length: u64,
    known: Option<Known>,
}

/// What the disk knows a file or a folder by, whatever name leads to it: so that what
/// is opened by a name can be told from something else put under that name since.
type Known = (u64, u64);

#[cfg(unix)]
fn known(meta: &fs::Metadata) -> Known {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// Where the disk has no number for it that can be asked for: when it was made, which
/// something put in its place was not.
#[cfg(windows)]
fn known(meta: &fs::Metadata) -> Known {
    use std::os::windows::fs::MetadataExt;
    (meta.creation_time(), u64::from(meta.is_dir()))
}

#[cfg(not(any(unix, windows)))]
fn known(meta: &fs::Metadata) -> Known {
    (u64::from(meta.is_file()), u64::from(meta.is_dir()))
}

fn changed(at: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("{} changed while it was read", at.display()))
}

/// Opens a file to read it. One that was listed under a folder is the file that was
/// listed, or is not read: not a link put in its place, and not another file.
fn opened(at: &Path, listed: Option<Known>) -> io::Result<File> {
    let file = File::open(at)?;
    if let Some(listed) = listed {
        // Of what is open, which is what will be read whatever becomes of the name;
        // and of the name, which is to lead nowhere else even now.
        let open = file.metadata()?;
        if !open.is_file() || known(&open) != listed || !fs::symlink_metadata(at)?.is_file() {
            return Err(changed(at));
        }
    }
    Ok(file)
}

/// The files under a folder, each by where it is in it and how long it is, in the order
/// of their names. No more than `most`: a torrent of more is not read by anybody.
fn listed(folder: &Path, hidden: bool, most: usize) -> io::Result<Vec<Found>> {
    let mut files = Vec::new();
    let mut to_go = vec![(folder.to_owned(), Vec::<String>::new())];
    while let Some((at, parts)) = to_go.pop() {
        // The folder that was named is what is meant, link or not; one found under it
        // is a folder, as it was when it was found, and what is gone through is that
        // folder and not where a link put in its place since would lead.
        let before = if parts.is_empty() { fs::metadata(&at)? } else { fs::symlink_metadata(&at)? };
        let entries = fs::read_dir(&at)?;
        if !before.is_dir() || known(&fs::metadata(&at)?) != known(&before) {
            return Err(changed(&at));
        }
        for entry in entries {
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
                let meta = entry.metadata()?;
                files.push(Found { parts, length: meta.len(), known: Some(known(&meta)) });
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

        // A file put in the place of one that was listed is not the one that was listed,
        // though it be as long; nor is a link put there, whatever it leads to.
        let found = listed(&folder, false, 100).unwrap();
        let b_bin = found.iter().find(|found| found.parts == ["b.bin"]).unwrap();
        assert!(opened(&folder.join("b.bin"), b_bin.known).is_ok());
        #[cfg(unix)]
        {
            fs::write(dir.join("another"), &b).unwrap();
            fs::rename(folder.join("b.bin"), dir.join("kept")).unwrap();
            fs::rename(dir.join("another"), folder.join("b.bin")).unwrap();
            assert_eq!(opened(&folder.join("b.bin"), b_bin.known).unwrap_err().kind(), io::ErrorKind::InvalidInput);
            fs::remove_file(folder.join("b.bin")).unwrap();
            std::os::unix::fs::symlink(dir.join("kept"), folder.join("b.bin")).unwrap();
            assert_eq!(opened(&folder.join("b.bin"), b_bin.known).unwrap_err().kind(), io::ErrorKind::InvalidInput);
            assert!(opened(&folder.join("b.bin"), None).is_ok(), "what was named is what is meant, link or not");
            fs::remove_file(folder.join("b.bin")).unwrap();
            fs::rename(dir.join("kept"), folder.join("b.bin")).unwrap();
            assert!(opened(&folder.join("b.bin"), b_bin.known).is_ok());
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
