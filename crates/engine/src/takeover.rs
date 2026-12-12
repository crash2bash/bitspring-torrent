//! The torrents the engine before this one left ([`crate::before`]) are taken into the
//! list of this one, once: the first time it starts where that one ran.
//!
//! Each is added as it was left: by its file where that was kept, where its files are,
//! stopped or not, with its trackers, its web seeds and the files that are wanted. Two
//! things are not taken on its word.
//!
//! Which pieces are here: that engine wrote them down some time after the pieces and
//! never made the two safe together, and believed what it had written at every start.
//! Here the files are read once, before anything is given of them or fetched over them:
//! of a torrent that runs, at once, in its turn among the others; of one that is
//! stopped, when it is started, and until then it is shown as that engine said it stood.
//!
//! What its files are called: that engine kept each by the name the torrent has for it,
//! read in whatever encoding it guessed the torrent to be written in, and with whatever
//! was in the name. This one keeps them by names made safe for every system
//! ([`torrent_core::metainfo::sanitise`]). A file that is there by the one name and would
//! be looked for by the other is given the other, in the folder it is in, where nothing
//! is by that name: or it would be taken for missing, and fetched again beside itself.
//!
//! Nothing of what that engine left is changed, or taken away: it is there for whoever
//! goes back to it.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use serde::{Deserialize, Serialize};
use torrent_core::{
    bencode,
    ids::{self, InfoHash, Sha1Digest},
    metainfo::{Info, Limits, Metainfo},
};

use crate::{
    before::{self, Left},
    session::{New, Session, Stood, Want},
};

/// The folder that engine kept its list in, inside the state folder.
const BEFORE: &str = "session";
/// Where it is written down, in the state folder, that its torrents were taken over, and
/// what came of it: they are not taken over again, and one that was taken out of the
/// list since does not come back.
pub(crate) const TAKEN_OVER: &str = "taken-over.json";

/// What came of taking over the torrents that were left.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TakenOver {
    /// When, in seconds since 1970.
    pub at: u64,
    /// How many were added to the list, and how many were in it already.
    pub added: usize,
    pub there_already: usize,
    /// Entries of that engine's list that could not be made out.
    pub unread: usize,
    /// Files given the name this engine keeps them by.
    pub renamed: usize,
    /// Those that could not be added, each by its hash, and why.
    pub not_added: Vec<(String, String)>,
}

/// Takes the torrents that engine left in `state` into the list, if it left any and
/// they were not taken over before. Says what came of it, if anything was done.
///
/// One that is stopped half way (the app is quit, the power goes) goes on the next time
/// from where it was: what was added is in the list, and is not added twice.
pub(crate) async fn take_over(session: &Arc<Session>, state: &Path) -> Option<TakenOver> {
    let (old, marker) = (state.join(BEFORE), state.join(TAKEN_OVER));
    if fs::symlink_metadata(&marker).is_ok() {
        return None;
    }
    let read = {
        let old = old.clone();
        tokio::task::spawn_blocking(move || before::read(&old)).await.ok()?
    };
    let left = match read {
        Ok(left) => left,
        // Not written down as done: it may be read another time.
        Err(e) => {
            tracing::error!(
                "{}: the list of torrents of the engine before this one cannot be read: {e}",
                old.display()
            );
            return None;
        }
    };
    if left.torrents.is_empty() && left.unread == 0 {
        return None;
    }
    tracing::info!("taking over {} torrent(s) from {}", left.torrents.len(), old.display());
    let mut done = TakenOver { unread: left.unread, ..TakenOver::default() };
    for torrent in left.torrents {
        let id = ids::to_hex(&torrent.info_hash);
        if session.get(&torrent.info_hash).is_some() {
            done.there_already += 1;
            continue;
        }
        let prepared = {
            let old = old.clone();
            tokio::task::spawn_blocking(move || prepare(torrent, &old)).await
        };
        let added = match prepared {
            Ok(Ok((new, renamed))) => {
                done.renamed += renamed;
                session.add(new).await
            }
            Ok(Err(why)) => Err(why),
            Err(_) => Err("it could not be read".to_owned()),
        };
        match added {
            Ok((_, false)) => done.added += 1,
            Ok((_, true)) => done.there_already += 1,
            Err(why) => {
                tracing::warn!("{id}: not taken over: {why}");
                done.not_added.push((id, why));
            }
        }
    }
    done.at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_secs());
    tracing::info!(
        "taken over: {} added, {} there already, {} not added, {} not made out, {} file(s) renamed",
        done.added,
        done.there_already,
        done.not_added.len(),
        done.unread,
        done.renamed
    );
    let written =
        serde_json::to_vec_pretty(&done).map_err(io::Error::other).and_then(|bytes| fs::write(&marker, bytes));
    if let Err(e) = written {
        // They are taken over again the next time, which adds none of them twice; but
        // one taken out of the list meanwhile comes back.
        tracing::error!("{}: it could not be written down that the torrents were taken over: {e}", marker.display());
    }
    Some(done)
}

