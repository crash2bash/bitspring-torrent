//! Ours (not rqbit's): making a .torrent file of a file or a folder.
//!
//! rqbit has `create_torrent`, which this does not replace for its own tests and
//! tools: it reads eight kilobytes at a time on one thread, takes the files in
//! whatever order the disk lists them (so the same folder is another torrent on
//! another machine), cuts every torrent into pieces of 2 MiB, and has no word for a
//! private torrent, a web seed, a comment, or how far it has got. Here the files go in
//! the order of their names, the pieces are hashed on as many threads as the machine
//! has to spare, the piece length follows the size, and what is made says everything a
//! .torrent file can say that this engine reads. The file is written out by hand: the
//! published types have no place for half of it.

use std::{
    collections::BTreeMap,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::sync_channel,
    },
};

use anyhow::{Context, bail};
use librqbit_core::hash_id::Id20;
use sha1w::ISha1;

/// The shortest and the longest piece that is made by itself.
const PIECE_LEAST: u32 = 32 * 1024;
const PIECE_MOST: u32 = 16 * 1024 * 1024;
/// About how many pieces a torrent is cut into, where its size allows.
const PIECES_WANTED: u64 = 2048;
/// What a system leaves in folders for itself, and nobody means to share.
const CLUTTER: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

/// How far the hashing has got, and the way to call it off.
#[derive(Default, Debug)]
pub struct MakeProgress {
    pub total_bytes: AtomicU64,
    pub hashed_bytes: AtomicU64,
    cancelled: AtomicBool,
}

impl MakeProgress {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// What goes into a .torrent file besides the files.
#[derive(Debug, Clone, Default)]
pub struct MakeTorrentOptions {
    /// Bytes in a piece, a power of two; `None` for one that suits the size.
    pub piece_length: Option<u32>,
    /// Peers come from its trackers and from nowhere else.
    pub private: bool,
    /// The trackers, tier by tier: those of a tier are tried as one.
    pub trackers: Vec<Vec<String>>,
    /// Servers that have the files (BEP 19).
    pub web_seeds: Vec<String>,
    pub comment: Option<String>,
    /// A word some private trackers want in the torrent, which makes it theirs alone.
    pub source: Option<String>,
    pub created_by: Option<String>,
    /// Seconds since 1970.
    pub creation_date: Option<u64>,
}

/// A torrent that was made.
#[derive(Debug, Clone)]
pub struct MadeTorrent {
    /// The .torrent file.
    pub bytes: Vec<u8>,
    pub info_hash: Id20,
    pub name: String,
    pub total_bytes: u64,
    pub piece_length: u32,
    pub pieces: u32,
    pub files: usize,
    /// It is of several files, in a folder of its name.
    pub several_files: bool,
}

/// What there is to make a torrent of.
#[derive(Debug, Clone)]
pub struct Measured {
    pub name: String,
    pub total_bytes: u64,
    pub files: usize,
    /// The piece length it would be given by itself.
    pub piece_length: u32,
}

/// The piece length that suits a size: a power of two that cuts it into about two
/// thousand pieces, between the shortest and the longest.
pub fn piece_length_for(total_bytes: u64) -> u32 {
    let wanted = total_bytes.div_ceil(PIECES_WANTED).clamp(u64::from(PIECE_LEAST), u64::from(PIECE_MOST));
    (wanted.next_power_of_two() as u32).min(PIECE_MOST)
}

/// The files of a torrent made of `path`, each with its path inside the torrent and
/// its length, in the order of their names; and whether it is a folder.
fn list(path: &Path) -> anyhow::Result<(Vec<(PathBuf, Vec<String>, u64)>, bool)> {
    let meta = std::fs::metadata(path).with_context(|| format!("{} is not there", path.display()))?;
    if !meta.is_dir() {
        return Ok((vec![(path.to_owned(), Vec::new(), meta.len())], false));
    }
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(path) {
        let entry = entry.with_context(|| format!("reading {}", path.display()))?;
        if !entry.file_type().is_file() || entry.file_name().to_str().is_some_and(|n| CLUTTER.contains(&n)) {
            continue;
        }
        let inside = entry.path().strip_prefix(path).context("bug: a file outside its folder")?;
        let parts = inside
            .components()
            .map(|c| match c {
                Component::Normal(part) => part.to_str().map(str::to_owned),
                _ => None,
            })
            .collect::<Option<Vec<String>>>()
            .with_context(|| format!("{} has a name that cannot be written in a torrent", entry.path().display()))?;
        let len = entry.metadata().with_context(|| format!("reading {}", entry.path().display()))?.len();
        files.push((entry.path().to_owned(), parts, len));
    }
    // By their names, so that the same folder is the same torrent wherever it is made.
    files.sort_by(|a, b| a.1.cmp(&b.1));
    if files.is_empty() {
        bail!("there are no files in {}", path.display());
    }
    Ok((files, true))
}

fn name_of(path: &Path) -> anyhow::Result<String> {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .with_context(|| format!("{} has no name a torrent could have", path.display()))
}

/// Looks at what there is to make a torrent of, without reading the files.
pub fn measure(path: &Path) -> anyhow::Result<Measured> {
    let (files, _) = list(path)?;
    let total_bytes = files.iter().map(|f| f.2).sum();
    Ok(Measured { name: name_of(path)?, total_bytes, files: files.len(), piece_length: piece_length_for(total_bytes) })
}

/// A value of a .torrent file, written out with the keys of every dictionary in order.
enum B {
    Int(u64),
    Bytes(Vec<u8>),
    List(Vec<B>),
    Dict(BTreeMap<&'static str, B>),
}

impl B {
    fn text(s: &str) -> B {
        B::Bytes(s.as_bytes().to_vec())
    }

