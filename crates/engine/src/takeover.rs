//! The torrents the engine before this one left ([`crate::before`]) are taken into the
//! list of this one, once: the first time it starts where that one ran.
//!
//! Each is added as it was left: by its file where that was kept, where its files are,
//! stopped or not, with its trackers, its web seeds, the files that are wanted and how
//! much each is. Two things are not taken on its word.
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
//! Where that cannot be done now (the disk the files are on is not there), it is done
//! before the files are next read ([`crate::session::Kept::named_before`]); and where
//! something else is by the name, the torrent is not started until that is gone.
//!
//! Nothing of what that engine left is changed, or taken away: it is there for whoever
//! goes back to it.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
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
use torrent_drive::{NORMAL, SKIP};

use crate::{
    before::{self, Left},
    session::{self, New, Session, Stood, Want, keep_whole},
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
    /// Those added stopped whether or not they were left so, each by its hash, and why:
    /// its files could not be given their names, for what is there by one or for what
    /// cannot be looked at, and it is not started until they can be.
    #[serde(default)]
    pub stopped: Vec<(String, String)>,
    /// Those that could not be added.
    pub not_added: Vec<NotAdded>,
}

/// A torrent that was left and could not be added.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NotAdded {
    /// Its hash.
    pub hash: String,
    pub why: String,
    /// It may be that it can be another time (its file could not be read, or kept):
    /// it is tried at the next start, and only it.
    #[serde(default)]
    pub again: bool,
}

