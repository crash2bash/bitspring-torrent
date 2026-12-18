//! The torrents that are here, each running or stopped, and kept from one run to the next.
//!
//! The engine under this one has the torrents it was given since it was started, and
//! of what was added it remembers nothing but what it wrote down of each torrent's
//! pieces. So the list is kept here: which torrents there are, where each one's files
//! go, whether it is stopped, its trackers and its web seeds, and the torrent's file as
//! it was given. Every torrent of the list is in the client: one that is stopped has
//! to do with nobody there (`Add::quiet`), and is looked at as any other, its files
//! read again or taken to another folder; stopping one and starting it is taking it
//! out of the client and putting it back the other way, with what was written down
//! of it.
//!
//! Every torrent has a folder of its own that its files are straight in, by whatever
//! name whoever adds it gives: the folder is not made of the torrent's name here.

use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use torrent_core::{
    Sha1Digest, Sha256Digest,
    ids::{self, InfoHash},
    magnet::Magnet,
    metainfo::{Info, Limits, Metainfo},
};
use torrent_drive::{Add, Check, Client, Config, Folder, Handle, Order, SpeedLimits, Start, Stats, Wanted};

use crate::takeover::{self, Named};

/// The list, in the folder the session is given.
const LIST: &str = "list.json";
/// What is said of a torrent that had something, and has nothing where its files are
/// kept: they are not read as nothing, nor fetched anew.
/// How long between two times the files of a torrent that stands still are looked
/// for, where they are not where they are kept: it is the folders around that are
/// gone through for it.
const SOUGHT_EVERY: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_secs(30) };

const AWAY: &str = "its files are not where they are kept, as on a disk that is away: it goes on when they are there";
/// The folder there that the torrents' files, as they were given, are kept in; and the
/// one the engine under this keeps what it writes down in.
const GIVEN: &str = "given";
const KEPT: &str = "kept";
/// The folder a torrent that is only looked at is given for its files: it wants none
/// of them, and nothing is made in it.
const LOOKED: &str = "looked";
/// The folder that what is written down of torrents that are only looked at is kept
/// in, apart from what is written down of those of the list: all of it is the
/// lookings', and none of it outlasts a run.
const KNOWN: &str = "known";

/// Which of a torrent's files are wanted, as it is kept.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) enum Want {
    #[default]
    All,
    /// These and no others, by their numbers: of a torrent whose files are not known yet.
    Only(Vec<u32>),
    /// Each as much as is said of it, in their order in the torrent.
    Each(Vec<u8>),
}

impl From<Want> for Wanted {
    fn from(want: Want) -> Wanted {
        match want {
            Want::All => Wanted::All,
            Want::Only(files) => Wanted::Only(files),
            Want::Each(files) => Wanted::Each(files),
        }
    }
}

/// How a torrent stood when it was last stopped: what is shown of one that is not
/// running, of which nothing else is known until it runs again.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct Stood {
    pub described: bool,
    pub pieces: u32,
    pub have: u32,
    pub size: u64,
    pub wanted: u64,
    pub left: u64,
    pub finished: bool,
}

impl Stood {
    fn of(stats: &Stats) -> Stood {
        Stood {
            described: stats.described,
            pieces: stats.pieces,
            have: stats.have,
            size: stats.size,
            wanted: stats.wanted,
            left: stats.left,
            finished: stats.finished,
        }
    }
}

/// A torrent as it is kept in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Kept {
    /// Its number: the torrents are in the order they were added in.
    pub order: usize,
    /// The hashes it is known by, of the first version and of the second, in the
    /// letters of sixteen: one of them at the least.
    pub v1: Option<String>,
    pub v2: Option<String>,
    pub name: Option<String>,
    /// The folder its files are straight in.
    pub folder: PathBuf,
    pub paused: bool,
    pub trackers: Vec<Vec<String>>,
    pub web_seeds: Vec<String>,
    pub wanted: Want,
    /// Its files have not been read since they came from somewhere else, or since
    /// what was written down of them was lost: they are read when it next runs, and
    /// this stays so until they have been read to the end.
    #[serde(default)]
    pub unread: bool,
    /// Its file was given, and is kept: it is not a link's, to be asked of whoever
    /// has it, if the file is not there.
    #[serde(default)]
    pub given: bool,
    /// Its files may be by the names the engine before this one kept them by, which
    /// are not all the names they are kept by here ([`crate::takeover`]): they are
    /// given these before they are next read, and this stays so until they could be.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub named_before: bool,
    /// Something of it is where its files are kept, as far as is known: it had pieces,
    /// or files by its names were found there when it was added. How it last stood
    /// ([`Kept::stood`]) does not say this of one whose files are being read, which
    /// has nothing until they have been. Of such a torrent, files that are not there
    /// are somewhere else, as on a disk that is away ([`Session::come_back`]), and
    /// are not fetched anew. Not so once its files were read and nothing was found.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub had: bool,
    /// Its files were found in another folder than they were kept in, which is the
    /// one it is kept in now, and have not been read there yet: where they were
    /// kept before, and whether they were to be read then. Gone back to, if the
    /// files that were found are not its own; and nothing, once they were read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found_from: Option<(PathBuf, bool)>,
    /// With everything here as it starts, its peers are shown it a piece at a time
    /// ([`torrent_drive::Add::super_seed`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub super_seed: bool,
    #[serde(default)]
    pub stood: Stood,
}

impl Kept {
    fn hash(&self) -> Option<InfoHash> {
        let v1 = self.v1.as_deref().map(ids::from_hex::<20>);
        let v2 = self.v2.as_deref().map(ids::from_hex::<32>);
        match (v1, v2) {
            (Some(Some(v1)), None) => Some(InfoHash::V1(Sha1Digest(v1))),
            (None, Some(Some(v2))) => Some(InfoHash::V2(Sha256Digest(v2))),
            (Some(Some(v1)), Some(Some(v2))) => Some(InfoHash::Hybrid { v1: Sha1Digest(v1), v2: Sha256Digest(v2) }),
            _ => None,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct List {
    /// The number the next torrent gets.
    #[serde(default)]
    next: usize,
    torrents: Vec<Kept>,
}

/// A torrent to add.
#[derive(Debug, Clone)]
pub(crate) struct New {
    /// The torrent's file, if there is one; of a link there is none, and what it is
    /// comes from peers.
    pub torrent: Option<Vec<u8>>,
    /// What it is known by. Of one with a file, what the file says it is, or it is
    /// not added.
    pub hash: InfoHash,
    pub name: Option<String>,
    pub trackers: Vec<Vec<String>>,
    pub web_seeds: Vec<String>,
    /// The folder its files go straight in.
    pub folder: PathBuf,
    pub paused: bool,
    pub wanted: Want,
    /// Peers known already: gone to if it is started now.
    pub peers: Vec<SocketAddr>,
    /// Files may be there already, from somewhere else: they are read before anything
    /// is fetched over them.
    pub unread: bool,
    /// How it stood where it comes from, if it comes from a list of another's keeping:
    /// what is shown of it until it runs here, which is when it is known.
    pub stood: Option<Stood>,
    /// See [`Kept::named_before`].
    pub named_before: bool,
}

/// A torrent of the list.
pub(crate) struct Torrent {
    pub order: usize,
    pub hash: InfoHash,
    kept: Mutex<Kept>,
    /// It in the client, if it could be put there. Held to read by whoever asks
    /// something of it, and to write by whoever starts or stops it: so nobody is half
    /// way through asking when it goes.
    here: tokio::sync::RwLock<Option<Here>>,
    /// How it stood when it was last looked at in the client.
    last: Mutex<Stats>,
    /// Why it could not be started, or taken away, the last time that was tried.
    error: Mutex<Option<String>>,
    /// It was taken out of the list: whoever holds it still does nothing with it.
    gone: AtomicBool,
    /// It stands still, and nothing of its files was where they are kept when that
    /// was last looked at ([`Session::come_back`]): a disk that is away.
    away: AtomicBool,
    /// Of one that is away: the folder its files were in is there, without them. They
    /// were moved or deleted, and no disk is away.
    files_gone: AtomicBool,
    /// Its file, in the folder it is kept in, if it is a torrent of one file and not of
    /// a folder of them; and nothing here until it is known which it is.
    one_file: Mutex<Option<Option<PathBuf>>>,
    /// The name its one file was kept by when it was found by another, which is not
    /// gone by until it has been read: the torrent's own is one of the two.
    one_file_kept_as: Mutex<Option<PathBuf>>,
    /// When its files were last looked for, of one that stands still for their not
    /// being where they are kept ([`Session::come_back`]).
    sought: Mutex<Option<Instant>>,
    /// What the last reading of its files had come to when this one was asked for:
    /// it is this one that is waited for, and not that one taken for it.
    read_before: Mutex<Option<Arc<Check>>>,
    /// One change at a time of what is kept of it besides: which files are wanted,
    /// its trackers, its web seeds. From when it is said to the torrent to when it
    /// is written down: of two at once, what is kept is what the torrent was told last.
    changing: tokio::sync::Mutex<()>,
    /// Its pieces are fetched from each file's start to its end, not the rarest first;
    /// and how fast it may go. For this run, as whoever keeps the list last said, and
    /// so each time it is put in the client: they are not kept here from one run to
    /// the next, which is whoever said them's to do.
    in_order: AtomicBool,
    limits: Mutex<SpeedLimits>,
    /// Bytes that came and were sent in this run by it as it was before it was last
    /// put in the client: each time it is, the client counts from nothing.
    before: Mutex<(u64, u64)>,
}

/// A torrent in the client.
struct Here {
    handle: Handle,
    /// It has to do with nobody there: it is stopped.
    quiet: bool,
}

impl Torrent {
    fn of(mut kept: Kept) -> Option<Torrent> {
        let hash = kept.hash()?;
        // A list written before this was: what it had, it had.
        kept.had |= kept.stood.have > 0;
        let last = Stats {
            name: kept.name.clone(),
            described: kept.stood.described,
            pieces: kept.stood.pieces,
            have: kept.stood.have,
            size: kept.stood.size,
            wanted: kept.stood.wanted,
            left: kept.stood.left,
            finished: kept.stood.finished,
            ..Stats::default()
        };
        Some(Torrent {
            order: kept.order,
            hash,
            kept: Mutex::new(kept),
            here: tokio::sync::RwLock::new(None),
            last: Mutex::new(last),
            error: Mutex::default(),
            gone: AtomicBool::new(false),
            away: AtomicBool::new(false),
            files_gone: AtomicBool::new(false),
            one_file: Mutex::default(),
            one_file_kept_as: Mutex::default(),
            sought: Mutex::default(),
            read_before: Mutex::default(),
            changing: tokio::sync::Mutex::default(),
            in_order: AtomicBool::new(false),
            limits: Mutex::default(),
            before: Mutex::default(),
        })
    }

    /// What it goes by among peers and everywhere it is named: twenty bytes, in the
    /// letters of sixteen.
    pub fn id(&self) -> String {
        ids::to_hex(&self.hash.id())
    }

    pub fn kept(&self) -> Kept {
        self.kept.lock().unwrap().clone()
    }

    /// See [`Kept::super_seed`].
    pub fn super_seed(&self) -> bool {
        self.kept.lock().unwrap().super_seed
    }

    /// Whether it is stopped, and stays so until it is started.
    pub fn paused(&self) -> bool {
        self.kept.lock().unwrap().paused
    }

    /// Why it is not in the client, or not as it was to be, if that is so.
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    /// Whether it stands still for its files not being where they are kept, having had
    /// something of them: the disk they are on is away, most likely. It is not stopped
    /// for that, and is as it was by itself when they are there again
    /// ([`Session::come_back`]), with what it had.
    pub fn away(&self) -> bool {
        self.away.load(Ordering::Relaxed)
    }

    /// Of one that is [`Torrent::away`]: the folder its files were in is there, and they
    /// are not in it, so they were moved or deleted rather than on a disk that is away.
    pub fn files_gone(&self) -> bool {
        self.away() && self.files_gone.load(Ordering::Relaxed)
    }

    /// How it stands: now, of one that is in the client; and of one that is not, or
    /// is being started or stopped at this moment, as it last stood, with nothing
    /// coming or going.
    pub fn stats(&self) -> Stats {
        if let Ok(here) = self.here.try_read()
            && let Some(Here { handle, .. }) = here.as_ref()
        {
            let stats = handle.stats();
            *self.last.lock().unwrap() = stats.clone();
            return stats;
        }
        still(self.last.lock().unwrap().clone())
    }

    /// Why nothing can be asked of it: it is not in the client.
    fn not_here(&self) -> String {
        let waits = self.paused() && self.kept().unread;
        let why = self.error().unwrap_or_else(|| match waits {
            true => "it is stopped, and its files are read when it is started".to_owned(),
            false => "it is being started".to_owned(),
        });
        format!("the torrent is not to be had as it stands: {why}")
    }

    /// Whether it is a torrent of one file rather than of a folder of them, once that
    /// is known: by whatever names its files are kept.
    fn is_one_file(&self) -> Option<bool> {
        self.one_file.lock().unwrap().as_ref().map(Option::is_some)
    }

    /// Its one file, where it is kept now, if that is what is looked for to tell
    /// whether its files are where they are kept ([`something_there`]): not of one
    /// whose files may be by other names than their own.
    fn mark(&self, kept: &Kept) -> Option<PathBuf> {
        let file = self.one_file.lock().unwrap().clone().flatten().filter(|_| !kept.named_before);
        file.map(|file| kept.folder.join(file))
    }

    /// It is out of the client, as it stood then.
    fn stopped(&self, mut stats: Stats) {
        {
            let mut kept = self.kept.lock().unwrap();
            kept.had |= stats.have > 0;
            // One whose disk would not open knows nothing of what it has: what was
            // written down of that is not written over with nothing.
            if !(stats.error.is_some() && stats.have < kept.stood.have) {
                kept.stood = Stood::of(&stats);
            }
        }
        // What it came to is counted as gone before, and not again as it stands.
        let mut before = self.before.lock().unwrap();
        (before.0, before.1) = (before.0 + stats.downloaded, before.1 + stats.uploaded);
        (stats.downloaded, stats.uploaded) = (0, 0);
        *self.last.lock().unwrap() = stats;
    }

    /// How it stands ([`Torrent::stats`]), with the bytes that came and were kept, and
    /// that were sent, in this run: each time it was in the client. The two are of one
    /// moment: it is not stopped meanwhile, which would count what it did twice.
    pub fn stats_counted(&self) -> (Stats, (u64, u64)) {
        let counted = |before: (u64, u64), stats: &Stats| (before.0 + stats.downloaded, before.1 + stats.uploaded);
        // Stopped by whoever holds it to write, and not while it is held to read.
        if let Ok(here) = self.here.try_read()
            && let Some(Here { handle, .. }) = here.as_ref()
        {
            let stats = handle.stats();
            *self.last.lock().unwrap() = stats.clone();
            let before = *self.before.lock().unwrap();
            return (stats.clone(), counted(before, &stats));
        }
        // What it last stood at and what was counted before are changed together.
        let before = self.before.lock().unwrap();
        let stats = still(self.last.lock().unwrap().clone());
        let counts = counted(*before, &stats);
        (stats, counts)
    }

    /// Something asked of it as it is in the client, stopped or not: how its files
    /// stand, who its peers are, a file of it to read. Nothing, of one that could not
    /// be put there ([`Torrent::error`]). Not what changes where its files are, which
    /// of them are wanted, or anything else that is kept of it: that is asked of the
    /// session, which writes it down.
    pub async fn asked<T>(&self, ask: impl AsyncFnOnce(&Handle) -> T) -> Option<T> {
        match self.here.read().await.as_ref() {
            Some(Here { handle, .. }) => Some(ask(handle).await),
            None => None,
        }
    }

    /// How fast it may go at the most, from now and each time it is started in this
    /// run. Said to it at once where nobody is starting or stopping it at this moment,
    /// and otherwise when it is put in the client: whoever says it again soon after
    /// has it said either way.
    pub fn set_limits(&self, limits: SpeedLimits) {
        *self.limits.lock().unwrap() = limits;
        if let Ok(here) = self.here.try_read()
            && let Some(Here { handle, .. }) = here.as_ref()
        {
            handle.set_limits(limits);
        }
    }

    /// Whether its pieces are to be fetched from each file's start to its end, from
    /// now and each time it is started in this run: said to it by
    /// [`Session::apply_order`].
    pub fn set_in_order(&self, in_order: bool) {
        self.in_order.store(in_order, Ordering::Relaxed);
    }

    pub fn in_order(&self) -> bool {
        self.in_order.load(Ordering::Relaxed)
    }

    /// Tells it of peers, if it is not stopped.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn tell_of(&self, peers: Vec<SocketAddr>) {
        if let Some(Here { handle, quiet: false }) = self.here.read().await.as_ref() {
            handle.add_peers(peers);
        }
    }
}

/// How a torrent stands that stood so when it ran: with nobody, and nothing under way.
fn still(stats: Stats) -> Stats {
    Stats {
        describing: None,
        checking: None,
        moved: None,
        disk_waiting: 0,
        disk_behind: false,
        down_rate: 0.0,
        up_rate: 0.0,
        peers: 0,
        hidden: 0,
        utp: 0,
        web_seeds: 0,
        holdup: None,
        dht: None,
        ..stats
    }
}

pub(crate) struct Session {
    client: Client,
    /// The folder the list is in, and all that is kept with it.
    state: PathBuf,
    torrents: RwLock<BTreeMap<usize, Arc<Torrent>>>,
    /// The torrents that are being added, and are not in the list until they have
    /// been, and those being taken away, until nothing is kept of them: each by what
    /// it goes by among peers. One of these is not added meanwhile.
    busy: Mutex<HashSet<[u8; 20]>>,
    /// Held by each looking at a link's torrent and each adding of one, and whole by
    /// the closing of the list, which waits so for each of them to be done.
    looking: tokio::sync::RwLock<()>,
    /// Whether the list is closed: nothing is looked at from then.
    closed: tokio::sync::watch::Sender<bool>,
    /// The number the next torrent gets: none is given twice, whatever was taken away.
    next: AtomicUsize,
    /// One writing of the list at a time, each of the list as it is then.
    writing: Mutex<()>,
    /// How many are adding many torrents now ([`Session::many`]).
    many: AtomicUsize,
}

/// A torrent kept from being added by another while this is held.
struct Busy<'a>(&'a Mutex<HashSet<[u8; 20]>>, [u8; 20]);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

const NOT_IN_THE_LIST: &str = "the torrent is not in the list any more";
const IN_THE_LIST: &str = "the torrent is in the list already";
const BUSY: &str = "the torrent is being added or taken away at this moment";
const LEFT: &str = "nobody waits to know what the torrent is any more";
const CLOSED: &str = "the list is closed";

impl Session {
    /// Starts a client and puts in it the torrents of the list in `state`, those that
    /// are stopped to have to do with nobody. A list that is there and cannot be read
    /// is an error, and nothing is started: it is not written over with one of fewer
    /// torrents.
    pub async fn start(config: Config, state: PathBuf) -> io::Result<Arc<Session>> {
        fs::create_dir_all(state.join(GIVEN))?;
        // What a run before left of torrents it looked at and did not add.
        let _ = fs::remove_dir_all(state.join(KNOWN));
        let list: List = match fs::read(state.join(LIST)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => List::default(),
            Err(e) => return Err(e),
        };
        let not_a_list = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
        let (mut torrents, mut ids) = (BTreeMap::new(), HashSet::new());
        for kept in list.torrents {
            let order = kept.order;
            let torrent = Torrent::of(kept)
                .ok_or_else(|| not_a_list(format!("torrent {order} of the list has no hash that is one")))?;
            // Two that are one torrent would have one journal and one file between them.
            if !ids.insert(torrent.hash.id()) {
                return Err(not_a_list(format!("torrent {order} of the list is in it twice")));
            }
            if torrents.insert(order, Arc::new(torrent)).is_some() {
                return Err(not_a_list(format!("two torrents of the list are number {order}")));
            }
        }
        let next = match torrents.keys().next_back() {
            Some(last) => last
                .checked_add(1)
                .ok_or_else(|| not_a_list("a torrent of the list has the last number there is".to_owned()))?,
            None => 0,
        };
        let next = next.max(list.next);
        let client = Client::start(config).await?;
        let session = Arc::new(Session {
            client,
            state,
            torrents: RwLock::new(torrents),
            busy: Mutex::default(),
            looking: tokio::sync::RwLock::default(),
            closed: tokio::sync::watch::Sender::new(false),
            next: AtomicUsize::new(next),
            writing: Mutex::default(),
            many: AtomicUsize::new(0),
        });
        for torrent in session.all() {
            // One that cannot be put there is in the list all the same, and says why.
            if let Err(why) = session.put(&torrent, Vec::new(), torrent.paused()).await {
                tracing::warn!("{}: not started: {why}", torrent.id());
            }
        }
        Ok(session)
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The torrents, in the order they were added in.
    pub fn all(&self) -> Vec<Arc<Torrent>> {
        self.torrents.read().unwrap().values().cloned().collect()
    }

    /// The torrent that goes by these twenty bytes among peers.
    pub fn get(&self, id: &[u8; 20]) -> Option<Arc<Torrent>> {
        self.torrents.read().unwrap().values().find(|torrent| torrent.hash.id() == *id).cloned()
    }

    /// Adds a torrent to the list, and starts it unless it is added stopped: it is in
    /// the client either way, and in the list once that is done, and not before. One that is in the list already is
    /// given as it is, and nothing of it is changed: the second of what this gives
    /// says so. One that is being added or taken away at this moment is not added.
    ///
    /// This, and all that is done to a torrent here, is done to the end once it is
    /// begun, whether or not whoever asked waits for it: a torrent half started, or
    /// taken to another folder and not written down there, is in nobody's hands.
    pub async fn add(self: &Arc<Self>, new: New) -> Result<(Arc<Torrent>, bool), String> {
        let session = self.clone();
        through(async move { session.add_now(new).await }).await?
    }

    async fn add_now(&self, new: New) -> Result<(Arc<Torrent>, bool), String> {
        // Nothing is added to a list that is closed, nor to a client that is being: one
        // that is being added is, before the list is.
        let _adding = self.looking.read().await;
        if *self.closed.borrow() {
            return Err(CLOSED.to_owned());
        }
        let New { torrent, mut hash, mut name, trackers, web_seeds, folder, paused, wanted, peers, unread, .. } = new;
        let (stood, named_before) = (new.stood, new.named_before);
        if let Some(bytes) = &torrent {
            let read =
                Metainfo::from_bytes(bytes, &Limits::default()).map_err(|e| format!("not a torrent's file: {e}"))?;
            if !agree(hash, read.info_hash) {
                return Err("the file is another torrent's than the one that was to be added".to_owned());
            }
            (hash, name) = (read.info_hash, Some(read.info.name));
        }
        let (id, given) = (hash.id(), torrent.is_some());
        let _busy = {
            let torrents = self.torrents.read().unwrap();
            let mut busy = self.busy.lock().unwrap();
            // One being taken away is in the list until it has been, and is not
            // given as one that is here.
            if busy.contains(&id) {
                return Err(BUSY.to_owned());
            }
            if let Some(here) = torrents.values().find(|here| here.hash.id() == id) {
                return Ok((here.clone(), true));
            }
            busy.insert(id);
            Busy(&self.busy, id)
        };
        let (v1, v2) = (hash.v1().map(|v1| ids::to_hex(&v1.0)), hash.v2().map(|v2| ids::to_hex(&v2.0)));
        let order = self.next.try_update(Ordering::Relaxed, Ordering::Relaxed, |next| next.checked_add(1));
        let order = order.map_err(|_| "there is no number left for another torrent")?;
        // Stopped until it has been started.
        // Its files are to be read, and nothing says it had none of them: they were
        // found where it is added. Or they may be by other names than its own.
        let had = named_before || (unread && stood.as_ref().is_none_or(|stood| stood.have > 0));
        let (paused_until_started, stood) = (true, stood.unwrap_or_default());
        let kept = Kept {
            order,
            v1,
            v2,
            name,
            folder,
            paused: paused_until_started,
            trackers,
            web_seeds,
            wanted,
            given,
            unread,
            named_before,
            had,
            found_from: None,
            super_seed: false,
            stood,
        };
        let added = Arc::new(Torrent::of(kept).ok_or("a torrent is known by a hash")?);
        // What is written down of it already, from a run that ended before it was
        // in the list, is not this adding's.
        let written_before = torrent_drive::written_down(&self.state.join(KEPT), added.hash);
        let started = async {
            if let Some(bytes) = torrent {
                let given = self.given(&added.hash);
                tokio::task::spawn_blocking(move || keep_whole(&given, &bytes))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| format!("the torrent's file could not be kept: {e}"))?;
            } else {
                // One that was looked at is known by what was kept of it then:
                // which is this torrent's from now, with all else written down.
                let (known, kept, hash) = (self.state.join(KNOWN), self.state.join(KEPT), added.hash);
                let _ = tokio::task::spawn_blocking(move || torrent_drive::hand_over(&known, &kept, hash)).await;
            }
            self.put(&added, peers, paused).await
        };
        // One whose disk is away is in the list all the same, and waits for it.
        if let Err(why) = started.await.or_else(|why| if why == AWAY { Ok(()) } else { Err(why) }) {
            // Nothing of it stays: it was never in the list, and what was begun to
            // be written down of it goes. Not what was written down before: one
            // that is not added for its files not being there has them still, and
            // what it has of them, when they are.
            let _ = fs::remove_file(self.given(&added.hash));
            if !written_before {
                let _ = torrent_drive::forget(&self.state.join(KEPT), added.hash, None, None);
            }
            return Err(why);
        }
        self.torrents.write().unwrap().insert(order, added.clone());
        // What was written down of it as one looked at has no use more.
        let _ = torrent_drive::forget(&self.state.join(KNOWN), added.hash, None, None);
        self.save();
        Ok((added, false))
    }