/// A torrent that was left, as it is to be added here; with its files given the names
/// this engine keeps them by, and how many were.
fn prepare(left: Left, old: &Path) -> Result<(New, usize), String> {
    let hash = InfoHash::V1(Sha1Digest(left.info_hash));
    let file = left.torrent(old).map_err(|e| format!("its file could not be read: {e}"))?;
    let only = |files: usize| match &left.only_files {
        None => Want::All,
        Some(only) => Want::Only(only.iter().filter(|file| **file < files).map(|file| *file as u32).collect()),
    };
    let Some(file) = file else {
        // A link's, of which nothing came: asked of peers here as it was there.
        let new = New {
            torrent: None,
            hash,
            name: None,
            trackers: left.trackers,
            web_seeds: left.web_seeds.unwrap_or_default(),
            folder: left.folder,
            paused: left.paused,
            wanted: only(usize::MAX),
            peers: Vec::new(),
            unread: false,
            stood: None,
        };
        return Ok((new, 0));
    };
    let read = Metainfo::from_bytes(&file, &Limits::default())
        .map_err(|e| format!("its file is not a torrent's as this engine reads one: {e}"))?;
    if read.info_hash.v1() != hash.v1() {
        return Err("its file is another torrent's".to_owned());
    }
    let names = names_before(&file);
    // The files are wanted by their numbers, which are that engine's: this one's where
    // the two count the same files. Where they do not, all are wanted, which fetches
    // more than was asked for and nothing less.
    let same_files = names.as_ref().is_some_and(|names| names.len() == read.info.files.len());
    let wanted = match same_files {
        true => only(read.info.files.len()),
        false => {
            if left.only_files.is_some() {
                tracing::warn!("{}: which of its files were wanted could not be told: all are", read.info.name);
            }
            Want::All
        }
    };
    let renamed = match (&names, same_files) {
        (Some(names), true) => rename_as_kept(&left.folder, names, &read.info),
        _ => 0,
    };
    let had = left.bits(old).ok().flatten().and_then(|bits| before::had(&bits, read.info.piece_count()));
    let new = New {
        stood: Some(stood(&read.info, &wanted, had.as_deref())),
        torrent: Some(file),
        hash,
        name: None,
        trackers: left.trackers,
        web_seeds: left.web_seeds.unwrap_or(read.web_seeds),
        folder: left.folder,
        paused: left.paused,
        wanted,
        peers: Vec::new(),
        // Which pieces are here is that engine's word: the files are read.
        unread: true,
    };
    Ok((new, renamed))
}

