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
    collections::BTreeMap,
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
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

    /// Something asked of it as it runs: nothing, of one that does not.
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
    /// One writing of the list at a time, each of the list as it is then.
    writing: Mutex<()>,
}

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
        let mut torrents = BTreeMap::new();
        for kept in list.torrents {
            let order = kept.order;
            let torrent = Torrent::of(kept).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("torrent {order} of the list has no hash that is one"),
                )
            })?;
            if torrents.insert(order, Arc::new(torrent)).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("two torrents of the list are number {order}"),
                ));
            }
        }
        let client = Client::start(config).await?;
        let session = Arc::new(Session { client, state, torrents: RwLock::new(torrents), writing: Mutex::default() });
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

    /// Adds a torrent to the list, and starts it unless it is added stopped. One that
    /// is in the list already is given as it is, and nothing of it is changed: the
    /// second of what this gives says so.
    pub async fn add(&self, new: New) -> Result<(Arc<Torrent>, bool), String> {
        let New { torrent, mut hash, mut name, trackers, web_seeds, folder, paused, wanted, peers, unread } = new;
        if let Some(bytes) = &torrent {
            let read =
                Metainfo::from_bytes(bytes, &Limits::default()).map_err(|e| format!("not a torrent's file: {e}"))?;
            if read.info_hash.id() != hash.id() {
                return Err("the file is another torrent's than the one that was to be added".to_owned());
            }
            (hash, name) = (read.info_hash, Some(read.info.name));
        }
        let (v1, v2) = (hash.v1().map(|v1| ids::to_hex(&v1.0)), hash.v2().map(|v2| ids::to_hex(&v2.0)));
        let added = {
            let mut torrents = self.torrents.write().unwrap();
            if let Some(here) = torrents.values().find(|here| here.hash.id() == hash.id()) {
                return Ok((here.clone(), true));
            }
            let order = torrents.keys().next_back().map_or(0, |last| last + 1);
            let stood = Stood::default();
            // Stopped until it has been started: one that could not be is not left
            // in the list as one that runs.
            let kept = Kept { order, v1, v2, name, folder, paused: true, trackers, web_seeds, wanted, unread, stood };
            let added = Arc::new(Torrent::of(kept).ok_or("a torrent is known by a hash")?);
            torrents.insert(order, added.clone());
            added
        };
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
                added.kept.lock().unwrap().paused = false;
            }
            Ok(())
        };
        if let Err(why) = started.await {
            // Nothing of it stays: not in the list, and not what was begun to be
            // written down of it.
            self.torrents.write().unwrap().remove(&added.order);
            let _ = fs::remove_file(self.given(&added.hash));
            let _ = torrent_drive::forget(&self.state.join(KEPT), added.hash, None, None);
            return Err(why);
        }
        self.save();
        Ok((added, false))
    }

    /// Stops a torrent: it is out of the client, with what was written of it made
    /// safe, and stays stopped from one run to the next until it is started.
    pub async fn pause(&self, torrent: &Torrent) {
        let mut going = torrent.going.write().await;
        if let Some(handle) = going.take() {
            let stats = handle.stats();
            handle.stop().await;
            torrent.kept.lock().unwrap().stood = Stood::of(&stats);
            *torrent.last.lock().unwrap() = stats;
        }
        torrent.kept.lock().unwrap().paused = true;
        drop(going);
        self.save();
    }

    /// Starts a torrent that is stopped: it is in the client again, with what was
    /// written down of it. One that cannot be started stays stopped, and says why.
    pub async fn resume(&self, torrent: &Torrent) -> Result<(), String> {
        let started = self.go(torrent, Vec::new()).await;
        *torrent.error.lock().unwrap() = started.clone().err();
        started?;
        torrent.kept.lock().unwrap().paused = false;
        self.save();
        Ok(())
    }

    /// Takes a torrent out of the list, with all that was kept of it, and with its
    /// files if that is asked: those it has something in. Gives the files that are
    /// there still. Where that cannot be done, it is in the list still, stopped,
    /// and says why.
    pub async fn remove(&self, torrent: &Torrent, files: bool) -> Result<Vec<PathBuf>, String> {
        let mut going = torrent.going.write().await;
        let taken = match going.take() {
            Some(handle) => handle.remove(files).await,
            None => {
                let (kept, hash, given) = (self.state.join(KEPT), torrent.hash, self.given(&torrent.hash));
                let folder = torrent.kept().folder;
                let taking = tokio::task::spawn_blocking(move || {
                    let info = read_given(&given, hash)?;
                    let files = files.then_some((folder.as_path(), Folder::Own));
                    torrent_drive::forget(&kept, hash, info.as_ref(), files).map_err(|e| e.to_string())
                });
                taking.await.unwrap_or_else(|_| Err("what is kept of it could not be gone to".to_owned()))
            }
        };
        let left = match taken {
            Ok(left) => left,
            Err(why) => {
                *torrent.error.lock().unwrap() = Some(why.clone());
                return Err(why);
            }
        };
        self.torrents.write().unwrap().remove(&torrent.order);
        drop(going);
        let _ = fs::remove_file(self.given(&torrent.hash));
        self.save();
        Ok(left)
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
                let stats = handle.stats();
                handle.stop().await;
                torrent.kept.lock().unwrap().stood = Stood::of(&stats);
                *torrent.last.lock().unwrap() = stats;
            }
        }
        self.save();
    }

    /// Where a torrent's file is kept as it was given.
    fn given(&self, hash: &InfoHash) -> PathBuf {
        self.state.join(GIVEN).join(format!("{}.torrent", ids::to_hex(&hash.id())))
    }

    /// Puts a torrent in the client, unless it is there: with its file if one was
    /// given, and otherwise by its hash, as what peers gave of it another time or
    /// to be asked of them.
    async fn go(&self, torrent: &Torrent, peers: Vec<SocketAddr>) -> Result<(), String> {
        let mut going = torrent.going.write().await;
        if going.is_some() {
            return Ok(());
        }
        let (kept, hash, given) = (torrent.kept(), torrent.hash, self.given(&torrent.hash));
        let info = tokio::task::spawn_blocking(move || read_given(&given, hash));
        let info = info.await.map_err(|e| e.to_string())??;
        let add = Add {
            info: info.map(Arc::new),
            info_hash: hash,
            name: kept.name,
            trackers: kept.trackers,
            dir: kept.folder,
            state: self.state.join(KEPT),
            start: Start::Journal,
            folder: Folder::Own,
            peers,
            named_peers: Vec::new(),
            web_seeds: kept.web_seeds,
            limits: SpeedLimits::default(),
            files: kept.wanted.into(),
        };
        let handle = self.client.add(add).await.map_err(|e| e.to_string())?;
        // Files that were to be read are read as it runs, and not waited for: it is
        // asked at once, before anything can have been fetched over them. Of one
        // that is not known yet there is nothing to read, and it stays to be.
        if kept.unread
            && handle.stats().described
            && let Err(why) = handle.recheck().await
        {
            handle.stop().await;
            return Err(why);
        }
        *going = Some(handle);
        Ok(())
    }

    /// Writes the list as it is now, whole or not at all. That it could not be
    /// written is said, and is no reason to undo what was done.
    fn save(&self) {
        let _writing = self.writing.lock().unwrap();
        let list = List { torrents: self.all().iter().map(|torrent| torrent.kept()).collect() };
        let written = serde_json::to_vec_pretty(&list)
            .map_err(io::Error::other)
            .and_then(|bytes| keep_whole(&self.state.join(LIST), &bytes));
        if let Err(e) = written {
            tracing::error!("{}: the list of torrents could not be written: {e}", self.state.display());
        }
    }
}