    fn write(&self, out: &mut Vec<u8>) {
        match self {
            B::Int(n) => out.extend(format!("i{n}e").bytes()),
            B::Bytes(b) => {
                out.extend(format!("{}:", b.len()).bytes());
                out.extend(b);
            }
            B::List(list) => {
                out.push(b'l');
                list.iter().for_each(|v| v.write(out));
                out.push(b'e');
            }
            B::Dict(dict) => {
                out.push(b'd');
                for (key, value) in dict {
                    B::text(key).write(out);
                    value.write(out);
                }
                out.push(b'e');
            }
        }
    }
}

fn sha1(bytes: &[u8]) -> [u8; 20] {
    let mut hash = sha1w::Sha1::new();
    hash.update(bytes);
    hash.finish()
}

/// The hash of every piece of the files read one after another, the pieces hashed on
/// several threads while this one reads.
fn hash_pieces(files: &[(PathBuf, Vec<String>, u64)], piece_length: usize, progress: &MakeProgress) -> anyhow::Result<Vec<u8>> {
    let total: u64 = files.iter().map(|f| f.2).sum();
    let mut hashes = vec![0u8; total.div_ceil(piece_length as u64) as usize * 20];
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 8);
    let (pieces, to_hash) = sync_channel::<(usize, Vec<u8>)>(workers * 2);
    let (to_hash, out) = (Mutex::new(to_hash), Mutex::new(&mut hashes));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let Ok((index, piece)) = to_hash.lock().unwrap().recv() else { break };
                    let hash = sha1(&piece);
                    out.lock().unwrap()[index * 20..index * 20 + 20].copy_from_slice(&hash);
                    progress.hashed_bytes.fetch_add(piece.len() as u64, Ordering::Relaxed);
                }
            });
        }
        // Read here, piece by piece, across the ends of files: a piece is of the
        // torrent, not of a file. (With `pieces` let go of at the end, or at an error,
        // the threads have nothing more to wait for.)
        let pieces = pieces;
        let (mut piece, mut index) = (Vec::with_capacity(piece_length), 0);
        for (path, _, len) in files {
            let mut file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
            let mut left = *len;
            while left > 0 {
                if progress.cancelled.load(Ordering::Relaxed) {
                    bail!("making the torrent was called off");
                }
                let room = (piece_length - piece.len()) as u64;
                let read = (&mut file).take(room.min(left)).read_to_end(&mut piece).with_context(|| format!("reading {}", path.display()))?;
                if read == 0 {
                    bail!("{} got shorter while it was read", path.display());
                }
                left -= read as u64;
                if piece.len() == piece_length {
                    let whole = std::mem::replace(&mut piece, Vec::with_capacity(piece_length));
                    pieces.send((index, whole)).ok().context("bug: nobody to hash a piece")?;
                    index += 1;
                }
            }
        }
        if !piece.is_empty() {
            pieces.send((index, piece)).ok().context("bug: nobody to hash a piece")?;
        }
        anyhow::Ok(())
    })?;
    drop(out);
    Ok(hashes)
}