/// Takes the torrents that engine left in `state` into the list, if it left any and
/// they were not taken over before; or those of them that could not be added then and
/// may be now. Says what came of it, if anything was done.
///
/// `levels` is how much each file of a torrent (by its hash) is wanted, of those that
/// are not wanted as any other: that engine was not told it, and the app kept it.
///
/// One that is stopped half way (the app is quit, the power goes) goes on the next time
/// from where it was: what was added is in the list, and is not added twice.
pub(crate) async fn take_over(
    session: &Arc<Session>,
    state: &Path,
    levels: impl Fn(&str) -> BTreeMap<usize, u8>,
) -> Option<TakenOver> {
    let (old, marker) = (state.join(BEFORE), state.join(TAKEN_OVER));
    let before = match fs::read(&marker) {
        Ok(bytes) => match serde_json::from_slice::<TakenOver>(&bytes) {
            Ok(before) if before.not_added.iter().any(|not| not.again) => Some(before),
            // Done; or written down as done in a way that is not made out, which is
            // not a reason to bring back what was taken out of the list.
            _ => return None,
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::error!("{}: whether the torrents left were taken over cannot be told: {e}", marker.display());
            return None;
        }
    };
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
    if before.is_none() && left.torrents.is_empty() && left.unread == 0 {
        return None;
    }
    // Of a time after the first, only those that were to be tried again: each is so
    // until it has been, and one that is not in that list this time is so still.
    let again: Option<HashSet<String>> = before
        .as_ref()
        .map(|before| before.not_added.iter().filter(|not| not.again).map(|not| not.hash.clone()).collect());
    let mut done = before.unwrap_or_else(|| TakenOver { unread: left.unread, ..TakenOver::default() });
    let mut tried = 0;
    tracing::info!("taking over torrents from {}", old.display());
    // Each of them would write the whole list: it is written once, when all are in it.
    let many = session.many();
    for torrent in left.torrents {
        let id = ids::to_hex(&torrent.info_hash);
        if again.as_ref().is_some_and(|again| !again.contains(&id)) {
            continue;
        }
        tried += 1;
        done.not_added.retain(|not| not.hash != id);
        if session.get(&torrent.info_hash).is_some() {
            done.there_already += 1;
            continue;
        }
        let prepared = {
            let (old, levels) = (old.clone(), levels(&id));
            tokio::task::spawn_blocking(move || prepare(torrent, &old, &levels)).await
        };
        let not = |why: String, again: bool| NotAdded { hash: id.clone(), why, again };
        let not_added = match prepared {
            Ok(Ok(Prepared { new, named, stopped })) => {
                done.renamed += named.renamed();
                let folder = new.folder.clone();
                match session.add(new).await {
                    Ok((_, false)) => {
                        done.added += 1;
                        if let (true, Some(why)) = (stopped, named.why_not(&folder)) {
                            tracing::warn!("{id}: added stopped: {why}");
                            done.stopped.push((id.clone(), why));
                        }
                        None
                    }
                    Ok((_, true)) => {
                        done.there_already += 1;
                        None
                    }
                    Err(why) => Some(not(why, true)),
                }
            }
            Ok(Err(Not { why, again })) => Some(not(why, again)),
            Err(_) => Some(not("it could not be read".to_owned(), true)),
        };
        if let Some(not_added) = not_added {
            tracing::warn!("{}: not taken over: {}", not_added.hash, not_added.why);
            done.not_added.push(not_added);
        }
    }
    drop(many);
    // Of a time after the first, with none of those that were to be tried in that
    // list: nothing was done, and what is written down holds.
    if again.is_some() && tried == 0 {
        return None;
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
    // That it was done is written down only when what was done is: or, the list being
    // as it was at the next start, they would be in it no more and never taken again.
    if let Err(e) = session.written() {
        tracing::error!("the list could not be written with the torrents taken over, which are taken again: {e}");
        return Some(done);
    }
    // Whole or not at all: half of it would read as done, with those to be tried again
    // forgotten.
    let written =
        serde_json::to_vec_pretty(&done).map_err(io::Error::other).and_then(|bytes| keep_whole(&marker, &bytes));
    if let Err(e) = written {
        // They are taken over again the next time, which adds none of them twice; but
        // one taken out of the list meanwhile comes back.
        tracing::error!("{}: it could not be written down that the torrents were taken over: {e}", marker.display());
    }
    Some(done)
}

/// A torrent that was left, as it is to be added here; and what came of giving its
/// files the names this engine keeps them by.
struct Prepared {
    new: New,
    named: Named,
    /// It is added stopped for its files not having come to their names, whether or
    /// not it was left so.
    stopped: bool,
}

/// Why a torrent that was left is not added, and whether it may be another time.
struct Not {
    why: String,
    again: bool,
}

fn prepare(left: Left, old: &Path, levels: &BTreeMap<usize, u8>) -> Result<Prepared, Not> {
    let hash = InfoHash::V1(Sha1Digest(left.info_hash));
    let file = left.torrent(old).map_err(|e| Not { why: format!("its file could not be read: {e}"), again: true })?;
    let only = |files: usize| match &left.only_files {
        None => Want::All,
        Some(only) => Want::Only(only.iter().filter(|file| **file < files).map(|file| *file as u32).collect()),
    };
    let Some(file) = file else {
        // A link's, of which nothing came; or one whose file that engine could not
        // keep, and then there may be files of it: asked of peers here as it was there,
        // and what is there is read before anything is fetched over it.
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
            unread: true,
            // Nothing is known of what it had: it is not waited for where nothing is.
            stood: Some(Stood::default()),
            named_before: false,
        };
        return Ok(Prepared { new, named: Named::All(0), stopped: false });
    };
    let never = |why: String| Not { why, again: false };
    let read = Metainfo::from_bytes(&file, &Limits::default())
        .map_err(|e| never(format!("its file is not a torrent's as this engine reads one: {e}")))?;
    if read.info_hash.v1() != hash.v1() {
        return Err(never("its file is another torrent's".to_owned()));
    }
    let names = names_before(&file).filter(|names| names.len() == read.info.files.len());
    // The files are wanted by their numbers, which are that engine's: this one's where
    // the two count the same files. Where they do not, all are wanted, which fetches
    // more than was asked for and nothing less.
    let wanted = match &names {
        Some(_) => each(only(read.info.files.len()), read.info.files.len(), levels),
        None => {
            if left.only_files.is_some() || !levels.is_empty() {
                tracing::warn!("{}: which of its files were wanted could not be told: all are", read.info.name);
            }
            Want::All
        }
    };
    let had = left.bits(old).ok().flatten().and_then(|bits| before::had(&bits, read.info.piece_count()));
    let stood = stood(&read.info, &wanted, had.as_deref());
    // One that had something, with nothing where its files are kept: they are on a
    // disk that is away, by whatever names, and are given these when it is back.
    let away = stood.have > 0 && !session::something_there(&left.folder, None);
    let named = match names {
        None => Named::All(0),
        Some(_) if away => Named::NotThere(0),
        Some(names) => name_as_kept(&left.folder, &names, &read.info),
    };
    // One whose files cannot be given their names is not started, for what would be
    // written over or fetched beside them: it is stopped, and says why when it is
    // started. Not one of which nothing is where its files are kept: that is a disk
    // that is away, and it waits for it, stopped or not ([`Session::come_back`]).
    let stopped = match named {
        Named::All(_) => false,
        Named::InTheWay(..) => true,
        Named::NotThere(_) => session::something_there(&left.folder, None),
    };
    let new = New {
        stood: Some(stood),
        torrent: Some(file),
        hash,
        name: None,
        trackers: left.trackers,
        web_seeds: left.web_seeds.unwrap_or(read.web_seeds),
        folder: left.folder,
        paused: left.paused || stopped,
        wanted,
        peers: Vec::new(),
        // Which pieces are here is that engine's word: the files are read.
        unread: true,
        named_before: !matches!(named, Named::All(_)),
    };
    Ok(Prepared { new, named, stopped })
}

