//! The torrents that are here, each running or stopped, and kept from one run to the next.
//!
//! The engine under this one has torrents that run, and no others: one that is stopped
//! is not in it at all, and of what was added it remembers nothing but what it wrote
//! down of each torrent's pieces. So the list is kept here: which torrents there are,
//! where each one's files go, whether it is stopped, its trackers and its web seeds,
//! and the torrent's file as it was given. A torrent of the list that is not stopped is
//! one running in the client; stopping it takes it out of the client, and starting it
//! puts it back, with what was written down of it.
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
};

use serde::{Deserialize, Serialize};
use torrent_core::{
    Sha1Digest, Sha256Digest,
    ids::{self, InfoHash},
    metainfo::{Info, Limits, Metainfo},
};
use torrent_drive::{Add, Client, Config, Folder, Handle, SpeedLimits, Start, Stats, Wanted};

/// The list, in the folder the session is given.
const LIST: &str = "list.json";
/// The folder there that the torrents' files, as they were given, are kept in; and the
/// one the engine under this keeps what it writes down in.
const GIVEN: &str = "given";
const KEPT: &str = "kept";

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
}

/// A torrent of the list.
pub(crate) struct Torrent {
    pub order: usize,
    pub hash: InfoHash,
    kept: Mutex<Kept>,
    /// It running in the client, if it is. Held to read by whoever asks something of
    /// it, and to write by whoever starts or stops it: so nobody is half way through
    /// asking when it goes.
    going: tokio::sync::RwLock<Option<Handle>>,
    /// How it stood when it was last looked at running, or was stopped.
    last: Mutex<Stats>,
    /// Why it could not be started, or taken away, the last time that was tried.
    error: Mutex<Option<String>>,
    /// It was taken out of the list: whoever holds it still does nothing with it.
    gone: AtomicBool,
    /// One saying of which files are wanted at a time.
    choosing: tokio::sync::Mutex<()>,
}