/// Makes a torrent of a file or a folder, reading every byte of it. Takes as long as
/// that does: not for a thread that has other things to do.
pub fn make_torrent(path: &Path, options: &MakeTorrentOptions, progress: &MakeProgress) -> anyhow::Result<MadeTorrent> {
    let name = name_of(path)?;
    let (files, several_files) = list(path)?;
    let total_bytes: u64 = files.iter().map(|f| f.2).sum();
    if total_bytes == 0 {
        bail!("there is nothing in {} to share", path.display());
    }
    let piece_length = options.piece_length.unwrap_or_else(|| piece_length_for(total_bytes));
    if !piece_length.is_power_of_two() || piece_length < 16 * 1024 {
        bail!("a piece is a power of two of bytes, 16 KiB at the least");
    }
    progress.total_bytes.store(total_bytes, Ordering::Relaxed);
    progress.hashed_bytes.store(0, Ordering::Relaxed);
    let hashes = hash_pieces(&files, piece_length as usize, progress)?;

    let mut info = BTreeMap::from([("name", B::text(&name)), ("piece length", B::Int(piece_length.into())), ("pieces", B::Bytes(hashes))]);
    if several_files {
        let listed = files.iter().map(|(_, parts, len)| B::Dict(BTreeMap::from([("length", B::Int(*len)), ("path", B::List(parts.iter().map(|p| B::text(p)).collect()))])));
        info.insert("files", B::List(listed.collect()));
    } else {
        info.insert("length", B::Int(total_bytes));
    }
    if options.private {
        info.insert("private", B::Int(1));
    }
    if let Some(source) = options.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        info.insert("source", B::text(source));
    }
    let info = B::Dict(info);
    let mut info_bytes = Vec::new();
    info.write(&mut info_bytes);
    let info_hash = Id20::new(sha1(&info_bytes));

    let mut torrent = BTreeMap::from([("info", info), ("encoding", B::text("UTF-8"))]);
    let tiers: Vec<&Vec<String>> = options.trackers.iter().filter(|tier| !tier.is_empty()).collect();
    if let Some(first) = tiers.first().and_then(|tier| tier.first()) {
        torrent.insert("announce", B::text(first));
        torrent.insert("announce-list", B::List(tiers.iter().map(|tier| B::List(tier.iter().map(|t| B::text(t)).collect())).collect()));
    }
    if !options.web_seeds.is_empty() {
        torrent.insert("url-list", B::List(options.web_seeds.iter().map(|u| B::text(u)).collect()));
    }
    if let Some(comment) = options.comment.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        torrent.insert("comment", B::text(comment));
    }
    if let Some(by) = &options.created_by {
        torrent.insert("created by", B::text(by));
    }
    if let Some(date) = options.creation_date {
        torrent.insert("creation date", B::Int(date));
    }
    let mut bytes = Vec::new();
    B::Dict(torrent).write(&mut bytes);

    Ok(MadeTorrent { bytes, info_hash, name, total_bytes, piece_length, pieces: total_bytes.div_ceil(piece_length.into()) as u32, files: files.len(), several_files })
}

#[cfg(test)]
mod tests {
    use librqbit_core::torrent_metainfo::torrent_from_bytes;