/// The torrent a file kept as it was given says it is, if there is one: nothing of a
/// link. One that is there and is not this torrent's file is an error.
fn read_given(given: &Path, hash: InfoHash) -> Result<Option<Info>, String> {
    let bytes = match fs::read(given) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("the torrent's file could not be read: {e}")),
    };
    let read =
        Metainfo::from_bytes(&bytes, &Limits::default()).map_err(|e| format!("the torrent's file is not one: {e}"))?;
    if read.info_hash.id() != hash.id() {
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
    let mut file = fs::File::create(&fresh)?;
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
        let from = vec![([127, 0, 0, 1], seeding.client().port()).into()];

        // Added stopped, it is in the list and not in the client: nothing comes.
        let leeching = Session::start(alone(), dir.join("leech/state")).await.unwrap();
        let (leech, _) = leeching.add(New { paused: true, ..new(&file, &read, &fetched) }).await.unwrap();
        assert!(leech.paused() && leech.running(async |_| ()).await.is_none());
        assert_eq!((leech.stats().name.as_deref(), leech.stats().have), (Some("named"), 0));
        // Started, it comes, straight into its folder.
        leeching.resume(&leech).await.unwrap();
        leech.tell_of(from.clone()).await;
        until("all of it", &leeching, || leech.stats().finished && leech.stats().disk_waiting == 0).await;
        assert!(
            fs::read(fetched.join("a.bin")).unwrap() == first
                && fs::read(fetched.join("deep/b.bin")).unwrap() == second
        );
        assert!(!leech.paused());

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
        fs::remove_dir_all(dir).unwrap();
    }
}