/// What is `wanted` of a torrent's `files`, with how much each of those that are not
/// wanted as any other is (`levels`): one that is not wanted at all is not, whatever
/// was said of how much.
fn each(wanted: Want, files: usize, levels: &BTreeMap<usize, u8>) -> Want {
    if levels.keys().all(|file| *file >= files) {
        return wanted;
    }
    let chosen = chosen(&wanted, files);
    let level = |file: usize| levels.get(&file).copied().filter(|level| *level != SKIP).unwrap_or(NORMAL);
    Want::Each(chosen.iter().enumerate().map(|(file, wanted)| if *wanted { level(file) } else { SKIP }).collect())
}

/// Which of a torrent's `files` are wanted at all.
fn chosen(wanted: &Want, files: usize) -> Vec<bool> {
    let mut chosen = vec![!matches!(wanted, Want::Only(_)); files];
    match wanted {
        Want::All => {}
        Want::Only(only) => {
            for file in only.iter().filter(|file| (**file as usize) < files) {
                chosen[*file as usize] = true;
            }
        }
        Want::Each(each) => chosen.iter_mut().zip(each).for_each(|(file, wanted)| *file = *wanted != SKIP),
    }
    chosen
}

/// How a torrent stood by that engine's word of which pieces it `had`: shown of one that
/// is stopped, until it is started and its files are read.
fn stood(info: &Info, wanted: &Want, had: Option<&[bool]>) -> Stood {
    let pieces = info.piece_count();
    let file_wanted = chosen(wanted, info.files.len());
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

/// What came of giving a torrent's files the names this engine keeps them by.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Named {
    /// Every one of them that is there is by its name, so many having been given it
    /// now: there is no more to do, ever.
    All(usize),
    /// So many were, and of the rest it could not be told: the folder they are in is
    /// not there, with the disk it is on, or something of it cannot be looked at. It
    /// is to be done when it can be, and the torrent is not to be started before:
    /// it would fetch what it has, beside it or on another disk.
    NotThere(usize),
    /// So many were given their names, and one could not be: something else is where
    /// it would go, which is this. The torrent is not to be started over it.
    InTheWay(usize, PathBuf),
}

impl Named {
    /// How many files were given their names.
    pub fn renamed(&self) -> usize {
        match self {
            Named::All(renamed) | Named::NotThere(renamed) | Named::InTheWay(renamed, _) => *renamed,
        }
    }

    /// Why the torrent is not to be started, if it is not.
    pub fn why_not(&self, folder: &Path) -> Option<String> {
        match self {
            Named::All(_) => None,
            Named::NotThere(_) => Some(format!(
                "its files cannot be looked at, to be given the names they are kept by: {} is not there, or not to be read",
                folder.display()
            )),
            Named::InTheWay(_, there) => Some(format!(
                "a file of it cannot be given the name it is kept by, for what is there by it already: {}",
                there.display()
            )),
        }
    }
}

/// Gives the files of a torrent, in `folder`, the names this engine keeps them by,
/// where they are by those the engine before this one kept them by ([`name_as_kept`]):
/// by the torrent's file, which is this torrent's (`info` is what was read of it). Of
/// one whose files the two engines count otherwise, there is nothing to do.
pub(crate) fn named_as_kept(torrent: &[u8], info: &Info, folder: &Path) -> Named {
    match names_before(torrent).filter(|names| names.len() == info.files.len()) {
        Some(names) => name_as_kept(folder, &names, info),
        None => Named::All(0),
    }
}