    use super::*;

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// Bytes that are not the same from one place to the next.
    fn noise(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i as u32).wrapping_mul(2654435761).to_le_bytes()[seed as usize % 4] ^ seed).collect()
    }

    #[test]
    fn the_piece_length_that_suits_a_size() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(piece_length_for(10 * 1024), 32 * 1024);
        assert_eq!(piece_length_for(100 * MIB), 64 * 1024);
        assert_eq!(piece_length_for(1024 * MIB), 512 * 1024);
        assert_eq!(piece_length_for(4 * 1024 * MIB), 2 * 1024 * 1024);
        assert_eq!(piece_length_for(500 * 1024 * MIB), 16 * 1024 * 1024);
    }

    #[test]
    fn a_folder_made_into_a_torrent() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("My Album");
        let (b, a, deep) = (noise(70_000, 1), noise(40_000, 2), noise(33_333, 3));
        // Written in another order than their names are in.
        write(&folder.join("b.flac"), &b);
        write(&folder.join("a.flac"), &a);
        write(&folder.join("art/cover.jpg"), &deep);
        write(&folder.join(".DS_Store"), b"not ours to share");

        let options = MakeTorrentOptions {
            piece_length: Some(32 * 1024),
            private: true,
            trackers: vec![vec!["https://one.example/announce".into(), "udp://two.example:6969".into()], vec![], vec!["https://spare.example/announce".into()]],
            web_seeds: vec!["https://files.example/pub/".into()],
            comment: Some("  A comment  ".into()),
            source: Some("ABC".into()),
            created_by: Some("test".into()),
            creation_date: Some(1_800_000_000),
        };
        let progress = MakeProgress::default();
        let made = make_torrent(&folder, &options, &progress).unwrap();
        let total = (a.len() + b.len() + deep.len()) as u64;
        assert_eq!((made.name.as_str(), made.total_bytes, made.files, made.several_files), ("My Album", total, 3, true));
        assert_eq!(made.pieces as u64, total.div_ceil(32 * 1024));
        assert_eq!(progress.hashed_bytes.load(Ordering::Relaxed), total);

        // Read back by the reader every torrent goes through: the files in the order of
        // their names, and the pieces what the files hash to, across their ends.
        let read = torrent_from_bytes(made.bytes.as_slice()).unwrap();
        assert_eq!(read.info_hash, made.info_hash);
        let info = &read.info.data;
        assert!(info.private);
        assert_eq!(info.piece_length, 32 * 1024);
        let listed: Vec<(String, u64)> = info.files.as_ref().unwrap().iter().map(|f| (f.path.iter().map(|p| String::from_utf8_lossy(p.as_ref()).into_owned()).collect::<Vec<_>>().join("/"), f.length)).collect();
        assert_eq!(listed, [("a.flac".to_owned(), 40_000), ("art/cover.jpg".to_owned(), 33_333), ("b.flac".to_owned(), 70_000)]);
        let all = [a, deep, b].concat();
        let hashes: Vec<u8> = all.chunks(32 * 1024).flat_map(sha1).collect();
        assert_eq!(info.pieces.as_ref(), hashes.as_slice());
        let trackers: Vec<String> = read.iter_announce().map(|t| String::from_utf8_lossy(t.as_ref()).into_owned()).collect();
        assert_eq!(trackers, ["https://one.example/announce", "udp://two.example:6969", "https://spare.example/announce"]);
        assert_eq!(read.comment.as_ref().map(|c| c.as_ref()), Some(&b"A comment"[..]));
        // What the published reader has no place for is there too.
        assert_eq!(crate::web_seeds::of_torrent(&made.bytes), [url::Url::parse("https://files.example/pub/").unwrap()]);
        assert!(made.bytes.windows(13).any(|w| w == b"6:source3:ABC"));

        // The same folder is the same torrent again; with another word for a source it is another.
        assert_eq!(make_torrent(&folder, &options, &MakeProgress::default()).unwrap().info_hash, made.info_hash);
        let other = MakeTorrentOptions { source: Some("XYZ".into()), ..options.clone() };
        assert_ne!(make_torrent(&folder, &other, &MakeProgress::default()).unwrap().info_hash, made.info_hash);
    }

    #[test]
    fn a_single_file_and_what_cannot_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("film.mkv");
        write(&file, &noise(100_000, 7));
        let measured = measure(&file).unwrap();
        assert_eq!((measured.name.as_str(), measured.total_bytes, measured.files, measured.piece_length), ("film.mkv", 100_000, 1, 32 * 1024));
        let made = make_torrent(&file, &MakeTorrentOptions::default(), &MakeProgress::default()).unwrap();
        let read = torrent_from_bytes(made.bytes.as_slice()).unwrap();
        assert_eq!((read.info.data.length, read.info.data.files.is_none(), made.several_files), (Some(100_000), true, false));
        assert_eq!((made.pieces, made.piece_length), (4, 32 * 1024));
        assert!(!read.info.data.private);

        // Called off before it began: nothing is made.
        let progress = MakeProgress::default();
        progress.cancel();
        assert!(format!("{:#}", make_torrent(&file, &MakeTorrentOptions::default(), &progress).unwrap_err()).contains("called off"));
        // Nothing to share, a piece that is not one, a place that is not there.
        write(&dir.path().join("empty/nothing.txt"), b"");
        assert!(make_torrent(&dir.path().join("empty"), &MakeTorrentOptions::default(), &MakeProgress::default()).is_err());
        assert!(make_torrent(&file, &MakeTorrentOptions { piece_length: Some(50_000), ..Default::default() }, &MakeProgress::default()).is_err());
        assert!(measure(&dir.path().join("nowhere")).is_err());
    }
}