    /// Finds out what the torrent of a link is, without adding it: it is asked of
    /// its peers, which is as long as it takes one of them to answer, and goes on
    /// for as long as whoever asked waits, and the list is not closed. Nothing of
    /// the torrent is fetched, and no file of it made.
    ///
    /// What it is, is kept for this run, apart from what is written down of the
    /// torrents of the list: one added after by its hash, with no file, is known at
    /// once and asks nobody again, and one looked at again is known so too. One that
    /// is not added is let go of ([`Session::let_go`]), or goes when the list is
    /// closed. Not of one that is in the list, or is being added, taken away or
    /// looked at at this moment.
    pub async fn look_at(self: &Arc<Self>, link: &Magnet) -> Result<Arc<Info>, String> {
        let id = link.info_hash.id();
        {
            let torrents = self.torrents.read().unwrap();
            let mut busy = self.busy.lock().unwrap();
            if busy.contains(&id) {
                return Err(BUSY.to_owned());
            }
            if torrents.values().any(|here| here.hash.id() == id) {
                return Err(IN_THE_LIST.to_owned());
            }
            busy.insert(id);
        }
        // Done apart from whoever asked, and to the end: one that waits no longer,
        // wherever it is let go of, leaves the torrent to be taken out of the
        // client by this, and nothing half done.
        let (waiting, left) = tokio::sync::oneshot::channel::<()>();
        let (session, link) = (self.clone(), link.clone());
        let looked = tokio::spawn(async move { session.look_now(link, left).await });
        let looked = looked.await.map_err(|_| "it could not be done to the end".to_owned());
        drop(waiting);
        looked?
    }

    async fn look_now(&self, link: Magnet, mut left: tokio::sync::oneshot::Receiver<()>) -> Result<Arc<Info>, String> {
        let (hash, id) = (link.info_hash, link.info_hash.id());
        let _busy = Busy(&self.busy, id);
        let _looking = self.looking.read().await;
        let mut closed = self.closed.subscribe();
        if *closed.borrow() {
            return Err(CLOSED.to_owned());
        }
        // What is kept already of what it is, is what it is: of a looking before
        // this, or among the torrents' own, of a run that ended before it was in
        // the list. Nothing of that is opened, and nobody is asked.
        let (known, kept) = (self.state.join(KNOWN), self.state.join(KEPT));
        for state in [known.clone(), kept] {
            let had = tokio::task::spawn_blocking(move || torrent_drive::described(&state, hash)).await;
            if let Ok(Some(info)) = had {
                return Ok(Arc::new(info));
            }
        }
        // All that this writes down is written apart from the torrents of the
        // list: nothing of theirs is opened by it, or goes with it.
        let add = Add {
            start: Start::Journal,
            folder: Folder::Own,
            files: Wanted::Only(Vec::new()),
            ..Add::magnet(&link, self.state.join(LOOKED), known)
        };
        let mut handle = self.client.add(add).await.map_err(|e| e.to_string())?;
        let known = tokio::select! {
            known = async {
                handle.described().await?;
                handle.info().await
            } => known,
            _ = &mut left => Err(LEFT.to_owned()),
            _ = async { let _ = closed.wait_for(|closed| *closed).await; } => Err(CLOSED.to_owned()),
        };
        // It is taken out of the client: with what it is kept, if that is known,
        // and may be added when that is done, not before. Nothing of it stays
        // otherwise; and what does stay where nobody waits for it any more is
        // let go of as any is, or goes with the run.
        match known.is_ok() {
            true => handle.stop().await,
            false => drop(handle.remove(false).await),
        }
        known
    }

    /// Lets go of what was kept of a torrent that was looked at ([`Session::look_at`])
    /// and is not to be added. Nothing is done of one that is in the list, or is
    /// being added, taken away or looked at at this moment; and nothing that was
    /// written down of a torrent as one of the list is touched by it.
    pub async fn let_go(self: &Arc<Self>, hash: InfoHash) -> Result<(), String> {
        let id = hash.id();
        {
            let torrents = self.torrents.read().unwrap();
            let mut busy = self.busy.lock().unwrap();
            if busy.contains(&id) || torrents.values().any(|here| here.hash.id() == id) {
                return Ok(());
            }
            busy.insert(id);
        }
        let session = self.clone();
        let gone = through(async move {
            let _busy = Busy(&session.busy, id);
            let known = session.state.join(KNOWN);
            let forgot = tokio::task::spawn_blocking(move || torrent_drive::forget(&known, hash, None, None)).await;
            let forgot = forgot.map_err(|e| e.to_string())?;
            forgot.map(drop).map_err(|e| format!("what was kept of the torrent could not be taken away: {e}"))
        });
        gone.await?
    }

    /// Stops a torrent: it has to do with nobody from then, with what was written of
    /// it made safe, and stays stopped from one run to the next until it is started.
    pub async fn pause(self: &Arc<Self>, torrent: &Arc<Torrent>) {
        let (session, torrent) = (self.clone(), torrent.clone());
        let _ = through(async move { session.pause_now(&torrent).await }).await;
    }

    async fn pause_now(&self, torrent: &Torrent) {
        if !self.ours(torrent) {
            return;
        }
        let _ = self.put(torrent, Vec::new(), true).await;
        self.save();
    }