/// Gives each file that is in `folder` by the name that engine kept it by (`names`,
/// file for file as `info` has them) the name this one keeps it by, where the two are
/// not one. Only a file, never what a link leads to; only where nothing is by the new
/// name; and nowhere but in the folder, by no link out of it. Done again, where it was
/// done or half done, it does what is left and nothing else.
fn name_as_kept(folder: &Path, names: &[Vec<String>], info: &Info) -> Named {
    let under = |parts: &[String]| parts.iter().fold(folder.to_owned(), |path, part| path.join(part));
    let mut to_name: Vec<(&[String], &[String])> = Vec::new();
    for (was, file) in names.iter().zip(&info.files) {
        let other = !file.padding && file.symlink.is_none() && *was != file.path;
        if other && was.iter().all(|part| is_a_name(part)) {
            to_name.push((was, &file.path));
        }
    }
    if to_name.is_empty() {
        return Named::All(0);
    }
    match fs::metadata(folder) {
        Ok(it) if it.is_dir() => {}
        // Gone, from a folder that is there: its files are gone with it, and there is
        // nothing to name. Where that is not there either, it is the disk that is away.
        Err(e) if e.kind() == io::ErrorKind::NotFound && folder.parent().is_some_and(|above| above.is_dir()) => {
            return Named::All(0);
        }
        _ => return Named::NotThere(0),
    }
    let is_a_file = |parts: &[String]| -> io::Result<bool> {
        if !in_the_folder(folder, parts)? {
            return Ok(false);
        }
        match fs::symlink_metadata(under(parts)) {
            Ok(it) => Ok(it.is_file()),
            Err(e) if not_there(&e) => Ok(false),
            Err(e) => Err(e),
        }
    };
    // By the name each is kept by, the name it was kept by before.
    let was_by: HashMap<&[String], &[String]> = names
        .iter()
        .zip(&info.files)
        .filter(|(_, file)| !file.padding)
        .map(|(was, file)| (&file.path[..], &was[..]))
        .collect();
    let mut left_behind: Vec<PathBuf> = Vec::new();
    let (mut renamed, mut unseen) = (0, false);
    // As often as one was given its name: the name one is to have may be the name
    // another has until it is given its own.
    loop {
        let (before, mut waiting) = (to_name.len(), Vec::new());
        for (was, is) in std::mem::take(&mut to_name) {
            let (from, to) = (under(was), under(is));
            // What is not there, or is no file (a link, a folder), or is under a link
            // that leads elsewhere, is not this engine's to move: it is as one that is
            // not there, and is fetched where it is kept. So is what is by the name it
            // had and may be another file ([`is_it`]). What cannot be looked at is not
            // taken for not there: it is looked at another time.
            match is_it(was, &was_by, &is_a_file, names.len()) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    tracing::warn!("{} could not be looked at: {e}", from.display());
                    unseen = true;
                    continue;
                }
            }
            match fs::symlink_metadata(&to) {
                // On a disk to which the two names are one (`Readme` and `README`, a
                // name with a dot after it and without), it is by its name already.
                Ok(_) => {
                    if !one_file(&from, &to) {
                        waiting.push((was, is));
                    }
                    continue;
                }
                Err(e) if not_there(&e) => {}
                Err(_) => {
                    unseen = true;
                    continue;
                }
            }
            match in_the_folder(folder, is) {
                Ok(true) => {}
                Ok(false) => {
                    waiting.push((was, is));
                    continue;
                }
                Err(_) => {
                    unseen = true;
                    continue;
                }
            }
            match to.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| put_by_name(&from, &to)) {
                Ok(()) => {
                    tracing::info!("{} is {} from now", from.display(), to.display());
                    renamed += 1;
                    left_behind
                        .extend(from.ancestors().skip(1).take_while(|above| *above != folder).map(Path::to_owned));
                }
                Err(e) => {
                    tracing::warn!("{} could not be called {}: {e}", from.display(), to.display());
                    waiting.push((was, is));
                }
            }
        }
        to_name = waiting;
        if to_name.is_empty() || to_name.len() == before {
            break;
        }
    }
    // The folders the files were in, where nothing is left in them: the deepest first.
    left_behind.sort_by_key(|folder| std::cmp::Reverse(folder.components().count()));
    left_behind.dedup();
    for emptied in left_behind {
        let _ = fs::remove_dir(emptied);
    }
    match to_name.first() {
        Some((_, is)) => Named::InTheWay(renamed, under(is)),
        None if unseen => Named::NotThere(renamed),
        None => Named::All(renamed),
    }
}

/// Whether what is by the name a file `was` kept by is that file. Where that name is
/// the name another is kept by now, it may be the other, given its name another time:
/// it is this one for sure only while the other is by the name it had, which is asked
/// of that one in its turn, and so on for as far as the names lead (`further`, which
/// is no further than there are files). Where it cannot be told, it is not: one is
/// left where it is, sooner than taken for another.
fn is_it(
    was: &[String],
    was_by: &HashMap<&[String], &[String]>,
    is_a_file: &dyn Fn(&[String]) -> io::Result<bool>,
    further: usize,
) -> io::Result<bool> {
    if !is_a_file(was)? {
        return Ok(false);
    }
    match was_by.get(was) {
        None => Ok(true),
        Some(others) if *others == was || further == 0 => Ok(false),
        Some(others) => is_it(others, was_by, is_a_file, further - 1),
    }
}