/// How a torrent stood by that engine's word of which pieces it `had`: shown of one that
/// is stopped, until it is started and its files are read.
fn stood(info: &Info, wanted: &Want, had: Option<&[bool]>) -> Stood {
    let (pieces, files) = (info.piece_count(), info.files.len());
    let mut file_wanted = vec![!matches!(wanted, Want::Only(_)); files];
    match wanted {
        Want::All => {}
        Want::Only(only) => {
            for file in only.iter().filter(|file| (**file as usize) < files) {
                file_wanted[*file as usize] = true;
            }
        }
        Want::Each(each) => file_wanted.iter_mut().zip(each).for_each(|(file, wanted)| *file = *wanted != 0),
    }
    let mut piece_wanted = vec![false; pieces as usize];
    for (file, _) in info.files.iter().enumerate().filter(|(at, file)| file_wanted[*at] && !file.padding) {
        for piece in info.layout.pieces_of(file) {
            piece_wanted[piece as usize] = true;
        }
    }
    let here = |piece: u32| had.is_some_and(|had| had.get(piece as usize).copied().unwrap_or(false));
    let bytes = |of: &dyn Fn(u32) -> bool| {
        (0..pieces).filter(|piece| of(*piece)).map(|piece| u64::from(info.layout.piece_len(piece))).sum::<u64>()
    };
    let left = bytes(&|piece| piece_wanted[piece as usize] && !here(piece));
    Stood {
        described: true,
        pieces,
        have: (0..pieces).filter(|piece| here(*piece)).count() as u32,
        size: bytes(&|_| true),
        wanted: bytes(&|piece| piece_wanted[piece as usize]),
        left,
        finished: left == 0,
    }
}

/// What that engine called each of a torrent's files, in the parts of its path under
/// the torrent's folder, in the order the torrent lists them: the names as the torrent
/// has them under `path` (and never `path.utf-8`), each read in the one encoding it
/// guessed all of them to be written in. Nothing, of what is no torrent's file.
fn names_before(torrent: &[u8]) -> Option<Vec<Vec<String>>> {
    let document = bencode::decode(torrent, bencode::Limits::FILE).ok()?;
    let info = document.root.get("info")?;
    let name = info.bytes("name");
    let mut guess = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    if let Some(name) = name {
        guess.feed(name, false);
    }
    let mut paths: Vec<Vec<&[u8]>> = Vec::new();
    match info.get("files").and_then(|files| files.as_list()) {
        Some(files) => {
            for file in files {
                let parts = file.get("path")?.as_list()?;
                let parts = parts.iter().map(|part| part.as_bytes()).collect::<Option<Vec<_>>>()?;
                parts.iter().for_each(|part| {
                    guess.feed(part, false);
                });
                paths.push(parts);
            }
        }
        // A torrent of one file is that file, by the torrent's name.
        None => paths.push(vec![name?]),
    }
    let encoding = guess.guess(None, chardetng::Utf8Detection::Allow);
    let read = |part: &&[u8]| encoding.decode(part).0.into_owned();
    Some(paths.iter().map(|parts| parts.iter().map(read).collect()).collect())
}

/// Gives each file that is in `folder` by the name that engine kept it by (`names`,
/// file for file as `info` has them) the name this one keeps it by, where the two are
/// not one. Only a file, never what a link leads to; only where nothing is by the new
/// name; and nowhere but under the folder. Says how many were given one. A file that
/// could not be is left as it is, and is as one that is not there.
fn rename_as_kept(folder: &Path, names: &[Vec<String>], info: &Info) -> usize {
    let under = |parts: &[String]| parts.iter().fold(folder.to_owned(), |path, part| path.join(part));
    let mut left_behind: Vec<PathBuf> = Vec::new();
    let mut renamed = 0;
    for (was, file) in names.iter().zip(&info.files) {
        if file.padding || file.symlink.is_some() || *was == file.path || !was.iter().all(|part| is_a_name(part)) {
            continue;
        }
        let (from, to) = (under(was), under(&file.path));
        let is_a_file = fs::symlink_metadata(&from).is_ok_and(|it| it.is_file());
        // On a disk to which the two names are one (`Readme` and `README`), it is there
        // by the new one already.
        if !is_a_file || fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        let moved = to.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::rename(&from, &to));
        match moved {
            Ok(()) => {
                tracing::info!("{} is {} from now", from.display(), to.display());
                renamed += 1;
                left_behind.extend(from.ancestors().skip(1).take_while(|above| *above != folder).map(Path::to_owned));
            }
            Err(e) => tracing::warn!("{} could not be called {}: {e}", from.display(), to.display()),
        }
    }
    // The folders the files were in, where nothing is left in them: the deepest first.
    left_behind.sort_by_key(|folder| std::cmp::Reverse(folder.components().count()));
    left_behind.dedup();
    for emptied in left_behind {
        let _ = fs::remove_dir(emptied);
    }
    renamed
}