    /// Starts a torrent that is stopped: it is in the client as one that goes on,
    /// with what was written down of it. One that cannot be started stays stopped,
    /// and says why.
    pub async fn resume(self: &Arc<Self>, torrent: &Arc<Torrent>) -> Result<(), String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.resume_now(&torrent).await }).await?
    }

    async fn resume_now(&self, torrent: &Torrent) -> Result<(), String> {
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        let started = self.put(torrent, Vec::new(), false).await;
        self.save();
        started
    }

    /// Takes a torrent out of the list, with all that was kept of it, and with its
    /// files if that is asked: those it has something in. Gives the files that are
    /// there still. Where that cannot be done, it is in the list still, stopped,
    /// and says why.
    pub async fn remove(self: &Arc<Self>, torrent: &Arc<Torrent>, files: bool) -> Result<Vec<PathBuf>, String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.remove_now(&torrent, files).await }).await?
    }

    async fn remove_now(&self, torrent: &Torrent, files: bool) -> Result<Vec<PathBuf>, String> {
        let mut here = torrent.here.write().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        // Nobody adds it anew before nothing is left of it as it was.
        let id = torrent.hash.id();
        self.busy.lock().unwrap().insert(id);
        let _busy = Busy(&self.busy, id);
        // One that does not know what it is has no files to take away, and would
        // say none are left: of such a one what was kept of it is asked, which
        // refuses if what the torrent is was written down and cannot be read.
        let unknown = here.as_ref().is_some_and(|is| files && !is.handle.stats().described);
        if unknown && let Some(Here { handle, .. }) = here.take() {
            torrent.stopped(handle.stats());
            handle.stop().await;
        }
        let taken = match here.take() {
            Some(Here { handle, .. }) => {
                torrent.stopped(handle.stats());
                handle.remove(files).await
            }
            None => {
                let (kept, hash, given) = (self.state.join(KEPT), torrent.hash, self.given(&torrent.hash));
                let (folder, was_given) = (torrent.kept().folder, torrent.kept().given);
                let taking = tokio::task::spawn_blocking(move || {
                    // What the torrent is, is wanted only to know its files by:
                    // one whose file cannot be read is taken out of the list all
                    // the same, if its files are not to go with it.
                    let info = if files { read_given(&given, hash, was_given)? } else { None };
                    let files = files.then_some((folder.as_path(), Folder::Own));
                    torrent_drive::forget(&kept, hash, info.as_ref(), files).map_err(|e| e.to_string())
                });
                taking.await.unwrap_or_else(|_| Err("what is kept of it could not be gone to".to_owned()))
            }
        };
        let left = match taken {
            Ok(left) => left,
            Err(why) => {
                // It is not in the client now, whatever became of its files: and is
                // not started by the next run to fetch what may have been taken away.
                torrent.kept.lock().unwrap().paused = true;
                *torrent.error.lock().unwrap() = Some(why.clone());
                drop(here);
                self.save();
                return Err(why);
            }
        };
        torrent.gone.store(true, Ordering::Relaxed);
        self.torrents.write().unwrap().remove(&torrent.order);
        drop(here);
        if let Err(e) = fs::remove_file(self.given(&torrent.hash))
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!("{}: the torrent's file that was kept could not be taken away: {e}", torrent.id());
        }
        self.save();
        Ok(left)
    }

    /// Takes a torrent's files to another folder, which is where they are kept from
    /// then on, in this run and the next: see [`Handle::move_to`]. Of one that is
    /// stopped as of one that is not.
    pub async fn move_to(self: &Arc<Self>, torrent: &Arc<Torrent>, folder: PathBuf) -> Result<Vec<PathBuf>, String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.move_now(&torrent, folder).await }).await?
    }

    async fn move_now(&self, torrent: &Torrent, folder: PathBuf) -> Result<Vec<PathBuf>, String> {
        let here = torrent.here.read().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        let Some(Here { handle, .. }) = here.as_ref() else { return Err(torrent.not_here()) };
        let left = handle.move_to(folder.clone()).await?;
        torrent.kept.lock().unwrap().folder = folder;
        drop(here);
        self.save();
        Ok(left)
    }

    /// Says how much each file of a torrent is wanted, in their order in the torrent,
    /// from now on and in the next run.
    pub async fn set_files(self: &Arc<Self>, torrent: &Arc<Torrent>, files: Vec<u8>) -> Result<(), String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.choose_now(&torrent, files).await }).await?
    }

    async fn choose_now(&self, torrent: &Torrent, files: Vec<u8>) -> Result<(), String> {
        let _changing = torrent.changing.lock().await;
        let here = torrent.here.read().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        match here.as_ref() {
            // One that is stopped before it is known what it is has nobody to learn
            // it from: what is said of its files is kept for when it is started.
            Some(Here { handle, quiet: true }) if !handle.stats().described => {}
            Some(Here { handle, .. }) => handle.set_files(files.clone()).await?,
            // Of one that is not in the client and whose file is here, it is said of
            // as many files as it has, or of none: when it is started, what is said
            // of another number of them would be as nothing said, and all be wanted.
            None if torrent.kept().given => {
                let (hash, given) = (torrent.hash, self.given(&torrent.hash));
                let info = tokio::task::spawn_blocking(move || read_given(&given, hash, true));
                let has = info.await.map_err(|e| e.to_string())??.map_or(0, |info| info.files.len());
                if has != files.len() {
                    return Err(format!("the torrent has {has} files, and it was said of {}", files.len()));
                }
            }
            None => {}
        }
        torrent.kept.lock().unwrap().wanted = Want::Each(files);
        drop(here);
        self.save();
        Ok(())
    }

    /// Whether a torrent that has everything shows it to its peers a piece at a time
    /// ([`Kept::super_seed`]): kept, and said to it as it runs. Over, its peers are
    /// told of everything at once; begun, it is so from when it next starts.
    pub async fn set_super_seed(&self, torrent: &Torrent, on: bool) {
        torrent.kept.lock().unwrap().super_seed = on;
        self.save();
        if let Some(Here { handle, .. }) = torrent.here.read().await.as_ref() {
            let _ = handle.set_super_seed(on).await;
        }
    }

    /// Tells a torrent in what order its pieces are to be fetched, as it was last said
    /// ([`Torrent::set_in_order`]): what is said of it then, whoever says it last, is
    /// what holds when two say it at once.
    pub async fn apply_order(&self, torrent: &Torrent) {
        if let Some(Here { handle, .. }) = torrent.here.read().await.as_ref() {
            let _ = handle.set_order(order_of(torrent.in_order())).await;
        }
    }

    /// Has a torrent's files be in another folder from now on, as they are there: none
    /// is taken there, and none is taken away from where it was. For files put there by
    /// somebody else, which are read before anything is fetched over them, as all of
    /// them are; what of the torrent is not there is fetched there.
    pub async fn relocate(self: &Arc<Self>, torrent: &Arc<Torrent>, folder: PathBuf) -> Result<(), String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.relocate_now(&torrent, folder).await }).await?
    }

    async fn relocate_now(&self, torrent: &Torrent, folder: PathBuf) -> Result<(), String> {
        let mut here = torrent.here.write().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        if let Some(Here { handle, .. }) = here.take() {
            torrent.stopped(handle.stats());
            handle.stop().await;
        }
        {
            let mut kept = torrent.kept.lock().unwrap();
            (kept.folder, kept.unread) = (folder, true);
        }
        let quiet = torrent.paused();
        let put = self.put_held(&mut here, torrent, Vec::new(), quiet, true).await;
        drop(here);
        self.save();
        put
    }

    /// Reads all of a torrent's files again, and takes nothing on trust of what is
    /// here: see [`Handle::recheck`]. This returns when it has begun; and if the run
    /// ends before it is done, it is done by the next.
    pub async fn recheck(self: &Arc<Self>, torrent: &Arc<Torrent>) -> Result<(), String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.recheck_now(&torrent).await }).await?
    }

    async fn recheck_now(&self, torrent: &Torrent) -> Result<(), String> {
        // Held as by one that starts or stops it: nobody looks at it meanwhile
        // ([`Session::look`]), to take what the last reading came to for this one.
        let mut here = torrent.here.write().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        // One whose disk would not open stands still in the client, and has nothing
        // read: it is taken out, to be put there anew. So is one whose files may be by
        // other names than they are looked for by: they are given these first, which
        // is done as it is put there.
        // And one with files that are somewhere by other names: they are looked for
        // as it is put there, before what is written down of them is written over.
        let anew = torrent.kept().named_before || here.as_ref().is_some_and(|is| is.handle.stats().error.is_some());
        let anew = anew || (torrent.kept().had && self.somewhere(torrent).await);
        if anew && let Some(Here { handle, .. }) = here.take() {
            torrent.stopped(handle.stats());
            handle.stop().await;
        }
        let read = match here.as_ref() {
            Some(Here { handle, .. }) => {
                let before = handle.stats().check;
                handle.recheck().await?;
                *torrent.read_before.lock().unwrap() = before;
                torrent.kept.lock().unwrap().unread = true;
                Ok(())
            }
            // One that is not in the client is put there, stopped or not as it is,
            // with its files to be read: which is what is asked for one whose
            // files were not where they were kept, and are to be taken as they
            // are now.
            None => {
                torrent.kept.lock().unwrap().unread = true;
                let quiet = torrent.paused();
                self.put_held(&mut here, torrent, Vec::new(), quiet, true).await
            }
        };
        drop(here);
        self.save();
        read
    }

    /// Gives a torrent more trackers, in tiers after those it has; one it has already
    /// is not taken twice. Says how many were new, and takes none of them if one is
    /// not the address of a tracker. They are asked from now by one that is not
    /// stopped, and are the torrent's in the next run.
    pub async fn add_trackers(
        self: &Arc<Self>,
        torrent: &Arc<Torrent>,
        tiers: Vec<Vec<String>>,
    ) -> Result<usize, String> {
        self.of_trackers(torrent, Trackers::Add(tiers)).await
    }

    /// Takes trackers away from a torrent, by their addresses; says how many of them
    /// it had.
    pub async fn remove_trackers(self: &Arc<Self>, torrent: &Arc<Torrent>, urls: Vec<String>) -> Result<usize, String> {
        self.of_trackers(torrent, Trackers::Remove(urls)).await
    }

    /// Puts one of a torrent's trackers in another of its tiers, counted from 0, or,
    /// one past the last, in a tier of its own after them: the last of the tier it
    /// goes to.
    pub async fn set_tracker_tier(
        self: &Arc<Self>,
        torrent: &Arc<Torrent>,
        url: String,
        tier: usize,
    ) -> Result<(), String> {
        self.of_trackers(torrent, Trackers::Tier(url, tier)).await.map(drop)
    }

    async fn of_trackers(self: &Arc<Self>, torrent: &Arc<Torrent>, change: Trackers) -> Result<usize, String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.trackers_now(&torrent, change).await }).await?
    }

    async fn trackers_now(&self, torrent: &Torrent, change: Trackers) -> Result<usize, String> {
        let _changing = torrent.changing.lock().await;
        let here = torrent.here.read().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        // What the torrent has by now, each of them once, as the client has them:
        // what is done to these is what is done to those.
        let mut tiers = tiers_as_kept(torrent.kept().trackers);
        let done = change.clone().done_to(&mut tiers)?;
        // One that is stopped has no trackers in the client, and is given them when
        // it is started.
        if let Some(Here { handle, quiet: false }) = here.as_ref() {
            match change {
                Trackers::Add(tiers) => drop(handle.add_trackers(tiers).await?),
                Trackers::Remove(urls) => drop(handle.remove_trackers(urls).await?),
                Trackers::Tier(url, tier) => handle.set_tracker_tier(url, tier).await?,
            }
        }
        torrent.kept.lock().unwrap().trackers = tiers;
        drop(here);
        self.save();
        Ok(done)
    }

    /// Gives a torrent more web seeds, or takes some away, by their addresses: says
    /// how many were new, or how many of them it had. They are the torrent's in the
    /// next run.
    pub async fn add_web_seeds(self: &Arc<Self>, torrent: &Arc<Torrent>, urls: Vec<String>) -> Result<usize, String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.seeds_now(&torrent, true, urls).await }).await?
    }

    pub async fn remove_web_seeds(
        self: &Arc<Self>,
        torrent: &Arc<Torrent>,
        urls: Vec<String>,
    ) -> Result<usize, String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.seeds_now(&torrent, false, urls).await }).await?
    }

    async fn seeds_now(&self, torrent: &Torrent, add: bool, urls: Vec<String>) -> Result<usize, String> {
        let _changing = torrent.changing.lock().await;
        let here = torrent.here.read().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        // It is the client that says what a web seed is, and which of them it keeps.
        let Some(Here { handle, .. }) = here.as_ref() else { return Err(torrent.not_here()) };
        let done = match add {
            true => handle.add_web_seeds(urls.clone()).await?,
            false => handle.remove_web_seeds(urls.clone()).await?,
        };
        // Those it has are the torrent's from now, and no other: not one it had no
        // place for, now or when it was put there, which would take the place of
        // one of these in the next run.
        let has = handle.stats().seeds.into_iter().map(|(url, _)| url).collect();
        torrent.kept.lock().unwrap().web_seeds = has;
        drop(here);
        self.save();
        Ok(done)
    }

    /// Asks a torrent's trackers now, all of them or the one named: see
    /// [`Handle::announce`]. Says how many are asked; none, of one that is stopped.
    pub async fn announce(&self, torrent: &Torrent, tracker: Option<String>) -> Result<usize, String> {
        let here = torrent.here.read().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        match (here.as_ref(), tracker) {
            (Some(Here { handle, quiet: false }), Some(url)) => handle.announce_to(url).await,
            (Some(Here { handle, quiet: false }), None) => handle.announce().await,
            _ => Ok(0),
        }
    }

    /// Looks at how each torrent stands, and writes down what of it is kept and has
    /// changed: the name of one that peers have said what it is, and that
    /// the files of one that were to be read have been. To be called now and then.
    pub fn look(&self) {
        let mut changed = false;
        for torrent in self.all() {
            let Ok(here) = torrent.here.try_read() else { continue };
            let Some(Here { handle, .. }) = here.as_ref() else { continue };
            let stats = handle.stats();
            let mut kept = torrent.kept.lock().unwrap();
            if stats.name.is_some() && stats.described && kept.name != stats.name {
                (kept.name, changed) = (stats.name.clone(), true);
            }
            // Read to the end: what that came to is said, which is not what the
            // reading before it came to, and nothing of it is under way. One that
            // could not be read to the end is to be read still.
            let mut before = torrent.read_before.lock().unwrap();
            let this_one = match (&stats.check, &*before) {
                (Some(check), Some(before)) => !Arc::ptr_eq(check, before),
                (check, _) => check.is_some(),
            };
            if kept.unread && stats.checking.is_none() && stats.error.is_none() && this_one {
                // What the reading found is what it has, and if that is nothing, it
                // has nothing anywhere: so it stands from now, whatever is written
                // of how it stood before, for a run that ends without stopping it.
                (kept.unread, kept.had, changed) = (false, stats.have > 0, true);
                kept.found_from = None;
                kept.stood = Stood::of(&stats);
            } else if !kept.unread && stats.checking.is_none() && stats.error.is_none() && this_one {
                // A reading nobody here asked for, as of files that were found to be
                // here already as another torrent's: what it found is how the torrent
                // stands from now, for a run that ends without stopping it. Once.
                (kept.stood, changed) = (Stood::of(&stats), true);
                *before = stats.check.clone();
            }
            if stats.have > 0 && stats.error.is_none() && !kept.had {
                (kept.had, changed) = (true, true);
            }
        }
        if changed {
            self.save();
        }
    }

    /// Looks at the torrents that stand still and had something, for whether anything
    /// of their files is where they are kept: one of which nothing is, is away
    /// ([`Torrent::away`]), and when something is there again it is put in the client
    /// anew, to go on or stopped as it was, with what it had: as when a disk that was
    /// taken away is put back. One that stands still with its files there is not
    /// started by this: what it wants is not here to tell. To be called now and then.
    pub async fn come_back(self: &Arc<Self>) {
        let mut standing = Vec::new();
        for torrent in self.all() {
            // Files that were found in another folder, and read, and are not its own:
            // it is kept where it was again, with nothing written where they are.
            let not_them = torrent.stats().error.as_deref().is_some_and(torrent_drive::not_them);
            if not_them && torrent.kept().found_from.is_some() {
                let (session, torrent) = (self.clone(), torrent.clone());
                let _ = through(async move { session.back_where_it_was(&torrent).await }).await;
            }
        }
        for torrent in self.all() {
            let stands = torrent.error().is_some() || torrent.stats().error.is_some();
            match stands.then(|| torrent.kept()).filter(|kept| kept.had) {
                Some(kept) => standing.push((kept, torrent)),
                None => torrent.away.store(false, Ordering::Relaxed),
            }
        }
        if standing.is_empty() {
            return;
        }
        // Of one that peers said what it is after it was put in the client, whether it
        // is one file is not known yet: it is, by what is kept of what they said.
        let unknown = |torrent: &Torrent| torrent.one_file.lock().unwrap().is_none().then_some(torrent.hash);
        let places: Vec<_> = standing
            .iter()
            .map(|(kept, torrent)| (kept.folder.clone(), torrent.mark(kept), unknown(torrent), torrent.is_one_file()))
            .collect();
        let described = self.state.join(KEPT);
        let looked = tokio::task::spawn_blocking(move || {
            let look = |(folder, file, unknown, one): &(PathBuf, Option<PathBuf>, Option<InfoHash>, Option<bool>)| {
                let found = unknown.and_then(|hash| {
                    let named = torrent_drive::named(&described, hash);
                    torrent_drive::described(&described, hash).map(|info| one_file(&info, &named))
                });
                let file = file.clone().or_else(|| found.clone().flatten().map(|file| folder.join(file)));
                let there = something_there(folder, file.as_deref());
                let one = one.or_else(|| found.as_ref().map(Option::is_some));
                (there, !there && kept_in_there(folder, one), found)
            };
            places.iter().map(look).collect()
        });
        let Ok::<Vec<(bool, bool, Option<Option<PathBuf>>)>, _>(there) = looked.await else { return };
        // Each of them would write the whole list: it is written once, after them all.
        let mut many = None;
        for ((kept, torrent), (there, gone, found)) in standing.into_iter().zip(there) {
            let folder = kept.folder.clone();
            if found.is_some() {
                torrent.one_file.lock().unwrap().get_or_insert(found.flatten());
            }
            torrent.files_gone.store(gone, Ordering::Relaxed);
            let was_away = torrent.away.swap(!there, Ordering::Relaxed);
            if was_away && there {
                many.get_or_insert_with(|| self.many());
                tracing::info!("{}: its files are in {} again", torrent.id(), folder.display());
                let (session, torrent) = (self.clone(), torrent.clone());
                let _ = through(async move { session.put_again(&torrent, &folder).await }).await;
            } else if !kept.named_before && self.sought(&torrent).await {
                // By other names, or in another folder: it goes on with them there,
                // which whoever puts it in the client finds as this did.
                many.get_or_insert_with(|| self.many());
                let (session, torrent) = (self.clone(), torrent.clone());
                let _ = through(async move { session.put_again(&torrent, &folder).await }).await;
            }
        }
        if many.take().is_some() {
            self.save();
        }
    }

    /// Has a torrent be kept in the folder its files were in before they were found
    /// in another ([`Kept::found_from`]), as it was then.
    async fn back_where_it_was(&self, torrent: &Torrent) {
        let mut here = torrent.here.write().await;
        let Some((folder, unread)) = torrent.kept().found_from.filter(|_| self.ours(torrent)) else { return };
        if let Some(Here { handle, .. }) = here.take() {
            torrent.stopped(handle.stats());
            handle.stop().await;
        }
        tracing::info!("{}: the files found in {} are not its own", torrent.id(), torrent.kept().folder.display());
        {
            let mut kept = torrent.kept.lock().unwrap();
            (kept.folder, kept.unread, kept.found_from) = (folder, unread, None);
        }
        let quiet = torrent.paused();
        let _ = self.put_held(&mut here, torrent, Vec::new(), quiet, false).await;
        drop(here);
        self.save();
    }

    /// What is known of the other torrents of the list, for what is theirs on the disk.
    fn others(&self, torrent: &Torrent) -> Vec<Other> {
        let other = |other: &Arc<Torrent>| {
            let kept = other.kept();
            let one_file = other.one_file.lock().unwrap().clone();
            let kept_as = other.one_file_kept_as.lock().unwrap().clone();
            Other {
                kept_as,
                hash: other.hash,
                folder: kept.folder,
                given: self.given(&other.hash),
                was_given: kept.given,
                one_file,
            }
        };
        self.all().iter().filter(|other| other.hash.id() != torrent.hash.id()).map(other).collect()
    }

    /// Whether files of a torrent that stands still, and are not where they are kept,
    /// are found somewhere ([`torrent_drive::found_again`]): looked for now and then,
    /// and not each time it is asked. Nothing is changed by this.
    async fn sought(&self, torrent: &Torrent) -> bool {
        {
            let mut sought = torrent.sought.lock().unwrap();
            if sought.is_some_and(|at| at.elapsed() < SOUGHT_EVERY) {
                return false;
            }
            *sought = Some(Instant::now());
        }
        self.somewhere(torrent).await
    }

    /// Whether files of a torrent that are not where they are kept are found
    /// somewhere. Nothing is changed by this.
    async fn somewhere(&self, torrent: &Torrent) -> bool {
        let (kept, hash, given, described) =
            (torrent.kept(), torrent.hash, self.given(&torrent.hash), self.state.join(KEPT));
        let others = self.others(torrent);
        let looking = tokio::task::spawn_blocking(move || {
            let info = match read_given(&given, hash, kept.given) {
                Ok(Some(info)) => info,
                _ => torrent_drive::described(&described, hash)?,
            };
            let (wanted, not) = (Wanted::from(kept.wanted), || own(others, &described));
            torrent_drive::found_again(&described, hash, &info, &kept.folder, Folder::Own, &wanted, not).ok().flatten()
        });
        looking.await.ok().flatten().is_some()
    }

    /// The names a torrent's files are by, of those that are not by their own: each
    /// the way to it from the folder its files are in ([`torrent_drive::named`]).
    pub fn named(&self, torrent: &Torrent) -> Vec<(usize, PathBuf)> {
        torrent_drive::named(&self.state.join(KEPT), torrent.hash)
    }

    /// Puts a torrent that stands still in the client anew, stopped or not as it is:
    /// if it stands still yet, and its files are kept where they were when that was
    /// looked at. Whoever stopped or started it meanwhile, or took its files elsewhere,
    /// has said how it is to be.
    async fn put_again(&self, torrent: &Torrent, folder: &Path) {
        let mut here = torrent.here.write().await;
        let stands = torrent.error().is_some() || here.as_ref().is_some_and(|is| is.handle.stats().error.is_some());
        if !self.ours(torrent) || !stands || torrent.kept().folder != folder {
            return;
        }
        let quiet = torrent.paused();
        if let Err(why) = self.put_held(&mut here, torrent, Vec::new(), quiet, false).await {
            tracing::warn!("{}: not started: {why}", torrent.id());
        }
    }

    /// Takes every torrent out of the client, each with what was written of it made
    /// safe, and none of them stopped for the next run by it. One that is being
    /// looked at is looked at no longer. Then the client is closed: nothing is to be
    /// added after.
    pub async fn close(&self) {
        self.close_within().await;
    }

    /// From now, nothing of the network is waited for longer than this
    /// ([`torrent_drive::Client::hurry`]): by one that has no time to speak of, as on
    /// a phone, whose system stops what it will when it will. Whatever is stopping a
    /// torrent already waits no longer either, and what was written is made safe as
    /// ever.
    pub fn hurry(&self, within: Duration) {
        self.client.hurry(within);
    }

    /// What can wait is done together, this long from one time to the next, or each
    /// thing when it is due ([`torrent_drive::Client::spare`]).
    pub fn spare(&self, every: Option<Duration>) {
        self.client.spare(every);
    }

    async fn close_within(&self) {
        // Whatever is being looked at is looked at no longer, and is out of the
        // client before this is done; and nothing is looked at after.
        self.closed.send_replace(true);
        drop(self.looking.write().await);
        let _ = fs::remove_dir_all(self.state.join(KNOWN));
        // All of them at once: each has its files to make safe and its trackers to
        // tell, and one after another is as long as all of them together. Each is
        // held until all are out: none is put there again meanwhile.
        let all = self.all();
        let (mut held, mut stopping) = (Vec::new(), Vec::new());
        for torrent in &all {
            let mut here = torrent.here.write().await;
            if let Some(Here { handle, .. }) = here.take() {
                torrent.stopped(handle.stats());
                stopping.push(tokio::spawn(handle.stop()));
            }
            held.push(here);
        }
        for stopped in stopping {
            let _ = stopped.await;
        }
        drop(held);
        self.save();
        // With nothing in it, the client: the router is told we are done, and the DHT
        // writes down whom it knows, for the next start.
        self.client.close().await;
    }

    /// What a torrent is, as it was given or as peers gave it, from what is kept of it:
    /// for whoever would know without its disk, which may not open.
    pub async fn described(&self, torrent: &Torrent) -> Option<Info> {
        let (kept, hash, given, was_given) =
            (self.state.join(KEPT), torrent.hash, self.given(&torrent.hash), torrent.kept().given);
        let reading = tokio::task::spawn_blocking(move || match read_given(&given, hash, was_given) {
            Ok(Some(info)) => Some(info),
            _ => torrent_drive::described(&kept, hash),
        });
        reading.await.ok().flatten()
    }

    /// Whether a torrent is one of this list, and in it still: not another list's,
    /// and not one that was taken out of this.
    fn ours(&self, torrent: &Torrent) -> bool {
        let torrents = self.torrents.read().unwrap();
        torrents.get(&torrent.order).is_some_and(|here| std::ptr::eq(Arc::as_ptr(here), torrent))
    }

    /// Where a torrent's file is kept as it was given.
    fn given(&self, hash: &InfoHash) -> PathBuf {
        self.state.join(GIVEN).join(format!("{}.torrent", ids::to_hex(&hash.id())))
    }

    /// Puts a torrent in the client, to go on or, `quiet`, to have to do with nobody;
    /// and it is stopped or not from then, as that is. One that is there the other
    /// way is taken out first, with what was written of it made safe; one that is
    /// there this way is left as it is. With its file if one was given, and otherwise
    /// by its hash, as what peers gave of it another time or to be asked of them.
    ///
    /// What came of it is the torrent's under the one hold, so that of two at once
    /// it is as the second left it: one that was to be stopped is stopped, whether
    /// or not it can be looked at after; one that was to be started and could not
    /// be is stopped as it was; and why it could not be put there is said.
    async fn put(&self, torrent: &Torrent, peers: Vec<SocketAddr>, quiet: bool) -> Result<(), String> {
        let mut here = torrent.here.write().await;
        if torrent.gone.load(Ordering::Relaxed) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        self.put_held(&mut here, torrent, peers, quiet, false).await
    }

    /// As [`Session::put`], by whoever holds the torrent already; and with `read`, its
    /// files read if they are to be, though it is put there stopped.
    async fn put_held(
        &self,
        here: &mut Option<Here>,
        torrent: &Torrent,
        peers: Vec<SocketAddr>,
        quiet: bool,
        read: bool,
    ) -> Result<(), String> {
        let put = self.put_there(here, torrent, peers, quiet, read).await;
        // One that cannot be started for its disk being away is not stopped for that:
        // it waits for the disk, and is started when that is back.
        let away = put.as_ref().is_err_and(|why| why == AWAY);
        if put.is_ok() || quiet || away {
            torrent.kept.lock().unwrap().paused = quiet;
        }
        let gone = away && {
            let (folder, one) = (torrent.kept().folder, torrent.is_one_file());
            tokio::task::spawn_blocking(move || kept_in_there(&folder, one)).await.unwrap_or(false)
        };
        torrent.files_gone.store(gone, Ordering::Relaxed);
        torrent.away.store(away, Ordering::Relaxed);
        *torrent.error.lock().unwrap() = put.clone().err();
        put
    }

    async fn put_there(
        &self,
        here: &mut Option<Here>,
        torrent: &Torrent,
        peers: Vec<SocketAddr>,
        quiet: bool,
        read: bool,
    ) -> Result<(), String> {
        // As it is to be: left so. Not one that stands still with an error, which is
        // put there anew to try again; nor one that is to be stopped and is reading its
        // files, which a stopped torrent does not do.
        let as_it_is = |is: &Here| {
            let stats = is.handle.stats();
            is.quiet == quiet && stats.error.is_none() && !(quiet && stats.checking.is_some())
        };
        if here.as_ref().is_some_and(as_it_is) {
            return Ok(());
        }
        if let Some(Here { handle, .. }) = here.take() {
            torrent.stopped(handle.stats());
            handle.stop().await;
        }
        let (mut kept, hash, given) = (torrent.kept(), torrent.hash, self.given(&torrent.hash));
        // One that is stopped, and whose files are to be read before what is in them is
        // taken for its own, is not in the client until it is started or that is asked:
        // what was written down of it is not to be believed meanwhile, and nothing of
        // it is to be read by whoever plays its files. It stands as it last stood.
        if kept.unread && quiet && !read {
            return Ok(());
        }
        let was_given = kept.given;
        // One that had something, and has nothing where its files are kept: they are
        // somewhere else, as on a disk that is away, and it is not put there, to read
        // them as nothing and fetch them anew wherever a folder of that name can be
        // made. Not where the reading was asked for, by one who says where they are
        // now. Files that may be by other names are not looked for by their own.
        let (had, had_once) = (kept.had && !read, kept.had);
        let (mut folder, by_its_own, described) = (kept.folder.clone(), !kept.named_before, self.state.join(KEPT));
        let wanted = Wanted::from(kept.wanted.clone());
        let reading = {
            let (folder, described, wanted) = (folder.clone(), described.clone(), wanted.clone());
            tokio::task::spawn_blocking(move || {
                let given = read_given_whole(&given, hash, was_given)?;
                // Of one that was given by a link, by what peers said it is, if they have.
                let said = match &given {
                    Some(_) => None,
                    None => torrent_drive::described(&described, hash),
                };
                let info = given.as_ref().map(|(info, _)| info).or(said.as_ref());
                // Whether a file of one that had them is not where it is kept: which
                // is seldom, and is all that is asked of most.
                let gone = match (had_once && by_its_own, info) {
                    (true, Some(info)) => {
                        torrent_drive::files_gone(&described, hash, info, &folder, Folder::Own, &wanted)
                    }
                    _ => Ok(false),
                };
                Ok::<_, String>((given, said, gone.unwrap_or(false)))
            })
        };
        let (mut given, mut said, may_be) = reading.await.map_err(|e| e.to_string())??;
        // Files of one that had them, that are not where they are kept: by another
        // name, or in another folder, they are the torrent's files still, and are
        // known by what is in them. Looked for before they are taken for gone, and
        // fetched again beside themselves: now with what is the other torrents' own,
        // which is not this one's whatever is in it. It is out of the client, this one.
        let mut found = None;
        if may_be {
            let others = self.others(torrent);
            let (folder, described, wanted) = (folder.clone(), described.clone(), wanted.clone());
            let looking = tokio::task::spawn_blocking(move || {
                let info = given.as_ref().map(|(info, _)| info).or(said.as_ref());
                let not = || own(others, &described);
                let looked = info
                    .map(|info| torrent_drive::found_again(&described, hash, info, &folder, Folder::Own, &wanted, not));
                // Not in another folder than whoever asked for them to be read said
                // they are in: by other names there, if they are.
                let found =
                    looked.and_then(|looked| looked.ok().flatten()).filter(|found| !read || found.folder.is_none());
                // That what was found could not be written down is said, and the
                // torrent is not put there: as it is, what it had of the files would
                // be taken for lost. Another time, then.
                if let Some(found) = &found {
                    torrent_drive::name_files(&described, hash, &found.names, found.folder.as_deref())
                        .map_err(|e| format!("where its files were found could not be written down: {e}"))?;
                }
                Ok::<_, String>((given, said, found))
            });
            (given, said, found) = looking.await.map_err(|e| e.to_string())??;
        }
        if let Some(now) = found.as_ref().and_then(|found| found.folder.clone()) {
            folder = now;
        }
        let looking = {
            let (folder, names) = (folder.clone(), found.as_ref().map(|found| found.names.clone()));
            tokio::task::spawn_blocking(move || {
                let info = given.as_ref().map(|(info, _)| info).or(said.as_ref());
                // By the names they were found by, which are not gone by yet: and
                // the one it was kept by, which it is by still if what was found is
                // read and is not it.
                let kept_by = torrent_drive::named(&described, hash);
                let kept_as = names.as_ref().and_then(|_| info.and_then(|info| one_file(info, &kept_by)));
                let named = names.unwrap_or(kept_by);
                let one_file = info.map(|info| one_file(info, &named));
                let file = one_file.clone().flatten().filter(|_| by_its_own).map(|file| folder.join(file));
                let away = had && !something_there(&folder, file.as_deref());
                (given, one_file, kept_as, away)
            })
        };
        let (given, one_file, kept_as, away) = looking.await.map_err(|e| e.to_string())?;
        *torrent.one_file.lock().unwrap() = one_file;
        *torrent.one_file_kept_as.lock().unwrap() = kept_as;
        if let Some(found) = found {
            // They are read before they are believed, as any that came from somewhere
            // else: found by what two pieces of each are, which is not all of it. And
            // are the torrent's from when they have been read, and are what it had.
            {
                let mut kept_so = torrent.kept.lock().unwrap();
                if let Some(folder) = &found.folder {
                    // Where they were kept, to go back to if these are not its own.
                    let was = (kept_so.folder.clone(), kept_so.unread);
                    kept_so.found_from.get_or_insert(was);
                    kept_so.folder.clone_from(folder);
                }
                kept_so.unread = true;
                kept = kept_so.clone();
            }
            let wherever = found.folder.as_deref().unwrap_or(&kept.folder).display();
            tracing::info!(
                "{}: {} of its files were not where they are kept, and are in {wherever}",
                torrent.id(),
                found.files
            );
            self.save();
            // And not while it is stopped, as none are.
            if quiet && !read {
                return Ok(());
            }
        }
        if away {
            return Err(AWAY.to_owned());
        }
        let (info, file) = given.unzip();
        let mut unread = kept.unread;
        // Files that may be by the names the engine before this one kept them by are
        // given those they are kept by here, before they are looked for by these: or
        // they would be taken for missing, and fetched again beside themselves. By the
        // torrent's file, which was seen to be this torrent's. Where they cannot be,
        // for what is there by a name already or for what cannot be looked at, the
        // torrent is not started: it would write over what is not its own, or fetch
        // what it has beside it.
        if let (true, Some(info), Some(file)) = (kept.named_before, &info, file) {
            let (info, folder) = (info.clone(), kept.folder.clone());
            let named = tokio::task::spawn_blocking(move || takeover::named_as_kept(&file, &info, &folder));
            let named = named.await.map_err(|e| e.to_string())?;
            {
                // Files that came to their names are read before they are believed,
                // whatever was written down of the torrent meanwhile.
                let mut kept = torrent.kept.lock().unwrap();
                kept.named_before = !matches!(named, Named::All(_));
                kept.unread |= named.renamed() > 0;
                unread = kept.unread;
            }
            if let Some(why) = named.why_not(&kept.folder) {
                return Err(why);
            }
        }
        // Files that were to be read are read before anything is fetched over them,
        // behind the torrent, which is added meanwhile and says how far that has come.
        let start = if unread { Start::CheckInBackground } else { Start::Journal };
        let add = Add {
            info: info.map(Arc::new),
            info_hash: hash,
            name: kept.name,
            trackers: kept.trackers,
            dir: kept.folder,
            state: self.state.join(KEPT),
            start,
            folder: Folder::Own,
            peers: if quiet { Vec::new() } else { peers },
            named_peers: Vec::new(),
            web_seeds: kept.web_seeds,
            limits: *torrent.limits.lock().unwrap(),
            files: kept.wanted.into(),
            quiet,
            // Asked again when its disk is opened, of each of its files: which may be
            // long after this, if it waits its turn to be read.
            had,
            super_seed: kept.super_seed,
        };
        let handle = match self.client.add(add).await {
            Ok(handle) => handle,
            // Not one of its files is there, of a torrent that had them: by its
            // journal, if nothing else said so, which is then as good as said. Looked
            // for again, they are not there since they were looked for above, as of a
            // disk taken away that moment; or they are gone from where the rest is.
            Err(error) if error.files_gone() => {
                torrent.kept.lock().unwrap().had = true;
                let (kept, file) = (torrent.kept(), torrent.mark(&torrent.kept()));
                let looked = tokio::task::spawn_blocking(move || something_there(&kept.folder, file.as_deref()));
                return Err(if looked.await.unwrap_or(true) { error.to_string() } else { AWAY.to_owned() });
            }
            Err(error) => return Err(error.to_string()),
        };
        if torrent.in_order() {
            let _ = handle.set_order(Order::InOrder).await;
        }
        *here = Some(Here { handle, quiet });
        *torrent.read_before.lock().unwrap() = None;
        Ok(())
    }

    /// Writes the list as it is now, whole or not at all. That it could not be
    /// written is said, and is no reason to undo what was done. Not while many
    /// torrents are being added by one that writes it when all are ([`Session::many`]).
    fn save(&self) {
        if self.many.load(Ordering::Relaxed) > 0 {
            return;
        }
        if let Err(e) = self.written() {
            tracing::error!("{}: the list of torrents could not be written: {e}", self.state.display());
        }
    }

    /// Writes the list as it is now, whole or not at all, and says if it could not be:
    /// for whoever has something to do that holds only if it is written.
    pub fn written(&self) -> io::Result<()> {
        let _writing = self.writing.lock().unwrap();
        let list = List {
            next: self.next.load(Ordering::Relaxed),
            torrents: self.all().iter().map(|torrent| torrent.kept()).collect(),
        };
        let bytes = serde_json::to_vec_pretty(&list).map_err(io::Error::other)?;
        keep_whole(&self.state.join(LIST), &bytes)
    }

    /// Many torrents are added from here until what this gives is let go of: the list,
    /// all of which each of them would write, is not written meanwhile, and is to be
    /// written when they are all in it ([`Session::written`]). What is not written of
    /// them if the run ends before that, is to be added again by whoever added it.
    pub fn many(&self) -> Many<'_> {
        self.many.fetch_add(1, Ordering::Relaxed);
        Many(self)
    }
}