/// Whether this says of something that it is not there, and not that it could not be
/// looked at.
fn not_there(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// Whether every folder on the way to a file, by these `parts` of its path under
/// `folder`, is a folder there or is not there at all: none is a link, which may lead
/// out of the folder, and none a file.
fn in_the_folder(folder: &Path, parts: &[String]) -> io::Result<bool> {
    let mut path = folder.to_owned();
    for part in &parts[..parts.len().saturating_sub(1)] {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(it) if it.is_dir() => {}
            Ok(_) => return Ok(false),
            Err(e) if not_there(&e) => return Ok(true),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Whether two paths are one file: by two names that are one to the disk, or by two
/// links to it. (Two links to one file are told as one only where the system says which
/// file a name is of, which is not everywhere: elsewhere they are two, and in each
/// other's way.)
fn one_file(one: &Path, other: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let same = |one: &fs::Metadata, other: &fs::Metadata| one.dev() == other.dev() && one.ino() == other.ino();
        matches!((fs::symlink_metadata(one), fs::symlink_metadata(other)), (Ok(one), Ok(other)) if same(&one, &other))
    }
    #[cfg(not(unix))]
    {
        matches!((fs::canonicalize(one), fs::canonicalize(other)), (Ok(one), Ok(other)) if one == other)
    }
}

/// Gives a file another name, and never the place of what is by that name: as a second
/// link to it, which is not made where something is, and the first taken away; or, on
/// a disk that has no such links, as a renaming, where nothing was there a moment ago.
/// It is by the one name or by the other after, and never by both: a file that cannot
/// be let go of by the name it had (somebody has it open) keeps it.
fn put_by_name(from: &Path, to: &Path) -> io::Result<()> {
    match fs::hard_link(from, to) {
        Ok(()) => fs::remove_file(from).inspect_err(|_| {
            let _ = fs::remove_file(to);
        }),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) if fs::symlink_metadata(to).is_ok() => Err(io::ErrorKind::AlreadyExists.into()),
        Err(_) => fs::rename(from, to),
    }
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

    /// Of no file was it said how much it is wanted.
    fn as_any_other(_: &str) -> BTreeMap<usize, u8> {
        BTreeMap::new()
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
        let done = take_over(&session, &state, as_any_other).await.unwrap();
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
        assert_eq!(take_over(&session, &state, as_any_other).await, None);
        session.remove(&taken, false).await.unwrap();
        session.close().await;
        drop((taken, session));
        let session = Session::start(alone(), state.join("list")).await.unwrap();
        assert_eq!(take_over(&session, &state, as_any_other).await, None);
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

        // One whose file cannot be read now: something else is where it is kept.
        let small = torrent_of(b"small", &[(&[b"s.bin"], vec![9; 100])], 16_384);
        let later = left_as(&old, 8, &small, &dir.join("small"), true, &[0]);
        let kept_as = old.join(format!("{}.torrent", ids::to_hex(&later)));
        fs::remove_file(&kept_as).unwrap();
        fs::create_dir(&kept_as).unwrap();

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
        // Of the second file of the one that runs it was said that it is wanted before
        // the others; and of a file it has not, which is as nothing said.
        let running_id = ids::to_hex(&running);
        let levels = |id: &str| match id == running_id {
            true => BTreeMap::from([(1, torrent_drive::HIGHEST), (9, torrent_drive::HIGHEST)]),
            false => BTreeMap::new(),
        };
        let done = take_over(&session, &state, levels).await.unwrap();
        assert_eq!((done.added, done.there_already, done.unread), (2, 0, 1));
        let not = |hash: [u8; 20]| done.not_added.iter().find(|not| not.hash == ids::to_hex(&hash)).unwrap();
        assert_eq!(done.not_added.len(), 2);
        assert!(not(broken).why.contains("not a torrent's") && !not(broken).again, "{done:?}");
        assert!(not(later).why.contains("could not be read") && not(later).again, "{done:?}");
        // In the order they were in, whatever their numbers were.
        let order: Vec<[u8; 20]> = session.all().iter().map(|torrent| torrent.hash.id()).collect();
        assert_eq!(order, [running, link]);
        // What may be there of one that is asked of peers is read before it is fetched
        // over, when it is known what it is.
        let of_a_link = session.get(&link).unwrap().kept();
        assert!(of_a_link.paused && !of_a_link.given && of_a_link.unread && of_a_link.wanted == Want::Only(vec![0]));
        assert_eq!(
            session.get(&running).unwrap().kept().wanted,
            Want::Each(vec![NORMAL, torrent_drive::HIGHEST, NORMAL])
        );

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
        assert!(!taken.kept().named_before);
        assert_eq!(fs::read_dir(&files).unwrap().count(), 3);

        // The one that could not be added is tried at the next start, when its file can
        // be read, and is; and no other is taken again, though it is in the list no more.
        // At a start when that engine's list cannot be found, it is to be tried still.
        session.remove(&taken, false).await.unwrap();
        fs::rename(old.join("session.json"), old.join("away.json")).unwrap();
        assert_eq!(take_over(&session, &state, as_any_other).await, None);
        fs::rename(old.join("away.json"), old.join("session.json")).unwrap();
        let written: TakenOver = serde_json::from_slice(&fs::read(state.join(TAKEN_OVER)).unwrap()).unwrap();
        assert_eq!(written, done);
        fs::remove_dir(&kept_as).unwrap();
        fs::write(&kept_as, &small).unwrap();
        let again = take_over(&session, &state, as_any_other).await.unwrap();
        assert_eq!((again.added, again.there_already, again.unread, again.renamed), (3, 0, 1, 2));
        assert_eq!(
            again.not_added.iter().map(|not| (not.hash.clone(), not.again)).collect::<Vec<_>>(),
            [(ids::to_hex(&broken), false)]
        );
        let order: Vec<[u8; 20]> = session.all().iter().map(|torrent| torrent.hash.id()).collect();
        assert_eq!(order, [link, later]);
        assert_eq!(take_over(&session, &state, as_any_other).await, None);
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }

    /// Files by the names that engine kept them by, as `names` has them for the files of
    /// a torrent of so many, each of its own bytes: `(the torrent, the names, the bytes)`.
    fn named(folder: &Path, names: &[&[&str]], kept_by: &[&[&str]]) -> (Info, Vec<Vec<String>>) {
        let listed: Vec<(Vec<&[u8]>, Vec<u8>)> = kept_by
            .iter()
            .enumerate()
            .map(|(at, path)| (path.iter().map(|part| part.as_bytes()).collect(), vec![at as u8 + 1; 100]))
            .collect();
        let listed: Vec<(&[&[u8]], Vec<u8>)> = listed.iter().map(|(path, bytes)| (&path[..], bytes.clone())).collect();
        let info = Metainfo::from_bytes(&torrent_of(b"named", &listed, 16_384), &Limits::default()).unwrap().info;
        let names: Vec<Vec<String>> =
            names.iter().map(|path| path.iter().map(|part| (*part).to_owned()).collect()).collect();
        for (at, path) in names.iter().enumerate() {
            let file = path.iter().fold(folder.to_owned(), |file, part| file.join(part));
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, vec![at as u8 + 1; 100]).unwrap();
        }
        (info, names)
    }

    #[test]
    fn a_file_is_given_its_name_only_where_nothing_is_and_never_through_a_link() {
        let dir = scratch("naming");
        let bytes = |folder: &Path, name: &str| fs::read(folder.join(name)).unwrap();

        // The name one is to have is the name another has until it is given its own.
        let chain = dir.join("chain");
        let (info, names) = named(&chain, &[&["w"], &["x"]], &[&["x"], &["y"]]);
        assert_eq!(name_as_kept(&chain, &names, &info), Named::All(2));
        assert_eq!(
            (bytes(&chain, "x"), bytes(&chain, "y"), chain.join("w").exists()),
            (vec![1; 100], vec![2; 100], false)
        );
        // Done once, there is nothing to do another time.
        assert_eq!(name_as_kept(&chain, &names, &info), Named::All(0));

        // Something else is by the name: neither is touched, until it is gone.
        let taken = dir.join("taken");
        let (info, names) = named(&taken, &[&["old", "a"], &["b"]], &[&["new", "a"], &["b"]]);
        fs::create_dir_all(taken.join("new")).unwrap();
        fs::write(taken.join("new/a"), b"another's").unwrap();
        assert_eq!(name_as_kept(&taken, &names, &info), Named::InTheWay(0, taken.join("new").join("a")));
        assert_eq!((bytes(&taken, "old/a"), bytes(&taken, "new/a")), (vec![1; 100], b"another's".to_vec()));
        fs::remove_file(taken.join("new/a")).unwrap();
        assert_eq!(name_as_kept(&taken, &names, &info), Named::All(1));
        assert!(bytes(&taken, "new/a") == vec![1; 100] && !taken.join("old").exists());

        // Two that would each have the other's name: which is which cannot be told
        // by their names, and neither is touched.
        let swapped = dir.join("swapped");
        let (info, names) = named(&swapped, &[&["y"], &["x"]], &[&["x"], &["y"]]);
        assert_eq!(name_as_kept(&swapped, &names, &info), Named::All(0));
        assert_eq!((bytes(&swapped, "y"), bytes(&swapped, "x")), (vec![1; 100], vec![2; 100]));

        // Three, each to have the name the next has: all are given theirs, the last
        // first; and done again, whole or from half way, nothing is taken for another.
        let three = dir.join("three");
        let (info, names) = named(&three, &[&["a"], &["b"], &["c"]], &[&["b"], &["c"], &["d"]]);
        assert_eq!(name_as_kept(&three, &names, &info), Named::All(3));
        let all = |folder: &Path| (bytes(folder, "b"), bytes(folder, "c"), bytes(folder, "d"));
        assert_eq!((all(&three), three.join("a").exists()), ((vec![1; 100], vec![2; 100], vec![3; 100]), false));
        assert_eq!(name_as_kept(&three, &names, &info), Named::All(0));
        assert_eq!(all(&three), (vec![1; 100], vec![2; 100], vec![3; 100]));
        let half = dir.join("half");
        let (info, names) = named(&half, &[&["a"], &["b"], &["c"]], &[&["b"], &["c"], &["d"]]);
        fs::rename(half.join("c"), half.join("d")).unwrap();
        assert_eq!(name_as_kept(&half, &names, &info), Named::All(2));
        assert_eq!((all(&half), half.join("a").exists()), ((vec![1; 100], vec![2; 100], vec![3; 100]), false));

        // The folder is gone from where it was: there is nothing to name. Where that
        // is not there either, it is the disk that is away: it is done when it is back.
        let (info, names) = named(&dir.join("elsewhere"), &[&["was"]], &[&["is"]]);
        assert_eq!(name_as_kept(&dir.join("gone"), &names, &info), Named::All(0));
        assert_eq!(name_as_kept(&dir.join("away").join("folder"), &names, &info), Named::NotThere(0));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // By both names already, which are one file's: nothing to do.
            let one = dir.join("one");
            let (info, names) = named(&one, &[&["was"]], &[&["is"]]);
            fs::hard_link(one.join("was"), one.join("is")).unwrap();
            assert_eq!(name_as_kept(&one, &names, &info), Named::All(0));
            // What cannot be looked at is not taken for not there.
            let shut = dir.join("shut");
            let (info, names) = named(&shut, &[&["in", "was"], &["b"]], &[&["in", "is"], &["c"]]);
            fs::set_permissions(shut.join("in"), fs::Permissions::from_mode(0o000)).unwrap();
            let seen = name_as_kept(&shut, &names, &info);
            fs::set_permissions(shut.join("in"), fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(seen, Named::NotThere(1));
            assert_eq!(name_as_kept(&shut, &names, &info), Named::All(1));
        }

        // Nothing is moved from under a link, or to under one: where it leads is not
        // the torrent's folder.
        #[cfg(unix)]
        {
            let (linked, outside) = (dir.join("linked"), dir.join("outside"));
            let (info, names) = named(&outside, &[&["a"]], &[&["a"]]);
            drop((info, names));
            fs::create_dir_all(&linked).unwrap();
            std::os::unix::fs::symlink(&outside, linked.join("old")).unwrap();
            let (info, names) = named(&linked, &[&["old", "a"], &["b"]], &[&["new", "a"], &["c"]]);
            std::os::unix::fs::symlink(&outside, linked.join("there")).unwrap();
            assert_eq!(name_as_kept(&linked, &names, &info), Named::All(1));
            assert!(outside.join("a").exists() && !linked.join("new").exists() && linked.join("c").exists());
            let (info, names) = named(&linked, &[&["d"]], &[&["there", "d"]]);
            assert_eq!(name_as_kept(&linked, &names, &info), Named::InTheWay(0, linked.join("there").join("d")));
            assert!(linked.join("d").exists() && !outside.join("d").exists());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    /// One whose files cannot be given their names when it is taken over, is given them
    /// when they can be: before they are read, and it is not started over what is in
    /// the way of one.
    #[tokio::test(flavor = "multi_thread")]
    async fn files_that_could_not_be_given_their_names_are_when_the_torrent_is_started() {
        let dir = scratch("later");
        let (state, old) = (dir.join("state"), dir.join("state").join(BEFORE));
        let cyrillic: &[u8] =
            b"\xcf\xf0\xe8\xe2\xe5\xf2, \xec\xe8\xf0 \xe8 \xe2\xf1\xe5 \xee\xf1\xf2\xe0\xeb\xfc\xed\xfb\xe5.txt";
        let of = |byte: u8| torrent_of(b"\xd1\xe1\xee\xf0\xed\xe8\xea", &[(&[cyrillic], vec![byte; 10_000])], 16_384);
        let (away, taken) = (of(1), of(2));
        let was = names_before(&away).unwrap().remove(0).remove(0);
        let is = Metainfo::from_bytes(&away, &Limits::default()).unwrap().info.files[0].path[0].clone();
        assert_ne!(was, is);
        // The disk one's files are on is not there; and where a file of the other
        // would go, which ran, something else is.
        let (not_there, in_the_way) = (dir.join("away").join("not there"), dir.join("in the way"));
        let away = left_as(&old, 0, &away, &not_there, false, &[0b1000_0000]);
        let taken = left_as(&old, 1, &taken, &in_the_way, false, &[0b1000_0000]);
        fs::create_dir_all(&in_the_way).unwrap();
        fs::write(in_the_way.join(&was), vec![2; 10_000]).unwrap();
        fs::write(in_the_way.join(&is), b"another's").unwrap();

        let session = Session::start(alone(), state.join("list")).await.unwrap();
        let done = take_over(&session, &state, as_any_other).await.unwrap();
        assert_eq!((done.added, done.renamed, done.not_added.len()), (2, 0, 0));
        let stopped: Vec<&str> = done.stopped.iter().map(|(hash, _)| hash.as_str()).collect();
        assert_eq!(stopped, [ids::to_hex(&taken)]);
        assert!(done.stopped[0].1.contains(&is), "{done:?}");
        let (away, taken) = (session.get(&away).unwrap(), session.get(&taken).unwrap());
        assert!(away.kept().named_before && taken.kept().named_before && taken.paused());

        // The one whose disk is away is not stopped: it waits for it, and nothing of it
        // is fetched meanwhile to wherever a folder of that name can be made.
        assert!(!away.paused() && away.away() && away.error().is_some_and(|why| why.contains("are not where")));
        session.come_back().await;
        let why = session.resume(&away).await.unwrap_err();
        assert!(why.contains("are not where"), "{why}");
        assert!(!away.paused() && away.away() && away.kept().named_before && !dir.join("away").exists());

        // Started, it says what is in the way, and nothing is written over that.
        let why = session.resume(&taken).await.unwrap_err();
        assert!(why.contains("cannot be given the name") && why.contains(&is), "{why}");
        assert!(taken.paused() && taken.error().is_some());
        assert_eq!(fs::read(in_the_way.join(&is)).unwrap(), b"another's");
        fs::remove_file(in_the_way.join(&is)).unwrap();
        session.resume(&taken).await.unwrap();
        until("its files to be read", &session, || !taken.kept().unread).await;
        assert!(taken.stats().finished && !taken.kept().named_before && !in_the_way.join(&was).exists());

        // The disk is there again: it goes on by itself, its files given their names
        // and read as here.
        fs::create_dir_all(&not_there).unwrap();
        fs::write(not_there.join(&was), vec![1; 10_000]).unwrap();
        session.come_back().await;
        until("its files to be read", &session, || !away.kept().unread).await;
        assert!(away.stats().finished && !away.kept().named_before, "{:?}", away.stats());
        assert_eq!(fs::read(not_there.join(&is)).unwrap(), vec![1; 10_000]);
        session.come_back().await;
        assert!(!away.away() && away.error().is_none());
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }

    /// Not a disk that is away: a folder that is there, and cannot be looked into.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_torrent_whose_files_cannot_be_looked_at_is_taken_over_stopped_and_stays_in_the_list() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("shut");
        let (state, old) = (dir.join("state"), dir.join("state").join(BEFORE));
        let cyrillic: &[u8] = b"\xcf\xf0\xe8\xe2\xe5\xf2.txt";
        let torrent = torrent_of(b"shut", &[(&[b"in", cyrillic], vec![3; 10_000])], 16_384);
        let was = names_before(&torrent).unwrap().remove(0).remove(1);
        let is = Metainfo::from_bytes(&torrent, &Limits::default()).unwrap().info.files[0].path[1].clone();
        assert_ne!(was, is);
        let folder = dir.join("files");
        fs::create_dir_all(folder.join("in")).unwrap();
        fs::write(folder.join("in").join(&was), vec![3; 10_000]).unwrap();
        let shut = |mode| fs::set_permissions(folder.join("in"), fs::Permissions::from_mode(mode)).unwrap();
        shut(0o000);
        // Whoever may look into anything, as the first of a machine's users, is not
        // kept out by this: there is nothing to see here then.
        if fs::read_dir(folder.join("in")).is_ok() {
            shut(0o755);
            fs::remove_dir_all(dir).unwrap();
            return;
        }
        let id = left_as(&old, 0, &torrent, &folder, false, &[0b1000_0000]);

        let session = Session::start(alone(), state.join("list")).await.unwrap();
        let done = take_over(&session, &state, as_any_other).await.unwrap();
        assert_eq!((done.added, done.not_added.len(), done.stopped.len()), (1, 0, 1), "{done:?}");
        let taken = session.get(&id).unwrap();
        assert!(taken.paused() && taken.kept().named_before && !taken.away());
        // Started so, it says why not, and is in the list still, stopped.
        assert!(session.resume(&taken).await.is_err());
        session.come_back().await;
        assert!(taken.paused() && !taken.away() && session.get(&id).is_some());
        // And when it can be looked into, its files are given their names and read.
        shut(0o755);
        session.resume(&taken).await.unwrap();
        until("its files to be read", &session, || !taken.kept().unread).await;
        assert!(taken.stats().finished && !taken.kept().named_before);
        assert_eq!(fs::read(folder.join("in").join(&is)).unwrap(), vec![3; 10_000]);
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }
}