/// Whether a part of a path that engine kept a file by is one name, under the folder
/// before it: it saw to it that none is `..` or has a `/` or a `\` in it, and no more.
fn is_a_name(part: &str) -> bool {
    let drive = cfg!(windows) && part.contains(':');
    !part.is_empty() && part != "." && part != ".." && !part.contains(['/', '\\', '\0']) && !drive
}

#[cfg(test)]
mod tests {
    use torrent_core::{bencode::Item, hash};
    use torrent_drive::Config;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("torrent-engine-takeover-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A client that has to do with nobody but this machine.
    fn alone() -> Config {
        Config { listen: ([127, 0, 0, 1], 0).into(), listen6: None, ..Config::default() }
    }

    async fn until(what: &str, session: &Session, done: impl Fn() -> bool) {
        for _ in 0..600 {
            session.look();
            if done() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("waited too long for {what}");
    }

    /// A torrent's file, of files with these paths (as they are written, byte for byte)
    /// and these bytes in them.
    fn torrent_of(name: &[u8], files: &[(&[&[u8]], Vec<u8>)], piece: usize) -> Vec<u8> {
        let all: Vec<u8> = files.iter().flat_map(|(_, bytes)| bytes.iter().copied()).collect();
        let pieces: Vec<u8> = all.chunks(piece).flat_map(|piece| hash::sha1(piece).0).collect();
        let listed = files.iter().map(|(path, bytes)| {
            Item::dict([
                ("length", Item::Int(bytes.len() as i64)),
                ("path", Item::list(path.iter().map(|part| Item::Bytes(part.to_vec())))),
            ])
        });
        let info = Item::dict([
            ("files", Item::list(listed)),
            ("name", Item::Bytes(name.to_vec())),
            ("piece length", Item::Int(piece as i64)),
            ("pieces", Item::Bytes(pieces)),
        ]);
        Item::dict([("info", info)]).encode()
    }

    /// What that engine wrote of a torrent it had, as it wrote it.
    fn left_as(old: &Path, number: usize, torrent: &[u8], folder: &Path, paused: bool, bits: &[u8]) -> [u8; 20] {
        let hash = Metainfo::from_bytes(torrent, &Limits::default()).unwrap().info_hash.id();
        fs::create_dir_all(old).unwrap();
        fs::write(old.join(format!("{}.torrent", ids::to_hex(&hash))), torrent).unwrap();
        fs::write(old.join(format!("{}.bitv", ids::to_hex(&hash))), bits).unwrap();
        let list = old.join("session.json");
        let mut all: serde_json::Value = match fs::read(&list) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
            Err(_) => serde_json::json!({ "torrents": {} }),
        };
        all["torrents"][number.to_string()] = serde_json::json!({
            "info_hash": ids::to_hex(&hash),
            "trackers": ["http://127.0.0.1:1/first", "http://127.0.0.1:1/second"],
            "tracker_tiers": [0, 1],
            "web_seeds": [],
            "output_folder": folder,
            "only_files": null,
            "is_paused": paused,
        });
        fs::write(&list, serde_json::to_vec(&all).unwrap()).unwrap();
        hash
    }

    #[test]
    fn the_names_the_engine_before_kept_files_by() {
        // As most are written: in UTF-8, and kept by the names as they are.
        let plain =
            torrent_of(b"named", &[(&[b"a.bin"], vec![1; 10]), (&[b"b", "caf\u{e9}.bin".as_bytes()], vec![2; 10])], 16);
        assert_eq!(
            names_before(&plain).unwrap(),
            [vec!["a.bin".to_owned()], vec!["b".to_owned(), "caf\u{e9}.bin".to_owned()]]
        );
        // Written in the letters of a system of its own, as old torrents are: read by
        // that engine in what it guessed them to be, and by this one as what is not
        // UTF-8 at all.
        let cyrillic: &[u8] =
            b"\xcf\xf0\xe8\xe2\xe5\xf2, \xec\xe8\xf0 \xe8 \xe2\xf1\xe5 \xee\xf1\xf2\xe0\xeb\xfc\xed\xfb\xe5.txt";
        let old =
            torrent_of(b"\xd1\xe1\xee\xf0\xed\xe8\xea", &[(&[cyrillic], vec![3; 10]), (&[b"b.bin"], vec![4; 10])], 16);
        let names = names_before(&old).unwrap();
        assert_eq!(
            names[0],
            [
                "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}, \u{43c}\u{438}\u{440} \u{438} \u{432}\u{441}\u{435} \u{43e}\u{441}\u{442}\u{430}\u{43b}\u{44c}\u{43d}\u{44b}\u{435}.txt"
            ]
        );
        let read = Metainfo::from_bytes(&old, &Limits::default()).unwrap();
        assert_ne!(read.info.files[0].path, names[0]);
        assert_eq!(read.info.files[1].path, names[1]);
        // A torrent of one file is that file; and what is no torrent's file has no names.
        let info = Item::dict([
            ("length", Item::Int(4)),
            ("name", Item::Bytes(b"one.bin".to_vec())),
            ("piece length", Item::Int(16)),
            ("pieces", Item::Bytes(hash::sha1(b"abcd").0.to_vec())),
        ]);
        assert_eq!(names_before(&Item::dict([("info", info)]).encode()).unwrap(), [["one.bin"]]);
        assert_eq!(names_before(b"d4:infoi1ee"), None);
        assert_eq!(names_before(b"not one"), None);
    }

    #[test]
    fn how_a_torrent_stood_by_the_bits_that_were_left() {
        // Three pieces of sixteen: the first file has the first and some of the second,
        // the second file the rest of the second and the third, which is short.
        let file = torrent_of(b"named", &[(&[b"a.bin"], vec![1; 20]), (&[b"b.bin"], vec![2; 20])], 16);
        let info = Metainfo::from_bytes(&file, &Limits::default()).unwrap().info;
        let all = stood(&info, &Want::All, Some(&[true, true, false]));
        assert_eq!((all.pieces, all.have, all.size, all.wanted, all.left, all.finished), (3, 2, 40, 40, 8, false));
        let first = stood(&info, &Want::Only(vec![0]), Some(&[true, true, false]));
        assert_eq!((first.have, first.wanted, first.left, first.finished), (2, 32, 0, true));
        let none = stood(&info, &Want::Only(vec![1]), None);
        assert_eq!((none.have, none.wanted, none.left, none.finished, none.described), (0, 24, 24, false, true));
    }

    /// What that engine itself left of a session (kept in `fixtures/before` as it wrote
    /// it, with where the files were written over) is taken over: a torrent of two
    /// files, stopped, with the first of them there.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_the_engine_before_this_one_left_is_taken_into_the_list_once() {
        let dir = scratch("left");
        let (state, files) = (dir.join("state"), dir.join("files/as it is called"));
        let old = state.join(BEFORE);
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&files).unwrap();
        fs::write(files.join("a.bin"), vec![7; 40_000]).unwrap();
        const HASH: &str = "ff01542c569421e3e826415294f1e6fc532cdc18";
        let folder = serde_json::to_string(&files).unwrap();
        let list = include_str!("../fixtures/before/session.json").replace("\"{FILES}\"", &folder);
        fs::write(old.join("session.json"), list).unwrap();
        let torrent = include_bytes!("../fixtures/before/ff01542c569421e3e826415294f1e6fc532cdc18.torrent");
        fs::write(old.join(format!("{HASH}.torrent")), torrent).unwrap();
        fs::write(
            old.join(format!("{HASH}.bitv")),
            include_bytes!("../fixtures/before/ff01542c569421e3e826415294f1e6fc532cdc18.bitv"),
        )
        .unwrap();
        let before: Vec<_> = fs::read_dir(&old).unwrap().map(|entry| entry.unwrap().file_name()).collect();