/// See [`Session::many`].
pub(crate) struct Many<'a>(&'a Session);

impl Drop for Many<'_> {
    fn drop(&mut self) {
        self.0.many.fetch_sub(1, Ordering::Relaxed);
    }
}

/// How pieces that are wanted alike are chosen among.
fn order_of(in_order: bool) -> Order {
    if in_order { Order::InOrder } else { Order::Rarest }
}

/// What is done to a torrent's trackers.
#[derive(Clone)]
enum Trackers {
    Add(Vec<Vec<String>>),
    Remove(Vec<String>),
    Tier(String, usize),
}

impl Trackers {
    /// Does it to the tiers as they are kept, as the client does it to those it has:
    /// gives how many it was done with, or why it is not done at all.
    fn done_to(self, tiers: &mut Vec<Vec<String>>) -> Result<usize, String> {
        let done = match self {
            Trackers::Add(new) => {
                if let Some(none) = new.iter().flatten().find(|url| !torrent_drive::is_tracker(url)) {
                    return Err(format!("{none} is not the address of a tracker"));
                }
                let mut taken = 0;
                for tier in new {
                    let mut fresh: Vec<String> = Vec::new();
                    for url in tier {
                        if !tiers.iter().flatten().chain(&fresh).any(|here| *here == url) {
                            fresh.push(url);
                        }
                    }
                    taken += fresh.len();
                    tiers.push(fresh);
                }
                taken
            }
            Trackers::Remove(urls) => {
                let were = tiers.iter().flatten().count();
                tiers.iter_mut().for_each(|tier| tier.retain(|url| !urls.contains(url)));
                were - tiers.iter().flatten().count()
            }
            Trackers::Tier(url, to) => {
                let from = tiers.iter().position(|tier| tier.contains(&url));
                let (Some(from), true) = (from, to <= tiers.len()) else {
                    return Err(format!(
                        "{url} is none of the torrent's trackers, or it has no tier {to} to be put in"
                    ));
                };
                if from != to {
                    tiers[from].retain(|here| *here != url);
                    match tiers.get_mut(to) {
                        Some(tier) => tier.push(url),
                        None => tiers.push(vec![url]),
                    }
                }
                1
            }
        };
        tiers.retain(|tier| !tier.is_empty());
        Ok(done)
    }
}