impl Torrent {
    fn of(kept: Kept) -> Option<Torrent> {
        let hash = kept.hash()?;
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
            going: tokio::sync::RwLock::new(None),
            last: Mutex::new(last),
            error: Mutex::default(),
            gone: AtomicBool::new(false),
            choosing: tokio::sync::Mutex::default(),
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

    /// Whether it is stopped, and stays so until it is started.
    pub fn paused(&self) -> bool {
        self.kept.lock().unwrap().paused
    }

    /// Why it is not running though it was to be, if that is so.
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    /// How it stands: now, of one that is running; and of one that is not, or is
    /// being started or stopped at this moment, as it last stood, with nothing
    /// coming or going.
    pub fn stats(&self) -> Stats {
        if let Ok(going) = self.going.try_read()
            && let Some(handle) = going.as_ref()
        {
            let stats = handle.stats();
            *self.last.lock().unwrap() = stats.clone();
            return stats;
        }
        still(self.last.lock().unwrap().clone())
    }

    /// It is stopped, as it stood then.
    fn stopped(&self, stats: Stats) {
        self.kept.lock().unwrap().stood = Stood::of(&stats);
        *self.last.lock().unwrap() = stats;
    }

    /// Something asked of it as it runs: nothing, of one that does not. Not what
    /// changes where its files are, which of them are wanted, or anything else that
    /// is kept of it: that is asked of the session, which writes it down.
    pub async fn running<T>(&self, ask: impl AsyncFnOnce(&Handle) -> T) -> Option<T> {
        match self.going.read().await.as_ref() {
            Some(handle) => Some(ask(handle).await),
            None => None,
        }
    }

    /// Tells it of peers, if it is running.
    pub async fn tell_of(&self, peers: Vec<SocketAddr>) {
        if let Some(handle) = self.going.read().await.as_ref() {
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
    /// The number the next torrent gets: none is given twice, whatever was taken away.
    next: AtomicUsize,
    /// One writing of the list at a time, each of the list as it is then.
    writing: Mutex<()>,
}

/// A torrent kept from being added by another while this is held.
struct Busy<'a>(&'a Mutex<HashSet<[u8; 20]>>, [u8; 20]);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

const NOT_IN_THE_LIST: &str = "the torrent is not in the list any more";

impl Session {
    /// Starts a client and puts in it the torrents of the list in `state` that are
    /// not stopped. A list that is there and cannot be read is an error, and nothing
    /// is started: it is not written over with one of fewer torrents.
    pub async fn start(config: Config, state: PathBuf) -> io::Result<Arc<Session>> {
        fs::create_dir_all(state.join(GIVEN))?;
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
            next: AtomicUsize::new(next),
            writing: Mutex::default(),
        });
        for torrent in session.all() {
            // One that cannot be started is in the list all the same, and says why.
            if !torrent.paused()
                && let Err(why) = session.go(&torrent, Vec::new()).await
            {
                tracing::warn!("{}: not started: {why}", torrent.id());
                *torrent.error.lock().unwrap() = Some(why);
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
    /// the list once that is done, and not before. One that is in the list already is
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
        let New { torrent, mut hash, mut name, trackers, web_seeds, folder, paused, wanted, peers, unread } = new;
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
                return Err("the torrent is being added or taken away at this moment".to_owned());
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
        let (paused_until_started, stood) = (true, Stood::default());
        let paused_now = paused_until_started;
        let kept =
            Kept { order, v1, v2, name, folder, paused: paused_now, trackers, web_seeds, wanted, given, unread, stood };
        let added = Arc::new(Torrent::of(kept).ok_or("a torrent is known by a hash")?);
        let started = async {
            if let Some(bytes) = torrent {
                let given = self.given(&added.hash);
                tokio::task::spawn_blocking(move || keep_whole(&given, &bytes))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| format!("the torrent's file could not be kept: {e}"))?;
            }
            if !paused {
                self.go(&added, peers).await?;
            }
            Ok(())
        };
        if let Err(why) = started.await {
            // Nothing of it stays: it was never in the list, and what was begun to
            // be written down of it goes.
            let _ = fs::remove_file(self.given(&added.hash));
            let _ = torrent_drive::forget(&self.state.join(KEPT), added.hash, None, None);
            return Err(why);
        }
        self.torrents.write().unwrap().insert(order, added.clone());
        self.save();
        Ok((added, false))
    }

    /// Stops a torrent: it is out of the client, with what was written of it made
    /// safe, and stays stopped from one run to the next until it is started.
    pub async fn pause(self: &Arc<Self>, torrent: &Arc<Torrent>) {
        let (session, torrent) = (self.clone(), torrent.clone());
        let _ = through(async move { session.pause_now(&torrent).await }).await;
    }

    async fn pause_now(&self, torrent: &Torrent) {
        let mut going = torrent.going.write().await;
        if !self.ours(torrent) {
            return;
        }
        if let Some(handle) = going.take() {
            torrent.stopped(handle.stats());
            handle.stop().await;
        }
        torrent.kept.lock().unwrap().paused = true;
        drop(going);
        self.save();
    }

    /// Starts a torrent that is stopped: it is in the client again, with what was
    /// written down of it. One that cannot be started stays stopped, and says why.
    pub async fn resume(self: &Arc<Self>, torrent: &Arc<Torrent>) -> Result<(), String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.resume_now(&torrent).await }).await?
    }

    async fn resume_now(&self, torrent: &Torrent) -> Result<(), String> {
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        let started = self.go(torrent, Vec::new()).await;
        if !torrent.gone.load(Ordering::Relaxed) {
            *torrent.error.lock().unwrap() = started.clone().err();
        }
        started?;
        self.save();
        Ok(())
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
        let mut going = torrent.going.write().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        // Nobody adds it anew before nothing is left of it as it was.
        let id = torrent.hash.id();
        self.busy.lock().unwrap().insert(id);
        let _busy = Busy(&self.busy, id);
        let taken = match going.take() {
            Some(handle) => {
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
                // It is not running now, whatever became of its files: and is not
                // started by the next run to fetch what may have been taken away.
                torrent.kept.lock().unwrap().paused = true;
                *torrent.error.lock().unwrap() = Some(why.clone());
                drop(going);
                self.save();
                return Err(why);
            }
        };
        torrent.gone.store(true, Ordering::Relaxed);
        self.torrents.write().unwrap().remove(&torrent.order);
        drop(going);
        if let Err(e) = fs::remove_file(self.given(&torrent.hash))
            && e.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!("{}: the torrent's file that was kept could not be taken away: {e}", torrent.id());
        }
        self.save();
        Ok(left)
    }

    /// Takes a running torrent's files to another folder, which is where they are
    /// kept from then on, in this run and the next: see [`Handle::move_to`]. Not of
    /// one that is stopped.
    pub async fn move_to(self: &Arc<Self>, torrent: &Arc<Torrent>, folder: PathBuf) -> Result<Vec<PathBuf>, String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.move_now(&torrent, folder).await }).await?
    }

    async fn move_now(&self, torrent: &Torrent, folder: PathBuf) -> Result<Vec<PathBuf>, String> {
        let going = torrent.going.read().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        let Some(handle) = going.as_ref() else {
            return Err("the torrent is stopped: its files are taken to another folder while it runs".to_owned());
        };
        let left = handle.move_to(folder.clone()).await?;
        torrent.kept.lock().unwrap().folder = folder;
        drop(going);
        self.save();
        Ok(left)
    }

    /// Says how much each file of a torrent is wanted, in their order in the torrent,
    /// from now on and in the next run: at once of one that is running, and when it
    /// is started of one that is not.
    pub async fn set_files(self: &Arc<Self>, torrent: &Arc<Torrent>, files: Vec<u8>) -> Result<(), String> {
        let (session, torrent) = (self.clone(), torrent.clone());
        through(async move { session.choose_now(&torrent, files).await }).await?
    }

    async fn choose_now(&self, torrent: &Torrent, files: Vec<u8>) -> Result<(), String> {
        // One saying of it at a time, from when it is said to when it is written
        // down: of two at once, what is kept is what the torrent was told last.
        let _choosing = torrent.choosing.lock().await;
        let going = torrent.going.read().await;
        if !self.ours(torrent) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        match going.as_ref() {
            Some(handle) => handle.set_files(files.clone()).await?,
            // Of one that is stopped and whose file is here, it is said of as many
            // files as it has, or of none: when it is started, what is said of
            // another number of them would be as nothing said, and all be wanted.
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
        drop(going);
        self.save();
        Ok(())
    }

    /// Looks at how each running torrent stands, and writes down what of it is kept
    /// and has changed: the name of one that peers have said what it is, and that
    /// the files of one that were to be read have been. To be called now and then.
    pub fn look(&self) {
        let mut changed = false;
        for torrent in self.all() {
            let Ok(going) = torrent.going.try_read() else { continue };
            let Some(handle) = going.as_ref() else { continue };
            let stats = handle.stats();
            let mut kept = torrent.kept.lock().unwrap();
            if stats.name.is_some() && stats.described && kept.name != stats.name {
                (kept.name, changed) = (stats.name.clone(), true);
            }
            // Read to the end: what that came to is said, and nothing of it is under way.
            if kept.unread && stats.checking.is_none() && stats.check.is_some() {
                (kept.unread, changed) = (false, true);
            }
        }
        if changed {
            self.save();
        }
    }

    /// Stops every torrent that runs, each with what was written of it made safe,
    /// and none of them stopped for the next run by it.
    pub async fn close(&self) {
        for torrent in self.all() {
            let mut going = torrent.going.write().await;
            if let Some(handle) = going.take() {
                torrent.stopped(handle.stats());
                handle.stop().await;
            }
        }
        self.save();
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

    /// Puts a torrent in the client, unless it is there, and it is not stopped from
    /// then: with its file if one was given, and otherwise by its hash, as what peers
    /// gave of it another time or to be asked of them.
    async fn go(&self, torrent: &Torrent, peers: Vec<SocketAddr>) -> Result<(), String> {
        let mut going = torrent.going.write().await;
        if torrent.gone.load(Ordering::Relaxed) {
            return Err(NOT_IN_THE_LIST.to_owned());
        }
        if going.is_some() {
            torrent.kept.lock().unwrap().paused = false;
            return Ok(());
        }
        let (kept, hash, given) = (torrent.kept(), torrent.hash, self.given(&torrent.hash));
        let was_given = kept.given;
        let info = tokio::task::spawn_blocking(move || read_given(&given, hash, was_given));
        let info = info.await.map_err(|e| e.to_string())??;
        // Files that were to be read are read before anything is fetched over them.
        // Of one whose file is here, as it runs, and not waited for: it is asked
        // below, at once. Of one that is known by its hash, by the client, when it is
        // known what it is; which is at once, and is waited for, if that was kept
        // from another time.
        let start = if kept.unread && info.is_none() { Start::Check } else { Start::Journal };
        let add = Add {
            info: info.map(Arc::new),
            info_hash: hash,
            name: kept.name,
            trackers: kept.trackers,
            dir: kept.folder,
            state: self.state.join(KEPT),
            start,
            folder: Folder::Own,
            peers,
            named_peers: Vec::new(),
            web_seeds: kept.web_seeds,
            limits: SpeedLimits::default(),
            files: kept.wanted.into(),
        };
        let handle = self.client.add(add).await.map_err(|e| e.to_string())?;
        if kept.unread
            && start == Start::Journal
            && let Err(why) = handle.recheck().await
        {
            handle.stop().await;
            return Err(why);
        }
        *going = Some(handle);
        torrent.kept.lock().unwrap().paused = false;
        Ok(())
    }

    /// Writes the list as it is now, whole or not at all. That it could not be
    /// written is said, and is no reason to undo what was done.
    fn save(&self) {
        let _writing = self.writing.lock().unwrap();
        let list = List {
            next: self.next.load(Ordering::Relaxed),
            torrents: self.all().iter().map(|torrent| torrent.kept()).collect(),
        };
        let written = serde_json::to_vec_pretty(&list)
            .map_err(io::Error::other)
            .and_then(|bytes| keep_whole(&self.state.join(LIST), &bytes));
        if let Err(e) = written {
            tracing::error!("{}: the list of torrents could not be written: {e}", self.state.display());
        }
    }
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
    Ok(Some(read.info))
}

/// Writes a file whole or not at all: beside where it goes, made safe, and moved there.
fn keep_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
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
    use std::time::Duration;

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
        }
    }

    /// Why a torrent was not added.
    async fn leechless(session: &Arc<Session>, new: New) -> String {
        session.add(new).await.map(|_| ()).unwrap_err()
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

        // Added stopped, it is in the list and not in the client: nothing comes.
        let leeching = Session::start(alone(), dir.join("leech/state")).await.unwrap();
        let (leech, _) = leeching.add(New { paused: true, ..new(&file, &read, &fetched) }).await.unwrap();
        assert!(leech.paused() && leech.running(async |_| ()).await.is_none());
        assert_eq!((leech.stats().name.as_deref(), leech.stats().have), (Some("named"), 0));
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
        assert!(leeching.move_to(&leech, was_in.clone()).await.unwrap_err().contains("stopped"));
        leeching.resume(&leech).await.unwrap();
        until("what was written down", &leeching, || leech.stats().finished).await;
        assert_eq!((leech.stats().downloaded, leech.kept().folder), (0, fetched.clone()));

        // Stopped, it is as it stood, with nobody; and so it is after another run,
        // of which the first thing is that it is not started.
        leeching.pause(&leech).await;
        let stood = leech.stats();
        assert!(leech.paused() && stood.finished && stood.peers == 0 && stood.have == stood.pieces);
        leeching.close().await;
        drop((leech, leeching));
        let leeching = Session::start(alone(), dir.join("leech/state")).await.unwrap();
        let leech = leeching.get(&id).unwrap();
        assert!(leech.paused() && leech.running(async |_| ()).await.is_none());
        assert_eq!((leech.stats().finished, leech.stats().have, leech.stats().size), (true, stood.pieces, 390_000));
        // Started, it has all of it by what was written down, with nothing read
        // and nothing fetched.
        leeching.resume(&leech).await.unwrap();
        until("what was written down", &leeching, || leech.stats().finished).await;
        assert_eq!((leech.stats().downloaded, leech.stats().check.is_none()), (0, true));

        // One that was running when the run ended is running in the next.
        seeding.close().await;
        drop((seed, again, seeding));
        let seeding = Session::start(alone(), dir.join("seed/state")).await.unwrap();
        let seed = seeding.get(&id).unwrap();
        assert!(!seed.paused() && seed.running(async |_| ()).await.is_some() && seed.error().is_none());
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