        let session = Session::start(alone(), state.join("list")).await.unwrap();
        let done = take_over(&session, &state).await.unwrap();
        assert_eq!((done.added, done.there_already, done.unread, done.renamed), (1, 0, 0, 0));
        assert!(done.not_added.is_empty() && done.at > 0);
        let id = ids::from_hex::<20>(HASH).unwrap();
        let taken = session.get(&id).unwrap();
        let kept = taken.kept();
        assert!(kept.paused && kept.unread && kept.given && kept.folder == files);
        assert_eq!(kept.name.as_deref(), Some("named"));
        let tier = |urls: &[&str]| urls.iter().map(|url| (*url).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            kept.trackers,
            [tier(&["http://127.0.0.1:1/first", "http://127.0.0.1:1/second"]), tier(&["http://127.0.0.1:1/third"])]
        );
        assert_eq!((kept.wanted, kept.web_seeds), (Want::All, Vec::new()));
        // Stopped, it is shown as that engine said it stood, and nothing of it is read
        // on that word: two pieces of the three.
        let stats = taken.stats();
        assert_eq!(
            (stats.described, stats.pieces, stats.have, stats.size, stats.left),
            (true, 3, 2, 45_000, 45_000 - 32_768)
        );
        assert!(taken.asked(async |_| ()).await.is_none());
        // Started, its files are read, and it has what is there.
        session.resume(&taken).await.unwrap();
        until("its files to be read", &session, || !taken.kept().unread).await;
        assert_eq!((taken.stats().have, taken.stats().left), (2, 45_000 - 32_768));