/// A torrent's tiers of trackers with each tracker once, in the first tier it is
/// in, and no tier of none: as the client has them, whatever was written down.
fn tiers_as_kept(tiers: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let mut kept: Vec<Vec<String>> = Vec::new();
    for tier in tiers {
        let mut fresh: Vec<String> = Vec::new();
        for url in tier {
            if !kept.iter().flatten().chain(&fresh).any(|here| *here == url) {
                fresh.push(url);
            }
        }
        if !fresh.is_empty() {
            kept.push(fresh);
        }
    }
    kept
}

/// The file of a torrent of one file, in the folder it is kept in: as the client has
/// it, which keeps such a file straight in the folder. Nothing of a folder of files.
fn one_file(info: &Info, named: &[(usize, PathBuf)]) -> Option<PathBuf> {
    let (index, file) = info.files.iter().enumerate().find(|(_, file)| !file.padding)?;
    let by = named.iter().find(|(file, _)| *file == index).map(|(_, way)| way.clone());
    info.single_file.then(|| by.unwrap_or_else(|| file.path.iter().collect()))
}

/// What is known of another torrent of the list, for what is its own on the disk
/// ([`own`]).
struct Other {
    hash: InfoHash,
    folder: PathBuf,
    given: PathBuf,
    was_given: bool,
    one_file: Option<Option<PathBuf>>,
    kept_as: Option<PathBuf>,
}

/// What is the own of each of these torrents, where its files are kept: its file, of
/// one that is one file, and else its folder with all that is in it. No file of
/// these is taken for the file of another torrent, whatever is in it. Of one of
/// which it is not known what it is, nothing.
fn own(others: Vec<Other>, described: &Path) -> Vec<PathBuf> {
    let its = |other: Other| {
        let one_file = other.one_file.or_else(|| {
            let named = torrent_drive::named(described, other.hash);
            let info = match read_given(&other.given, other.hash, other.was_given) {
                Ok(Some(info)) => Some(info),
                _ => torrent_drive::described(described, other.hash),
            };
            info.map(|info| one_file(&info, &named))
        })?;
        let also = other.kept_as.as_ref().map(|file| other.folder.join(file));
        Some(std::iter::once(one_file.map_or(other.folder.clone(), |file| other.folder.join(file))).chain(also))
    };
    others.into_iter().filter_map(its).flatten().collect()
}

/// Whether something is where a torrent's files are kept: its file, of a torrent of
/// one file; or else its folder with anything in it. A folder with nothing in it is
/// what a disk that was taken away may leave where it was. What cannot be looked at
/// is not taken for not there: a folder may be gone into by one who may not list it,
/// and whoever opens the files says what is wrong with them. This is one look, to be
/// had of every torrent that stands still, now and then: whether each of its files
/// is there is asked by the client when its disk is opened ([`Add::had`]).
pub(crate) fn something_there(folder: &Path, file: Option<&Path>) -> bool {
    let not_there = |error: &io::Error| matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory);
    // A folder that is not reached by name ([`torrent_drive::mount`]) is not looked
    // at by name: whoever opens the files there says what is there, and what it
    // cannot say is not taken for not there either.
    if let Some(there) = torrent_drive::anything_in_storage(file.unwrap_or(folder)) {
        return there.unwrap_or(true);
    }
    // A file that is not all here may go by its name with something after it, and by
    // its own when it is ([`torrent_drive::UNFINISHED`]): either is the file, and which
    // it goes by now is not asked again for this.
    let other = |file: &Path| {
        let name = file.file_name()?.to_str()?;
        let other = match name.strip_suffix(torrent_drive::UNFINISHED).filter(|own| !own.is_empty()) {
            Some(own) => own.to_owned(),
            None => format!("{name}{}", torrent_drive::UNFINISHED),
        };
        Some(file.with_file_name(other))
    };
    let is_there = |file: &Path| fs::metadata(file).map_or_else(|error| !not_there(&error), |_| true);
    match file {
        Some(file) => is_there(file) || other(file).is_some_and(|other| is_there(&other)),
        None => fs::read_dir(folder).map_or_else(|error| !not_there(&error), |mut in_it| in_it.next().is_some()),
    }
}

/// Of a torrent whose files are not where they are kept: whether the folder they were
/// in is there, with something in it, so that they were moved or deleted and no disk is
/// away. A torrent of one file (`one`) had it in `folder`; one of a folder of files had
/// that folder in the one above it. A folder with nothing in it is no sign: one by the
/// name of a disk may be left where it was mounted, and a storage
/// ([`torrent_drive::mount`]) whose card is out has nothing in it. Of a torrent not known
/// to be either, and of what cannot be looked at, a disk that is away is what is said,
/// as it was before this was looked at.
pub(crate) fn kept_in_there(folder: &Path, one: Option<bool>) -> bool {
    let within = match one {
        Some(true) => Some(folder),
        Some(false) => folder.parent(),
        None => None,
    };
    within.is_some_and(|within| match torrent_drive::anything_in_storage(within) {
        Some(there) => there.unwrap_or(false),
        None => fs::read_dir(within).is_ok_and(|mut in_it| in_it.next().is_some()),
    })
}

/// Does something to the end, whether or not whoever asked waits for it.
async fn through<T: Send + 'static>(doing: impl Future<Output = T> + Send + 'static) -> Result<T, String> {
    tokio::spawn(doing).await.map_err(|_| "it could not be done to the end".to_owned())
}

/// Whether a torrent that is said to be one is the one a file says it is: by every
/// hash that was said of it, each whole.
fn agree(said: InfoHash, is: InfoHash) -> bool {
    said.v1().is_none_or(|v1| is.v1() == Some(v1)) && said.v2().is_none_or(|v2| is.v2() == Some(v2))
}

/// The torrent a file kept as it was given says it is, if there is one: nothing of a
/// link. One that is there and is not this torrent's file is an error; and so is one
/// that was given and is not there, which is no link's: what a file says of a torrent
/// that peers are not asked for, where it may be looked for among it, is not to be
/// guessed at.
fn read_given(given: &Path, hash: InfoHash, was_given: bool) -> Result<Option<Info>, String> {
    Ok(read_given_whole(given, hash, was_given)?.map(|(info, _)| info))
}

/// As [`read_given`], with the file as it is kept.
fn read_given_whole(given: &Path, hash: InfoHash, was_given: bool) -> Result<Option<(Info, Vec<u8>)>, String> {
    use std::io::Read;
    let limits = Limits::default();
    // No more of it than a torrent's file may be: the rest is not read to be refused.
    let mut bytes = Vec::new();
    let read = fs::File::open(given).and_then(|file| file.take(limits.max_bytes as u64 + 1).read_to_end(&mut bytes));
    match read {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound && !was_given => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err("the torrent's file that was kept is not there".to_owned());
        }
        Err(e) => return Err(format!("the torrent's file could not be read: {e}")),
    };
    let read = Metainfo::from_bytes(&bytes, &limits).map_err(|e| format!("the torrent's file is not one: {e}"))?;
    if read.info_hash != hash {
        return Err("the torrent's file that was kept is another torrent's".to_owned());
    }
    Ok(Some((read.info, bytes)))
}

/// Writes a file whole or not at all: beside where it goes, made safe, and moved there.
pub(crate) fn keep_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut fresh = path.as_os_str().to_owned();
    fresh.push(".new");
    let fresh = PathBuf::from(fresh);
    // One left by a crash goes; and the new one is made, never opened: whatever is
    // put in its place meanwhile, a link to somewhere else included, is refused.
    let _ = fs::remove_file(&fresh);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&fresh)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&fresh, path)
}

#[cfg(test)]
mod tests {

    use torrent_drive::Making;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("torrent-engine-session-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Nobody but this machine: no DHT, no word to the network it is on, no router.
    fn alone() -> Config {
        Config { listen: ([127, 0, 0, 1], 0).into(), listen6: None, ..Config::default() }
    }

    async fn until(what: &str, session: &Session, mut done: impl FnMut() -> bool) {
        for _ in 0..1200 {
            session.look();
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("it never came to: {what}");
    }

    fn new(torrent: &[u8], read: &Metainfo, folder: &Path) -> New {
        New {
            torrent: Some(torrent.to_vec()),
            hash: read.info_hash,
            name: None,
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            folder: folder.to_owned(),
            paused: false,
            wanted: Want::All,
            peers: Vec::new(),
            unread: false,
            stood: None,
            named_before: false,
        }
    }

    /// Why a torrent was not added.
    async fn leechless(session: &Arc<Session>, new: New) -> String {
        session.add(new).await.map(|_| ()).unwrap_err()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn what_another_torrent_of_the_list_has_whole_is_had_by_one_that_is_added_with_nobody_to_ask() {
        let dir = scratch("here-already");
        let (first, second, made, state) = (dir.join("first"), dir.join("second"), dir.join("made"), dir.join("state"));
        let film: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        fs::create_dir_all(&first).unwrap();
        fs::write(first.join("film.bin"), &film).unwrap();
        let (file, read) =
            torrent_drive::make(&first, Making { piece_length: 32 * 1024, ..Making::default() }, |_, _| true).unwrap();
        // Another release of it: by another name, beside another file, in pieces of
        // another length. Only its torrent is here; its files are nowhere.
        fs::create_dir_all(&made).unwrap();
        fs::write(made.join("more.bin"), vec![7u8; 100_000]).unwrap();
        fs::write(made.join("the film.bin"), &film).unwrap();
        let (other_file, other_read) =
            torrent_drive::make(&made, Making { piece_length: 16 * 1024, ..Making::default() }, |_, _| true).unwrap();
        fs::remove_dir_all(&made).unwrap();

        let session = Session::start(alone(), state.clone()).await.unwrap();
        let (seed, _) = session.add(New { unread: true, ..new(&file, &read, &first) }).await.unwrap();
        until("the files read", &session, || !seed.kept().unread).await;
        assert!(seed.stats().finished);
        let (leech, _) = session.add(new(&other_file, &other_read, &second)).await.unwrap();
        let found = |leech: &Torrent| leech.stats().check.is_some() && leech.stats().checking.is_none();
        until("what is here found", &session, || found(&leech) && !leech.kept().unread).await;
        let stats = leech.stats();
        assert!(stats.have > 0 && stats.downloaded == 0 && !stats.finished, "{} of {}", stats.have, stats.pieces);
        assert!(fs::read(second.join("the film.bin")).unwrap() == film && !second.join("more.bin").exists());
        // It has something from now: by the next look, and for the next run, when it
        // has been stopped as it stood.
        session.look();
        assert!(leech.kept().had && leech.kept().stood.have == stats.have);
        session.close().await;
        drop((seed, leech, session));
        fs::remove_dir_all(dir).unwrap();
    }

    /// A disk that is taken away, with the torrents on it, and put back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_torrent_whose_disk_is_away_waits_for_it_and_goes_on_when_it_is_back() {
        let dir = scratch("away");
        let (disk, elsewhere, state) = (dir.join("disk"), dir.join("elsewhere"), dir.join("state"));
        let source = disk.join("named");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("a.bin"), (0..200_000u32).map(|i| (i % 251) as u8).collect::<Vec<u8>>()).unwrap();
        let (file, read) =
            torrent_drive::make(&source, Making { piece_length: 32 * 1024, ..Making::default() }, |_, _| true).unwrap();
        let (id, pieces) = (read.info_hash.id(), read.info.piece_count());

        let session = Session::start(alone(), state.clone()).await.unwrap();
        let (seed, _) = session.add(New { unread: true, ..new(&file, &read, &source) }).await.unwrap();
        until("the files read", &session, || !seed.kept().unread).await;
        assert!(seed.stats().finished);
        session.close().await;
        drop((seed, session));

        // The disk is away when the next run starts: the torrent stands still, not
        // stopped, as it stood; and nothing is made where its files were.
        fs::rename(&disk, &elsewhere).unwrap();
        let session = Session::start(alone(), state.clone()).await.unwrap();
        let seed = session.get(&id).unwrap();
        let stands = |seed: &Torrent| seed.error().is_some() || seed.stats().error.is_some();
        until("it to stand still", &session, || stands(&seed)).await;
        session.come_back().await;
        assert!(seed.away() && !seed.paused() && !disk.exists());
        session.come_back().await;
        assert!(seed.away() && stands(&seed) && !disk.exists());
        // Nor where a folder with nothing in it is left by its name, as where a disk
        // was: started, it waits still, and nothing is put there.
        fs::create_dir_all(&source).unwrap();
        session.come_back().await;
        assert!(session.resume(&seed).await.unwrap_err().contains("are not where"));
        assert!(seed.away() && !seed.paused() && fs::read_dir(&source).unwrap().next().is_none());
        fs::remove_dir_all(&disk).unwrap();
        // It is back: the torrent goes on by itself, with what it had, and reads nothing
        // again, having it written down.
        fs::rename(&elsewhere, &disk).unwrap();
        session.come_back().await;
        until("it to go on", &session, || !stands(&seed) && seed.stats().finished).await;
        assert!(!seed.kept().unread && seed.stats().check.is_none() && seed.stats().have == pieces);
        session.come_back().await;
        assert!(!seed.away());

        // Stopped, and started with its disk away: it is not stopped for that, and
        // goes on when the disk is back, as one that was running.
        session.pause(&seed).await;
        fs::rename(&disk, &elsewhere).unwrap();
        assert!(session.resume(&seed).await.unwrap_err().contains("are not where"));
        assert!(seed.away() && !seed.paused() && !disk.exists());
        // Stopped while it is away, it is stopped when the disk is back: it stands as
        // it stood, and says nothing of a disk any more.
        session.pause(&seed).await;
        assert!(seed.away() && seed.paused() && stands(&seed));
        fs::rename(&elsewhere, &disk).unwrap();
        session.come_back().await;
        assert!(seed.paused() && !stands(&seed) && !seed.away() && seed.stats().have == pieces);
        session.resume(&seed).await.unwrap();
        assert!(seed.stats().finished && seed.stats().check.is_none());

        // Its files gone from a folder that has something in it is not a disk that is
        // away: it stands still, and is not started again and again.
        session.pause(&seed).await;
        fs::write(source.join("other.txt"), b"something else").unwrap();
        fs::remove_file(source.join("a.bin")).unwrap();
        assert!(session.resume(&seed).await.unwrap_err().contains("none of its files"));
        session.come_back().await;
        assert!(!seed.away() && stands(&seed) && seed.paused() && !source.join("a.bin").exists());
        session.remove(&seed, false).await.unwrap();
        let content: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(source.join("a.bin"), &content).unwrap();

        // One added stopped where files by its names are, which are to be read before
        // anything else: nothing is known of what it has, and started with its disk
        // away it is not read as nothing either.
        let found = New { unread: true, paused: true, ..new(&file, &read, &source) };
        let (seed, _) = session.add(found).await.unwrap();
        assert!(seed.paused() && seed.kept().had && seed.stats().have == 0);
        fs::rename(&disk, &elsewhere).unwrap();
        assert!(session.resume(&seed).await.unwrap_err().contains("are not where"));
        assert!(seed.away() && !seed.paused() && !disk.exists());
        fs::rename(&elsewhere, &disk).unwrap();
        session.come_back().await;
        until("the files read", &session, || !seed.kept().unread).await;
        assert!(seed.stats().finished && !stands(&seed));
        // Read where its files are no more, when that is asked, it has nothing: and
        // is no more one that had something, to wait for it.
        session.pause(&seed).await;
        fs::remove_file(source.join("a.bin")).unwrap();
        session.recheck(&seed).await.unwrap();
        until("the files read", &session, || !seed.kept().unread).await;
        assert!(!seed.kept().had && seed.stats().have == 0 && !stands(&seed));
        assert_eq!(seed.kept().stood.have, 0, "written down as it stands, for a run that ends at once");
        session.remove(&seed, false).await.unwrap();
        fs::write(source.join("a.bin"), &content).unwrap();

        // One whose files are to be read, and that had something: not read as nothing
        // while its disk is away, whether it is added so or started so.
        fs::rename(&disk, &elsewhere).unwrap();
        let had =
            Stood { described: true, pieces, have: pieces, size: 200_000, wanted: 200_000, left: 0, finished: true };
        let unread = New { unread: true, stood: Some(had), ..new(&file, &read, &source) };
        let (seed, _) = session.add(unread).await.unwrap();
        assert!(seed.away() && !seed.paused() && seed.error().is_some_and(|why| why.contains("are not where")));
        assert!(session.resume(&seed).await.unwrap_err().contains("are not where") && !disk.exists());
        assert_eq!((seed.stats().have, seed.kept().unread), (pieces, true));
        // And at the next run, the same; until the disk is back, and they are read.
        session.close().await;
        drop((seed, session));
        let session = Session::start(alone(), state.clone()).await.unwrap();
        let seed = session.get(&id).unwrap();
        assert!(seed.away() && !seed.paused() && !disk.exists());
        fs::rename(&elsewhere, &disk).unwrap();
        session.come_back().await;
        until("the files read", &session, || !seed.kept().unread).await;
        assert!(seed.stats().finished && !stands(&seed));
        session.close().await;
        drop((seed, session));

        // A run that ended before it was written in the list that the torrent has
        // anything: its journal says so, which is as good, and it waits as any other.
        let list = state.join(LIST);
        let mut written: serde_json::Value = serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
        let of_it = written["torrents"][0].as_object_mut().unwrap();
        assert_eq!(of_it.remove("had"), Some(true.into()));
        of_it["stood"]["have"] = 0.into();
        fs::write(&list, serde_json::to_vec(&written).unwrap()).unwrap();
        fs::rename(&disk, &elsewhere).unwrap();
        let session = Session::start(alone(), state).await.unwrap();
        let seed = session.get(&id).unwrap();
        assert!(seed.away() && seed.kept().had && !seed.paused() && !disk.exists(), "{:?}", seed.error());
        fs::rename(&elsewhere, &disk).unwrap();
        session.come_back().await;
        assert!(seed.stats().finished && !stands(&seed) && seed.stats().check.is_none());
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }

    /// A torrent of one file, kept in a folder with other things in it: the folder
    /// being there says nothing of the file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_torrent_of_one_file_is_away_when_its_file_is_and_is_looked_for_where_it_is_kept_now() {
        let dir = scratch("away-one");
        let (shared, other, state) = (dir.join("shared"), dir.join("other"), dir.join("state"));
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(shared.join("one.bin"), (0..100_000u32).map(|i| (i % 241) as u8).collect::<Vec<u8>>()).unwrap();
        fs::write(shared.join("another's.txt"), b"not the torrent's").unwrap();
        let making = Making { piece_length: 32 * 1024, ..Making::default() };
        let (file, read) = torrent_drive::make(&shared.join("one.bin"), making, |_, _| true).unwrap();
        assert!(read.info.single_file);
        let stands = |seed: &Torrent| seed.error().is_some() || seed.stats().error.is_some();

        let session = Session::start(alone(), state).await.unwrap();
        let (seed, _) = session.add(New { unread: true, ..new(&file, &read, &shared) }).await.unwrap();
        until("the file read", &session, || !seed.kept().unread).await;
        assert!(seed.stats().finished);
        // Taken to another folder, it is there that its file is looked for.
        assert_eq!(session.move_to(&seed, other.clone()).await, Ok(Vec::new()));
        session.pause(&seed).await;
        fs::rename(other.join("one.bin"), dir.join("one.away")).unwrap();
        fs::write(other.join("something.txt"), b"so that the folder is not empty").unwrap();
        fs::write(shared.join("one.bin"), b"where it was before, which is not where it is kept").unwrap();
        assert!(session.resume(&seed).await.unwrap_err().contains("are not where"));
        session.come_back().await;
        assert!(seed.away() && !seed.paused() && !other.join("one.bin").exists());
        fs::rename(dir.join("one.away"), other.join("one.bin")).unwrap();
        session.come_back().await;
        assert!(!stands(&seed) && seed.stats().finished && seed.stats().check.is_none());
        session.come_back().await;
        assert!(!seed.away());
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }

    /// Files are known by what is in them, not by where they are: given another name,
    /// or put in another folder, by whoever has them, they are the torrent's still.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn files_given_other_names_and_a_folder_given_another_are_found_and_given_to_whoever_asks() {
        let dir = scratch("found-again");
        let (source, state) = (dir.join("seed/as it came"), dir.join("seed/state"));
        fs::create_dir_all(source.join("deep")).unwrap();
        let (first, second): (Vec<u8>, Vec<u8>) = (
            (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect(),
            (0..90_000u32).map(|i| (i % 241) as u8).collect(),
        );
        fs::write(source.join("a.bin"), &first).unwrap();
        fs::write(source.join("deep/b.bin"), &second).unwrap();
        let (file, read) =
            torrent_drive::make(&source, Making { piece_length: 32 * 1024, ..Making::default() }, |_, _| true).unwrap();
        let id = read.info_hash.id();
        let stands = |seed: &Torrent| seed.error().is_some() || seed.stats().error.is_some();
        let way = |way: &str| PathBuf::from(way);

        let session = Session::start(alone(), state.clone()).await.unwrap();
        let (seed, _) = session.add(New { unread: true, ..new(&file, &read, &source) }).await.unwrap();
        until("the files read", &session, || !seed.kept().unread).await;
        assert!(seed.stats().finished && session.named(&seed).is_empty());

        // One of them given another name, and the other put in another folder, while
        // it is stopped: started, it finds them, reads them, and has all it had.
        session.pause(&seed).await;
        fs::rename(source.join("a.bin"), source.join("The first one.bin")).unwrap();
        fs::create_dir_all(source.join("sorted")).unwrap();
        fs::rename(source.join("deep/b.bin"), source.join("sorted/b, the second.bin")).unwrap();
        session.resume(&seed).await.unwrap();
        until("the files found and read", &session, || !seed.kept().unread && seed.stats().check.is_some()).await;
        assert!(seed.stats().finished && seed.stats().downloaded == 0 && !stands(&seed), "{:?}", seed.error());
        assert_eq!(session.named(&seed), [(0, way("The first one.bin")), (1, way("sorted/b, the second.bin"))]);
        assert!(!source.join("a.bin").exists() && !source.join("deep/b.bin").exists());

        // And gives them to whoever asks, from where they are.
        let fetched = dir.join("leech/files");
        let leeching = Session::start(alone(), dir.join("leech/state")).await.unwrap();
        let from = vec![([127, 0, 0, 1], session.client().port()).into()];
        let (leech, _) = leeching.add(New { peers: from, ..new(&file, &read, &fetched) }).await.unwrap();
        until("all of it fetched", &leeching, || leech.stats().finished).await;
        leeching.close().await;
        assert!(
            fs::read(fetched.join("a.bin")).unwrap() == first
                && fs::read(fetched.join("deep/b.bin")).unwrap() == second
        );
        drop((leech, leeching));

        // Taken to another folder, they are there by the names they have.
        let moved = dir.join("seed/taken here");
        assert_eq!(session.move_to(&seed, moved.clone()).await, Ok(Vec::new()));
        assert!(moved.join("The first one.bin").exists() && moved.join("sorted/b, the second.bin").exists());
        assert!(seed.stats().finished && !source.join("The first one.bin").exists());
        let source = moved;

        // The folder given another name between one run and the next: found beside
        // where it was, with the names its files have in it, and read.
        session.close().await;
        drop((seed, session));
        let renamed = dir.join("seed/as I call it");
        fs::rename(&source, &renamed).unwrap();
        let session = Session::start(alone(), state.clone()).await.unwrap();
        let seed = session.get(&id).unwrap();
        until("the folder found and read", &session, || !seed.kept().unread && seed.stats().check.is_some()).await;
        assert!(seed.stats().finished && !stands(&seed) && !seed.away(), "{:?}", seed.error());
        assert_eq!(seed.kept().folder, renamed);
        assert_eq!(session.named(&seed).len(), 2);
        assert!(!source.exists());

        // Taken where it is not looked for, it is away, and waits: and is found when
        // it is beside where it was, by whoever looks now and then.
        session.pause(&seed).await;
        let (far, back) = (dir.join("far/away/from it"), dir.join("seed/back again"));
        fs::create_dir_all(far.parent().unwrap()).unwrap();
        fs::rename(&renamed, &far).unwrap();
        assert!(session.resume(&seed).await.unwrap_err().contains("are not where"));
        session.come_back().await;
        assert!(seed.away() && seed.kept().folder == renamed && !renamed.exists());
        fs::rename(&far, &back).unwrap();
        session.come_back().await;
        until("found again and read", &session, || !seed.kept().unread && seed.stats().check.is_some()).await;
        assert!(seed.stats().finished && !stands(&seed) && !seed.away(), "{:?}", seed.error());
        assert_eq!(seed.kept().folder, back);

        // Taken out of the list with its files, it is the files by the names they
        // have that go.
        session.remove(&seed, true).await.unwrap();
        assert!(!back.join("The first one.bin").exists() && !back.join("sorted/b, the second.bin").exists());
        session.close().await;
        drop((seed, session));

        // A torrent that is one file, among whatever else is in the folder: given
        // another name there, it is found, and is not away for its name.
        let shared = dir.join("shared");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("one.bin"), &first).unwrap();
        fs::write(shared.join("as long.bin"), vec![3u8; first.len()]).unwrap();
        let making = Making { piece_length: 32 * 1024, ..Making::default() };
        let (file, read) = torrent_drive::make(&shared.join("one.bin"), making, |_, _| true).unwrap();
        let session = Session::start(alone(), dir.join("one/state")).await.unwrap();
        let (seed, _) = session.add(New { unread: true, ..new(&file, &read, &shared) }).await.unwrap();
        until("the file read", &session, || !seed.kept().unread).await;
        session.pause(&seed).await;
        fs::rename(shared.join("one.bin"), shared.join("One, as I call it.bin")).unwrap();
        session.resume(&seed).await.unwrap();
        until("the file found and read", &session, || !seed.kept().unread && seed.stats().check.is_some()).await;
        assert!(seed.stats().finished && !stands(&seed) && !seed.away(), "{:?}", seed.error());
        assert_eq!(session.named(&seed), [(0, way("One, as I call it.bin"))]);
        session.come_back().await;
        assert!(!seed.away() && seed.kept().folder == shared);
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }

    /// What is found is the torrent's when it has been read and is what the torrent
    /// had: a folder that is like it as far as was looked, and is not it, is left as
    /// it is, and the torrent is kept where it was.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn files_that_are_like_a_torrents_and_are_not_its_own_are_left_as_they_are() {
        let dir = scratch("not-them");
        let (source, state) = (dir.join("seed/as it came"), dir.join("seed/state"));
        fs::create_dir_all(source.join("deep")).unwrap();
        let (first, second): (Vec<u8>, Vec<u8>) = (
            (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect(),
            (0..90_000u32).map(|i| (i % 241) as u8).collect(),
        );
        fs::write(source.join("a.bin"), &first).unwrap();
        fs::write(source.join("deep/b.bin"), &second).unwrap();
        let (file, read) =
            torrent_drive::make(&source, Making { piece_length: 32 * 1024, ..Making::default() }, |_, _| true).unwrap();
        let session = Session::start(alone(), state).await.unwrap();
        let (seed, _) = session.add(New { unread: true, ..new(&file, &read, &source) }).await.unwrap();
        until("the files read", &session, || !seed.kept().unread).await;

        // A file given another name while it stands stopped, and its files asked to
        // be read: looked for first, and not read as gone.
        session.pause(&seed).await;
        fs::rename(source.join("a.bin"), source.join("first.bin")).unwrap();
        session.recheck(&seed).await.unwrap();
        until("the files read again", &session, || !seed.kept().unread).await;
        assert!(seed.stats().finished && seed.paused(), "{:?}", seed.stats().have);
        assert_eq!(session.named(&seed), [(0, PathBuf::from("first.bin"))]);

        // Its folder taken far away, and beside where it was a folder with files by
        // the same names, as long, and the same at both ends: found, and read, and
        // not the torrent's. Nothing is written there, and it is kept where it was.
        let (like_it, far) = (dir.join("seed/a look-alike"), dir.join("far/away"));
        let mut nearly = first.clone();
        nearly[100_000..140_000].fill(0);
        fs::create_dir_all(like_it.join("deep")).unwrap();
        fs::write(like_it.join("first.bin"), &nearly).unwrap();
        fs::write(like_it.join("deep/b.bin"), &second).unwrap();
        fs::create_dir_all(far.parent().unwrap()).unwrap();
        fs::rename(&source, &far).unwrap();
        session.resume(&seed).await.unwrap();
        assert_eq!((seed.kept().folder, seed.kept().found_from), (like_it.clone(), Some((source.clone(), false))));
        let not_them = |seed: &Torrent| seed.stats().error.as_deref().is_some_and(torrent_drive::not_them);
        until("the files found read", &session, || not_them(&seed)).await;
        session.come_back().await;
        assert!(seed.away() && seed.kept().folder == source && seed.kept().found_from.is_none() && !seed.kept().unread);
        assert!(fs::read(like_it.join("first.bin")).unwrap() == nearly && !source.exists());
        // Nor is it found again: the torrent waits for its files.
        session.come_back().await;
        assert!(seed.away() && seed.kept().folder == source, "{:?} {:?}", seed.error(), seed.kept().folder);
        assert!(seed.kept().stood.finished, "what it had is what is written down of it still");
        // Its own, beside where it was, is.
        let back = dir.join("seed/its own again");
        fs::rename(&far, &back).unwrap();
        session.come_back().await;
        until("its own found and read", &session, || !seed.kept().unread && seed.stats().check.is_some()).await;
        assert!(
            seed.stats().finished && !seed.away() && seed.kept().folder == back && seed.kept().found_from.is_none()
        );
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }

    /// A system that stops what it will gives it no time to say goodbye in: what was
    /// written is safe at once, and a tracker that is slow to hear is not waited for.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn torrents_are_stopped_all_at_once_and_a_tracker_that_does_not_answer_is_not_waited_for() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = scratch("soon");
        // A tracker that answers each torrent once, and after that hears and says
        // nothing: as one does that is far away, when the network is going.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tracker = format!("http://{}/announce", listener.local_addr().unwrap());
        let (asked, stopped) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let hears = {
            let (asked, stopped) = (asked.clone(), stopped.clone());
            tokio::spawn(async move {
                let mut kept = Vec::new();
                loop {
                    let Ok((mut peer, _)) = listener.accept().await else { return };
                    let (mut request, mut some) = (Vec::new(), [0; 1024]);
                    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                        match peer.read(&mut some).await {
                            Ok(read) if read > 0 => request.extend_from_slice(&some[..read]),
                            _ => break,
                        }
                    }
                    if String::from_utf8_lossy(&request).contains("event=stopped") {
                        stopped.fetch_add(1, Ordering::Relaxed);
                        kept.push(peer);
                        continue;
                    }
                    asked.fetch_add(1, Ordering::Relaxed);
                    let body = "d8:intervali1800e5:peers0:e";
                    let answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                    let _ = peer.write_all(answer.as_bytes()).await;
                }
            })
        };
        let config = Config { local_trackers: true, ..alone() };
        let state = dir.join("state");
        let session = Session::start(config.clone(), state.clone()).await.unwrap();
        let mut seeds = Vec::new();
        for nth in 0..4u32 {
            let source = dir.join(format!("files/{nth}"));
            fs::create_dir_all(&source).unwrap();
            let bytes: Vec<u8> = (0..70_000u32).map(|i| (i.wrapping_mul(nth + 7) >> 3) as u8).collect();
            fs::write(source.join("a.bin"), &bytes).unwrap();
            let made = Making { piece_length: 32 * 1024, trackers: vec![vec![tracker.clone()]], ..Making::default() };
            let (file, read) = torrent_drive::make(&source, made, |_, _| true).unwrap();
            let new = New { unread: true, trackers: vec![vec![tracker.clone()]], ..new(&file, &read, &source) };
            seeds.push(session.add(new).await.unwrap().0);
        }
        until("the files read and the tracker told", &session, || {
            seeds.iter().all(|seed| !seed.kept().unread) && asked.load(Ordering::Relaxed) >= 4
        })
        .await;
        let answered = |seed: &Arc<Torrent>| {
            seed.stats()
                .trackers
                .iter()
                .any(|tracker| matches!(tracker.state, torrent_drive::TrackerState::Answered { .. }))
        };
        until("the tracker's answer heard", &session, || seeds.iter().all(answered)).await;
        // One of them is being stopped, by one who waits for its tracker to hear it,
        // when there is no more time: a tenth of a second for whoever is to be told,
        // from now. That one waits no longer either, and nor does any of the others:
        // every one of them was told, and what they had is safe.
        let stopping = {
            let (session, seed) = (session.clone(), seeds[0].clone());
            tokio::spawn(async move { session.pause(&seed).await })
        };
        until("one of them told to stop", &session, || stopped.load(Ordering::Relaxed) >= 1).await;
        let began = Instant::now();
        session.hurry(Duration::from_millis(100));
        session.close().await;
        stopping.await.unwrap();
        let took = began.elapsed();
        assert!(took < Duration::from_secs(3), "{took:?}");
        // Told all the same, each of them, by a client that is there long enough
        // after: which one that is let go of at once may not be.
        for _ in 0..1200 {
            if stopped.load(Ordering::Relaxed) >= 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(stopped.load(Ordering::Relaxed), 4, "the trackers told of the stop");
        seeds[0].kept.lock().unwrap().paused = false;
        session.save();
        drop((session, seeds));
        // And what they had is here the next time, as it was written down.
        let session = Session::start(config, state).await.unwrap();
        assert!(session.all().iter().all(|torrent| torrent.stats().finished));
        until("the trackers told of the start", &session, || asked.load(Ordering::Relaxed) >= 8).await;
        until("the trackers' answers heard", &session, || session.all().iter().all(answered)).await;
        // One after another, and waited for, they would be twenty seconds: together
        // they are as long as one.
        let began = Instant::now();
        session.close().await;
        let took = began.elapsed();
        assert!(took < Duration::from_secs(12), "{took:?}");
        hears.abort();
        fs::remove_dir_all(dir).unwrap();
    }

    /// How long a stop and a start take, with many torrents: a phone's system stops
    /// what it will, when it will, and gives it no time to speak of. Said, not held
    /// to a number: `cargo test -p torrent-engine --release -- --ignored --nocapture a_stop_and`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "a measure, and long"]
    async fn a_stop_and_a_start_of_many_torrents_are_timed() {
        let many: usize = std::env::var("MANY").ok().and_then(|many| many.parse().ok()).unwrap_or(300);
        let dir = scratch("stop-start");
        let state = dir.join("state");
        let session = Session::start(alone(), state.clone()).await.unwrap();
        let mut seeds = Vec::new();
        for nth in 0..many {
            let source = dir.join(format!("files/{nth}"));
            fs::create_dir_all(&source).unwrap();
            let bytes: Vec<u8> = (0..70_000u32).map(|i| (i.wrapping_mul(nth as u32 + 7) >> 3) as u8).collect();
            fs::write(source.join("a.bin"), &bytes).unwrap();
            let made = Making { piece_length: 32 * 1024, ..Making::default() };
            let (file, read) = torrent_drive::make(&source, made, |_, _| true).unwrap();
            let (seed, _) = session.add(New { unread: true, ..new(&file, &read, &source) }).await.unwrap();
            seeds.push(seed);
        }
        until("the files read", &session, || seeds.iter().all(|seed| !seed.kept().unread)).await;
        // A third of them stopped, as some are.
        for seed in seeds.iter().step_by(3) {
            session.pause(seed).await;
        }
        let began = Instant::now();
        session.close().await;
        let stopped = began.elapsed();
        drop((session, seeds));
        let began = Instant::now();
        let session = Session::start(alone(), state).await.unwrap();
        let started = began.elapsed();
        let here = session.all().iter().filter(|torrent| torrent.stats().finished).count();
        println!("{many} torrents: stopped in {stopped:?}, started in {started:?}, {here} whole at once");
        session.close().await;
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_is_there_of_a_torrents_files_is_told_by_one_look() {
        let dir = scratch("there");
        let (empty, full) = (dir.join("empty"), dir.join("full"));
        fs::create_dir_all(&empty).unwrap();
        fs::create_dir_all(&full).unwrap();
        fs::write(full.join("a"), b"a").unwrap();
        assert!(something_there(&full, None) && something_there(&full, Some(&full.join("a"))));
        assert!(!something_there(&empty, None) && !something_there(&dir.join("gone"), None));
        assert!(!something_there(&full, Some(&full.join("b"))) && !something_there(&full, Some(&full.join("a/b"))));
        // Files gone from a folder that is there with something in it, of one file or of a
        // folder of them; not from one with nothing in it, as where a disk was, nor from
        // one that is not there, nor of a torrent not known to be either.
        assert!(kept_in_there(&full, Some(true)) && kept_in_there(&full.join("named"), Some(false)));
        assert!(!kept_in_there(&empty, Some(true)) && !kept_in_there(&empty.join("named"), Some(false)));
        assert!(!kept_in_there(&dir.join("gone"), Some(true)) && !kept_in_there(&full, None));
        // What is kept in a folder that is not reached by name is not looked for by
        // name: whoever opens the files there says what is there, when it is asked.
        struct Says(Option<bool>);
        impl torrent_drive::Storage for Says {
            fn open(&self, _: &Path, _: bool, _: bool) -> io::Result<fs::File> {
                Err(io::ErrorKind::NotFound.into())
            }
            fn length(&self, _: &Path) -> io::Result<Option<u64>> {
                Ok(None)
            }
            fn remove(&self, _: &Path) -> io::Result<()> {
                Ok(())
            }
            fn remove_empty(&self, _: &Path) -> io::Result<()> {
                Ok(())
            }
            fn anything_at(&self, path: &Path) -> io::Result<bool> {
                let said = self.0.ok_or_else(|| io::Error::other("it cannot be looked at"))?;
                Ok(said && path != Path::new("downloads/b"))
            }
        }
        let known_as = dir.join("known as");
        let (downloads, mount) = (known_as.join("downloads"), |says| {
            torrent_drive::mount(&known_as, std::sync::Arc::new(Says(says))).unwrap();
        });
        assert!(!something_there(&downloads, None));
        mount(Some(true));
        assert!(something_there(&downloads, None) && something_there(&downloads, Some(&downloads.join("a"))));
        assert!(kept_in_there(&downloads, Some(true)) && kept_in_there(&downloads.join("named"), Some(false)));
        assert!(!something_there(&downloads, Some(&downloads.join("b"))));
        // With the card out, nothing is there; and what cannot be said is not that.
        mount(Some(false));
        assert!(!something_there(&downloads, None) && !something_there(&downloads, Some(&downloads.join("a"))));
        // Nor are its files taken for gone from it, nor of one that cannot be looked at.
        assert!(!kept_in_there(&downloads, Some(true)) && !kept_in_there(&downloads.join("named"), Some(false)));
        mount(None);
        assert!(something_there(&downloads, None) && something_there(&downloads, Some(&downloads.join("a"))));
        assert!(!kept_in_there(&downloads, Some(true)));
        assert!(torrent_drive::unmount(&known_as).unwrap() && !something_there(&downloads, None));
        // A folder that may be gone into and not listed is not one with nothing in it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&full, fs::Permissions::from_mode(0o311)).unwrap();
            assert!(something_there(&full, None) && something_there(&full, Some(&full.join("a"))));
            fs::set_permissions(&full, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_torrent_is_stopped_and_started_and_is_in_the_list_from_one_run_to_the_next() {
        let dir = scratch("list");
        // The folder is the torrent's own, and is not called what the torrent is.
        let (source, fetched) = (dir.join("seed/named"), dir.join("leech/as it is called"));
        fs::create_dir_all(source.join("deep")).unwrap();
        let (first, second): (Vec<u8>, Vec<u8>) =
            ((0..300_000u32).map(|i| (i % 251) as u8).collect(), (0..90_000u32).map(|i| (i % 241) as u8).collect());
        fs::write(source.join("a.bin"), &first).unwrap();
        fs::write(source.join("deep/b.bin"), &second).unwrap();
        let (file, read) =
            torrent_drive::make(&source, Making { piece_length: 32 * 1024, ..Making::default() }, |_, _| true).unwrap();
        let id = read.info_hash.id();

        // The files are there, from somewhere else: they are read, and it has them.
        let seeding = Session::start(alone(), dir.join("seed/state")).await.unwrap();
        let (seed, was_here) = seeding.add(New { unread: true, ..new(&file, &read, &source) }).await.unwrap();
        assert!(!was_here && seed.kept().unread);
        until("the files read", &seeding, || !seed.kept().unread).await;
        assert!(seed.stats().finished && seed.stats().downloaded == 0);
        // Added again it is the one that is here.
        let (again, was_here) = seeding.add(new(&file, &read, &dir.join("elsewhere"))).await.unwrap();
        assert!(was_here && again.order == seed.order && seeding.all().len() == 1);
        // And a file that is not the torrent that was to be added is not added: by
        // either hash, where two are said of it.
        let other = InfoHash::V1(Sha1Digest([7; 20]));
        assert!(
            leechless(&seeding, New { hash: other, ..new(&file, &read, &source) }).await.contains("another torrent's")
        );
        let from = vec![([127, 0, 0, 1], seeding.client().port()).into()];

        // Added stopped, it is in the list, and has to do with nobody: nothing
        // comes, whoever it is told of. It is looked at all the same.
        let leeching = Session::start(alone(), dir.join("leech/state")).await.unwrap();
        let (leech, _) = leeching.add(New { paused: true, ..new(&file, &read, &fetched) }).await.unwrap();
        leech.tell_of(from.clone()).await;
        assert!(leech.paused() && leech.error().is_none());
        assert_eq!((leech.stats().name.as_deref(), leech.stats().have), (Some("named"), 0));
        let files = leech.asked(async |handle| handle.files().await).await.unwrap().unwrap();
        assert_eq!(files.iter().map(|file| file.here).collect::<Vec<_>>(), vec![0, 0]);
        assert_eq!(leeching.announce(&leech, None).await, Ok(0));
        // Its trackers are kept as they are changed while it is stopped: each once,
        // in tiers, and none that is no tracker's address.
        let (one, two, three) = ("http://127.0.0.1:1/a", "http://127.0.0.1:1/b", "udp://127.0.0.1:1");
        let tier = |urls: &[&str]| urls.iter().map(|url| (*url).to_owned()).collect::<Vec<String>>();
        assert_eq!(leeching.add_trackers(&leech, vec![tier(&[one, two]), tier(&[one, three])]).await, Ok(3));
        assert!(leeching.add_trackers(&leech, vec![tier(&["nowhere"])]).await.unwrap_err().contains("not the address"));
        leeching.set_tracker_tier(&leech, two.to_owned(), 2).await.unwrap();
        assert!(leeching.set_tracker_tier(&leech, two.to_owned(), 9).await.is_err());
        assert_eq!(leeching.remove_trackers(&leech, tier(&[three, "http://127.0.0.1:1/c"])).await, Ok(1));
        assert_eq!(leech.kept().trackers, vec![tier(&[one]), tier(&[two])]);
        assert_eq!(leeching.remove_trackers(&leech, tier(&[one, two])).await, Ok(2));
        assert!(leech.kept().trackers.is_empty() && leech.stats().trackers.is_empty());
        // What is wanted of it is said while it is stopped, and is so when it runs.
        assert!(leeching.set_files(&leech, vec![torrent_drive::SKIP]).await.unwrap_err().contains("2 files"));
        leeching.set_files(&leech, vec![torrent_drive::NORMAL, torrent_drive::HIGHEST]).await.unwrap();
        assert_eq!(leech.kept().wanted, Want::Each(vec![torrent_drive::NORMAL, torrent_drive::HIGHEST]));
        // Started, it comes, straight into its folder.
        leeching.resume(&leech).await.unwrap();
        leech.tell_of(from.clone()).await;
        until("all of it", &leeching, || leech.stats().finished && leech.stats().disk_waiting == 0).await;
        assert!(
            fs::read(fetched.join("a.bin")).unwrap() == first
                && fs::read(fetched.join("deep/b.bin")).unwrap() == second
        );
        assert!(!leech.paused());
        // Taken to another folder, its files are there from then on: stopped and
        // started, it has them by what was written down.
        let (was_in, fetched) = (fetched, dir.join("leech/moved"));
        assert_eq!(leeching.move_to(&leech, fetched.clone()).await, Ok(Vec::new()));
        assert!(!was_in.join("a.bin").exists() && fs::read(fetched.join("a.bin")).unwrap() == first);
        leeching.pause(&leech).await;
        // Stopped, it is looked at and done with as before: how its files stand is
        // said, they are read again, and taken to another folder and back.
        let files = leech.asked(async |handle| handle.files().await).await.unwrap().unwrap();
        assert_eq!(files.iter().map(|file| file.here).collect::<Vec<_>>(), vec![300_000, 90_000]);
        leeching.recheck(&leech).await.unwrap();
        assert!(leech.kept().unread);
        until("the files read again", &leeching, || !leech.kept().unread).await;
        assert!(leech.paused() && leech.stats().finished && leech.stats().check.is_some());
        assert_eq!(leeching.move_to(&leech, was_in.clone()).await, Ok(Vec::new()));
        assert!(fs::read(was_in.join("deep/b.bin")).unwrap() == second && leech.kept().folder == was_in);
        assert_eq!(leeching.move_to(&leech, fetched.clone()).await, Ok(Vec::new()));
        leeching.resume(&leech).await.unwrap();
        until("what was written down", &leeching, || leech.stats().finished).await;
        assert_eq!((leech.stats().downloaded, leech.kept().folder), (0, fetched.clone()));
        // Its trackers and web seeds are changed as it runs, in the client and in
        // what is kept; and are its own in the next run.
        let web = "http://127.0.0.1:1/files/".to_owned();
        assert_eq!(leeching.add_trackers(&leech, vec![tier(&[one]), tier(&[two])]).await, Ok(2));
        leeching.set_tracker_tier(&leech, two.to_owned(), 0).await.unwrap();
        assert_eq!(leeching.add_web_seeds(&leech, vec![web.clone()]).await, Ok(1));
        assert_eq!(leeching.add_web_seeds(&leech, vec![web.clone()]).await, Ok(0));
        assert!(leeching.add_web_seeds(&leech, vec!["nowhere".to_owned()]).await.is_err());
        let listed = |stats: Stats| stats.trackers.iter().map(|it| (it.url.clone(), it.tier)).collect::<Vec<_>>();
        assert_eq!(listed(leech.stats()), vec![(one.to_owned(), 0), (two.to_owned(), 0)]);
        assert_eq!((leech.kept().trackers, leech.kept().web_seeds), (vec![tier(&[one, two])], vec![web.clone()]));
        assert_eq!(leeching.announce(&leech, Some(one.to_owned())).await, Ok(1));
        assert_eq!(leeching.remove_trackers(&leech, tier(&[one])).await, Ok(1));

        // Stopped, it is as it stood, with nobody; and so it is after another run,
        // of which the first thing is that it is not started.
        leeching.pause(&leech).await;
        let stood = leech.stats();
        assert!(leech.paused() && stood.finished && stood.peers == 0 && stood.have == stood.pieces);
        leeching.close().await;
        drop((leech, leeching));
        // With its files not where they were kept, as on a disk that is not there,
        // it is in the list and says so, as it last stood: nothing is made there,
        // and what was written down of it is not written over. It is stopped as it
        // was; and started so it waits for them, which is not to be stopped
        // ([`Session::come_back`]).
        // (Not beside where they were, where they would be found by another name.)
        let away = dir.join("leech/far/away");
        fs::create_dir_all(away.parent().unwrap()).unwrap();
        fs::rename(&fetched, &away).unwrap();
        let leeching = Session::start(alone(), dir.join("leech/state")).await.unwrap();
        let leech = leeching.get(&id).unwrap();
        assert!(leech.paused() && leech.error().unwrap().contains("are not where") && !fetched.exists());
        assert_eq!((leech.stats().finished, leech.stats().have), (true, stood.pieces));
        assert!(leeching.move_to(&leech, away.clone()).await.unwrap_err().contains("are not where"));
        assert!(leeching.resume(&leech).await.is_err() && !leech.paused() && leech.away() && !fetched.exists());
        leeching.pause(&leech).await;
        assert!(leech.paused() && leech.stats().have == stood.pieces && !fetched.exists());
        // Read as they are now, when that is asked, there are none, and it has
        // nothing; put back and read again, it has all of it. Stopped throughout.
        leeching.recheck(&leech).await.unwrap();
        until("nothing found", &leeching, || !leech.kept().unread).await;
        assert!(leech.paused() && leech.error().is_none() && leech.stats().have == 0);
        leeching.close().await;
        drop((leech, leeching));
        let _ = fs::remove_dir_all(&fetched);
        fs::rename(&away, &fetched).unwrap();
        let leeching = Session::start(alone(), dir.join("leech/state")).await.unwrap();
        let leech = leeching.get(&id).unwrap();
        leeching.recheck(&leech).await.unwrap();
        until("all of it found", &leeching, || !leech.kept().unread && leech.stats().finished).await;
        assert!(leech.paused());
        leeching.close().await;
        drop((leech, leeching));
        let leeching = Session::start(alone(), dir.join("leech/state")).await.unwrap();
        let leech = leeching.get(&id).unwrap();
        assert!(leech.paused() && leech.error().is_none() && leech.stats().trackers.is_empty());
        assert_eq!((leech.stats().finished, leech.stats().have, leech.stats().size), (true, stood.pieces, 390_000));
        assert_eq!((leech.kept().trackers, leech.kept().web_seeds), (vec![tier(&[two])], vec![web.clone()]));
        assert_eq!(leeching.remove_web_seeds(&leech, vec![web]).await, Ok(1));
        // Started, it has all of it by what was written down, with nothing read
        // and nothing fetched.
        leeching.resume(&leech).await.unwrap();
        until("what was written down", &leeching, || leech.stats().finished).await;
        assert_eq!((leech.stats().downloaded, leech.stats().trackers.len()), (0, 1));
        assert!(leech.kept().web_seeds.is_empty() && leech.stats().seeds.is_empty());

        // One that was running when the run ended is running in the next.
        seeding.close().await;
        drop((seed, again, seeding));
        let seeding = Session::start(alone(), dir.join("seed/state")).await.unwrap();
        let seed = seeding.get(&id).unwrap();
        assert!(!seed.paused() && seed.asked(async |_| ()).await.is_some() && seed.error().is_none());
        until("what was written down", &seeding, || seed.stats().finished).await;

        // Taken away with its files while it is stopped, and taken away while it
        // runs: the files are gone, the folder that was given is not, and nothing
        // of either is in the list of the next run.
        leeching.pause(&leech).await;
        assert_eq!(leeching.remove(&leech, true).await, Ok(Vec::new()));
        assert!(!fetched.join("a.bin").exists() && !fetched.join("deep").exists() && fetched.is_dir());
        assert_eq!(seeding.remove(&seed, false).await, Ok(Vec::new()));
        assert!(fs::read(source.join("a.bin")).unwrap() == first);
        // Whoever holds one that was taken away does nothing with it: it is not
        // started, and what is added after it, under a number of its own, is not
        // taken away in its place.
        let (after, _) = seeding.add(New { paused: true, ..new(&file, &read, &source) }).await.unwrap();
        assert!(after.order > seed.order);
        assert_eq!(seeding.resume(&seed).await, Err(NOT_IN_THE_LIST.to_owned()));
        assert_eq!(seeding.remove(&seed, true).await, Err(NOT_IN_THE_LIST.to_owned()));
        assert!(seeding.all().len() == 1 && fs::read(source.join("a.bin")).unwrap() == first);
        // Nor does a list do anything with a torrent of another list.
        assert_eq!(leeching.remove(&after, true).await, Err(NOT_IN_THE_LIST.to_owned()));
        assert!(fs::read(source.join("a.bin")).unwrap() == first);
        // One whose file was given and is not there is not a link's: it is not
        // started, to be asked of whoever has it.
        fs::remove_file(seeding.given(&after.hash)).unwrap();
        assert!(seeding.resume(&after).await.unwrap_err().contains("is not there"));
        assert!(after.paused() && after.error().is_some());
        assert_eq!(seeding.remove(&after, false).await, Ok(Vec::new()));
        for (session, state) in [(leeching, "leech/state"), (seeding, "seed/state")] {
            assert!(session.all().is_empty());
            session.close().await;
            drop(session);
            let kept = |folder: &str| fs::read_dir(dir.join(state).join(folder)).map(|kept| kept.count()).unwrap_or(0);
            assert_eq!((kept(GIVEN), kept(KEPT)), (0, 0), "{state}");
            assert!(Session::start(alone(), dir.join(state)).await.unwrap().all().is_empty());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_links_torrent_is_looked_at_and_is_known_when_it_is_added_after() {
        let dir = scratch("look");
        let source = dir.join("seed/files");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("a.bin"), vec![7u8; 100_000]).unwrap();
        fs::write(source.join("b.bin"), vec![9u8; 40_000]).unwrap();
        let (file, read) =
            torrent_drive::make(&source, Making { piece_length: 32 * 1024, ..Making::default() }, |_, _| true).unwrap();
        let id = read.info_hash.id();
        let seeding = Session::start(alone(), dir.join("seed/state")).await.unwrap();
        let (seed, _) = seeding.add(New { unread: true, ..new(&file, &read, &source) }).await.unwrap();
        until("the files read", &seeding, || seed.stats().finished).await;
        // Another, for one that is looked at and left at that.
        let other_source = dir.join("seed/other");
        fs::create_dir_all(&other_source).unwrap();
        fs::write(other_source.join("c.bin"), vec![5u8; 50_000]).unwrap();
        let (other_file, other_read) =
            torrent_drive::make(&other_source, Making { piece_length: 32 * 1024, ..Making::default() }, |_, _| true)
                .unwrap();
        let (other, _) =
            seeding.add(New { unread: true, ..new(&other_file, &other_read, &other_source) }).await.unwrap();
        until("the other's files read", &seeding, || other.stats().finished).await;
        let other_link = |peer: u16| {
            format!("magnet:?xt=urn:btih:{}&x.pe=127.0.0.1:{peer}", ids::to_hex(&other_read.info_hash.id()))
        };

        let state = dir.join("leech/state");
        let leeching = Session::start(alone(), state.clone()).await.unwrap();
        let count = |of: &str| fs::read_dir(state.join(of)).map(|of| of.count()).unwrap_or(0);
        let (kept, known) = (|| count(KEPT), || count(KNOWN));
        let link = |peer: u16| {
            Magnet::parse(&format!("magnet:?xt=urn:btih:{}&dn=looked&x.pe=127.0.0.1:{peer}", ids::to_hex(&id))).unwrap()
        };
        fn soon<F: Future>(looking: F) -> tokio::time::Timeout<F> {
            tokio::time::timeout(Duration::from_secs(20), looking)
        }
        // It is known by what the link says of it, which is the one hash.
        let hash = link(1).info_hash;
        // With nobody to ask, whoever waits no longer leaves nothing of it behind:
        // and it is looked at again, or added, as one never seen.
        let nobody = tokio::time::timeout(Duration::from_millis(300), leeching.look_at(&link(1))).await;
        assert!(nobody.is_err());
        until("nothing of it left", &leeching, || known() == 0 && leeching.busy.lock().unwrap().is_empty()).await;
        // Asked of one that has it, it is known: by its files, and with nothing of
        // it fetched and nothing made where files would go. It is not in the list,
        // and nothing is written down of it where the list's torrents are.
        let looked = soon(leeching.look_at(&link(seeding.client().port()))).await.unwrap().unwrap();
        let files: Vec<u64> = looked.files.iter().map(|file| file.length).collect();
        assert_eq!((looked.name.as_str(), files), ("files", vec![100_000, 40_000]));
        assert!(leeching.all().is_empty() && count(LOOKED) == 0 && kept() == 0 && known() > 0);
        // Looked at again it is known with nobody asked.
        assert!(soon(leeching.look_at(&link(1))).await.unwrap().is_ok());
        // Added after, stopped, by its hash alone: it has to do with nobody, and is
        // known all the same, by what was kept of it, which is the torrent's now.
        let by_hash = New { torrent: None, hash, paused: true, ..new(&file, &read, &dir.join("leech/files")) };
        let (leech, _) = leeching.add(by_hash.clone()).await.unwrap();
        let stats = leech.stats();
        assert_eq!((stats.described, stats.name.as_deref(), stats.size, stats.have), (true, Some("files"), 140_000, 0));
        assert!(kept() > 0 && known() == 0);
        // One that is in the list is not looked at, nor let go of.
        assert_eq!(leeching.look_at(&link(1)).await.map(drop), Err(IN_THE_LIST.to_owned()));
        let had = kept();
        leeching.let_go(hash).await.unwrap();
        assert!(kept() == had && leeching.get(&id).is_some());
        // And it comes when it is started.
        leeching.resume(&leech).await.unwrap();
        leech.tell_of(vec![([127, 0, 0, 1], seeding.client().port()).into()]).await;
        until("all of it", &leeching, || leech.stats().finished).await;
        assert_eq!(leeching.remove(&leech, true).await, Ok(Vec::new()));
        // One that was looked at and is not added is let go of, and nothing is kept.
        soon(leeching.look_at(&link(seeding.client().port()))).await.unwrap().unwrap();
        assert!(known() > 0 && kept() == 0);
        leeching.let_go(hash).await.unwrap();
        assert_eq!((known(), kept()), (0, 0));
        // What is written down of one as a torrent of the list, in a run that
        // ended before it was in the list, is not a looking's: it is known by it
        // with nobody to ask and nothing of it opened, and is not let go of. And
        // what a run left of those it looked at does not outlast it.
        soon(leeching.look_at(&link(seeding.client().port()))).await.unwrap().unwrap();
        let (leech, _) = leeching.add(by_hash).await.unwrap();
        drop(leech);
        soon(leeching.look_at(&Magnet::parse(&other_link(seeding.client().port())).unwrap())).await.unwrap().unwrap();
        assert!(known() > 0);
        leeching.close().await;
        drop(leeching);
        assert_eq!(known(), 0);
        fs::remove_file(state.join(LIST)).unwrap();
        fs::create_dir_all(state.join(KNOWN)).unwrap();
        fs::write(state.join(KNOWN).join("left"), b"of a run that did not end well").unwrap();
        let leeching = Session::start(alone(), state.clone()).await.unwrap();
        let before = kept();
        assert!(leeching.all().is_empty() && before > 0 && known() == 0);
        assert_eq!(soon(leeching.look_at(&link(1))).await.unwrap().map(|is| is.name.clone()), Ok("files".to_owned()));
        leeching.let_go(hash).await.unwrap();
        assert_eq!((kept(), known()), (before, 0));
        // A list that is closed looks at nothing more, and waits for nothing.
        let unanswered = Magnet::parse(&format!("magnet:?xt=urn:btih:{}&x.pe=127.0.0.1:1", "ab".repeat(20))).unwrap();
        let looking = tokio::spawn({
            let leeching = leeching.clone();
            async move { leeching.look_at(&unanswered).await }
        });
        until("looked at", &leeching, || !leeching.busy.lock().unwrap().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        soon(leeching.close()).await.unwrap();
        let closed = soon(looking).await.unwrap().unwrap();
        assert_eq!(closed.map(drop), Err(CLOSED.to_owned()));
        assert!(leeching.busy.lock().unwrap().is_empty());
        for session in [leeching, seeding] {
            session.close().await;
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_list_that_cannot_be_read_is_not_written_over() {
        let dir = scratch("unread");
        fs::write(dir.join(LIST), b"{\"torrents\": [{\"order\": 0").unwrap();
        assert_eq!(
            Session::start(alone(), dir.clone()).await.err().map(|e| e.kind()),
            Some(io::ErrorKind::InvalidData)
        );
        // Nor is one with a torrent in it that has no hash.
        let nameless = r#"{"torrents": [{"order": 0, "v1": null, "v2": null, "name": null, "folder": "/", "paused": true,
            "trackers": [], "web_seeds": [], "wanted": "All"}]}"#;
        fs::write(dir.join(LIST), nameless).unwrap();
        assert_eq!(
            Session::start(alone(), dir.clone()).await.err().map(|e| e.kind()),
            Some(io::ErrorKind::InvalidData)
        );
        assert_eq!(fs::read(dir.join(LIST)).unwrap(), nameless.as_bytes());
        // Nor one with a torrent in it twice, under two numbers.
        let one = |order: usize| {
            format!(
                r#"{{"order": {order}, "v1": "{}", "v2": null, "name": null, "folder": "/", "paused": true,
                "trackers": [], "web_seeds": [], "wanted": "All"}}"#,
                "ab".repeat(20)
            )
        };
        fs::write(dir.join(LIST), format!(r#"{{"torrents": [{}, {}]}}"#, one(0), one(1))).unwrap();
        assert_eq!(
            Session::start(alone(), dir.clone()).await.err().map(|e| e.kind()),
            Some(io::ErrorKind::InvalidData)
        );
        // One of them alone is a list, and the next torrent's number is past it.
        fs::write(dir.join(LIST), format!(r#"{{"torrents": [{}]}}"#, one(4))).unwrap();
        let session = Session::start(alone(), dir.clone()).await.unwrap();
        assert_eq!((session.all().len(), session.next.load(Ordering::Relaxed)), (1, 5));
        fs::remove_dir_all(dir).unwrap();
    }
}