        // Not taken over twice: one taken out of the list does not come back, and
        // nothing of what that engine left was touched.
        assert_eq!(take_over(&session, &state).await, None);
        session.remove(&taken, false).await.unwrap();
        session.close().await;
        drop((taken, session));
        let session = Session::start(alone(), state.join("list")).await.unwrap();
        assert_eq!(take_over(&session, &state).await, None);
        assert!(session.all().is_empty());
        let after: Vec<_> = fs::read_dir(&old).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(before, after);
        assert_eq!(serde_json::from_slice::<TakenOver>(&fs::read(state.join(TAKEN_OVER)).unwrap()).unwrap(), done);
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }

    /// A list of several: one that runs, whose files are by names this engine does not
    /// keep them by; one whose file is no torrent's; one that is a link's.
    #[tokio::test(flavor = "multi_thread")]
    async fn files_are_given_the_names_they_are_kept_by_and_what_cannot_be_added_is_said() {
        let dir = scratch("names");
        let (state, files) = (dir.join("state"), dir.join("files"));
        let old = state.join(BEFORE);
        // Names in the letters of a system of its own, which that engine read as
        // Cyrillic and this one does not; and a folder whose name ends in a dot.
        let cyrillic: &[u8] =
            b"\xcf\xf0\xe8\xe2\xe5\xf2, \xec\xe8\xf0 \xe8 \xe2\xf1\xe5 \xee\xf1\xf2\xe0\xeb\xfc\xed\xfb\xe5.txt";
        let (first, second, third) = (vec![5; 40_000], vec![6; 9_000], vec![7; 3_000]);
        let listed: [(&[&[u8]], Vec<u8>); 3] =
            [(&[cyrillic], first.clone()), (&[b"vol. 1.", b"b.bin"], second.clone()), (&[b"c.bin"], third.clone())];
        let torrent = torrent_of(b"\xd1\xe1\xee\xf0\xed\xe8\xea", &listed, 16_384);
        let names = names_before(&torrent).unwrap();
        fs::create_dir_all(files.join(&names[1][0])).unwrap();
        fs::write(files.join(&names[0][0]), &first).unwrap();
        fs::write(files.join(&names[1][0]).join("b.bin"), &second).unwrap();
        fs::write(files.join("c.bin"), &third).unwrap();
        // Everything was there by that engine's word, of four pieces.
        let running = left_as(&old, 3, &torrent, &files, false, &[0b1111_0000]);

        // One whose file is no torrent's, and one of which there is no file at all.
        let (broken, link) = ([0x1a; 20], [0x2b; 20]);
        let mut list: serde_json::Value = serde_json::from_slice(&fs::read(old.join("session.json")).unwrap()).unwrap();
        for (number, hash, paused) in [(1, broken, false), (7, link, true)] {
            list["torrents"][number.to_string()] = serde_json::json!({
                "info_hash": ids::to_hex(&hash), "trackers": ["udp://127.0.0.1:1"], "output_folder": dir.join("nowhere"),
                "only_files": [0], "is_paused": paused,
            });
        }
        list["torrents"]["9"] = serde_json::json!({ "info_hash": "not one" });
        fs::write(old.join("session.json"), serde_json::to_vec(&list).unwrap()).unwrap();
        fs::write(old.join(format!("{}.torrent", ids::to_hex(&broken))), b"d4:infoi1ee").unwrap();

        let session = Session::start(alone(), state.join("list")).await.unwrap();
        let done = take_over(&session, &state).await.unwrap();
        assert_eq!((done.added, done.there_already, done.unread), (2, 0, 1));
        assert_eq!(done.not_added.len(), 1);
        assert!(
            done.not_added[0].0 == ids::to_hex(&broken) && done.not_added[0].1.contains("not a torrent's"),
            "{done:?}"
        );
        // In the order they were in, whatever their numbers were.
        let order: Vec<[u8; 20]> = session.all().iter().map(|torrent| torrent.hash.id()).collect();
        assert_eq!(order, [running, link]);
        let of_a_link = session.get(&link).unwrap().kept();
        assert!(of_a_link.paused && !of_a_link.given && !of_a_link.unread && of_a_link.wanted == Want::Only(vec![0]));

        // Its files are where this engine looks for them, by the names it keeps them
        // by, and are all read as here: nothing is fetched, and nothing is beside them.
        let taken = session.get(&running).unwrap();
        let info = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info;
        assert_eq!(done.renamed, 2);
        let now = |file: usize| info.files[file].path.iter().fold(files.clone(), |path, part| path.join(part));
        assert_ne!(now(0), files.join(&names[0][0]));
        assert_eq!(
            (fs::read(now(0)).unwrap(), fs::read(now(1)).unwrap(), fs::read(now(2)).unwrap()),
            (first, second, third)
        );
        assert!(!files.join(&names[0][0]).exists() && !files.join(&names[1][0]).join("b.bin").exists());
        until("its files to be read", &session, || !taken.kept().unread).await;
        let stats = taken.stats();
        assert!(stats.finished && stats.have == 4 && stats.left == 0 && !taken.paused(), "{stats:?}");
        assert_eq!(fs::read_dir(&files).unwrap().count(), 3);
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }
}
