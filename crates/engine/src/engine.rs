//! The engine: one BitTorrent session, the torrents in it, and the settings it runs with.

use std::{
    collections::{HashMap, HashSet},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow, bail};
use tokio::{
    io::{AsyncRead, AsyncSeek},
    sync::Notify,
};
use torrent_core::{
    bitfield::Bitfield,
    ids::{self, InfoHash},
    kept_out::KeptOut,
    magnet,
    metainfo::{Info, Limits, Metainfo},
};
use torrent_drive::{
    Config, DhtConfig, Encryption, Failure, ForwardConfig, HIGHEST, LsdConfig, NORMAL, Proxy, ROUTERS, SKIP, SpeedLimits, Tiers, TrackersBy,
    Tracker, TrackerState, Transport, WebSeedState,
};

use crate::{
    care::{Book, Care, Priority, SeedRule, seeded_enough},
    kept_out::{self, Listed},
    media,
    model::*,
    rss::{self, Feeds, Matcher},
    schedule::{self, Followed},
    session::{New, Session, Torrent, Want},
    takeover,
    settings::{Hiding, SeededThen, Settings},
    shares::{self, Capacity, Claim, InLine},
    stream::{self, StreamServer},
};

/// How long to look for a magnet link's description (its file list and hashes, which come
/// from other peers) before giving up. A torrent nobody is sharing never answers.
const DESCRIPTION_TIMEOUT: Duration = Duration::from_secs(120);

/// How often the watched folders are looked into. A file is taken when it is the same
/// at two looks in a row: one that is still being written is left to be finished.
const WATCH_EVERY: Duration = Duration::from_secs(3);

/// What is added to the name of a file from a watched folder once it has been dealt with:
/// it is not looked at again, and is there for whoever wants to know what became of it.
const WATCHED_ADDED: &str = "added";
const WATCHED_FAILED: &str = "failed";

/// How often it is looked whether a feed is due to be asked.
const FEEDS_LOOKED_EVERY: Duration = Duration::from_secs(60);

/// How long a feed has to answer, and how much of an answer is taken.
const FEED_TIMEOUT: Duration = Duration::from_secs(30);
const FEED_LARGEST: usize = 8 << 20;

/// How many things done unasked are kept to be told of, if nobody asks.
const NOTICES_KEPT: usize = 50;

/// How often order is kept: the queue looked over, the speed limits divided again.
const ROUND: Duration = Duration::from_secs(1);

/// The two ways bytes go, as indexes.
const DOWN: usize = 0;
const UP: usize = 1;

/// How often what torrents have given and how long they have seeded is written down. What
/// was counted since is lost if the engine is killed, and only then.
const COUNT_SAVED_EVERY: Duration = Duration::from_secs(30);

/// A round longer than this did not happen: the machine slept, and nothing was seeded.
const LONGEST_ROUND: Duration = Duration::from_secs(5);

/// How many of the files that lost something to a check are told by name.
const LOST_NAMES: usize = 5;

/// Stretches in a list row's piece map, and in the details panel's.
const ROW_MAP: usize = 64;
const DETAILS_MAP: usize = 480;

/// The largest .torrent file taken from an address: a list of names and hashes, a few
/// megabytes for the largest there are.
const LARGEST_TORRENT_FILE: usize = 64 << 20;

/// What this engine calls itself, to web servers.
const CLIENT_NAME: &str = concat!("BitSpring Torrent ", env!("CARGO_PKG_VERSION"));

/// The folder in the state folder the list of torrents is kept in, with all that is
/// kept of each.
const LIST: &str = "list";

/// Where the engine keeps its own files, and where downloads go until a folder is chosen.
#[derive(Debug, Clone)]
pub struct Paths {
    /// Settings, the list of torrents, resume data, the DHT's routing table.
    pub state: PathBuf,
    /// The download folder of a first start (the system's Downloads, on a computer).
    pub default_downloads: PathBuf,
}

/// A torrent whose description we have, looked at but not yet added.
struct Resolved {
    id: String,
    hash: InfoHash,
    name: String,
    /// Its files, but for the filler between them, which is nobody's to see.
    files: Vec<FileEntry>,
    /// How many files the torrent has, the filler among them.
    file_count: usize,
    /// Its folder inside the download folder: empty for a single file, which is saved as is.
    subfolder: PathBuf,
    /// Its .torrent file. Of a magnet link there is none: what the torrent is, the
    /// list of torrents has kept from when its peers said, and is the torrent's once
    /// it is added.
    torrent_file: Option<Vec<u8>>,
    trackers: Vec<Vec<String>>,
    web_seeds: Vec<String>,
    /// Peers the link names: the download starts with them.
    peers: Vec<SocketAddr>,
    /// Its peers are its trackers' affair: it is given no trackers but its own.
    private: bool,
}

/// How far the making of a torrent has got, and whether it is to go on.
#[derive(Default)]
struct Making {
    hashed: AtomicU64,
    total: AtomicU64,
    off: AtomicBool,
}

/// What a torrent has given and how long it has seeded, over every run. The session counts
/// what is given from each start of a torrent anew; here it is added up.
#[derive(Default, Clone, Copy)]
struct Count {
    uploaded: u64,
    seeded_ms: u64,
    /// The session's own count of bytes given when it was last looked at.
    seen: u64,
    /// For how long on end it has run and hardly moved, by now ([`Settings::slow`]):
    /// of this run of the engine, and nothing once it moves or stands still.
    slow_ms: u64,
    /// For how long on end it has seeded with nothing going from it to anybody, by
    /// now ([`Settings::seed_idle_minutes`]): of this run of the engine as well.
    idle_ms: u64,
}

impl Count {
    fn of(care: &Care) -> Count {
        Count { uploaded: care.uploaded, seeded_ms: care.seeded_secs * 1000, seen: 0, slow_ms: 0, idle_ms: 0 }
    }
}

impl Count {
    /// Takes in the session's count of bytes given, which starts over whenever the torrent
    /// is started: less than was last seen is a count begun anew.
    fn give(&mut self, session_count: u64) {
        self.uploaded += session_count.checked_sub(self.seen).unwrap_or(session_count);
        self.seen = session_count;
    }
}

struct Counts {
    of: HashMap<String, Count>,
    looked: Instant,
    saved: Instant,
}

/// What the last round of keeping order came to.
#[derive(Default)]
struct Order {
    /// Torrent by torrent: what it may use down and up, where a speed is being divided.
    shares: HashMap<String, [Option<u64>; 2]>,
    /// What the line seems to carry each way, for when no limit says what there is to divide.
    capacity: [Capacity; 2],
}

pub struct Engine {
    /// The state folder is this engine's alone while it runs (see [`Engine::start`]): held
    /// open and locked for as long as the engine lives.
    _owner: std::fs::File,
    session: Arc<Session>,
    /// Where what is done unasked by a call that does not wait for it is done: the
    /// runtime the engine was started in, which may not be the caller's.
    runtime: tokio::runtime::Handle,
    /// What feeds and the addresses of .torrent files are asked through.
    web: reqwest::Client,
    /// What each torrent is, once that is known: asked of it once, for what is
    /// asked of it often (its files' names, the pieces in each).
    infos: Mutex<HashMap<String, Arc<Info>>>,
    /// Each torrent's row map as it was last drawn, with how much of it was there
    /// then and what was wanted: drawn anew in a round of keeping order when that
    /// has changed, and not for each look at the list.
    maps: Mutex<HashMap<String, RowMap>>,
    /// How many times files were chosen, counted over all torrents; and of each torrent,
    /// the count at the last time its were. A map drawn of a choice before the last of
    /// its torrent is drawn again, even where it was being drawn as the choice was made.
    chosen: AtomicU64,
    choices: Mutex<HashMap<String, u64>>,
    settings_file: PathBuf,
    /// What the session was started with; network settings changed since need a restart.
    started_with: Settings,
    settings: RwLock<Settings>,
    /// One change of the settings at a time, held from reading them to saving what was made
    /// of them: two changes at once would each start from what was there before the other,
    /// and the one saved last would undo the other. See [`Engine::settings_to_change`].
    changing_settings: Mutex<()>,
    resolved: Mutex<HashMap<String, Arc<Resolved>>>,
    cancel_resolving: Notify,
    streams: Option<StreamServer>,
    /// Priorities, limits and places in the queue, torrent by torrent.
    book: Book,
    order: Mutex<Order>,
    /// Something changed that order depends on: it is kept now, not when the second is up.
    disorder: Arc<Notify>,
    /// What each torrent has given and how long it has seeded.
    counts: Mutex<Counts>,
    /// Torrents whose files are being checked because somebody asked: the queue lets the
    /// check be, whoever else is downloading.
    rechecking: Mutex<HashSet<String>>,
    /// The torrents whose files are being moved. Nothing starts, stops, checks or
    /// removes them meanwhile.
    moving: Mutex<HashSet<String>>,
    /// What was done unasked and not yet told of.
    notices: Mutex<Vec<Notice>>,
    /// What the list of those to keep out came to when it was last read.
    listed: Mutex<Listed>,
    /// Feeds of torrents and the rules that download from them, kept in `rss.json`.
    feeds: Mutex<Feeds>,
    feeds_file: PathBuf,
    /// The feeds being asked now, by address: one asking of a feed at a time.
    checking_feeds: Mutex<HashSet<String>>,
    /// The torrent that is being made of somebody's files, if one is: how far, and the
    /// way to call it off. One at a time.
    making: Mutex<Option<Arc<Making>>>,
    /// The clock that switches the sets of speed limits, as it was last looked at, and when.
    clock: Mutex<(Followed, Instant)>,
    /// One round of keeping order at a time.
    keeping: tokio::sync::Mutex<()>,
    /// One change of which files of a torrent are wanted, and how much, at a time.
    choosing: tokio::sync::Mutex<()>,
    stopped: AtomicBool,
}

/// A row's map of a torrent, and what it was drawn of.
struct RowMap {
    have: u32,
    wanted: u64,
    /// Of which choice of its files ([`Engine::chosen`]).
    choice: u64,
    map: Vec<u8>,
}

/// The hold on the settings of one who is changing them: see [`Engine::settings_to_change`].
/// Taken by reference where the settings are saved, so they are saved by nobody else.
struct ChangingSettings<'a>(#[allow(dead_code)] MutexGuard<'a, ()>);

impl Engine {
    /// Starts the session and picks up the torrents of the last run where they were left.
    /// Call it inside a Tokio runtime.
    pub async fn start(paths: Paths) -> anyhow::Result<Arc<Self>> {
        Self::start_as(paths, None::<fn(&mut Settings)>, |_| {}).await
    }

    /// [`Engine::start`], with the settings as they were left and then as `settle` has
    /// them, which is kept: for what is to hold before the first torrent of the list
    /// has to do with anybody, as who is kept out is. Those kept out by hand are
    /// `settle`'s to say here; one that is no address keeps nobody out.
    pub async fn start_having(paths: Paths, settle: impl FnOnce(&mut Settings)) -> anyhow::Result<Arc<Self>> {
        Self::start_as(paths, Some(settle), |_| {}).await
    }

    /// [`Engine::start`], with the client set up as the settings say and then as `tune`
    /// says: for trying things out where everything is on one machine.
    #[cfg(test)]
    async fn start_with(paths: Paths, tune: impl Fn(&mut Config)) -> anyhow::Result<Arc<Self>> {
        Self::start_as(paths, None::<fn(&mut Settings)>, tune).await
    }

    async fn start_as(
        paths: Paths,
        settle: Option<impl FnOnce(&mut Settings)>,
        tune: impl Fn(&mut Config),
    ) -> anyhow::Result<Arc<Self>> {
        let config = |settings: &Settings, port, kept_out: &Arc<KeptOut>| {
            let mut config = client_config(settings, &paths.state, port)?;
            config.kept_out = kept_out.clone();
            tune(&mut config);
            anyhow::Ok(config)
        };
        std::fs::create_dir_all(&paths.state).with_context(|| format!("creating {}", paths.state.display()))?;
        // One engine to a state folder: two (a second copy of an app, or two apps sharing the
        // folder, as the Tauri and the native Mac app do) would each keep a list of torrents of
        // their own and write it to the same files, the one saved last erasing the other's.
        // The lock goes with the process, however it ends.
        let lock_file = paths.state.join("engine.lock");
        let owner = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_file)
            .with_context(|| format!("opening {}", lock_file.display()))?;
        match owner.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                anyhow::bail!("another copy of BitSpring Torrent is running with {}: quit it first", paths.state.display())
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e).with_context(|| format!("locking {}", lock_file.display())),
        }
        let settings_file = paths.state.join("settings.json");
        let mut settings = Settings::load(&settings_file, &paths.default_downloads);
        if let Some(settle) = settle {
            // Kept if it changed anything: a file that could not be read, or says
            // what a later engine understands, is not written over for nothing.
            let were = settings.clone();
            settle(&mut settings);
            if settings != were {
                settings.save(&settings_file)?;
            }
        }
        // The set of speed limits the clock says holds now is the one to start with.
        let mut clock = Followed::default();
        let by_the_clock = settings.alt_schedule.on.then(|| settings.alt_schedule.holds(schedule::now().0)).and_then(|says| clock.look(says, false));
        let switched = by_the_clock.is_some_and(|second| std::mem::replace(&mut settings.alt_limits, second) != second);
        // The first start chose a port: keep it.
        if switched || !settings_file.exists() {
            settings.save(&settings_file)?;
        }

        // Those kept out are known before the first peer is met: by a list, which is
        // read now, and by hand.
        let listed = Listed::read(kept_out::file_of(settings.ip_filter.as_ref()));
        if let Some(why) = &listed.failed {
            tracing::warn!("the list of addresses to keep out: {why}");
        }
        let kept_out = Arc::new(listed.with(&settings.banned));
        let list = paths.state.join(LIST);
        let session = match Session::start(config(&settings, settings.listen_port, &kept_out)?, list.clone()).await {
            Ok(s) => s,
            // Most often the port is taken (a second copy, another client). Any free port is
            // better than no session; the status bar shows the one we got.
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                tracing::warn!("starting on port {}: {e}; trying any free port", settings.listen_port);
                Session::start(config(&settings, 0, &kept_out)?, list).await.context("starting the BitTorrent session")?
            }
            Err(e) => return Err(e).context("starting the BitTorrent session"),
        };
        // The torrents the engine before this one left are taken into the list, the first
        // time this one starts where that one ran: before anything looks at the list. With
        // how much each of their files is wanted, which that engine was told at every
        // start and this one keeps.
        let book = Book::open(paths.state.join("torrents.json"));
        let levels = |id: &str| {
            let care = book.get(id);
            care.files.keys().map(|&file| (file, file_priority(&care, file))).collect()
        };
        takeover::take_over(&session, &paths.state, levels).await;
        let web = web_client(&settings, None)?;

        // Without it everything but playing from the app still works.
        let streams = match stream::serve(session.clone()).await {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::error!("stream endpoint: {e:#}");
                None
            }
        };

        let engine = Arc::new(Self {
            _owner: owner,
            session,
            runtime: tokio::runtime::Handle::current(),
            web,
            infos: Mutex::default(),
            maps: Mutex::default(),
            chosen: AtomicU64::new(0),
            choices: Mutex::default(),
            settings_file,
            started_with: settings.clone(),
            settings: RwLock::new(settings),
            changing_settings: Mutex::default(),
            resolved: Mutex::default(),
            cancel_resolving: Notify::new(),
            streams,
            book,
            order: Mutex::default(),
            disorder: Arc::default(),
            counts: Mutex::new(Counts { of: HashMap::new(), looked: Instant::now(), saved: Instant::now() }),
            rechecking: Mutex::default(),
            moving: Mutex::default(),
            making: Mutex::default(),
            notices: Mutex::default(),
            listed: Mutex::new(listed),
            feeds: Mutex::new(Feeds::load(&paths.state.join("rss.json"))),
            feeds_file: paths.state.join("rss.json"),
            checking_feeds: Mutex::default(),
            clock: Mutex::new((clock, Instant::now())),
            keeping: tokio::sync::Mutex::default(),
            choosing: tokio::sync::Mutex::default(),
            stopped: AtomicBool::new(false),
        });

        // The list knows how much each file of a torrent is wanted, and not the order its
        // pieces were to be fetched in.
        for t in engine.all() {
            if engine.book.get(&t.id()).in_order {
                t.set_in_order(true);
                engine.session.apply_order(&t).await;
            }
        }

        // Order is kept for as long as there is an engine to keep it in.
        let (weak, disorder) = (Arc::downgrade(&engine), engine.disorder.clone());
        tokio::spawn(async move {
            loop {
                {
                    let Some(engine) = weak.upgrade() else { break };
                    if engine.stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    engine.keep_order().await;
                }
                tokio::select! {
                    _ = tokio::time::sleep(ROUND) => {}
                    _ = disorder.notified() => {}
                }
            }
        });

        // And the watched folders are looked into.
        let weak = Arc::downgrade(&engine);
        tokio::spawn(async move {
            // The files seen at the last look, as they were then, and those being dealt with.
            let mut seen: HashMap<PathBuf, (u64, Option<std::time::SystemTime>)> = HashMap::new();
            let taking: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
            loop {
                tokio::time::sleep(WATCH_EVERY).await;
                let Some(engine) = weak.upgrade() else { break };
                if engine.stopped.load(Ordering::Relaxed) {
                    break;
                }
                let mut now = HashMap::new();
                for watch in engine.settings().watch {
                    for (file, as_it_is) in watched_files(&watch.folder) {
                        // The same as it was a look ago, and nobody on it yet: it is taken.
                        if seen.get(&file) == Some(&as_it_is) && taking.lock().unwrap().insert(file.clone()) {
                            let (engine, taking, watch) = (engine.clone(), taking.clone(), watch.clone());
                            tokio::spawn(async move {
                                // One that could not be marked stays taken: it is not
                                // dealt with again at every look for as long as this runs.
                                if engine.take_watched(&file, &watch).await {
                                    taking.lock().unwrap().remove(&file);
                                }
                            });
                        } else {
                            now.insert(file, as_it_is);
                        }
                    }
                }
                seen = now;
            }
        });

        // And the feeds are asked, each when it is due.
        let weak = Arc::downgrade(&engine);
        tokio::spawn(async move {
            loop {
                {
                    let Some(engine) = weak.upgrade() else { break };
                    if engine.stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    let now = unix_now();
                    let due: Vec<String> = {
                        let feeds = engine.feeds.lock().unwrap();
                        let every = u64::from(feeds.every_minutes.max(1)) * 60;
                        feeds.feeds.iter().filter(|f| f.checked_at.is_none_or(|at| now.saturating_sub(at) >= every)).map(|f| f.url.clone()).collect()
                    };
                    for url in due {
                        engine.check_feed(&url).await;
                    }
                }
                tokio::time::sleep(FEEDS_LOOKED_EVERY).await;
            }
        });

        Ok(engine)
    }

    /// Adds what a file in a watched folder holds, and marks the file as dealt with by
    /// adding to its name: it is not removed, being somebody's file. Says whether it
    /// could be marked.
    async fn take_watched(&self, file: &Path, watch: &WatchFolder) -> bool {
        let shown = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let options = || AddOptions { category: watch.category.clone(), ..Default::default() };
        let added = async {
            let mut names = Vec::new();
            if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("magnet")) {
                let links = tokio::fs::read_to_string(file).await.context("reading the file")?;
                for link in links.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    let outcome = self.add(AddSource::Link(link.to_owned()), options()).await?;
                    names.push(self.torrent(&outcome.id).map_or(outcome.id, |t| name_of(&t)));
                }
                anyhow::ensure!(!names.is_empty(), "there is no link in it");
            } else {
                let bytes = tokio::fs::read(file).await.context("reading the file")?;
                let outcome = self.add(AddSource::File(bytes), options()).await?;
                names.push(self.torrent(&outcome.id).map_or(outcome.id, |t| name_of(&t)));
            }
            anyhow::Ok(names)
        }
        .await;
        let (mark, notices) = match added {
            Ok(names) => {
                tracing::info!("{}: added from a watched folder", file.display());
                (WATCHED_ADDED, names.into_iter().map(|name| Notice::WatchAdded { file: shown.clone(), name }).collect::<Vec<_>>())
            }
            // One that is in the list already is as good as added.
            Err(e) if format!("{e:#}").contains("already in the list") => (WATCHED_ADDED, Vec::new()),
            Err(e) => {
                tracing::warn!("{}: not added from a watched folder: {e:#}", file.display());
                (WATCHED_FAILED, vec![Notice::WatchFailed { file: shown.clone(), why: format!("{e:#}") }])
            }
        };
        let mut marked = file.as_os_str().to_owned();
        marked.push(format!(".{mark}"));
        let renamed = tokio::fs::rename(file, &marked).await;
        if let Err(e) = &renamed {
            tracing::warn!("{}: could not be marked as {mark}: {e}", file.display());
        }
        self.notify(notices);
        renamed.is_ok()
    }

    /// Keeps things done unasked to be told of: the latest of them, if nobody asks.
    fn notify(&self, notices: impl IntoIterator<Item = Notice>) {
        let mut kept = self.notices.lock().unwrap();
        kept.extend(notices);
        let over = kept.len().saturating_sub(NOTICES_KEPT);
        kept.drain(..over);
    }

    /// What the engine did unasked since this was last asked: each thing is told once.
    pub fn take_notices(&self) -> Vec<Notice> {
        std::mem::take(&mut *self.notices.lock().unwrap())
    }

    // ---------------------------------------------------------------- feeds

    /// The feeds with their entries, and the rules.
    pub fn feeds(&self) -> FeedsView {
        let checking = self.checking_feeds.lock().unwrap().iter().cloned().collect();
        self.feeds.lock().unwrap().view(checking)
    }

    /// Changes what is kept of feeds and saves it.
    fn change_feeds<T>(&self, change: impl FnOnce(&mut Feeds) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let mut feeds = self.feeds.lock().unwrap();
        let mut changed = feeds.clone();
        let out = change(&mut changed)?;
        changed.save(&self.feeds_file)?;
        *feeds = changed;
        Ok(out)
    }

    /// Adds a feed by its address and asks it at once. A feed that does not answer, or
    /// answers with something that is not a feed, is kept with what went wrong: it may be
    /// down for now.
    pub async fn add_feed(self: &Arc<Self>, url: &str) -> anyhow::Result<()> {
        let url = url.trim();
        let parsed = url::Url::parse(url).with_context(|| format!("not an address: {url}"))?;
        anyhow::ensure!(matches!(parsed.scheme(), "http" | "https"), "a feed is an http or https address: {url}");
        self.change_feeds(|feeds| {
            anyhow::ensure!(!feeds.feeds.iter().any(|f| f.url == url), "this feed is in the list already");
            feeds.feeds.push(Feed { url: url.to_owned(), name: parsed.host_str().unwrap_or(url).to_owned(), named: false, items: Vec::new(), checked_at: None, error: None });
            Ok(())
        })?;
        self.check_feed(url).await;
        Ok(())
    }

    pub fn remove_feed(&self, url: &str) -> anyhow::Result<()> {
        self.change_feeds(|feeds| {
            let before = feeds.feeds.len();
            feeds.feeds.retain(|f| f.url != url);
            anyhow::ensure!(feeds.feeds.len() < before, "no such feed");
            Ok(())
        })
    }

    /// Gives a feed a name of one's own, or (`None`) the feed's own title back, which comes
    /// the next time it is asked.
    pub fn rename_feed(&self, url: &str, name: Option<&str>) -> anyhow::Result<()> {
        let name = name.map(str::trim).filter(|n| !n.is_empty());
        self.change_feeds(|feeds| {
            let feed = feeds.feeds.iter_mut().find(|f| f.url == url).context("no such feed")?;
            feed.named = name.is_some();
            if let Some(name) = name {
                feed.name = name.to_owned();
            }
            Ok(())
        })
    }

    /// Asks one feed now, or all of them (`None`), whether they are due or not.
    pub async fn refresh_feeds(self: &Arc<Self>, url: Option<&str>) {
        let urls: Vec<String> = match url {
            Some(url) => vec![url.to_owned()],
            None => self.feeds.lock().unwrap().feeds.iter().map(|f| f.url.clone()).collect(),
        };
        let mut checks = tokio::task::JoinSet::new();
        for url in urls {
            let engine = self.clone();
            checks.spawn(async move { engine.check_feed(&url).await });
        }
        checks.join_all().await;
    }

    /// Marks entries as looked at: these of one feed, all of one feed (`ids` empty), or all
    /// of every feed (`url` too `None`).
    pub fn mark_read(&self, url: Option<&str>, ids: &[String]) -> anyhow::Result<()> {
        self.change_feeds(|feeds| {
            for feed in feeds.feeds.iter_mut().filter(|f| url.is_none_or(|u| f.url == u)) {
                for item in feed.items.iter_mut().filter(|i| ids.is_empty() || ids.contains(&i.id)) {
                    item.read = true;
                }
            }
            Ok(())
        })
    }

    /// Notes that an entry was added by hand: it is shown as added, and is read.
    pub fn feed_item_added(&self, url: &str, id: &str) -> anyhow::Result<()> {
        self.change_feeds(|feeds| {
            let item = feeds.feeds.iter_mut().find(|f| f.url == url).and_then(|f| f.items.iter_mut().find(|i| i.id == id)).context("no such entry")?;
            item.added = true;
            item.read = true;
            Ok(())
        })
    }

    /// How often feeds are asked, in minutes, and whether rules download anything.
    pub fn set_feed_options(&self, every_minutes: u32, auto: bool) -> anyhow::Result<()> {
        anyhow::ensure!((1..=7 * 24 * 60).contains(&every_minutes), "feeds are asked every minute at most, and once a week at least");
        self.change_feeds(|feeds| {
            feeds.every_minutes = every_minutes;
            feeds.auto = auto;
            Ok(())
        })
    }

    /// Makes a rule, or changes the one called `was`. A rule that is changed keeps when it
    /// was made, so it does not take what came before it, and the episodes it has had.
    pub fn save_rule(&self, mut rule: FeedRule, was: Option<&str>) -> anyhow::Result<()> {
        rule.name = label(&rule.name)?;
        Matcher::new(&rule)?;
        if let Some(folder) = &rule.folder {
            anyhow::ensure!(folder.is_absolute(), "not a folder: {}", folder.display());
        }
        if let Some(category) = &rule.category {
            rule.category = Some(label(category)?);
        }
        self.change_feeds(|feeds| {
            let at = was.and_then(|was| feeds.rules.iter().position(|r| r.name == was));
            if feeds.rules.iter().enumerate().any(|(n, r)| r.name == rule.name && Some(n) != at) {
                bail!("there is a rule called \"{}\" already", rule.name);
            }
            match at {
                Some(n) => {
                    let old = &feeds.rules[n];
                    rule.made_at = old.made_at;
                    rule.episodes = old.episodes.clone();
                    feeds.rules[n] = rule;
                }
                None => {
                    rule.made_at = unix_now();
                    rule.episodes.clear();
                    feeds.rules.push(rule);
                }
            }
            Ok(())
        })
    }

    pub fn remove_rule(&self, name: &str) -> anyhow::Result<()> {
        self.change_feeds(|feeds| {
            let before = feeds.rules.len();
            feeds.rules.retain(|r| r.name != name);
            anyhow::ensure!(feeds.rules.len() < before, "no such rule");
            Ok(())
        })
    }

    /// The entries of the feeds now that a rule matches, newest first: what it would have
    /// downloaded, had it been there when they came.
    pub fn match_rule(&self, rule: &FeedRule) -> anyhow::Result<Vec<RuleMatch>> {
        let matcher = Matcher::new(rule)?;
        let feeds = self.feeds.lock().unwrap();
        let mut found: Vec<(u64, RuleMatch)> = Vec::new();
        for feed in feeds.feeds.iter().filter(|f| rss::rule_looks_at(rule, &f.url)) {
            for item in feed.items.iter().filter(|i| matcher.matches(&i.title)) {
                let episode = rule.once_per_episode.then(|| rss::episode(&item.title)).flatten();
                let had = episode.as_ref().is_some_and(|e| rule.episodes.contains(e));
                found.push((item.published.unwrap_or(item.seen_at), RuleMatch { feed: feed.url.clone(), id: item.id.clone(), title: item.title.clone(), episode, had }));
            }
        }
        found.sort_by_key(|f| std::cmp::Reverse(f.0));
        Ok(found.into_iter().map(|(_, m)| m).collect())
    }

    /// Asks a feed for what it has now, keeps that, and has the rules download what is new
    /// and theirs. A feed being asked already is not asked twice.
    async fn check_feed(self: &Arc<Self>, url: &str) {
        if !self.checking_feeds.lock().unwrap().insert(url.to_owned()) {
            return;
        }
        let answer = self.fetch_feed(url).await;
        let now = unix_now();
        let mut downloads = Vec::new();
        let saved = self.change_feeds(|feeds| {
            let auto = feeds.auto;
            let Some(feed) = feeds.feeds.iter_mut().find(|f| f.url == url) else { return Ok(()) };
            let new = match answer {
                Ok(parsed) => rss::merge(feed, parsed, now),
                Err(e) => {
                    tracing::info!("feed {}: {e:#}", rss::shown(url));
                    feed.checked_at = Some(now);
                    feed.error = Some(format!("{e:#}"));
                    return Ok(());
                }
            };
            if !auto || new.is_empty() {
                return Ok(());
            }
            let items: Vec<FeedItem> = feed.items.iter().filter(|i| new.contains(&i.id)).cloned().collect();
            for rule in feeds.rules.iter_mut().filter(|r| r.on && rss::rule_looks_at(r, url)) {
                let Ok(matcher) = Matcher::new(rule) else { continue };
                // The feed's order is newest first: the episodes are taken oldest first.
                for item in items.iter().rev() {
                    let Some(torrent) = item.torrent.clone() else { continue };
                    let taken = |d: &FeedDownload| d.releases.iter().any(|(id, ..)| *id == item.id);
                    if item.seen_at < rule.made_at || !matcher.matches(&item.title) || downloads.iter().any(taken) {
                        continue;
                    }
                    let release = (item.id.clone(), item.title.clone(), torrent);
                    let episode = rule.once_per_episode.then(|| rss::episode(&item.title)).flatten();
                    if let Some(episode) = &episode {
                        // Another release of an episode taken in this same asking: the one
                        // to try if that one cannot be added.
                        if let Some(d) = downloads.iter_mut().find(|d| d.rule.name == rule.name && d.episode.as_ref() == Some(episode)) {
                            d.releases.push(release);
                            continue;
                        }
                        if rule.episodes.contains(episode) {
                            continue;
                        }
                        // Written down now, before it is added: it is not taken twice.
                        rule.episodes.push(episode.clone());
                    }
                    downloads.push(FeedDownload { rule: rule.clone(), releases: vec![release], episode });
                }
            }
            Ok(())
        });
        if let Err(e) = saved {
            tracing::warn!("keeping what feed {} said: {e:#}", rss::shown(url));
        }
        self.checking_feeds.lock().unwrap().remove(url);

        for FeedDownload { rule, releases, episode } in downloads {
            let (engine, url) = (self.clone(), url.to_owned());
            tokio::spawn(async move {
                let options = || AddOptions { category: rule.category.clone(), folder: rss::rule_folder(&rule), paused: rule.paused, ..Default::default() };
                // The releases of an episode one after another, until one is added.
                let mut notices = Vec::new();
                let mut had = false;
                for (id, title, torrent) in releases {
                    let added = engine.add(AddSource::Link(torrent.clone()), options()).await;
                    let failed = match &added {
                        Ok(_) => None,
                        // One that is in the list already is as good as added.
                        Err(e) if format!("{e:#}").contains("already in the list") => None,
                        // What went wrong may name the torrent's address, key and all.
                        Err(e) => Some(format!("{e:#}").replace(&torrent, &rss::shown(&torrent))),
                    };
                    match &failed {
                        None => tracing::info!("rule \"{}\" added \"{title}\" from {}", rule.name, rss::shown(&url)),
                        Some(why) => tracing::warn!("rule \"{}\" could not add \"{title}\" from {}: {why}", rule.name, rss::shown(&url)),
                    }
                    if let Some(why) = failed {
                        notices.push(Notice::FeedFailed { rule: rule.name.clone(), title, why });
                        continue;
                    }
                    let kept = engine.change_feeds(|feeds| {
                        if let Some(item) = feeds.feeds.iter_mut().find(|f| f.url == url).and_then(|f| f.items.iter_mut().find(|i| i.id == id)) {
                            item.added = true;
                        }
                        Ok(())
                    });
                    if let Err(e) = kept {
                        tracing::warn!("keeping what rule \"{}\" did: {e:#}", rule.name);
                    }
                    if added.is_ok_and(|o| !o.already_present) {
                        notices.push(Notice::FeedAdded { rule: rule.name.clone(), title });
                    }
                    had = true;
                    break;
                }
                // An episode not had after all may come in a release yet to come.
                if !had
                    && let Some(episode) = &episode
                    && let Err(e) = engine.change_feeds(|feeds| {
                        if let Some(r) = feeds.rules.iter_mut().find(|r| r.name == rule.name) {
                            r.episodes.retain(|e| e != episode);
                        }
                        Ok(())
                    })
                {
                    tracing::warn!("keeping what rule \"{}\" did: {e:#}", rule.name);
                }
                engine.notify(notices);
            });
        }
    }

    /// What a feed has now, read.
    async fn fetch_feed(&self, url: &str) -> anyhow::Result<rss::Parsed> {
        let response = self.web()?.get(url).timeout(FEED_TIMEOUT).send().await.map_err(|e| e.without_url()).context("asking the feed")?;
        anyhow::ensure!(response.status().is_success(), "the server answered {}", response.status());
        anyhow::ensure!(response.content_length().is_none_or(|n| n as usize <= FEED_LARGEST), "the feed is larger than {} MiB", FEED_LARGEST >> 20);
        // Read a piece at a time and given up on as soon as it is too large: a server that
        // says nothing of its answer's length, or says less than it sends, is not believed.
        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url()).context("reading the feed")? {
            anyhow::ensure!(bytes.len() + chunk.len() <= FEED_LARGEST, "the feed is larger than {} MiB", FEED_LARGEST >> 20);
            bytes.extend_from_slice(&chunk);
        }
        rss::parse(&bytes)
    }

    /// Stops the session, writing resume data. The engine is of no use after it.
    pub async fn shutdown(&self) {
        self.shutdown_within().await;
    }

    /// What can wait is done together, this long from one time to the next; or, with
    /// none, each thing when it is due, as it is unless this is said. For a phone that
    /// is not on a charger, or has the app out of sight: its radio is awake for some
    /// seconds after anything is sent, and what is said in one breath wakes it once.
    /// What a torrent that is still fetching does waits for nothing
    /// ([`torrent_drive::Client::spare`]).
    pub fn spare(&self, every: Option<Duration>) {
        self.session.spare(every);
    }

    /// [`Engine::shutdown`], by one that has no time to speak of: a phone's system stops
    /// what it will when it will. What was written is made safe and written down as ever;
    /// trackers and the router are told, and waited for no longer than this from now,
    /// by this or by whatever is stopping a torrent already.
    pub async fn shutdown_soon(&self, within: Duration) {
        self.session.hurry(within);
        self.shutdown_within().await;
    }

    async fn shutdown_within(&self) {
        // First, so nothing is started or stopped by the queue on the way out.
        self.stopped.store(true, Ordering::Relaxed);
        // A move under way is called off: what was moved is put back, and files that
        // were being copied are where they were.
        let moving: Vec<String> = self.moving.lock().unwrap().iter().cloned().collect();
        for id in moving {
            if let Ok(t) = self.torrent(&id) {
                t.asked(async |h| h.give_up_move().await).await;
            }
        }
        let _round = self.keeping.lock().await;
        self.count(true);
        self.session.close().await;
    }

    // ---------------------------------------------------------------- reading

    pub fn snapshot(&self) -> Snapshot {
        let all = self.all();
        let (stats, counted): (Vec<torrent_drive::Stats>, Vec<(u64, u64)>) = all.iter().map(|t| t.stats_counted()).unzip();
        let mut torrents: Vec<TorrentSummary> = all.iter().zip(&stats).map(|(t, stats)| self.summarize(t, stats)).collect();
        torrents.sort_by_key(|t| t.order);

        let client = self.session.client();
        let settings = self.settings.read().unwrap();
        let [download_limit, upload_limit] = settings.speed_limits();
        let (minute, second) = schedule::now();
        let alt_switch_at = settings.alt_schedule.next_switch(minute, settings.alt_limits).map(|minutes| {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            now - u64::from(second) + u64::from(minutes) * 60
        });
        let feeds_unread = self.feeds.lock().unwrap().feeds.iter().flat_map(|f| &f.items).filter(|i| !i.read).count();
        let listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        let own_addresses: Vec<OwnAddress> = client
            .own_addresses()
            .into_iter()
            .map(|a| OwnAddress {
                ip: a.ip.to_string(),
                router: a.router,
                tracker: a.tracker,
                peers: a.peers,
                itself: a.itself,
                inner: !a.outer(),
            })
            .collect();
        // What the torrents have done in this run, however often they were stopped: of one
        // that was taken out of the list, nothing any more.
        let sum = |of: fn(&torrent_drive::Stats) -> u64| stats.iter().map(of).sum::<u64>();
        let (downloaded, uploaded) = counted.iter().fold((0, 0), |(d, u), (td, tu)| (d + td, u + tu));
        Snapshot {
            feeds_unread,
            categories: settings.categories.clone(),
            torrents,
            session: SessionSummary {
                download_speed: sum(|s| s.down_rate as u64),
                upload_speed: sum(|s| s.up_rate as u64),
                downloaded_bytes: downloaded,
                uploaded_bytes: uploaded,
                peers_connected: sum(|s| s.peers as u64) as u32,
                listen_port: Some(client.port()),
                dht_nodes: client.dht_nodes(),
                download_limit,
                upload_limit,
                alt_limits: settings.alt_limits,
                other_download_limit: if settings.alt_limits { settings.download_limit } else { settings.alt_download_limit },
                other_upload_limit: if settings.alt_limits { settings.upload_limit } else { settings.alt_upload_limit },
                alt_switch_at,
                active_downloads: settings.active_downloads,
                own_addresses: own_addresses.clone(),
                peers_passed_over: client.peers_passed_over(),
                provider_nat: client.router_hides_its_address() || own_addresses.iter().any(|a| a.router && a.inner),
                network_away: client.only_by_there() == Some(false),
                kept_out: client.kept_out().ranges(),
                ip_filter_failed: listed.failed.clone(),
                ip_filter_lines_unread: listed.lines_unread,
            },
        }
    }

    /// Bytes per second, down and up, over all torrents. Costs nothing next to `snapshot`:
    /// for what shows a speed and no list.
    pub fn speeds(&self) -> (u64, u64) {
        self.all().iter().map(|t| t.stats()).fold((0, 0), |(down, up), s| (down + s.down_rate as u64, up + s.up_rate as u64))
    }

    pub async fn details(&self, id: &str) -> anyhow::Result<TorrentDetails> {
        let torrent = self.torrent(id)?;
        let stats = torrent.stats();
        let summary = self.summarize(&torrent, &stats);
        let kept = torrent.kept();
        let care = self.book.get(id);
        let info = self.info_of(&torrent).await;
        // How much of each file is here, and how much each is wanted: known of one that is
        // in the client and is known to be what it is.
        let states = torrent.asked(async |h| h.files().await.ok()).await.flatten();
        let as_kept = wanted_files(&kept.wanted, info.as_ref().map_or(0, |info| info.files.len()));
        let wanted = |index: usize| match &states {
            Some(states) => states.get(index).is_none_or(|s| s.priority != SKIP),
            None => as_kept.get(index).copied().unwrap_or(true),
        };
        // By the name each has now, of those whoever has them gave another: where it is.
        let named: HashMap<usize, PathBuf> = self.session.named(&torrent).into_iter().collect();
        let files: Vec<FileEntry> = info
            .iter()
            .flat_map(|info| info.files.iter().enumerate())
            .filter(|(_, f)| !f.padding)
            .map(|(index, f)| {
                let path = path_now(&named, index, &f.path);
                FileEntry {
                    index,
                    kind: media::kind(&path),
                    path,
                    length: f.length,
                    progress_bytes: states.as_ref().and_then(|s| s.get(index)).map_or(0, |s| s.here),
                    included: wanted(index),
                    priority: care.files.get(&index).copied().unwrap_or_default(),
                }
            })
            .collect();

        let paused = torrent.paused();
        let trackers = tracker_rows(&kept.trackers, &stats.trackers, paused);
        let web_seeds = stats.seeds.iter().map(|(url, state)| web_seed_entry(url, *state)).collect();

        // Peers are known only while the torrent is running.
        let mut peers: Vec<PeerEntry> = torrent
            .asked(async |h| h.peers().await.unwrap_or_default())
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|p| PeerEntry {
                address: p.addr.to_string(),
                client: p.client.or_else(|| p.view.as_ref().and_then(|v| v.client.clone())),
                connection: Some(if p.utp { "utp" } else { "tcp" }.to_owned()),
                downloaded_bytes: p.view.as_ref().map_or(0, |v| v.downloaded),
                uploaded_bytes: p.view.as_ref().map_or(0, |v| v.uploaded),
            })
            .collect();
        peers.sort_by(|a, b| b.downloaded_bytes.cmp(&a.downloaded_bytes).then_with(|| a.address.cmp(&b.address)));

        let chosen = info.as_ref().and_then(|info| chosen_pieces(info, &kept.wanted));
        let pieces = match summary.state {
            // Everything there, which is the common case: it costs nothing. Of the whole
            // torrent that is everything only with every file chosen.
            TorrentState::Seeding | TorrentState::Completed if chosen.is_none() => vec![255; DETAILS_MAP],
            TorrentState::Checking => Vec::new(),
            _ => match torrent.asked(async |h| h.have().await.ok()).await.flatten() {
                Some(have) => stretch_fill(have.len() as usize, DETAILS_MAP, |i| have.get(i as u32)),
                None => Vec::new(),
            },
        };
        Ok(TorrentDetails {
            play_file: media::pick_playable_file(&files),
            pieces,
            pieces_chosen: chosen.map(|chosen| chosen_stretches(&chosen, DETAILS_MAP)).unwrap_or_default(),
            summary,
            files,
            trackers,
            web_seeds,
            private: info.as_ref().is_some_and(|info| info.private),
            peers,
            total_pieces: info.as_ref().map_or(0, |info| info.piece_count()),
            piece_length: info.as_ref().map_or(0, |info| info.piece_length),
        })
    }

    // ---------------------------------------------------------------- adding

    /// Looks at a torrent without adding it: its name, size and files, for the "add" dialog.
    /// For a magnet link this waits for the description to come from the network.
    pub async fn preview(&self, source: AddSource) -> anyhow::Result<Preview> {
        let r = self.resolve(source).await?;
        let folder = self.settings().download_folder.join(&r.subfolder);
        let skipped = skipped(&self.settings().skipped_names, &r.files);
        Ok(Preview {
            existing_files: existing(&folder, &r.files),
            id: r.id.clone(),
            name: r.name.clone(),
            total_bytes: r.files.iter().map(|f| f.length).sum(),
            play_file: media::pick_playable_file(&r.files),
            files: r.files.iter().map(|f| FileEntry { included: !skipped.contains(&f.index), ..f.clone() }).collect(),
            output_folder: folder.to_string_lossy().into_owned(),
        })
    }

    /// Which files of a torrent that is being looked at are already in the folder it would
    /// be saved into (`folder`, or the default one), by index. Adding it there continues
    /// them, which is what one wants of a download left half done, and is the end of a file
    /// of one's own that happens to have the same name: so it is asked about first.
    pub fn existing_files(&self, previewed: &str, folder: Option<&str>) -> anyhow::Result<Vec<usize>> {
        let r = self.resolved.lock().unwrap().get(previewed).cloned().context("this torrent is no longer open in the add dialog")?;
        let base = folder.map(PathBuf::from).unwrap_or_else(|| self.settings().download_folder.clone());
        Ok(existing(&base.join(&r.subfolder), &r.files))
    }

    /// Gives up on every [`Engine::preview`] and [`Engine::add`] still waiting for a magnet
    /// link's description (the dialog was closed).
    pub fn cancel_pending(&self) {
        self.cancel_resolving.notify_waiters();
    }

    /// Adds a torrent and, unless asked otherwise, starts it. Returns its id.
    pub async fn add(&self, source: AddSource, options: AddOptions) -> anyhow::Result<AddOutcome> {
        let r = self.resolve(source).await?;
        let category = options.category.as_deref().map(label).transpose()?;
        let chosen_folder = options.folder.as_deref().map(PathBuf::from);
        let base = options.folder.map(PathBuf::from).unwrap_or_else(|| {
            let settings = self.settings.read().unwrap();
            // A category with a folder of its own is where its torrents go.
            let of_category = category.as_ref().and_then(|name| settings.categories.iter().find(|c| c.name == *name)?.folder.clone());
            of_category.unwrap_or_else(|| settings.download_folder.clone())
        });
        let folder = base.join(&r.subfolder);
        // Where the folder is not reached by name, whoever opens the files there now is
        // who opens them when the torrent is added: what is looked at is what is added to.
        let _held = torrent_drive::hold_storage(&folder);
        // Files of the torrent's names that are there already would be written over wherever
        // they differ from it. That is right for a download left half done and wrong for
        // anything else, and only the person knows which it is.
        let there = existing(&folder, &r.files);
        if !there.is_empty() && !options.over_existing {
            bail!(
                "{} of this torrent's {} files are already in {}; adding it there continues them, writing over what differs",
                there.len(),
                r.files.len(),
                folder.display()
            );
        }
        // With nothing said of which files are wanted, all but those that are not
        // fetched unless asked for, by their names.
        let skipped = skipped(&self.settings().skipped_names, &r.files);
        let unsaid = (!skipped.is_empty()).then(|| r.files.iter().map(|f| f.index).filter(|f| !skipped.contains(f)).collect());
        let wanted = match options.only_files.or(unsaid) {
            None => Want::All,
            Some(only) => {
                if let Some(f) = only.iter().find(|&&f| f >= r.file_count) {
                    bail!("no file {f} in the torrent");
                }
                Want::Each(chosen_files(r.file_count, only).into_iter().map(|c| if c { NORMAL } else { SKIP }).collect())
            }
        };
        let new = New {
            torrent: r.torrent_file.clone(),
            hash: r.hash,
            name: Some(r.name.clone()),
            trackers: with_those_for_new(&r.trackers, &self.settings().trackers_for_new, r.private),
            web_seeds: r.web_seeds.clone(),
            folder,
            paused: options.paused,
            wanted,
            peers: r.peers.clone(),
            // What is there is read before anything is fetched over it.
            unread: !there.is_empty(),
            stood: None,
            named_before: false,
        };
        let (t, already_present) = self.session.add(new).await.map_err(|why| anyhow!(why)).context("adding the torrent")?;
        self.resolved.lock().unwrap().remove(&r.id);
        if !already_present {
            if options.in_order {
                self.book.change(&r.id, |c| c.in_order = true);
                t.set_in_order(true);
                self.session.apply_order(&t).await;
            }
            if let Some(chosen) = &chosen_folder {
                self.remember_folder(chosen);
            }
            let ids = [r.id.clone()];
            if category.is_some() {
                self.set_category(&ids, category.as_deref())?;
            }
            if !options.tags.is_empty() {
                self.set_tags(&ids, &options.tags, &[])?;
            }
        }
        // With only so many downloading at once, the newcomer may have to wait: said now,
        // before it has been seen to start and stop.
        self.keep_order().await;
        Ok(AddOutcome { id: r.id.clone(), already_present })
    }

    /// Puts a folder somebody chose to save into at the top of those offered next time.
    /// Not being able to write that down is no reason to fail what was done.
    fn remember_folder(&self, folder: &Path) {
        let (held, mut settings) = self.settings_to_change();
        if settings.remember_folder(folder)
            && let Err(e) = self.apply_settings(&held, settings)
        {
            tracing::warn!("remembering {}: {e:#}", folder.display());
        }
    }

    /// Takes a folder off those saved into of late, or all of them (`None`).
    pub fn forget_folders(&self, folder: Option<&str>) -> anyhow::Result<()> {
        let (held, mut settings) = self.settings_to_change();
        match folder {
            Some(folder) => settings.recent_folders.retain(|f| f != Path::new(folder)),
            None => settings.recent_folders.clear(),
        }
        self.apply_settings(&held, settings).map(|_| ())
    }

    /// The torrent's description, from a .torrent file or, for a magnet link, from the network.
    /// Kept until the torrent is added, so "look, then add" asks the network once.
    async fn resolve(&self, source: AddSource) -> anyhow::Result<Arc<Resolved>> {
        let bytes = match source {
            AddSource::Previewed(id) => {
                return self.resolved.lock().unwrap().get(&id).cloned().context("this torrent is no longer open in the add dialog");
            }
            AddSource::File(bytes) => bytes,
            AddSource::Link(link) => match normalize_link(&link)? {
                Link::Magnet(link) => return self.look_at(link).await,
                Link::File(url) => self.fetch_torrent(&url).await?,
            },
        };
        let torrent = Metainfo::from_bytes(&bytes, &Limits::default()).context("reading the torrent")?;
        self.not_in_the_list(&torrent.info_hash, &torrent.info.name)?;
        let r = resolved(torrent.info_hash, &torrent.info, Some(bytes), torrent.announce, torrent.web_seeds, Vec::new());
        Ok(self.keep_resolved(r))
    }

    /// What the torrent of a magnet link is, asked of its peers.
    async fn look_at(&self, link: magnet::Magnet) -> anyhow::Result<Arc<Resolved>> {
        self.not_in_the_list(&link.info_hash, link.name.as_deref().unwrap_or_default())?;
        let looked = tokio::select! {
            looked = self.session.look_at(&link) => looked.map_err(|why| anyhow!(why)).context("reading the torrent")?,
            _ = self.cancel_resolving.notified() => bail!("cancelled"),
            _ = tokio::time::sleep(DESCRIPTION_TIMEOUT) => bail!(
                "no peer answered with this torrent's description in {} s; it may have no one sharing it",
                DESCRIPTION_TIMEOUT.as_secs()
            ),
        };
        let trackers = link.trackers.iter().map(|tracker| vec![tracker.clone()]).collect();
        let peers = link.peers.iter().filter_map(|peer| peer.parse().ok()).collect();
        let mut r = resolved(link.info_hash, &looked, None, trackers, link.web_seeds.clone(), peers);
        // The files the link chooses are those offered.
        if let Some(only) = &link.select_only {
            for file in &mut r.files {
                file.included = only.contains(&(file.index as u32));
            }
        }
        Ok(self.keep_resolved(r))
    }

    /// An error if the torrent is in the list already: said now, and not after the person
    /// has chosen files and a folder for a torrent that will not be added.
    fn not_in_the_list(&self, hash: &InfoHash, name: &str) -> anyhow::Result<()> {
        if let Some(t) = self.session.get(&hash.id()) {
            let name = Some(name_of(&t)).filter(|n| !n.is_empty()).unwrap_or_else(|| name.to_owned());
            bail!("\"{name}\" is already in the list");
        }
        Ok(())
    }

    /// Keeps a torrent that was looked at until it is added, or another few are looked at.
    fn keep_resolved(&self, r: Resolved) -> Arc<Resolved> {
        let r = Arc::new(r);
        let mut cache = self.resolved.lock().unwrap();
        // Dialogs closed without adding leave their torrents here; a few is all we keep. What
        // the list kept of those that came from peers goes with them.
        if cache.len() >= 8 {
            for (_, gone) in cache.drain() {
                if gone.torrent_file.is_none() {
                    let session = self.session.clone();
                    self.runtime.spawn(async move { session.let_go(gone.hash).await });
                }
            }
        }
        cache.insert(r.id.clone(), r.clone());
        r
    }

    /// A .torrent file from an address on the web.
    async fn fetch_torrent(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        let response = self.web()?.get(url).timeout(FEED_TIMEOUT).send().await.map_err(|e| e.without_url()).context("asking for the torrent")?;
        anyhow::ensure!(response.status().is_success(), "the server answered {}", response.status());
        let too_large = || anyhow!("the answer is larger than a .torrent file is, {} MiB", LARGEST_TORRENT_FILE >> 20);
        if response.content_length().is_some_and(|n| n as usize > LARGEST_TORRENT_FILE) {
            return Err(too_large());
        }
        let mut response = response;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url()).context("reading the torrent")? {
            if bytes.len() + chunk.len() > LARGEST_TORRENT_FILE {
                return Err(too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    // ---------------------------------------------------------------- acting on a torrent

    /// Stops a torrent until it is resumed. One that was waiting in the queue leaves it.
    /// A check of its files stops with it, and goes on from there when it is resumed.
    pub async fn pause(&self, id: &str) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        self.not_moving(id)?;
        self.book.change(id, |c| {
            c.waiting = false;
            c.out_of_turn = false;
            c.seed_on = false;
        });
        // One that is stopped and reading its files, as asked, stops reading them.
        if !t.paused() || t.stats().checking.is_some() {
            self.session.pause(&t).await;
        }
        // The place it leaves goes to the next in line.
        self.keep_order().await;
        Ok(())
    }

    /// Starts a stopped torrent, or puts it in the queue if only so many may download at
    /// once. Asked for a torrent that is already waiting in the queue, it starts it past the
    /// queue: asked for twice, it is wanted now.
    pub async fn resume(&self, id: &str) -> anyhow::Result<()> {
        self.set_going(id, false).await
    }

    /// Starts a torrent whatever the queue says, for a file somebody is about to play.
    pub async fn start_now(&self, id: &str) -> anyhow::Result<()> {
        self.set_going(id, true).await
    }

    async fn set_going(&self, id: &str, now: bool) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        self.not_moving(id)?;
        let stats = t.stats();
        let broken = broken(&t, &stats);
        // Whether only so many may do at once what it is to do: download, or seed.
        let [downloads, seeds] = self.settings().lines();
        let queued = if stats.finished { seeds } else { downloads };
        if !t.paused() && !broken {
            // Running; "now" still means the queue is not to stop it.
            if now && queued {
                self.book.change(id, |c| c.out_of_turn = true);
            }
            return Ok(());
        }
        // Nothing to download, and as many seed as would: the queue has no say.
        if broken || (stats.finished && !queued) {
            // Asked to seed with its limit reached: it seeds until it is stopped by hand,
            // and is not stopped again at the next look.
            if stats.finished {
                let (uploaded, seeded_secs) = self.counted(id);
                let care = self.book.get(id);
                if seeded_enough(uploaded, stats.wanted, seeded_secs, self.seed_limits(&care)) {
                    self.book.change(id, |c| c.seed_on = true);
                }
            }
            return self.session.resume(&t).await.map_err(|why| anyhow!(why));
        }
        // To seed past what it was to give, as above: asked for, it seeds when its
        // turn comes, and is not stopped again at the next look.
        if stats.finished {
            let (uploaded, seeded_secs) = self.counted(id);
            if seeded_enough(uploaded, stats.wanted, seeded_secs, self.seed_limits(&self.book.get(id))) {
                self.book.change(id, |c| c.seed_on = true);
            }
        }
        self.book.change(id, |c| {
            if queued && (now || c.waiting) {
                c.out_of_turn = true;
            }
            c.waiting = true;
        });
        self.keep_order().await;
        Ok(())
    }

    /// Takes the torrent off the list; with `delete_files`, off the disk too.
    pub async fn remove(&self, id: &str, delete_files: bool) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        self.not_moving(id)?;
        let left = self.session.remove(&t, delete_files).await.map_err(|why| anyhow!(why))?;
        for file in left {
            tracing::warn!("{id}: {} was to go with the torrent and is there still", file.display());
        }
        self.book.forget(id);
        self.counts.lock().unwrap().of.remove(id);
        self.rechecking.lock().unwrap().remove(id);
        self.order.lock().unwrap().shares.remove(id);
        self.infos.lock().unwrap().remove(id);
        self.maps.lock().unwrap().remove(id);
        self.choices.lock().unwrap().remove(id);
        self.disorder.notify_one();
        Ok(())
    }

    /// Reads every piece of the torrent's files again and checks it against the torrent's
    /// hashes, whatever was remembered of them: for files that may have been damaged,
    /// changed or put back behind the engine's back. The torrent then goes on as it was:
    /// one that was running downloads what turned out damaged or gone, a stopped one
    /// stays stopped. What the check came to is [`TorrentSummary::check`].
    pub async fn recheck(&self, id: &str) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        self.not_moving(id)?;
        self.session.recheck(&t).await.map_err(|why| anyhow!(why)).context("checking the files")?;
        self.rechecking.lock().unwrap().insert(id.to_owned());
        self.disorder.notify_one();
        Ok(())
    }

    // ---------------------------------------------------------------- moving the files

    /// Moves a torrent's files into another folder, where the torrent goes on from where
    /// it was: nothing is downloaded or checked again. `folder` is the folder to save
    /// into, as when a torrent is added: a torrent of several files keeps its own folder
    /// inside it. The torrent goes on meanwhile.
    ///
    /// On the same disk that is at once; to another disk the files are copied, which
    /// takes as long as they are big ([`TorrentSummary::moving`] says how far it is, and
    /// [`Engine::cancel_move`] calls it off). No file is lost if it fails or is called
    /// off: the torrent stays where it was. No file in the new folder is written over:
    /// if one of the torrent's names is there, nothing is moved, unless none of the
    /// torrent's own files is where it was, in which case the ones found are taken for
    /// them and the torrent's files are checked.
    pub async fn move_files(&self, id: &str, folder: &str, take_found: bool) -> anyhow::Result<MoveOutcome> {
        let t = self.torrent(id)?;
        self.not_moving(id)?;
        let base = PathBuf::from(folder);
        anyhow::ensure!(base.is_absolute(), "not a folder: {folder}");
        let info = self.info_of(&t).await.context("what the torrent is, is not known yet: its files are moved once it is")?;
        let from = t.kept().folder;
        // A torrent that is a folder has a folder of its own, which goes with it.
        let to = match from.file_name() {
            Some(name) if !info.single_file => base.join(name),
            _ => base,
        };
        let nothing = |folder: &Path| MoveOutcome {
            folder: folder.to_string_lossy().into_owned(),
            moved: false,
            moved_files: 0,
            moved_bytes: 0,
            copied: false,
            found_files: 0,
            left_behind: 0,
            no_room: None,
            short_by: None,
        };
        if to == from {
            return Ok(nothing(&to));
        }
        // Files are taken from one name to another, and a folder that is not reached by
        // name has none: said before anything is looked for by a name there.
        if torrent_drive::in_storage(&from) || torrent_drive::in_storage(&to) {
            bail!("the torrent's files are not taken there: {}", torrent_drive::NOT_BY_NAME);
        }
        // Which of its files are where they were, and which of its names are taken in the
        // new folder by files that are not where they were: moved there by hand before, or
        // somebody's own that only share a name.
        let (mut moved_files, mut moved_bytes, mut found_files) = (0, 0, 0);
        let named: std::collections::HashMap<usize, PathBuf> = self.session.named(&t).into_iter().collect();
        for (index, file) in info.files.iter().enumerate().filter(|(_, f)| !f.padding) {
            // Each by the name it has, which it keeps where it is taken.
            let way = named.get(&index).cloned().unwrap_or_else(|| file.path.iter().collect());
            let (old, new) = (from.join(&way), to.join(&way));
            match std::fs::metadata(&old) {
                Ok(is) if is.is_file() => (moved_files, moved_bytes) = (moved_files + 1, moved_bytes + is.len()),
                _ if new.exists() => found_files += 1,
                _ => {}
            }
        }
        if found_files > 0 {
            // Whose they are is not ours to say.
            if !take_found {
                return Ok(MoveOutcome { found_files, ..nothing(&to) });
            }
            // Its files go to one folder or another, not some to each.
            anyhow::ensure!(
                moved_files == 0,
                "{found_files} of its files are in {} already, and {moved_files} are where they were: take those there by hand, or choose another folder",
                to.display()
            );
            self.session.relocate(&t, to.clone()).await.map_err(|why| anyhow!(why))?;
            self.rechecking.lock().unwrap().insert(id.to_owned());
            self.disorder.notify_one();
            self.remember_folder(Path::new(folder));
            return Ok(MoveOutcome { moved: true, found_files, ..nothing(&to) });
        }
        if !self.moving.lock().unwrap().insert(id.to_owned()) {
            bail!("its files are being moved already");
        }
        let copied = !same_disk(&from, &to);
        let moved = self.session.move_to(&t, to.clone()).await;
        self.moving.lock().unwrap().remove(id);
        self.disorder.notify_one();
        let left = match moved {
            Ok(left) => left,
            // Nor is there room for them there.
            Err(why) if torrent_drive::no_room(&why).is_some() => {
                let (need, free) = torrent_drive::no_room(&why).unwrap_or_default();
                return Ok(MoveOutcome { no_room: Some(NoRoom { need, free }), ..nothing(&to) });
            }
            Err(why) => return Err(anyhow!(why)).with_context(|| format!("moving the files to {}", to.display())),
        };
        tracing::info!("{id}: {moved_files} file(s), {moved_bytes} bytes moved to {}", to.display());
        self.remember_folder(Path::new(folder));
        Ok(MoveOutcome {
            folder: to.to_string_lossy().into_owned(),
            moved: true,
            moved_files,
            moved_bytes,
            copied,
            found_files: 0,
            left_behind: left.len(),
            no_room: None,
            short_by: None,
        })
    }

    /// Calls off the move of a torrent's files, if one is under way: what was moved is
    /// put back, and [`Engine::move_files`] ends with an error saying so.
    pub fn cancel_move(&self, id: &str) {
        if self.moving.lock().unwrap().contains(id)
            && let Ok(t) = self.torrent(id)
        {
            self.runtime.spawn(async move { t.asked(async |h| h.give_up_move().await).await });
        }
    }

    /// An error if the torrent's files are being moved: it is left alone until they are there.
    fn not_moving(&self, id: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.moving.lock().unwrap().contains(id), "its files are being moved");
        Ok(())
    }

    // ---------------------------------------------------------------- trackers

    /// Adds trackers to a torrent, as they are typed: an address to a line, an empty
    /// line between tiers. They go in tiers after its others. Says how many were not
    /// among its trackers yet. A running torrent asks them at once, as their tiers are
    /// asked, and they stay with the torrent over restarts.
    pub async fn add_trackers(&self, id: &str, trackers: &[String]) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        self.session.add_trackers(&t, tracker_tiers(trackers)?).await.map_err(|why| anyhow!(why))
    }

    /// Puts one of a torrent's trackers in another tier: one of its tiers (from 0), or,
    /// one past the last, a tier of its own after them. It goes last in that tier.
    pub async fn set_tracker_tier(&self, id: &str, tracker: &str, tier: u32) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        let url = address(tracker.trim())?;
        let tiers = t.kept().trackers.len() as u32;
        anyhow::ensure!(tier <= tiers, "the torrent has {tiers} tiers of trackers");
        self.session.set_tracker_tier(&t, url, tier as usize).await.map_err(|why| anyhow!(why))
    }

    /// Takes trackers off a torrent; says how many were among them.
    pub async fn remove_trackers(&self, id: &str, trackers: &[String]) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        self.session.remove_trackers(&t, tracker_urls(trackers)?).await.map_err(|why| anyhow!(why))
    }

    /// Adds web seeds to a torrent, each an http(s) address on a line of its own or in a
    /// list: servers its files can be had from besides its peers. Says how many were not
    /// among its web seeds yet. A running torrent asks them at once, and they stay with
    /// the torrent over restarts.
    pub async fn add_web_seeds(&self, id: &str, web_seeds: &[String]) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        let urls = web_seed_urls(web_seeds)?;
        self.session.add_web_seeds(&t, urls).await.map_err(|why| anyhow!(why))
    }

    /// Takes web seeds off a torrent; says how many were among them.
    pub async fn remove_web_seeds(&self, id: &str, web_seeds: &[String]) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        self.session.remove_web_seeds(&t, tracker_urls(web_seeds)?).await.map_err(|why| anyhow!(why))
    }

    /// Asks a torrent's trackers for peers now, all of them or the one named; says how
    /// many will be asked. Each is asked as soon as it allows: a tracker names the
    /// shortest time between two requests, and one that did not is given a minute. A
    /// torrent that is not running asks nobody.
    pub async fn announce(&self, id: &str, tracker: Option<&str>) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        let only = tracker.map(|u| address(u.trim())).transpose()?;
        self.session.announce(&t, only).await.map_err(|why| anyhow!(why))
    }

    /// For how long the torrent seeds once it has everything: by the settings, until it is
    /// stopped, or by limits of its own (see [`SeedRule`]). A torrent stopped at the limit
    /// it had is not started by a wider one: that is for a person to do.
    pub fn set_seeding(&self, id: &str, rule: SeedRule) -> anyhow::Result<()> {
        self.torrent(id)?;
        let rule = match rule {
            SeedRule::Own { ratio, minutes } => {
                if ratio.is_some_and(|r| !r.is_finite() || r < 0.0) {
                    bail!("a ratio is a number, zero or more");
                }
                SeedRule::Own { ratio: ratio.filter(|r| *r > 0.0), minutes: minutes.filter(|m| *m > 0) }
            }
            rule => rule,
        };
        self.book.change(id, |c| {
            c.seeding = rule;
            c.seed_on = false;
        });
        self.disorder.notify_one();
        Ok(())
    }

    /// Whether a torrent that has everything shows it to its peers a piece at a time
    /// (see [`TorrentSummary::super_seed`]). Begun for one that is seeding, it is
    /// started over, so that the peers it has, who know it has everything, come to it
    /// anew; over, its peers are told of everything at once. Kept from run to run.
    pub async fn set_super_seed(&self, id: &str, on: bool) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        self.not_moving(id)?;
        if t.super_seed() == on {
            return Ok(());
        }
        self.session.set_super_seed(&t, on).await;
        if on && !t.paused() && t.stats().finished {
            self.session.pause(&t).await;
            self.session.resume(&t).await.map_err(|why| anyhow!(why))?;
        }
        Ok(())
    }

    /// Whether the torrent is downloaded from each file's start to its end, and not the
    /// rarest pieces first (see [`TorrentSummary::in_order`]).
    pub fn set_in_order(&self, id: &str, in_order: bool) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        self.book.change(id, |c| c.in_order = in_order);
        // Said to it as it stands when it is told: of two said at once, the one said last.
        t.set_in_order(in_order);
        let session = self.session.clone();
        self.runtime.spawn(async move { session.apply_order(&t).await });
        Ok(())
    }

    /// Chooses which files to download. Files already there stay.
    pub async fn set_files(&self, id: &str, files: Vec<usize>) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        self.not_moving(id)?;
        let info = self.info_of(&t).await.context("what the torrent is, is not known yet")?;
        if let Some(f) = files.iter().find(|&&f| f >= info.files.len()) {
            bail!("no file {f} in the torrent");
        }
        let _choosing = self.choosing.lock().await;
        let care = self.book.get(id);
        let chosen = chosen_files(info.files.len(), files.iter().copied());
        let wanted = chosen.iter().enumerate().map(|(f, &c)| if c { file_priority(&care, f) } else { SKIP }).collect();
        let set = self.session.set_files(&t, wanted).await.map_err(|why| anyhow!(why));
        // The row's map is of the files chosen: drawn again at the next round, though no
        // more of the torrent is here, nor more or less of it wanted, than before.
        let choice = self.chosen.fetch_add(1, Ordering::SeqCst) + 1;
        self.choices.lock().unwrap().insert(id.to_owned(), choice);
        set
    }

    // ---------------------------------------------------------------- limits and priorities

    /// A torrent's own speed limits, in bytes per second; `None` for none. They hold under
    /// the limits over all torrents, never over them.
    pub fn set_torrent_limits(&self, id: &str, download: Option<u32>, upload: Option<u32>) -> anyhow::Result<()> {
        self.torrent(id)?;
        self.book.change(id, |c| {
            c.download_limit = download.filter(|&l| l > 0);
            c.upload_limit = upload.filter(|&l| l > 0);
        });
        self.share_out();
        Ok(())
    }

    // ---------------------------------------------------------------- making torrents

    /// What there is to make a torrent of at a path, a file or a folder, without reading it.
    pub fn measure_source(&self, path: &str) -> anyhow::Result<SourceMeasure> {
        let m = torrent_drive::measure(&source_path(path)?, &torrent_drive::Making::default())?;
        Ok(SourceMeasure { name: m.name, total_bytes: m.size, files: m.files, piece_length: m.piece_length })
    }

    /// Makes a torrent of a file or a folder: reads and hashes every byte of it (on
    /// several threads; [`Engine::creating`] says how far that has got), writes the
    /// .torrent file where asked, and, asked to, adds the torrent to the list to seed
    /// from where the files are. The files in a folder go in the order of their names,
    /// so the same folder makes the same torrent anywhere.
    pub async fn create_torrent(&self, new: NewTorrent) -> anyhow::Result<CreatedTorrent> {
        let path = source_path(&new.path)?;
        let trackers = tracker_tiers(&new.trackers)?;
        let web_seeds = web_seed_urls(&new.web_seeds)?;
        if new.private && trackers.is_empty() {
            bail!("a private torrent needs a tracker: its peers come from nowhere else");
        }
        let save_to = new.save_to.as_deref().map(str::trim).filter(|p| !p.is_empty()).map(PathBuf::from);
        if let Some(file) = &save_to {
            anyhow::ensure!(file.is_absolute(), "not a place for a file: {}", file.display());
        }
        let making = torrent_drive::Making {
            piece_length: new.piece_length.unwrap_or(0),
            private: new.private,
            trackers: trackers.clone(),
            web_seeds: web_seeds.clone(),
            comment: new.comment,
            source: new.source,
            created_by: Some(CLIENT_NAME.to_owned()),
            creation_date: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs() as i64),
            ..Default::default()
        };
        let progress = Arc::new(Making::default());
        {
            let mut making = self.making.lock().unwrap();
            anyhow::ensure!(making.is_none(), "a torrent is being made already");
            *making = Some(progress.clone());
        }
        let made = tokio::task::spawn_blocking({
            let path = path.clone();
            move || {
                torrent_drive::make(&path, making, |hashed, total| {
                    progress.hashed.store(hashed, Ordering::Relaxed);
                    progress.total.store(total, Ordering::Relaxed);
                    !progress.off.load(Ordering::Relaxed)
                })
            }
        })
        .await;
        *self.making.lock().unwrap() = None;
        let (bytes, made) = made.context("making the torrent")?.context("making the torrent")?;
        let id = ids::to_hex(&made.info_hash.id());
        let info = &made.info;
        let files: Vec<_> = info.files.iter().filter(|f| !f.padding).collect();
        tracing::info!("made {id}: {}, {} piece(s) of {} bytes", info.name, info.piece_count(), info.piece_length);

        let save_to = match &save_to {
            Some(file) if new.keep_existing => Some(write_new(file, &bytes).with_context(|| format!("writing {}", file.display()))?),
            Some(file) => {
                // Written beside and renamed over, as everything that is kept.
                let tmp = file.with_extension("torrent.tmp");
                std::fs::write(&tmp, &bytes).and_then(|()| std::fs::rename(&tmp, file)).with_context(|| format!("writing {}", file.display()))?;
                Some(file.clone())
            }
            None => None,
        };
        let seeding = if new.seed {
            // The files are where they were read: the folder of a torrent of several is
            // the folder it was made of, which has its name.
            let folder = path.parent().context("the files are in no folder")?.to_string_lossy().into_owned();
            self.add(AddSource::File(bytes.clone()), AddOptions { folder: Some(folder), over_existing: true, ..Default::default() }).await.is_ok() || self.torrent(&id).is_ok()
        } else {
            false
        };

        let part = |text: &str| url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
        let mut magnet = format!("magnet:?xt=urn:btih:{id}&dn={}", part(&info.name));
        for tracker in trackers.iter().flatten() {
            magnet.push_str(&format!("&tr={}", part(tracker)));
        }
        for seed in &web_seeds {
            magnet.push_str(&format!("&ws={}", part(seed)));
        }
        Ok(CreatedTorrent {
            id,
            name: info.name.clone(),
            total_bytes: files.iter().map(|f| f.length).sum(),
            piece_length: info.piece_length,
            pieces: info.piece_count(),
            files: files.len(),
            magnet,
            saved_to: save_to.map(|f| f.to_string_lossy().into_owned()),
            seeding,
        })
    }

    /// How far the torrent that is being made has got, if one is.
    pub fn creating(&self) -> Option<CreateProgress> {
        self.making.lock().unwrap().as_ref().map(|p| CreateProgress { hashed_bytes: p.hashed.load(Ordering::Relaxed), total_bytes: p.total.load(Ordering::Relaxed) })
    }

    /// Calls off the making of a torrent, if one is being made: nothing is written.
    pub fn cancel_create(&self) {
        if let Some(progress) = self.making.lock().unwrap().as_ref() {
            progress.off.store(true, Ordering::Relaxed);
        }
    }

    // ---------------------------------------------------------------- categories and tags

    /// Every tag that is on some torrent. A tag is there for as long as a torrent has it.
    pub fn tags(&self) -> Vec<String> {
        self.book.tags()
    }

    /// Makes a category, or gives one that is there another folder: where a torrent
    /// added in it is saved unless another folder is chosen, `None` for where all
    /// downloads go. The files of torrents already in it stay where they are.
    pub fn save_category(&self, name: &str, folder: Option<&str>) -> anyhow::Result<()> {
        let name = label(name)?;
        let folder = folder.map(str::trim).filter(|f| !f.is_empty()).map(PathBuf::from);
        if let Some(folder) = &folder {
            anyhow::ensure!(folder.is_absolute(), "not a folder: {}", folder.display());
        }
        let (held, mut settings) = self.settings_to_change();
        match settings.categories.iter_mut().find(|c| c.name == name) {
            Some(category) => category.folder = folder,
            None => settings.categories.push(Category { name, folder }),
        }
        self.apply_settings(&held, settings).map(|_| ())
    }

    /// Gives a category another name. The torrents in it stay in it.
    pub fn rename_category(&self, from: &str, to: &str) -> anyhow::Result<()> {
        let to = label(to)?;
        let (held, mut settings) = self.settings_to_change();
        anyhow::ensure!(from == to || !settings.categories.iter().any(|c| c.name == to), "there is a category \"{to}\" already");
        settings.categories.iter_mut().find(|c| c.name == from).context("no such category")?.name = to.clone();
        self.apply_settings(&held, settings)?;
        self.book.recategorize(from, Some(&to));
        Ok(())
    }

    /// Does away with a category. The torrents in it are in none, and are otherwise as
    /// they were.
    pub fn remove_category(&self, name: &str) -> anyhow::Result<()> {
        let (held, mut settings) = self.settings_to_change();
        settings.categories.retain(|c| c.name != name);
        self.apply_settings(&held, settings)?;
        self.book.recategorize(name, None);
        Ok(())
    }

    /// Puts torrents in a category, which is made if there is none of the name, or in
    /// none. Their files stay where they are.
    pub fn set_category(&self, ids: &[String], category: Option<&str>) -> anyhow::Result<()> {
        let category = category.map(label).transpose()?;
        for id in ids {
            self.torrent(id)?;
        }
        if let Some(name) = &category
            && !self.settings.read().unwrap().categories.iter().any(|c| c.name == *name)
        {
            self.save_category(name, None)?;
        }
        for id in ids {
            self.book.change(id, |c| c.category = category.clone());
        }
        Ok(())
    }

    /// Puts tags on torrents and takes tags off them. Tags typed with commas between them
    /// are so many tags.
    pub fn set_tags(&self, ids: &[String], add: &[String], remove: &[String]) -> anyhow::Result<()> {
        let split = |typed: &[String]| typed.iter().flat_map(|t| t.split(',')).map(str::trim).filter(|t| !t.is_empty()).map(label).collect::<anyhow::Result<Vec<_>>>();
        let (add, remove) = (split(add)?, split(remove)?);
        for id in ids {
            self.torrent(id)?;
        }
        for id in ids {
            self.book.change(id, |c| {
                for tag in &remove {
                    c.tags.remove(tag);
                }
                c.tags.extend(add.iter().cloned());
            });
        }
        Ok(())
    }

    /// A torrent's priority among the others: its part of a speed that is divided, and its
    /// place in the queue.
    pub fn set_priority(&self, id: &str, priority: Priority) -> anyhow::Result<()> {
        self.torrent(id)?;
        self.book.change(id, |c| c.priority = priority);
        self.share_out();
        self.disorder.notify_one();
        Ok(())
    }

    /// The priority of files inside a torrent: the higher are downloaded first. (Whether a
    /// file is downloaded at all is [`Engine::set_files`].)
    pub async fn set_file_priority(&self, id: &str, files: &[usize], priority: Priority) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        let info = self.info_of(&t).await.context("what the torrent is, is not known yet")?;
        if let Some(f) = files.iter().find(|&&f| f >= info.files.len()) {
            bail!("no file {f} in the torrent");
        }
        // One change of what is wanted of a torrent's files at a time: each is told it as
        // the book has it then, which is with what was said before it.
        let _choosing = self.choosing.lock().await;
        let care = self.book.change(id, |c| {
            for &f in files {
                if priority == Priority::Normal {
                    c.files.remove(&f);
                } else {
                    c.files.insert(f, priority);
                }
            }
        });
        let kept = wanted_files(&t.kept().wanted, info.files.len());
        let wanted = kept.iter().enumerate().map(|(f, &w)| if w { file_priority(&care, f) } else { SKIP }).collect();
        self.session.set_files(&t, wanted).await.map_err(|why| anyhow!(why))
    }

    /// The speed limits over all torrents, without the rest of the settings: those of
    /// the set that holds now, the usual one or the second.
    pub fn set_speed_limits(&self, download: Option<u32>, upload: Option<u32>) -> anyhow::Result<()> {
        let (held, mut settings) = self.settings_to_change();
        let (download, upload) = (download.filter(|&l| l > 0), upload.filter(|&l| l > 0));
        if settings.alt_limits {
            (settings.alt_download_limit, settings.alt_upload_limit) = (download, upload);
        } else {
            (settings.download_limit, settings.upload_limit) = (download, upload);
        }
        self.update_held_settings(&held, settings).map(|_| ())
    }

    /// Switches to the second set of speed limits, or back to the usual one, by hand. It
    /// holds until it is switched again, by hand or by the clock at the next moment its
    /// schedule begins or ends a stretch.
    pub fn set_alt_limits(&self, second: bool) -> anyhow::Result<()> {
        let (held, mut settings) = self.settings_to_change();
        if settings.alt_limits == second {
            return Ok(());
        }
        settings.alt_limits = second;
        self.apply_settings(&held, settings).map(|_| ())
    }

    /// Looks at the clock, and switches the set of speed limits if this is a moment its
    /// schedule does.
    fn follow_the_clock(&self) {
        let (on, says, second) = {
            let settings = self.settings.read().unwrap();
            (settings.alt_schedule.on, settings.alt_schedule.holds(schedule::now().0), settings.alt_limits)
        };
        let switch = {
            let mut clock = self.clock.lock().unwrap();
            let slept = std::mem::replace(&mut clock.1, Instant::now()).elapsed() > LONGEST_ROUND;
            if on {
                clock.0.look(says, slept)
            } else {
                clock.0.forget();
                None
            }
        };
        if let Some(to) = switch.filter(|&to| to != second) {
            tracing::info!("by the clock: the {} set of speed limits holds now", if to { "second" } else { "usual" });
            if let Err(e) = self.set_alt_limits(to) {
                tracing::warn!("switching the speed limits by the clock: {e:#}");
            }
        }
    }

    /// One round of keeping order: who downloads and who waits, then who may use how much.
    async fn keep_order(&self) {
        let _round = self.keeping.lock().await;
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        self.follow_the_clock();
        self.session.look();
        self.session.come_back().await;
        self.look_over().await;
        self.line_up().await;
        self.count(false);
        self.stop_seeding().await;
        self.share_out();
    }

    /// Asks each torrent what it is, once that is known and until it has said; and draws
    /// its row's map anew where what is there of it, or what is wanted, has changed.
    async fn look_over(&self) {
        for t in self.all() {
            let id = t.id();
            let stats = t.stats();
            if !stats.described {
                continue;
            }
            let Some(info) = self.info_of(&t).await else { continue };
            // Taken before what is chosen is read: of a choice made meanwhile, the map is
            // drawn again the next round.
            let choice = self.chosen.load(Ordering::SeqCst);
            let last = self.choices.lock().unwrap().get(&id).copied().unwrap_or(0);
            let drawn = self.maps.lock().unwrap().get(&id).is_some_and(|m| m.have == stats.have && m.wanted == stats.wanted && m.choice >= last);
            if drawn {
                continue;
            }
            let map = if stats.finished {
                // Everything asked for is there, which is the common case: it costs nothing.
                vec![255; ROW_MAP]
            } else {
                let Some(have) = t.asked(async |h| h.have().await.ok()).await.flatten() else { continue };
                row_map(&info, &t.kept().wanted, &have)
            };
            self.maps.lock().unwrap().insert(id, RowMap { have: stats.have, wanted: stats.wanted, choice, map });
        }
    }

    /// What a torrent is, if that is known: kept from when it was first asked.
    async fn info_of(&self, t: &Torrent) -> Option<Arc<Info>> {
        let id = t.id();
        if let Some(info) = self.infos.lock().unwrap().get(&id) {
            return Some(info.clone());
        }
        // Asked of it in the client, and otherwise read from what is kept of it: one whose
        // files are not where they were stands still without knowing what it is.
        let info = match t.asked(async |h| h.info().await.ok()).await.flatten() {
            Some(info) => info,
            None => Arc::new(self.session.described(t).await?),
        };
        self.infos.lock().unwrap().insert(id, info.clone());
        Some(info)
    }

    /// Adds what was given and seeded since the last round to each torrent's count, and
    /// writes the counts down now and then (`now`: at once).
    fn count(&self, now: bool) {
        let torrents = self.all();
        let slow = self.settings.read().unwrap().slow;
        let mut counts = self.counts.lock().unwrap();
        let round = counts.looked.elapsed();
        counts.looked = Instant::now();
        let round_ms = if round > LONGEST_ROUND { 0 } else { round.as_millis() as u64 };
        for t in &torrents {
            let id = t.id();
            let (stats, running) = (t.stats(), !t.paused());
            let count = counts.of.entry(id).or_insert_with_key(|id| Count::of(&self.book.get(id)));
            // The session's count starts over with every start of the torrent.
            let given = if running { stats.uploaded } else { 0 };
            let had_given = count.uploaded;
            count.give(given);
            // Not one that stands still, as for its disk being away: it seeds nothing.
            let moves = running && !broken(t, &stats);
            if moves && stats.finished {
                count.seeded_ms += round_ms;
            }
            let seeds_for_nobody = moves && stats.finished && count.uploaded == had_given;
            count.idle_ms = if seeds_for_nobody { count.idle_ms + round_ms } else { 0 };
            // Hardly moving: what it is there for, which is to fetch or else to give,
            // goes on at less than the settings call moving.
            let hardly = slow.is_some_and(|slow| match stats.finished {
                true => stats.up_rate < f64::from(slow.upload),
                false => stats.down_rate < f64::from(slow.download),
            });
            count.slow_ms = if moves && hardly { count.slow_ms + round_ms } else { 0 };
        }
        if now || counts.saved.elapsed() >= COUNT_SAVED_EVERY {
            counts.saved = Instant::now();
            let all: Vec<(String, u64, u64)> = counts.of.iter().map(|(id, c)| (id.clone(), c.uploaded, c.seeded_ms / 1000)).collect();
            drop(counts);
            self.book.count(&all);
        }
    }

    /// What a torrent has given and the seconds it has seeded, over every run.
    fn counted(&self, id: &str) -> (u64, u64) {
        match self.counts.lock().unwrap().of.get(id) {
            Some(c) => (c.uploaded, c.seeded_ms / 1000),
            None => {
                let care = self.book.get(id);
                (care.uploaded, care.seeded_secs)
            }
        }
    }

    /// The limits of seeding that hold for a torrent: its own, or the settings'.
    fn seed_limits(&self, care: &Care) -> (Option<f32>, Option<u32>) {
        let settings = self.settings.read().unwrap();
        let (ratio, minutes) = care.seeding.limits((settings.seed_ratio, settings.seed_minutes));
        (ratio.filter(|r| *r > 0.0), minutes.filter(|m| *m > 0))
    }

    /// Stops the torrents that have seeded enough: given so many times their size, or
    /// seeded for so long, by their own limits or the settings'; or, of those that go
    /// by the settings, seeded for so long with nothing going to anybody. One a person
    /// started with its limit reached is theirs to stop. Where the settings have
    /// something else become of one that has seeded enough, that is done in place of
    /// stopping it ([`Settings::seeded_then`]).
    async fn stop_seeding(&self) {
        let (idle_minutes, then) = {
            let settings = self.settings.read().unwrap();
            (settings.seed_idle_minutes.filter(|minutes| *minutes > 0), settings.seeded_then)
        };
        for t in self.all() {
            // Nothing more is stopped by the queue on the way out.
            if self.stopped.load(Ordering::Relaxed) {
                return;
            }
            let stats = t.stats();
            // One that stands still is not stopped for having seeded enough: it is not
            // seeding, and one that waits for its disk would not go on when that is back.
            if t.paused() || !stats.finished || broken(&t, &stats) {
                continue;
            }
            let id = t.id();
            let care = self.book.get(&id);
            let (uploaded, seeded_secs) = self.counted(&id);
            let idle_ms = self.counts.lock().unwrap().of.get(&id).map_or(0, |count| count.idle_ms);
            let wanted_by_nobody = care.seeding == SeedRule::Common
                && idle_minutes.is_some_and(|minutes| idle_ms >= u64::from(minutes) * 60_000);
            let enough =
                wanted_by_nobody || seeded_enough(uploaded, stats.wanted, seeded_secs, self.seed_limits(&care));
            if care.seed_on || !enough {
                continue;
            }
            let said = format!("{id} has seeded enough ({uploaded} bytes given, {seeded_secs} s)");
            match then {
                SeededThen::Stop => {
                    self.session.pause(&t).await;
                    tracing::info!("{said} and is stopped");
                }
                // Once: it goes on so, and has seeded enough at every look from now.
                SeededThen::SuperSeed if t.super_seed() => {}
                SeededThen::SuperSeed => match self.set_super_seed(&id, true).await {
                    Ok(()) => tracing::info!("{said} and shows what it has a piece at a time from now"),
                    Err(why) => tracing::warn!("{said} and could not be made to show a piece at a time: {why:#}"),
                },
                SeededThen::Remove | SeededThen::RemoveWithFiles => {
                    let with_files = then == SeededThen::RemoveWithFiles;
                    match self.remove(&id, with_files).await {
                        Ok(()) if with_files => tracing::info!("{said} and is gone from the list, its files with it"),
                        Ok(()) => tracing::info!("{said} and is gone from the list"),
                        Err(why) => tracing::warn!("{said} and could not be taken off the list: {why:#}"),
                    }
                }
            }
        }
    }

    /// The queue. Torrents that want to download are those with something left to fetch
    /// that no person has stopped; of them, as many run as the settings say, by priority.
    /// Where the settings say how many may seed at once, or how many may run at all,
    /// those that have everything and that no person has stopped are a line of their
    /// own, for the places those that download leave.
    async fn line_up(&self) {
        let settings = self.settings();
        let seeds_wait = settings.lines()[1];
        // Those that have run and hardly moved for as long as the settings say.
        let slow: HashSet<String> = match settings.slow {
            Some(slow) => {
                let long = |count: &Count| count.slow_ms >= u64::from(slow.secs) * 1000;
                let counts = self.counts.lock().unwrap();
                counts.of.iter().filter(|(_, count)| long(count)).map(|(id, _)| id.clone()).collect()
            }
            None => HashSet::new(),
        };
        let mut line = Vec::new();
        let mut seats = Vec::new();
        let (mut seeds, mut seed_seats) = (Vec::new(), Vec::new());
        for t in self.all() {
            // Nothing more is started by the queue on the way out, nor is its place
            // in the line another.
            if self.stopped.load(Ordering::Relaxed) {
                return;
            }
            let id = t.id();
            let care = self.book.get(&id);
            let stats = t.stats();
            let stopped = t.paused();
            let broken = broken(&t, &stats);
            // Its files are being moved: it is left as it is until they are there.
            if self.moving.lock().unwrap().contains(&id) {
                continue;
            }
            // A check somebody asked for is not a download, and takes nobody's place: the
            // queue looks at the torrent again when it is known what it has.
            {
                let mut rechecking = self.rechecking.lock().unwrap();
                if rechecking.contains(&id) {
                    if stats.checking.is_some() {
                        continue;
                    }
                    rechecking.remove(&id);
                }
            }
            // Its disk is away: it is as the queue left it when that is back, in the line
            // if it was held there.
            if broken && t.away() {
                continue;
            }
            if stats.finished && !broken && seeds_wait {
                // Stopped by a person, or having seeded enough: not in the line at all.
                if stopped && !care.waiting {
                    continue;
                }
                let (uploaded, _) = self.counted(&id);
                let given = uploaded.saturating_mul(1000) / stats.wanted.max(1);
                let (priority, out_of_turn) = (care.priority, care.out_of_turn);
                let slow = !stopped && slow.contains(&id);
                seeds.push(InLine { priority, given, order: t.order, running: !stopped, out_of_turn, slow });
                seed_seats.push((t, id, stopped));
                continue;
            }
            if stats.finished || broken {
                // Nothing left to wait for. One the queue had stopped goes on to seed.
                if care.waiting || care.out_of_turn {
                    self.book.change(&id, |c| {
                        c.waiting = false;
                        c.out_of_turn = false;
                    });
                    if care.waiting && stopped && !broken {
                        let _ = self.session.resume(&t).await;
                    }
                }
                continue;
            }
            // Stopped by a person: not in the line at all.
            if stopped && !care.waiting {
                continue;
            }
            let (priority, out_of_turn) = (care.priority, care.out_of_turn);
            let slow = !stopped && slow.contains(&id);
            line.push(InLine { priority, given: 0, order: t.order, running: !stopped, out_of_turn, slow });
            seats.push((t, id, stopped));
        }
        let downloads = shares::line_up(settings.active_downloads, settings.active_torrents, &line);
        // What is started past the queue takes no place of those that seed either.
        let downloading = downloads.iter().zip(&line).filter(|(runs, in_line)| **runs && !in_line.out_of_turn).count();
        let left = settings.active_torrents.map(|all| all.saturating_sub(downloading));
        let seeding = shares::line_up(settings.active_uploads, left, &seeds);
        let turns = seats.into_iter().zip(downloads).chain(seed_seats.into_iter().zip(seeding));
        for ((t, id, stopped), runs) in turns {
            // Nothing more is started or stopped by the queue on the way out.
            if self.stopped.load(Ordering::Relaxed) {
                return;
            }
            let done = if runs && stopped {
                self.session.resume(&t).await.map(|()| false)
            } else if !runs && !stopped {
                self.session.pause(&t).await;
                Ok(true)
            } else {
                continue;
            };
            match done {
                Ok(waiting) => drop(self.book.change(&id, |c| c.waiting = waiting)),
                Err(why) => tracing::warn!("the queue could not {} {id}: {why}", if runs { "start" } else { "hold" }),
            }
        }
    }

    /// The speed limits. Each torrent is held to its own; and where several are moving
    /// under a limit over all of them, that limit is divided between them by priority, so
    /// that it is not simply the torrent with the most peers that takes it. With no limit
    /// set and torrents of different priority, what the line has been seen to carry is
    /// divided the same way: a low torrent gives way when a higher one can use the room.
    fn share_out(&self) {
        struct Moving {
            id: String,
            care: Care,
            speeds: [u64; 2],
            downloading: bool,
        }
        let settings = self.settings();
        let torrents = self.all();
        let moving: Vec<Moving> = torrents
            .iter()
            .filter(|t| !t.paused())
            .map(|t| {
                let (stats, id) = (t.stats(), t.id());
                Moving {
                    care: self.book.get(&id),
                    id,
                    speeds: [stats.down_rate as u64, stats.up_rate as u64],
                    downloading: !stats.finished,
                }
            })
            .collect();

        let mut order = self.order.lock().unwrap();
        let mut shares: HashMap<String, [Option<u64>; 2]> = HashMap::new();
        let limits = settings.speed_limits();
        for (way, limit) in [(DOWN, limits[DOWN]), (UP, limits[UP])] {
            let claimants: Vec<&Moving> = moving.iter().filter(|m| way == UP || m.downloading).collect();
            let claims: Vec<Claim> = claimants
                .iter()
                .map(|m| Claim {
                    priority: m.care.priority,
                    cap: [m.care.download_limit, m.care.upload_limit][way].map(u64::from),
                    speed: m.speeds[way],
                    given: order.shares.get(&m.id).and_then(|s| s[way]),
                })
                .collect();
            let uneven = claims.windows(2).any(|pair| pair[0].priority != pair[1].priority);
            let to_divide = match limit {
                // One torrent under a limit has all of it: nothing to divide.
                Some(limit) if claims.len() > 1 => Some(u64::from(limit)),
                None if uneven => Some(order.capacity[way].estimate(claims.iter().map(|c| c.speed).sum())),
                _ => None,
            };
            if limit.is_some() || !uneven {
                order.capacity[way].forget();
            }
            if let Some(amount) = to_divide {
                for (m, share) in claimants.iter().zip(shares::divide(amount, &claims)) {
                    shares.entry(m.id.clone()).or_default()[way] = Some(share);
                }
            }
        }

        let bps = |share: Option<u64>, own: Option<u32>| share.map(|s| s.min(u64::from(u32::MAX)) as u32).or(own).unwrap_or(0);
        for t in &torrents {
            let id = t.id();
            let care = self.book.get(&id);
            let share = shares.get(&id).copied().unwrap_or_default();
            t.set_limits(SpeedLimits::of(bps(share[DOWN], care.download_limit), bps(share[UP], care.upload_limit)));
        }
        order.shares = shares;
    }

    // ---------------------------------------------------------------- streaming

    /// A file of a torrent as a byte stream and its length. Reading waits for pieces that
    /// have not arrived, and the pieces at the read position are asked for first, so a player
    /// can open a file that is still downloading and seek in it.
    pub async fn open_stream(
        &self,
        id: &str,
        file: usize,
    ) -> anyhow::Result<(impl AsyncRead + AsyncSeek + Send + Unpin + 'static, u64)> {
        let t = self.torrent(id)?;
        let stream = t.asked(async |h| h.stream(file).await).await.context("the torrent is not to be had as it stands")?;
        let stream = stream.map_err(|why| anyhow!(why))?;
        let len = stream.len();
        Ok((stream, len))
    }

    /// The same stream as an address on this machine, for a player that opens URLs (HTTP with
    /// range requests). `None` if the stream endpoint could not start.
    pub fn stream_url(&self, id: &str, file: usize) -> anyhow::Result<Option<String>> {
        self.torrent(id)?;
        let info = self.infos.lock().unwrap().get(id).cloned().context("what the torrent is, is not known yet")?;
        let name = info.files.get(file).filter(|f| !f.padding).and_then(|f| f.path.last()).context("no such file in the torrent")?;
        Ok(self.streams.as_ref().map(|s| s.url(id, file, name)))
    }

    /// Where a file or a folder of a torrent is on disk, named by its path as the details
    /// give it (`/` between folders; empty for the torrent's own folder). Nothing that is
    /// not one of the torrent's files, or a folder of them, can be named this way: what the
    /// interface opens or shows goes through here.
    pub fn place_of(&self, id: &str, path: &str) -> anyhow::Result<PathBuf> {
        let t = self.torrent(id)?;
        let folder = t.kept().folder;
        if path.is_empty() {
            return Ok(folder);
        }
        let info = self.infos.lock().unwrap().get(id).cloned().context("what the torrent is, is not known yet")?;
        // By the names the details give them by, which are those they have now.
        let named: HashMap<usize, PathBuf> = self.session.named(&t).into_iter().collect();
        let files = info.files.iter().enumerate().filter(|(_, f)| !f.padding);
        // A file is where it is by the name it has on the disk, which is another than
        // it is shown by while it is not all here ([`path_now`]).
        if let Some((index, _)) = files.clone().find(|(index, f)| path_now(&named, *index, &f.path) == path)
            && let Some(way) = named.get(&index)
        {
            return Ok(folder.join(way));
        }
        place_in(&folder, files.map(|(index, f)| path_now(&named, index, &f.path)), path)
            .with_context(|| format!("no such file or folder in the torrent: {path}"))
    }

    // ---------------------------------------------------------------- settings

    pub fn settings(&self) -> Settings {
        self.settings.read().unwrap().clone()
    }

    /// The settings as they are, to be changed and given to [`Engine::apply_settings`], and
    /// the hold that keeps every other change waiting until the hold is let go of.
    fn settings_to_change(&self) -> (ChangingSettings<'_>, Settings) {
        // Nothing is kept under the lock, so one a panic let go of is as good as any.
        let held = ChangingSettings(self.changing_settings.lock().unwrap_or_else(PoisonError::into_inner));
        (held, self.settings())
    }

    /// Saves the settings and applies what can be applied to a running session (speed limits,
    /// the queue, the download folder of new torrents). Returns whether the rest needs a restart.
    pub fn update_settings(&self, new: Settings) -> anyhow::Result<bool> {
        let (held, _) = self.settings_to_change();
        self.update_held_settings(&held, new)
    }

    /// [`Engine::update_settings`], with the settings as whoever shows them has them:
    /// what is said there is as it is said, and a setting that is not said at all stays
    /// as it is. An app that was made before a setting was does not know of it, and
    /// is not to put it back as it was at first by saving the ones it does know.
    pub fn update_settings_given(&self, given: serde_json::Value) -> anyhow::Result<bool> {
        let (held, now) = self.settings_to_change();
        let (serde_json::Value::Object(mut all), serde_json::Value::Object(given)) = (serde_json::to_value(&now)?, given)
        else {
            bail!("settings are names and what each is set to");
        };
        all.extend(given);
        let new = serde_json::from_value(serde_json::Value::Object(all)).context("the settings as they were given")?;
        self.update_held_settings(&held, new)
    }

    /// Keeps these addresses out from now, each an address, a range (`1.2.3.4-1.2.3.9`)
    /// or a network (`1.2.3.0/24`): nobody there is connected to, nobody that comes from
    /// there is answered, and whoever of them is a peer of some torrent is parted from.
    /// Kept with the settings.
    pub fn ban(&self, addresses: &[String]) -> anyhow::Result<()> {
        let (held, mut settings) = self.settings_to_change();
        for said in addresses.iter().map(|said| said.trim()) {
            let range = torrent_core::kept_out::range(said).with_context(|| format!("not an address, a range of them or a network: {said}"))?;
            if !settings.banned.iter().any(|kept| torrent_core::kept_out::range(kept) == Some(range)) {
                settings.banned.push(said.to_owned());
            }
        }
        // Nothing is written for nothing said, or for what was said before.
        if settings.banned == self.settings().banned {
            return Ok(());
        }
        self.apply_settings(&held, settings).map(drop)
    }

    /// Lets in again what was kept out by hand: each as it is written among those kept
    /// out, or as anything that names the same addresses.
    pub fn unban(&self, addresses: &[String]) -> anyhow::Result<()> {
        let (held, mut settings) = self.settings_to_change();
        let let_in: Vec<_> = addresses.iter().map(|said| (said.trim(), torrent_core::kept_out::range(said))).collect();
        settings.banned.retain(|kept| {
            let range = torrent_core::kept_out::range(kept);
            !let_in.iter().any(|(said, of)| *said == kept.trim() || (of.is_some() && *of == range))
        });
        if settings.banned == self.settings().banned {
            return Ok(());
        }
        self.apply_settings(&held, settings).map(drop)
    }

    /// Reads the list of addresses to keep out again, as it is in its file now: for one
    /// that was replaced by a newer. What it came to is in the snapshot.
    pub fn read_ip_filter_again(&self) {
        let (_held, settings) = self.settings_to_change();
        self.keep_out(&settings, true);
    }

    /// Has the client keep out those the settings say: the list read again if it is
    /// another file's by now, or if that is asked for.
    fn keep_out(&self, settings: &Settings, again: bool) {
        let file = kept_out::file_of(settings.ip_filter.as_ref());
        let listed = || self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        // Read with nobody kept waiting who would know what it came to the last time:
        // one change of the settings at a time is all that reads it.
        if again || !listed().is_of(file) {
            let read = Listed::read(file);
            if let Some(why) = &read.failed {
                tracing::warn!("the list of addresses to keep out: {why}");
            }
            *listed() = read;
        }
        let out = listed().with(&settings.banned);
        self.session.client().keep_out(out);
    }

    /// [`Engine::update_settings`], by one who holds the settings already.
    fn update_held_settings(&self, held: &ChangingSettings, mut new: Settings) -> anyhow::Result<bool> {
        new.alt_schedule.check()?;
        // Each watched folder once, and a folder that can be found.
        let mut folders = HashSet::new();
        new.watch.retain(|w| folders.insert(w.folder.clone()));
        if let Some(w) = new.watch.iter().find(|w| !w.folder.is_absolute()) {
            bail!("not a folder to watch: {}", w.folder.display());
        }
        {
            // Which set of speed limits holds is not a setting among the others (see
            // [`Settings::alt_limits`]). A schedule that is new or changed is followed from
            // this moment: what it says holds now.
            let now = self.settings.read().unwrap();
            // Nor are the categories: they are made and changed where they are used.
            new.categories = now.categories.clone();
            // Nor the folders saved into of late, which are kept as torrents are added.
            new.recent_folders = now.recent_folders.clone();
            // Nor those kept out by hand, who are named where they are seen.
            new.banned = now.banned.clone();
            new.alt_limits = now.alt_limits;
            if new.alt_schedule.on && new.alt_schedule != now.alt_schedule {
                let says = new.alt_schedule.holds(schedule::now().0);
                self.clock.lock().unwrap().0.look(says, false);
                new.alt_limits = says;
            }
        }
        self.apply_settings(held, new)
    }

    /// [`Engine::update_settings`], with which set of speed limits holds taken from `new` too.
    /// Only one who holds the settings (see [`Engine::settings_to_change`]) saves them.
    fn apply_settings(&self, _held: &ChangingSettings, new: Settings) -> anyhow::Result<bool> {
        if new.download_folder.as_os_str().is_empty() {
            bail!("the download folder is empty");
        }
        if new.seed_ratio.is_some_and(|r| !r.is_finite() || r < 0.0) {
            bail!("a ratio is a number, zero or more");
        }
        new.save(&self.settings_file)?;
        let [down, up] = new.speed_limits();
        self.session.client().set_limits(SpeedLimits::of(down.unwrap_or(0), up.unwrap_or(0)));
        let restart = self.started_with.needs_restart(&new);
        let out_as_they_were = {
            let now = self.settings.read().unwrap();
            now.ip_filter == new.ip_filter && now.banned == new.banned
        };
        if !out_as_they_were {
            self.keep_out(&new, false);
        }
        *self.settings.write().unwrap() = new;
        self.share_out();
        self.disorder.notify_one();
        Ok(restart)
    }

    /// Whether settings saved since the start are waiting for a restart.
    pub fn restart_pending(&self) -> bool {
        self.started_with.needs_restart(&self.settings.read().unwrap())
    }

    fn all(&self) -> Vec<Arc<Torrent>> {
        self.session.all()
    }

    fn torrent(&self, id: &str) -> anyhow::Result<Arc<Torrent>> {
        let hash = (id.len() == 40).then(|| ids::from_hex::<20>(id)).flatten().context("not a torrent id")?;
        self.session.get(&hash).context("no such torrent")
    }

    /// What feeds and the addresses of .torrent files are asked through: by the one
    /// network everything goes by, where there is one, as it is now; and nothing is
    /// asked while that is away. (A name is still asked after by the system.)
    fn web(&self) -> anyhow::Result<reqwest::Client> {
        let Some(network) = self.started_with.network() else { return Ok(self.web.clone()) };
        anyhow::ensure!(torrent_drive::network(network).is_some(), NETWORK_AWAY);
        web_client(&self.started_with, Some(network))
    }

    fn summarize(&self, t: &Torrent, stats: &torrent_drive::Stats) -> TorrentSummary {
        let mut s = summarize(t, stats);
        let care = self.book.get(&s.id);
        // Held by the queue. (One held while its files were being checked is there too:
        // its files are read when its turn comes.)
        // So is one that has everything and waits its turn to seed.
        if matches!(s.state, TorrentState::Paused | TorrentState::Completed) && care.waiting {
            s.state = TorrentState::Queued;
        }
        // Its files are being moved, whatever it was doing before.
        if self.moving.lock().unwrap().contains(&s.id) || stats.moved.is_some() {
            s.state = TorrentState::Moving;
            let (moved_bytes, total_bytes) = stats.moved.unwrap_or_default();
            s.moving = Some(MoveView { moved_bytes, total_bytes });
        }
        if s.state != TorrentState::Downloading {
            s.holdup = None;
        } else if s.download_speed == 0 && self.session.client().only_by_there() == Some(false) {
            // With the one network everything goes by away, that is why nothing comes.
            s.holdup = Some(Holdup { why: HoldupWhy::NetworkAway, count: 0 });
        }
        s.in_order = care.in_order;
        (s.uploaded_bytes, s.seeded_secs) = self.counted(&s.id);
        s.seeding = care.seeding;
        (s.seed_ratio, s.seed_minutes) = self.seed_limits(&care);
        s.seeded_enough = s.state == TorrentState::Completed && seeded_enough(s.uploaded_bytes, s.total_bytes, s.seeded_secs, (s.seed_ratio, s.seed_minutes));
        let info = self.infos.lock().unwrap().get(&s.id).cloned();
        // Read before the client says how big it is: as big as its files are.
        if let (Some((done, of)), 0, Some(info)) = (stats.checking, s.total_bytes, &info) {
            s.total_bytes = info.files.iter().filter(|f| !f.padding).map(|f| f.length).sum();
            s.progress_bytes = checked(s.total_bytes, done, of);
        }
        s.check = stats.check.as_ref().map(|report| {
            let names = report
                .lost_files
                .iter()
                .take(LOST_NAMES)
                .filter_map(|(file, _)| info.as_ref()?.files.get(*file).map(|f| f.path.join("/")))
                .collect();
            CheckResult {
                asked: report.asked,
                finished_at: report.finished.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                took_ms: report.took.as_millis() as u64,
                checked_bytes: report.hashed,
                total_pieces: report.pieces,
                good_pieces: report.good,
                lost_pieces: report.lost,
                lost_bytes: report.lost_bytes,
                found_pieces: report.found,
                found_bytes: report.found_bytes,
                lost_files: report.lost_files.len(),
                lost_names: names,
            }
        });
        s.priority = care.priority;
        s.category = care.category.clone();
        s.tags = care.tags.iter().cloned().collect();
        s.download_limit = care.download_limit;
        s.upload_limit = care.upload_limit;
        let share = self.order.lock().unwrap().shares.get(&s.id).copied().unwrap_or_default();
        s.download_share = share[DOWN];
        s.upload_share = share[UP];
        // A row's map is of what was asked for: with one file of two chosen and there, it is
        // full. It is drawn as it was last drawn, and is drawn anew by the round of keeping
        // order: of one that has everything there, it costs nothing.
        s.pieces = match s.state {
            TorrentState::Seeding | TorrentState::Completed => vec![255; ROW_MAP],
            TorrentState::Checking => Vec::new(),
            _ => self.maps.lock().unwrap().get(&s.id).map(|m| m.map.clone()).unwrap_or_default(),
        };
        s
    }
}

/// `have` is one bit per piece, the first piece in the highest bit of the first byte.
/// What a rule is to download from a feed: an entry, or the releases of one episode, to
/// be tried in turn until one is added.
struct FeedDownload {
    rule: FeedRule,
    /// Each one's id, title, and what to add.
    releases: Vec<(String, String, String)>,
    episode: Option<String>,
}

/// Seconds since 1970.
fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
fn has_piece(have: &[u8], piece: usize) -> bool {
    have.get(piece / 8).is_some_and(|b| b & (0x80 >> (piece % 8)) != 0)
}

/// Returns, for each of `stretches` equal runs of `pieces` pieces, the share of them
/// present (0-255). Fewer pieces than stretches get one stretch per piece.
fn stretch_fill(pieces: usize, stretches: usize, has: impl Fn(usize) -> bool) -> Vec<u8> {
    let stretches = stretches.min(pieces);
    (0..stretches)
        .map(|s| {
            let (from, to) = (s * pieces / stretches, (s + 1) * pieces / stretches);
            let present = (from..to).filter(|&i| has(i)).count();
            // Something there must show, and only everything there may look full.
            match present {
                0 => 0,
                n if n == to - from => 255,
                n => ((n * 255) / (to - from)).clamp(1, 254) as u8,
            }
        })
        .collect()
}

/// Which pieces of a torrent hold something of the files chosen for download; `None`
/// when all of its files are.
fn chosen_pieces(info: &Info, wanted: &Want) -> Option<Vec<bool>> {
    let files = info.files.len();
    let wanted = wanted_files(wanted, files);
    if wanted.iter().all(|&w| w) {
        return None;
    }
    let layout = &info.layout;
    let ranges = (0..files).filter(|&f| wanted[f] && !info.files[f].padding).map(|f| {
        let pieces = layout.pieces_of(f);
        pieces.start as usize..pieces.end as usize
    });
    Some(pieces_of(info.piece_count() as usize, ranges))
}

/// A row's map of a torrent: of the files chosen for download, from the first of them to
/// the last.
fn row_map(info: &Info, wanted: &Want, have: &Bitfield) -> Vec<u8> {
    match chosen_pieces(info, wanted) {
        Some(chosen) => {
            let asked: Vec<u32> = (0..have.len()).filter(|&i| chosen.get(i as usize).copied().unwrap_or(true)).collect();
            stretch_fill(asked.len(), ROW_MAP, |i| have.get(asked[i]))
        }
        None => stretch_fill(have.len() as usize, ROW_MAP, |i| have.get(i as u32)),
    }
}

/// Whether a torrent's file is wanted, as the list has it.
/// Which of a torrent's `files` are chosen for download, as the list keeps that: in one
/// pass, however many files there are and however many of them were chosen.
fn wanted_files(wanted: &Want, files: usize) -> Vec<bool> {
    match wanted {
        Want::All => vec![true; files],
        Want::Only(only) => chosen_files(files, only.iter().map(|&f| f as usize)),
        Want::Each(each) => (0..files).map(|f| each.get(f).is_none_or(|&p| p != SKIP)).collect(),
    }
}

/// Whether a file's name is one a pattern stands for: `*` for any letters or none, `?`
/// for any one, everything else for itself, a capital letter as a small one.
fn named_so(pattern: &str, name: &str) -> bool {
    let lower = |text: &str| text.chars().flat_map(char::to_lowercase).collect::<Vec<char>>();
    let (pattern, name) = (lower(pattern.trim()), lower(name));
    // Where the last `*` was, and how much of the name it had taken: gone back to
    // and given one letter more when what comes after it does not fit.
    let (mut p, mut n, mut star) = (0, 0, None);
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(&c) if c == '?' || c == name[n] => (p, n) = (p + 1, n + 1),
            _ => match star {
                Some((at, taken)) => (p, n, star) = (at + 1, taken + 1, Some((at, taken + 1))),
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// The files, by index, that are not fetched unless asked for: those whose own names
/// (and not the folders they are in) one of the patterns stands for.
fn skipped(patterns: &[String], files: &[FileEntry]) -> Vec<usize> {
    let patterns: Vec<&str> = patterns.iter().map(|pattern| pattern.trim()).filter(|pattern| !pattern.is_empty()).collect();
    let name = |file: &FileEntry| file.path.rsplit('/').next().unwrap_or_default().to_owned();
    files.iter().filter(|file| patterns.iter().any(|pattern| named_so(pattern, &name(file)))).map(|file| file.index).collect()
}

/// A torrent's trackers with those every new torrent is given
/// ([`Settings::trackers_for_new`]) after them, in tiers of their own: but for one
/// it has already, and all of them for a private torrent.
fn with_those_for_new(own: &[Vec<String>], for_new: &[String], private: bool) -> Vec<Vec<String>> {
    let mut trackers = own.to_vec();
    if private {
        return trackers;
    }
    let mut tier: Vec<String> = Vec::new();
    // (Cut at line ends by hand: an entry with nothing in it is an empty line too.)
    for line in for_new.iter().flat_map(|typed| typed.split('\n')).map(str::trim).chain([""]) {
        if line.is_empty() {
            if !tier.is_empty() {
                trackers.push(std::mem::take(&mut tier));
            }
        } else if address(line).is_ok() && !trackers.iter().flatten().chain(&tier).any(|has| has == line) {
            tier.push(line.to_owned());
        }
    }
    trackers
}

/// Of `files`, those `chosen`: a choice that names a file past the last names none.
fn chosen_files(files: usize, chosen: impl IntoIterator<Item = usize>) -> Vec<bool> {
    let mut each = vec![false; files];
    for f in chosen {
        if let Some(file) = each.get_mut(f) {
            *file = true;
        }
    }
    each
}

/// How much a file that is wanted is wanted, by its priority among the torrent's files:
/// nothing of a lower one is asked for while a peer has something of a higher one.
fn file_priority(care: &Care, file: usize) -> u8 {
    match care.files.get(&file).copied().unwrap_or_default() {
        Priority::High => HIGHEST,
        Priority::Normal => NORMAL,
        Priority::Low => 1,
    }
}

/// The pieces, of so many, that are in one of the ranges.
fn pieces_of(pieces: usize, ranges: impl Iterator<Item = std::ops::Range<usize>>) -> Vec<bool> {
    let mut chosen = vec![false; pieces];
    for range in ranges {
        for c in chosen.iter_mut().take(range.end).skip(range.start) {
            *c = true;
        }
    }
    chosen
}

/// The stretches of a map of the whole torrent (see [`stretch_fill`]) that hold something
/// of the files chosen for download. The rest is nobody's to wait for.
fn chosen_stretches(chosen: &[bool], stretches: usize) -> Vec<bool> {
    let pieces = chosen.len();
    let stretches = stretches.min(pieces);
    (0..stretches).map(|s| chosen[s * pieces / stretches..(s + 1) * pieces / stretches].iter().any(|&c| c)).collect()
}

/// The client as the settings have it, with peers coming to `port`.
fn client_config(s: &Settings, state: &Path, port: u16) -> anyhow::Result<Config> {
    let [down, up] = s.speed_limits();
    let proxy = s.proxy.as_deref().map(str::trim).filter(|p| !p.is_empty());
    // A proxy that cannot be gone through is not gone around: what it was set to hide
    // would be told to everybody.
    let proxy = proxy.map(|p| Proxy::parse(p).map_err(|e| anyhow!("the proxy in the settings: {e}"))).transpose()?;
    let trackers_by = trackers_by(s)?;
    let mut config = Config {
        listen: (Ipv4Addr::UNSPECIFIED, port).into(),
        dht: s.dht.then(|| DhtConfig {
            routers: ROUTERS.map(str::to_owned).to_vec(),
            state: Some(state.join("dht.nodes")),
            ..DhtConfig::default()
        }),
        lsd: s.local_discovery.then(LsdConfig::default),
        // A web seed is as much of a stranger's choosing as a tracker is.
        local_trackers: s.local_trackers,
        nearby_web_seeds: s.local_trackers,
        tracker_tiers: Tiers { every_tracker: s.announce_every_tracker, every_tier: s.announce_every_tier },
        forward: s.upnp.then(ForwardConfig::default),
        transport: if s.utp { Transport::Both } else { Transport::Tcp },
        limits: SpeedLimits::of(down.unwrap_or(0), up.unwrap_or(0)),
        encryption: match s.encryption {
            Hiding::Preferred => Encryption::Preferred,
            Hiding::Required => Encryption::Required,
            Hiding::Off => Encryption::Off,
        },
        nameless: s.anonymous,
        preallocate: s.preallocate,
        mark_unfinished: s.mark_unfinished,
        proxy,
        trackers_by,
        only_by: s.network().map(str::to_owned),
        ..Config::default()
    };
    if let Some(peers) = s.peers_per_torrent {
        config.most_peers = peers.max(1);
    }
    config.most_peers_in_all = Some(s.connections.unwrap_or(crate::settings::CONNECTIONS).max(1));
    if let Some(slots) = s.upload_slots {
        config.torrent.upload_slots = slots.max(1);
    }
    config.upload_slots_in_all = s.upload_slots_all.map(|slots| slots.max(1));
    config.dscp = s.dscp.map(|class| class.min(63));
    Ok(config)
}

/// Why nothing is asked of the web while the one network everything goes by is away.
const NETWORK_AWAY: &str = "the network everything is to go by is not there";

/// Asks the system after a name for the web client, while the network of this name is
/// there and not otherwise: the system asks by whichever network is left.
struct WhileThere(String);

impl reqwest::dns::Resolve for WhileThere {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let network = self.0.clone();
        Box::pin(async move {
            // Looked at by the one that asks, right before it does, and not by one
            // that then waits its turn to ask.
            let asking = tokio::task::spawn_blocking(move || {
                if torrent_drive::network(&network).is_none() {
                    return Err(std::io::Error::new(std::io::ErrorKind::NotConnected, NETWORK_AWAY));
                }
                std::net::ToSocketAddrs::to_socket_addrs(&(name.as_str(), 0)).map(|found| found.collect::<Vec<_>>())
            });
            let found: Vec<SocketAddr> = asking.await??;
            Ok(Box::new(found.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// How trackers are asked, as the settings have it ([`Settings::proxy_trackers`]): as
/// everything else is, with nothing said; from here; or through a proxy of their own.
fn trackers_by(s: &Settings) -> anyhow::Result<TrackersBy> {
    Ok(match s.proxy_trackers.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        None => TrackersBy::AsPeers,
        Some(direct) if direct.eq_ignore_ascii_case("direct") => TrackersBy::Directly,
        // One that cannot be gone through is not gone around, as of the other.
        Some(p) => TrackersBy::Proxy(Proxy::parse(p).map_err(|e| anyhow!("the proxy for trackers in the settings: {e}"))?),
    })
}

/// What feeds and the addresses of .torrent files are asked through: the proxy
/// trackers are asked through, which is that of the settings unless another is said
/// for them, and by `network` and no other, if one is given.
fn web_client(s: &Settings, network: Option<&str>) -> anyhow::Result<reqwest::Client> {
    let mut client = reqwest::Client::builder();
    // Nor is a feed, or wherever a torrent's file is, told what asks it by one that
    // keeps to itself what it is.
    if !s.anonymous {
        client = client.user_agent(CLIENT_NAME);
    }
    if let Some(name) = network {
        // A name is asked after only while that network is there, looked at each time
        // one is: the first, and whichever an answer sends us on to.
        client = client.dns_resolver(Arc::new(WhileThere(name.to_owned())));
        // By its name where a socket is held to a network by that, each time one is
        // made; and elsewhere by an address the network has now.
        #[cfg(any(
            target_os = "android",
            target_os = "fuchsia",
            target_os = "illumos",
            target_os = "ios",
            target_os = "linux",
            target_os = "macos",
            target_os = "solaris",
            target_os = "tvos",
            target_os = "visionos",
            target_os = "watchos",
        ))]
        {
            client = client.interface(name);
        }
        #[cfg(not(any(
            target_os = "android",
            target_os = "fuchsia",
            target_os = "illumos",
            target_os = "ios",
            target_os = "linux",
            target_os = "macos",
            target_os = "solaris",
            target_os = "tvos",
            target_os = "visionos",
            target_os = "watchos",
        )))]
        {
            let there = torrent_drive::network(name).context(NETWORK_AWAY)?;
            let ours = there.v4.map(std::net::IpAddr::from).or(there.v6.map(std::net::IpAddr::from));
            client = client.local_address(ours.context(NETWORK_AWAY)?);
        }
    }
    let of_all = s.proxy.as_deref().map(str::trim).filter(|p| !p.is_empty());
    let proxy = match trackers_by(s)? {
        TrackersBy::AsPeers => of_all.map(|p| Proxy::parse(p).map_err(|e| anyhow!("the proxy in the settings: {e}"))).transpose()?,
        TrackersBy::Directly => None,
        TrackersBy::Proxy(theirs) => Some(theirs),
    };
    if let Some(proxy) = proxy {
        // As this client reads it: `httph` is the engine's own word, and a proxy of
        // the web is given names by whoever asks it anything.
        client = client.proxy(reqwest::Proxy::all(proxy.address()).context("the proxy in the settings")?);
    }
    client.build().context("making the web client")
}

/// What a torrent goes by: its own name, the link's until that is known, or its id.
fn name_of(t: &Torrent) -> String {
    t.stats().name.or_else(|| t.kept().name).unwrap_or_else(|| t.id())
}

/// It is not in the client, or stands still there: it can go no further as it is.
fn broken(t: &Torrent, stats: &torrent_drive::Stats) -> bool {
    t.error().is_some() || stats.error.is_some()
}

fn summarize(t: &Torrent, stats: &torrent_drive::Stats) -> TorrentSummary {
    let paused = t.paused();
    let state = if broken(t, stats) {
        TorrentState::Error
    } else if stats.checking.is_some() {
        TorrentState::Checking
    } else {
        match (paused, stats.finished) {
            (false, true) => TorrentState::Seeding,
            (false, false) => TorrentState::Downloading,
            (true, true) => TorrentState::Completed,
            (true, false) => TorrentState::Paused,
        }
    };
    let (download_speed, upload_speed) = (stats.down_rate as u64, stats.up_rate as u64);
    let total_bytes = if stats.described { stats.wanted } else { 0 };
    let left = if stats.described { stats.left.min(stats.wanted) } else { 0 };
    // While its files are read, how far that has come, as a part of the torrent: it is
    // not known before what of it is here.
    let (total_bytes, left) = match stats.checking {
        Some((done, of)) if of > 0 => {
            let total = if total_bytes > 0 { total_bytes } else { stats.size };
            (total, total - checked(total, done, of))
        }
        _ => (total_bytes, left),
    };
    TorrentSummary {
        id: t.id(),
        order: t.order,
        name: name_of(t),
        category: None,
        tags: Vec::new(),
        state,
        error: t.error().or_else(|| stats.error.clone()),
        away: state == TorrentState::Error && t.away(),
        files_gone: state == TorrentState::Error && t.files_gone(),
        progress_bytes: total_bytes - left,
        total_bytes,
        uploaded_bytes: stats.uploaded,
        seeded_secs: 0,
        seeding: SeedRule::Common,
        seed_ratio: None,
        seed_minutes: None,
        seeded_enough: false,
        download_speed,
        upload_speed,
        eta_secs: (state == TorrentState::Downloading && download_speed > 0 && stats.described).then(|| left / download_speed),
        peers_connected: stats.peers as u32,
        peers_seen: (stats.peers + stats.known) as u32,
        output_folder: t.kept().folder.to_string_lossy().into_owned(),
        priority: Priority::default(),
        download_limit: None,
        upload_limit: None,
        download_share: None,
        upload_share: None,
        pieces: Vec::new(),
        in_order: false,
        super_seed: t.super_seed(),
        check: None,
        moving: None,
        holdup: holdup_of(state, stats),
    }
}

/// Why nothing is coming to a torrent, as a person is told: of one that is downloading
/// and nothing else. That its pieces are being hashed is no holdup to speak of. Not
/// while the speed that is said of it is of what came a moment ago: nothing is said to
/// be coming beside a reason why nothing is, nor a time left by it.
fn holdup_of(state: TorrentState, stats: &torrent_drive::Stats) -> Option<Holdup> {
    use torrent_core::torrent::Holdup as Core;
    let nothing_comes = state == TorrentState::Downloading && stats.down_rate as u64 == 0;
    let (why, count) = match stats.holdup.filter(|_| nothing_comes)? {
        Core::NoPeers => (HoldupWhy::NoPeers, 0),
        Core::NobodyHasIt { pieces } => (HoldupWhy::NobodyHasIt, pieces),
        Core::AllChoking { peers } => (HoldupWhy::AllChoking, peers),
        Core::PeersSilent { peers } => (HoldupWhy::PeersSilent, peers),
        Core::Checking { .. } => return None,
    };
    Some(Holdup { why, count })
}

/// The part `done` of `of` of `total`.
fn checked(total: u64, done: u32, of: u32) -> u64 {
    (u128::from(total) * u128::from(done.min(of)) / u128::from(of.max(1))) as u64
}

/// A torrent that was looked at, as it is offered to be added.
fn resolved(
    hash: InfoHash,
    info: &Info,
    torrent_file: Option<Vec<u8>>,
    trackers: Vec<Vec<String>>,
    web_seeds: Vec<String>,
    peers: Vec<SocketAddr>,
) -> Resolved {
    let files = info
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.padding)
        .map(|(index, f)| {
            let path = f.path.join("/");
            FileEntry { index, kind: media::kind(&path), path, length: f.length, progress_bytes: 0, included: true, priority: Priority::default() }
        })
        .collect();
    Resolved {
        id: ids::to_hex(&hash.id()),
        hash,
        name: info.name.clone(),
        files,
        file_count: info.files.len(),
        // A torrent of one file is that file in the folder it is saved into; one that is a
        // folder is a folder of its name there.
        subfolder: if info.single_file { PathBuf::new() } else { PathBuf::from(&info.name) },
        torrent_file,
        trackers,
        web_seeds,
        peers,
        private: info.private,
    }
}

/// Whether two folders are on the same disk, as far as the system says: of a folder that
/// is not there yet, the nearest one above it that is.
fn same_disk(one: &Path, other: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let disk = |path: &Path| path.ancestors().find_map(|at| std::fs::metadata(at).ok()).map(|is| is.dev());
        disk(one).is_some_and(|one| disk(other) == Some(one))
    }
    #[cfg(not(unix))]
    {
        one.components().next() == other.components().next()
    }
}

/// The files of a torrent, by index, that exist in `folder` already.
fn existing(folder: &Path, files: &[FileEntry]) -> Vec<usize> {
    // In a folder that is not reached by name, as whoever opens the files there has
    // it: and one that could not say is taken to have the file, which is then read
    // before anything is written to it.
    let there = |path: &Path| match torrent_drive::length_in_storage(path) {
        Some(said) => said.map_or(true, |is| is.is_some()),
        None => path.exists(),
    };
    // By its own name, or by the one a file that is not all here goes by: such a file
    // is the torrent's as much, left by it when it was last here.
    let unfinished = |f: &FileEntry| folder.join(format!("{}{}", f.path, torrent_drive::UNFINISHED));
    files.iter().filter(|f| there(&folder.join(&f.path)) || there(&unfinished(f))).map(|f| f.index).collect()
}

/// The addresses in what a person typed or pasted: one to a line, blank lines between
/// them or not (as tracker lists are passed around).
fn tracker_urls(typed: &[String]) -> anyhow::Result<Vec<String>> {
    typed.iter().flat_map(|t| t.lines()).map(str::trim).filter(|line| !line.is_empty()).map(address).collect()
}

/// An address as it was typed, if it is one: of a tracker, a web seed. It is kept as
/// it was typed, which is how a torrent's own are known by.
fn address(typed: &str) -> anyhow::Result<String> {
    let url: url::Url = typed.parse().ok().with_context(|| format!("not an address: {typed}"))?;
    anyhow::ensure!(url.has_host(), "not an address: {typed}");
    Ok(typed.to_owned())
}

/// Web seeds as they are typed: http and https addresses, one to a line.
fn web_seed_urls(typed: &[String]) -> anyhow::Result<Vec<String>> {
    let urls = tracker_urls(typed)?;
    if let Some(other) = urls.iter().find(|u| !(u.to_ascii_lowercase().starts_with("http://") || u.to_ascii_lowercase().starts_with("https://"))) {
        bail!("a web seed is an http or https address: {other}");
    }
    Ok(urls)
}

/// The files in a watched folder that are there to be added (.torrent, and .magnet with
/// links in it), each with its size and when it was last written.
fn watched_files(folder: &Path) -> Vec<(PathBuf, (u64, Option<std::time::SystemTime>))> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            let wanted = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent") || e.eq_ignore_ascii_case("magnet"));
            let meta = entry.metadata().ok().filter(|m| wanted && m.is_file())?;
            Some((path, (meta.len(), meta.modified().ok())))
        })
        .collect()
}

/// The file or folder a torrent is made of, as it was given.
fn source_path(path: &str) -> anyhow::Result<PathBuf> {
    let path = PathBuf::from(path.trim());
    anyhow::ensure!(path.is_absolute(), "not a file or a folder: {}", path.display());
    Ok(path)
}

/// Trackers as they are typed, for a new torrent or one there is, an address to a line: an empty line
/// begins the next tier.
fn tracker_tiers(typed: &[String]) -> anyhow::Result<Vec<Vec<String>>> {
    let mut tiers: Vec<Vec<String>> = vec![Vec::new()];
    // (Cut at line ends by hand: an entry with nothing in it is an empty line too.)
    for line in typed.iter().flat_map(|t| t.split('\n')).map(str::trim) {
        if line.is_empty() {
            if tiers.last().is_some_and(|tier| !tier.is_empty()) {
                tiers.push(Vec::new());
            }
            continue;
        }
        let url: url::Url = line.parse().ok().with_context(|| format!("not an address: {line}"))?;
        anyhow::ensure!(url.has_host(), "not an address: {line}");
        tiers.last_mut().expect("there is always a tier").push(line.to_owned());
    }
    tiers.retain(|tier| !tier.is_empty());
    Ok(tiers)
}

/// The name of a category or a tag, as it is kept: without the space around it, and one
/// that can be shown on a line.
fn label(name: &str) -> anyhow::Result<String> {
    let name = name.trim();
    anyhow::ensure!(!name.is_empty(), "a name is needed");
    anyhow::ensure!(name.chars().count() <= 64, "a name of 64 characters at the most: {name}");
    anyhow::ensure!(!name.chars().any(|c| c.is_control() || c == ','), "a name of one line, without commas: {name:?}");
    Ok(name.to_owned())
}

fn web_seed_entry(url: &str, state: WebSeedState) -> WebSeedEntry {
    let (status, message) = match state {
        WebSeedState::Waiting => (WebSeedStatus::Idle, None),
        WebSeedState::Asked => (WebSeedStatus::Working, None),
        WebSeedState::NoUse { times } => (WebSeedStatus::Failed, Some(format!("it was no use, {times} time(s) in a row"))),
        WebSeedState::Lied => (WebSeedStatus::Failed, Some("it gave what is not the torrent's, and is not asked again".to_owned())),
    };
    WebSeedEntry { url: url.to_owned(), status, message, downloaded_bytes: 0 }
}

/// A torrent's trackers as the list keeps them, tier by tier, each as the client says it
/// stands where it says so: one that is stopped has none in the client, and is shown
/// them all the same, asked nothing.
fn tracker_rows(kept: &[Vec<String>], asked: &[Tracker], paused: bool) -> Vec<TrackerEntry> {
    let by_url: HashMap<&str, &Tracker> = asked.iter().map(|t| (t.url.as_str(), t)).collect();
    let listed: HashSet<&str> = kept.iter().flatten().map(String::as_str).collect();
    let mut rows: Vec<TrackerEntry> = kept
        .iter()
        .enumerate()
        .flat_map(|(tier, urls)| urls.iter().map(move |url| (tier, url)))
        .map(|(tier, url)| match by_url.get(url.as_str()) {
            Some(tracker) => TrackerEntry { tier: tier as u32, ..tracker_entry(tracker, paused) },
            None => TrackerEntry {
                url: url.clone(),
                tier: tier as u32,
                status: if paused { TrackerStatus::Idle } else { TrackerStatus::Standby },
                message: None,
                peers: None,
                seeders: None,
                leechers: None,
                downloaded: None,
                last_at: None,
                next_in_secs: None,
            },
        })
        .collect();
    // And any the client has that the list does not: of a tier of their own after the rest.
    let more = asked.iter().filter(|t| !listed.contains(t.url.as_str()));
    let next = kept.len() as u32;
    rows.extend(more.map(|t| TrackerEntry { tier: next + t.tier as u32, ..tracker_entry(t, paused) }));
    rows
}

/// How a tracker of a torrent stands, for whoever looks: one of a torrent that is stopped
/// is asked nothing.
fn tracker_entry(tracker: &Tracker, paused: bool) -> TrackerEntry {
    let (status, message, answer) = match &tracker.state {
        // Not where a torrent may send us, or not a kind of tracker that is asked from here.
        TrackerState::Failed(Failure::NotAsked, why) => {
            let spoken = ["http://", "https://", "udp://"].iter().any(|s| tracker.url.to_ascii_lowercase().starts_with(s));
            (if spoken { TrackerStatus::Refused } else { TrackerStatus::Unsupported }, Some(why.clone()), None)
        }
        _ if paused => (TrackerStatus::Idle, None, None),
        TrackerState::NotAsked if tracker.next.is_some() => (TrackerStatus::Waiting, None, None),
        TrackerState::NotAsked => (TrackerStatus::Standby, None, None),
        TrackerState::Asking => (TrackerStatus::Asking, None, None),
        TrackerState::Answered { peers, seeders, leechers, warning } => {
            (TrackerStatus::Working, warning.clone(), Some((*peers as u32, *seeders, *leechers)))
        }
        TrackerState::Failed(_, why) => (TrackerStatus::Failed, Some(why.clone()), None),
    };
    let (now, counted) = (Instant::now(), tracker.scraped);
    TrackerEntry {
        url: tracker.url.clone(),
        tier: tracker.tier as u32,
        status,
        message,
        peers: answer.map(|(peers, ..)| peers),
        seeders: answer.and_then(|(_, seeders, _)| seeders.or(counted.map(|counted| counted.seeders))),
        leechers: answer.and_then(|(.., leechers)| leechers.or(counted.map(|counted| counted.leechers))),
        downloaded: answer.and(counted).map(|counted| counted.downloaded),
        last_at: None,
        // Rounded up: "in 0 s" is for a tracker that is due.
        next_in_secs: tracker.next.filter(|_| !paused).map(|at| {
            let d = at.saturating_duration_since(now);
            d.as_secs() + u64::from(d.subsec_nanos() > 0)
        }),
    }
}

/// A path inside a torrent with `/` between folders, whatever the OS writes.
/// Where `path` is under `folder`, if it is one of `files` (paths with `/` between
/// folders) or a folder of them.
/// The path of a file of a torrent as it is now, with `/` between folders: by the name
/// whoever has it gave it, if they did, and else by its own.
///
/// A file that is not all here may go by its name with something after it
/// ([`torrent_drive::UNFINISHED`]): that is where it is on the disk, and not what it is
/// called. It is shown by the name it will have, and found where it is ([`Engine::place_of`]).
fn path_now(named: &HashMap<usize, PathBuf>, index: usize, own: &[String]) -> String {
    let Some(way) = named.get(&index) else { return own.join("/") };
    let now = way.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/");
    let marked = |name: &str| name.len() > torrent_drive::UNFINISHED.len() && name.ends_with(torrent_drive::UNFINISHED);
    let its_own = own.last().is_some_and(|name| marked(name));
    match now.rsplit('/').next().filter(|name| marked(name) && !its_own) {
        Some(_) => now[..now.len() - torrent_drive::UNFINISHED.len()].to_owned(),
        None => now,
    }
}

fn place_in(folder: &Path, mut files: impl Iterator<Item = String>, path: &str) -> Option<PathBuf> {
    files
        .any(|file| file == path || file.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')))
        .then(|| path.split('/').fold(folder.to_owned(), |p, part| p.join(part)))
}

/// What a person pasted, as what it is.
enum Link {
    Magnet(magnet::Magnet),
    /// The address of a .torrent file.
    File(String),
}

/// What people paste: a magnet link, the address of a .torrent file, or a bare info hash.
fn normalize_link(link: &str) -> anyhow::Result<Link> {
    let link = link.trim();
    let lower = link.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(Link::File(link.to_owned()));
    }
    match magnet::parse_any(link) {
        Ok(magnet) => Ok(Link::Magnet(magnet)),
        Err(magnet::Error::NotALinkOrHash) => bail!("not a magnet link, a .torrent address or an info hash"),
        Err(e) => Err(anyhow!("not a magnet link that can be read: {e}")),
    }
}

/// Writes `bytes` to `file`, or, if something is there, to the first free name after it
/// ("Name 2.torrent", "Name 3.torrent"): made new, never over what is there, the check and the
/// making being one step of the file system's, so that nothing written meanwhile is replaced.
fn write_new(file: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = file.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut place = file.to_path_buf();
    for n in 2.. {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&place) {
            Ok(mut out) => {
                let written = out.write_all(bytes).and_then(|()| out.sync_all());
                if let Err(e) = written {
                    let _ = std::fs::remove_file(&place);
                    return Err(e);
                }
                return Ok(place);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 10_000 => {
                place = file.with_file_name(format!("{stem} {n}{ext}"));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_made_torrent_does_not_write_over_one_that_is_there() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-write-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Sintel.torrent");
        std::fs::write(&file, b"theirs").unwrap();
        let first = write_new(&file, b"ours").unwrap();
        let second = write_new(&file, b"ours again").unwrap();
        assert_eq!(first, dir.join("Sintel 2.torrent"));
        assert_eq!(second, dir.join("Sintel 3.torrent"));
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
        assert_eq!(std::fs::read(&second).unwrap(), b"ours again");
        let _ = std::fs::remove_dir_all(&dir);
    }
    use super::*;

    #[test]
    fn what_a_watched_folder_has_to_add() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-watch", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub.torrent")).unwrap();
        for name in ["a.torrent", "B.TORRENT", "links.magnet", "a.torrent.added", "b.torrent.failed", "notes.txt", "sub.torrent/inside.torrent"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let mut found: Vec<String> = watched_files(&dir).into_iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        found.sort();
        // Not what was dealt with before, not a folder, not what is in a folder inside.
        assert_eq!(found, ["B.TORRENT", "a.torrent", "links.magnet"]);
        assert!(watched_files(&dir.join("nowhere")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_torrents_own_files_and_folders_have_a_place() {
        let folder = Path::new("/downloads/Sintel");
        let files = || ["Sintel.mp4", "subs/Sintel_en.srt", "subs/more/Sintel_de.srt"].map(str::to_owned).into_iter();
        assert_eq!(place_in(folder, files(), "Sintel.mp4"), Some(folder.join("Sintel.mp4")));
        assert_eq!(place_in(folder, files(), "subs"), Some(folder.join("subs")));
        assert_eq!(place_in(folder, files(), "subs/more"), Some(folder.join("subs").join("more")));
        assert_eq!(place_in(folder, files(), "subs/more/Sintel_de.srt"), Some(folder.join("subs").join("more").join("Sintel_de.srt")));
        // Half a name is not a folder; nor is anything else.
        assert_eq!(place_in(folder, files(), "sub"), None);
        assert_eq!(place_in(folder, files(), "Sintel"), None);
        assert_eq!(place_in(folder, files(), "../Sintel.mp4"), None);
        assert_eq!(place_in(folder, files(), "subs/../../etc"), None);
        assert_eq!(place_in(folder, files(), "/etc/passwd"), None);
    }

    #[test]
    fn trackers_of_a_new_torrent() {
        let typed = ["https://one.example/announce\n udp://two.example:6969 \n\n\nhttps://spare.example/a".to_owned(), "".to_owned(), "udp://last.example:1".to_owned()];
        assert_eq!(
            tracker_tiers(&typed).unwrap(),
            [vec!["https://one.example/announce".to_owned(), "udp://two.example:6969".to_owned()], vec!["https://spare.example/a".to_owned()], vec!["udp://last.example:1".to_owned()]]
        );
        assert!(tracker_tiers(&[]).unwrap().is_empty());
        assert!(tracker_tiers(&["not an address".to_owned()]).is_err());
        assert!(source_path("relative/file").is_err());
    }

    #[test]
    fn names_of_categories_and_tags() {
        assert_eq!(label("  Films ").unwrap(), "Films");
        assert_eq!(label("кино 4K").unwrap(), "кино 4K");
        for bad in ["", "   ", "a,b", "two\nlines", &"x".repeat(65)] {
            assert!(label(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn trackers_as_they_are_typed() {
        let typed = ["udp://tracker.example:6969/announce\n\n  https://tracker.example/announce?key=1  \n".to_owned(), "http://[::1]:8080/a".to_owned()];
        let urls: Vec<String> = tracker_urls(&typed).unwrap().iter().map(|u| u.to_string()).collect();
        assert_eq!(urls, ["udp://tracker.example:6969/announce", "https://tracker.example/announce?key=1", "http://[::1]:8080/a"]);
        assert!(tracker_urls(&[]).unwrap().is_empty());
        for not in ["tracker.example:6969", "just words", "mailto:someone@example.org"] {
            let err = tracker_urls(&[not.to_owned()]).unwrap_err();
            assert!(err.to_string().contains(not), "{err}");
        }
    }

    #[test]
    fn what_is_given_adds_up_over_starts() {
        let mut count = Count { uploaded: 100, seeded_ms: 0, seen: 0, slow_ms: 0, idle_ms: 0 };
        count.give(10);
        count.give(25);
        assert_eq!(count.uploaded, 125);
        // Paused: the session counts nothing. Started again: it counts from nothing.
        count.give(0);
        count.give(0);
        assert_eq!(count.uploaded, 125);
        count.give(5);
        assert_eq!(count.uploaded, 130);
        // Started anew between two looks, and already giving.
        count.give(3);
        assert_eq!(count.uploaded, 133);
    }

    #[test]
    fn piece_maps() {
        let fill = |have: &[u8], pieces, stretches| stretch_fill(pieces, stretches, |i| has_piece(have, i));
        // 16 pieces: the first 8 present, then one of the next 4, then none.
        let have = [0b1111_1111, 0b0100_0000];
        assert_eq!(fill(&have, 16, 4), vec![255, 255, 63, 0]);
        // One present piece of many still shows; one missing of many is not "full".
        assert_eq!(fill(&[0b1000_0000, 0, 0, 0], 32, 1), vec![7]);
        assert_eq!(fill(&[0xff, 0xff, 0xff, 0xfe], 32, 1), vec![247]);
        // Fewer pieces than stretches: one stretch per piece.
        assert_eq!(fill(&[0b1010_0000], 3, 64), vec![255, 0, 255]);
        assert!(fill(&[], 0, 64).is_empty());
    }

    #[test]
    fn a_map_of_what_is_chosen() {
        // 16 pieces, two files: pieces 0 to 9 and 9 to 15 (they share piece 9). The
        // first is chosen and all there; of the second nothing is.
        let chosen = pieces_of(16, std::iter::once(0..10));
        assert_eq!(chosen.iter().filter(|&&c| c).count(), 10);
        let have = [0b1111_1111, 0b1100_0000];
        let asked: Vec<usize> = (0..16).filter(|&i| chosen[i]).collect();
        // Of what was asked for, everything is there: the row's map is full.
        assert_eq!(stretch_fill(asked.len(), 4, |i| has_piece(&have, asked[i])), vec![255; 4]);
        // Of the whole torrent it is not, and the map says which part nobody asked for.
        assert_eq!(stretch_fill(16, 4, |i| has_piece(&have, i)), vec![255, 255, 127, 0]);
        assert_eq!(chosen_stretches(&chosen, 4), vec![true, true, true, false]);
        // A file chosen in the middle, and one past the end of the torrent.
        assert_eq!(pieces_of(6, [2..4, 5..9].into_iter()), vec![false, false, true, true, false, true]);
        assert!(chosen_stretches(&[], 64).is_empty());
    }

    #[test]
    fn files_that_are_there_already() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-existing", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Extras")).unwrap();
        std::fs::write(dir.join("film.mkv"), b"somebody's own").unwrap();
        std::fs::write(dir.join("Extras").join("making of.mp4"), b"").unwrap();

        let file = |index, path: &str| FileEntry { index, path: path.into(), length: 1, progress_bytes: 0, included: true, priority: Priority::Normal, kind: None };
        let files = [file(0, "film.mkv"), file(1, "film.srt"), file(2, "Extras/making of.mp4")];
        assert_eq!(existing(&dir, &files), [0, 2]);
        assert!(existing(&dir.join("elsewhere"), &files).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn links_people_paste() {
        let hash = "cab507494d02ebb1178b38f2e9d7be299c86b862";
        let of = |link: Link| match link {
            Link::Magnet(magnet) => ids::to_hex(&magnet.info_hash.id()),
            Link::File(url) => url,
        };
        assert_eq!(of(normalize_link(&format!("  {hash}\n")).unwrap()), hash);
        assert_eq!(of(normalize_link(&format!("MAGNET:?xt=urn:btih:{hash}")).unwrap()), hash);
        assert_eq!(of(normalize_link(" https://example.org/a.torrent").unwrap()), "https://example.org/a.torrent");
        assert!(normalize_link("/home/me/a.torrent").is_err());
        assert!(normalize_link("").is_err());
    }

    /// Settings changed from many threads at once, as the apps' calls come (the Mac app's
    /// door and Tauri both run them side by side): no change fails, each is made to what
    /// the one before it left, and the file on disk has every one of them.
    #[tokio::test(flavor = "multi_thread")]
    async fn settings_changed_from_many_threads_at_once() {
        const THREADS: usize = 4;
        const ROUNDS: usize = 25;
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-settings", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let folder = |name: String| dir.join(name);
        // Off the network, which none of this needs; and folders saved into before, to be forgotten.
        let mut first = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (first.dht, first.upnp, first.local_discovery) = (false, false, false);
        first.recent_folders = (0..THREADS).map(|t| folder(format!("old {t}"))).collect();
        first.save(&state.join("settings.json")).unwrap();
        let engine = Engine::start(Paths { state: state.clone(), default_downloads: dir.join("downloads") }).await.unwrap();

        let errors = Mutex::new(Vec::new());
        tokio::task::block_in_place(|| {
            std::thread::scope(|scope| {
                for t in 0..THREADS {
                    let (engine, errors, folder) = (&engine, &errors, &folder);
                    scope.spawn(move || {
                        let failed = |what: &str, e: anyhow::Error| errors.lock().unwrap().push(format!("{what} on thread {t}: {e:#}"));
                        for k in 0..ROUNDS {
                            // As the settings window does: all of them, one of them changed.
                            let mut settings = engine.settings();
                            settings.seed_minutes = Some((t * ROUNDS + k) as u32 + 1);
                            if let Err(e) = engine.update_settings(settings) {
                                failed("update_settings", e);
                            }
                            // As adding a torrent to a folder of its own does.
                            engine.remember_folder(&folder(format!("new {t}")));
                            if let Err(e) = engine.forget_folders(Some(&folder(format!("old {t}")).to_string_lossy())) {
                                failed("forget_folders", e);
                            }
                            if let Err(e) = engine.save_category(&format!("category {t}-{k}"), None) {
                                failed("save_category", e);
                            }
                        }
                    });
                }
            })
        });
        let errors = errors.into_inner().unwrap();
        assert!(errors.is_empty(), "{} calls failed; the first: {}", errors.len(), errors[0]);

        let saved = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        assert_eq!(saved, engine.settings(), "what is on disk is what the engine has");
        let mut recent = saved.recent_folders.clone();
        recent.sort();
        assert_eq!(recent, (0..THREADS).map(|t| folder(format!("new {t}"))).collect::<Vec<_>>(), "every folder remembered, every old one forgotten");
        let mut categories: Vec<_> = saved.categories.iter().map(|c| c.name.clone()).collect();
        categories.sort();
        let mut every: Vec<_> = (0..THREADS).flat_map(|t| (0..ROUNDS).map(move |k| format!("category {t}-{k}"))).collect();
        every.sort();
        assert_eq!(categories, every, "no category lost");
        assert!(saved.seed_minutes.is_some_and(|m| (1..=(THREADS * ROUNDS) as u32).contains(&m)));
        let left: Vec<_> = std::fs::read_dir(&state).unwrap().map(|e| e.unwrap().file_name()).filter(|n| n.to_string_lossy().ends_with(".tmp")).collect();
        assert!(left.is_empty(), "files written to be renamed are all renamed: {left:?}");

        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trackers_of_a_stopped_torrent_are_shown_as_kept() {
        let kept = vec![vec!["udp://a.example:1337".to_owned(), "http://b.example/announce".to_owned()], vec!["https://c.example/announce".to_owned()]];
        let rows = tracker_rows(&kept, &[], true);
        let shown: Vec<(&str, u32)> = rows.iter().map(|r| (r.url.as_str(), r.tier)).collect();
        assert_eq!(shown, [("udp://a.example:1337", 0), ("http://b.example/announce", 0), ("https://c.example/announce", 1)]);
        assert!(rows.iter().all(|r| r.status == TrackerStatus::Idle && r.next_in_secs.is_none()));
        // Of one that runs, those the client does not have yet stand by.
        let rows = tracker_rows(&kept, &[], false);
        assert!(rows.len() == 3 && rows.iter().all(|r| r.status == TrackerStatus::Standby));
    }

    #[test]
    fn a_check_says_how_far_it_has_come() {
        assert_eq!(checked(1000, 1, 4), 250);
        assert_eq!(checked(1000, 9, 4), 1000);
        assert_eq!(checked(u64::MAX, 1, 2), u64::MAX / 2);
        assert_eq!(chosen_files(4, [3, 1, 9]), [false, true, false, true]);
    }

    /// An engine started where the engine before this one ran has that one's torrents in
    /// its list, as they were left: here the one of `fixtures/before`, stopped, with two
    /// of its three pieces by that engine's word. Started, its files are read.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_torrents_of_the_engine_before_are_in_the_list_of_this_one() {
        const HASH: &str = "ff01542c569421e3e826415294f1e6fc532cdc18";
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-before", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (state, files) = (dir.join("state"), dir.join("files/as it is called"));
        let old = state.join("session");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("a.bin"), vec![7; 40_000]).unwrap();
        let folder = serde_json::to_string(&files).unwrap();
        std::fs::write(old.join("session.json"), include_str!("../fixtures/before/session.json").replace("\"{FILES}\"", &folder)).unwrap();
        std::fs::write(old.join(format!("{HASH}.torrent")), include_bytes!("../fixtures/before/ff01542c569421e3e826415294f1e6fc532cdc18.torrent")).unwrap();
        std::fs::write(old.join(format!("{HASH}.bitv")), include_bytes!("../fixtures/before/ff01542c569421e3e826415294f1e6fc532cdc18.bitv")).unwrap();
        let mut settings = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
        settings.save(&state.join("settings.json")).unwrap();
        let alone = |config: &mut Config| {
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
            config.listen6 = None;
        };
        let paths = || Paths { state: state.clone(), default_downloads: dir.join("downloads") };
        let engine = Engine::start_with(paths(), alone).await.unwrap();

        let row = engine.snapshot().torrents.into_iter().next().expect("the torrent that was left");
        assert_eq!((row.id.as_str(), row.name.as_str(), row.state), (HASH, "named", TorrentState::Paused));
        assert_eq!((row.progress_bytes, row.total_bytes), (32_768, 45_000));
        assert_eq!(row.output_folder, files.to_string_lossy());
        let details = engine.details(HASH).await.unwrap();
        assert_eq!(details.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["a.bin", "b/c.bin"]);
        assert_eq!(details.trackers.iter().map(|t| t.tier).collect::<Vec<_>>(), [0, 0, 1]);
        // Started, its files are read before anything is asked of anybody: what is there
        // is there, and it goes on to fetch the rest.
        engine.resume(HASH).await.unwrap();
        until("its files to be read", || engine.snapshot().torrents[0].check.is_some()).await;
        let row = engine.snapshot().torrents.into_iter().next().unwrap();
        assert_eq!((row.state, row.progress_bytes, row.total_bytes), (TorrentState::Downloading, 32_768, 45_000));
        engine.shutdown().await;
        drop(engine);

        // And at the next start it is there as this engine left it, taken over no more.
        let engine = Engine::start_with(paths(), alone).await.unwrap();
        assert_eq!(engine.snapshot().torrents.len(), 1);
        engine.remove(HASH, false).await.unwrap();
        engine.shutdown().await;
        drop(engine);
        let engine = Engine::start_with(paths(), alone).await.unwrap();
        assert!(engine.snapshot().torrents.is_empty(), "one taken out of the list does not come back");
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Those kept out are kept out from the start, by a list and by hand; and a setting
    /// that an app does not say, not knowing of it, stays as it is.
    #[tokio::test(flavor = "multi_thread")]
    async fn those_kept_out_are_so_from_the_start_and_a_setting_that_is_not_said_stays_as_it_is() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-kept-out", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (state, list) = (dir.join("state"), dir.join("list.dat"));
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(&list, "001.002.003.000 - 001.002.003.255 , 000 , Somebody\nwhat is this\n").unwrap();
        let mut settings = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
        (settings.ip_filter, settings.banned) = (Some(list.clone()), vec!["10.0.0.0/8".into()]);
        settings.save(&state.join("settings.json")).unwrap();
        let alone = |config: &mut Config| {
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
            config.listen6 = None;
        };
        let paths = || Paths { state: state.clone(), default_downloads: dir.join("downloads") };
        let engine = Engine::start_with(paths(), alone).await.unwrap();
        let kept_out = |engine: &Engine| engine.snapshot().session.kept_out;
        let session = engine.snapshot().session;
        assert_eq!((session.kept_out, session.ip_filter_lines_unread, session.ip_filter_failed), (2, 1, None));

        // By hand, at once: and not twice over for being written another way.
        engine.ban(&["2001:db8::/32".into(), " 10.0.0.0-10.255.255.255 ".into()]).unwrap();
        assert_eq!((engine.settings().banned.len(), kept_out(&engine)), (2, 3));
        assert!(engine.ban(&["nobody".into()]).is_err() && engine.settings().banned.len() == 2);

        // An app that knows of the speed limits and no more saves them: the list stays
        // the list. Nor are those kept out by hand changed with the other settings.
        let given = serde_json::json!({ "download_limit": 1000, "banned": [], "encryption": "required" });
        assert!(engine.update_settings_given(given).unwrap(), "what is hidden is so from the next start");
        let now = engine.settings();
        assert_eq!((now.download_limit, now.ip_filter.as_ref(), now.banned.len()), (Some(1000), Some(&list), 2));
        assert_eq!((now.encryption, kept_out(&engine)), (Hiding::Required, 3));
        assert!(engine.update_settings_given(serde_json::json!([])).is_err());

        // The list replaced by another is read when that is asked for.
        std::fs::write(&list, "1.2.3.4\n5.6.7.8\n").unwrap();
        assert_eq!(kept_out(&engine), 3);
        engine.read_ip_filter_again();
        assert_eq!(kept_out(&engine), 4);
        engine.unban(&["10.0.0.0 - 10.255.255.255".into()]).unwrap();
        assert_eq!((engine.settings().banned, kept_out(&engine)), (vec!["2001:db8::/32".to_owned()], 3));
        // One that is gone keeps nobody out, and says so; none is none.
        std::fs::remove_file(&list).unwrap();
        engine.read_ip_filter_again();
        assert!(engine.snapshot().session.ip_filter_failed.is_some() && kept_out(&engine) == 1);
        engine.update_settings_given(serde_json::json!({ "ip_filter": null })).unwrap();
        assert!(engine.snapshot().session.ip_filter_failed.is_none() && kept_out(&engine) == 1);
        engine.shutdown().await;
        drop(engine);

        // And at the next start whoever was kept out by hand is so still.
        let engine = Engine::start_with(paths(), alone).await.unwrap();
        assert_eq!((kept_out(&engine), engine.settings().encryption), (1, Hiding::Required));
        assert!(!engine.restart_pending());
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only so many seed at once, where the settings say: the rest wait their turn,
    /// the next takes the place of one that is stopped, and one started twice over
    /// seeds past the queue.
    #[tokio::test(flavor = "multi_thread")]
    async fn of_those_that_have_everything_only_so_many_seed_at_once_and_the_rest_wait_their_turn() {
        use TorrentState::{Completed, Queued, Seeding};
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-seeds-wait", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (state, files) = (dir.join("state"), dir.join("files"));
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&files).unwrap();
        let mut settings = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
        settings.save(&state.join("settings.json")).unwrap();
        let alone = |config: &mut Config| {
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
            config.listen6 = None;
        };
        let engine =
            Engine::start_with(Paths { state: state.clone(), default_downloads: dir.join("downloads") }, alone)
                .await
                .unwrap();
        let states = |e: &Engine| e.snapshot().torrents.into_iter().map(|t| t.state).collect::<Vec<_>>();
        let mut ids = Vec::new();
        for (n, name) in ["a.bin", "b.bin", "c.bin"].into_iter().enumerate() {
            std::fs::write(files.join(name), vec![n as u8 + 1; 100_000]).unwrap();
            let path = files.join(name).to_string_lossy().into_owned();
            let new = NewTorrent { path, seed: true, ..Default::default() };
            ids.push(engine.create_torrent(new).await.unwrap().id);
        }
        until("the files they were made of to be read", || states(&engine) == [Seeding; 3]).await;

        // One at a time: the oldest goes on, where none has given anything.
        let mut settings = engine.settings();
        settings.active_uploads = Some(1);
        engine.update_settings(settings).unwrap();
        engine.keep_order().await;
        assert_eq!(states(&engine), [Seeding, Queued, Queued]);
        // Stopped by hand, it is out of the line, and its place is the next one's.
        engine.pause(&ids[0]).await.unwrap();
        assert_eq!(states(&engine), [Completed, Seeding, Queued]);
        // Started again, it waits its turn; asked for twice, it is wanted now.
        engine.resume(&ids[0]).await.unwrap();
        assert_eq!(states(&engine), [Queued, Seeding, Queued]);
        engine.resume(&ids[0]).await.unwrap();
        assert_eq!(states(&engine), [Seeding, Seeding, Queued]);
        // One that shows what it has a piece at a time is started over for it, keeps
        // its place, and is so still when the list is read again.
        engine.set_super_seed(&ids[1], true).await.unwrap();
        until("it to seed again", || states(&engine) == [Seeding, Seeding, Queued]).await;
        let shows = |e: &Engine| e.snapshot().torrents.into_iter().map(|t| t.super_seed).collect::<Vec<_>>();
        assert_eq!(shows(&engine), [false, true, false]);
        assert!(engine.torrent(&ids[1]).unwrap().kept().super_seed);
        engine.set_super_seed(&ids[1], false).await.unwrap();
        assert_eq!((shows(&engine), states(&engine)), (vec![false; 3], vec![Seeding, Seeding, Queued]));
        // No more than one of all runs: what downloads would come first, and nothing does.
        let mut settings = engine.settings();
        (settings.active_uploads, settings.active_torrents) = (None, Some(1));
        engine.update_settings(settings).unwrap();
        engine.keep_order().await;
        assert_eq!(states(&engine), [Seeding, Seeding, Queued]);
        // And with no say about it, all of them seed.
        let mut settings = engine.settings();
        settings.active_torrents = None;
        engine.update_settings(settings).unwrap();
        engine.keep_order().await;
        assert_eq!(states(&engine), [Seeding; 3]);
        // One at a time again, and two wait. But one that runs and gives hardly
        // anything takes no place, where the settings have it so: the next goes on
        // in its stead, and the one after.
        engine.pause(&ids[0]).await.unwrap();
        engine.resume(&ids[0]).await.unwrap();
        let mut settings = engine.settings();
        settings.active_uploads = Some(1);
        engine.update_settings(settings).unwrap();
        engine.keep_order().await;
        assert_eq!(states(&engine).iter().filter(|state| **state == Seeding).count(), 1);
        let mut settings = engine.settings();
        settings.slow = Some(crate::Slow { secs: 0, ..Default::default() });
        engine.update_settings(settings).unwrap();
        engine.keep_order().await;
        engine.keep_order().await;
        assert_eq!(states(&engine), [Seeding; 3]);
        // Nothing goes from any of them to anybody. After as long of that as the
        // settings say one has seeded enough, and what they say becomes of it: it
        // shows what it has a piece at a time, or is gone from the list, with its
        // files where they were.
        let mut settings = engine.settings();
        (settings.seed_idle_minutes, settings.seeded_then) = (Some(1), SeededThen::SuperSeed);
        engine.update_settings(settings).unwrap();
        engine.stop_seeding().await;
        assert_eq!(shows(&engine), [false; 3]);
        engine.counts.lock().unwrap().of.get_mut(&ids[2]).unwrap().idle_ms = 60_000;
        engine.stop_seeding().await;
        until("the last to show a piece at a time", || shows(&engine) == [false, false, true]).await;
        let mut settings = engine.settings();
        settings.seeded_then = SeededThen::Remove;
        engine.update_settings(settings).unwrap();
        engine.counts.lock().unwrap().of.get_mut(&ids[2]).unwrap().idle_ms = 60_000;
        engine.stop_seeding().await;
        until("the last to be gone from the list", || states(&engine).len() == 2).await;
        assert!(files.join("c.bin").exists() && engine.torrent(&ids[2]).is_err());
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Waits until it is so, for a while.
    async fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..600 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("waited too long for {what}");
    }

    /// A disk taken away between two runs, with a torrent on it that seeds: it is said to
    /// be away and is not stopped, for that or for having seeded long enough, which it does
    /// not do meanwhile; and it seeds again by itself when the disk is back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_whose_disk_is_away_is_said_to_be_and_seeds_again_when_it_is_back() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-away", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (state, disk, elsewhere) = (dir.join("state"), dir.join("disk"), dir.join("elsewhere"));
        let gift = disk.join("Gift");
        std::fs::create_dir_all(&gift).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(gift.join("film.mkv"), vec![5; 300_000]).unwrap();
        let mut settings = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
        settings.seed_minutes = Some(1);
        settings.save(&state.join("settings.json")).unwrap();
        let alone = |config: &mut Config| {
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
            config.listen6 = None;
        };
        let paths = || Paths { state: state.clone(), default_downloads: dir.join("downloads") };
        let first = |e: &Engine| e.snapshot().torrents.first().map(|t| (t.state, t.away));

        let engine = Engine::start_with(paths(), alone).await.unwrap();
        let new = NewTorrent { path: gift.to_string_lossy().into_owned(), seed: true, ..Default::default() };
        let made = engine.create_torrent(new).await.unwrap();
        until("the files it was made of to be read", || first(&engine) == Some((TorrentState::Seeding, false))).await;
        engine.shutdown().await;
        drop(engine);

        // It has seeded an hour of the minute it is to, by what is written of it; and
        // the disk is away when the next run starts.
        Book::open(state.join("torrents.json")).change(&made.id, |care| care.seeded_secs = 3600);
        std::fs::rename(&disk, &elsewhere).unwrap();
        let engine = Engine::start_with(paths(), alone).await.unwrap();
        for _ in 0..2 {
            engine.keep_order().await;
            let row = engine.snapshot().torrents.into_iter().next().unwrap();
            assert_eq!((row.state, row.away, row.progress_bytes), (TorrentState::Error, true, 300_000), "{:?}", row.error);
            assert!(!row.files_gone);
            assert!(!engine.torrent(&made.id).unwrap().paused() && !disk.exists());
        }
        // It is back: the torrent seeds, which is when it is seen to have seeded enough.
        std::fs::rename(&elsewhere, &disk).unwrap();
        engine.keep_order().await;
        until("it to have seeded enough", || first(&engine) == Some((TorrentState::Completed, false))).await;
        let row = engine.snapshot().torrents.into_iter().next().unwrap();
        assert!(row.seeded_enough && row.error.is_none() && row.progress_bytes == 300_000, "{row:?}");
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Files taken from a disk that is there, a torrent's one file and a torrent's
    /// folder: each waits for them as for a disk that is away, and is said to have its
    /// files gone, not its disk. With the disk away as well, it is the disk that is.
    #[tokio::test(flavor = "multi_thread")]
    async fn files_gone_from_a_disk_that_is_there_are_not_said_to_be_on_a_disk_that_is_away() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-gone", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (state, disk, elsewhere) = (dir.join("state"), dir.join("disk"), dir.join("elsewhere"));
        let pack = disk.join("Pack");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(disk.join("film.mkv"), vec![5; 300_000]).unwrap();
        std::fs::write(pack.join("a.bin"), vec![6; 200_000]).unwrap();
        let mut settings = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
        settings.save(&state.join("settings.json")).unwrap();
        let alone = |config: &mut Config| {
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
            config.listen6 = None;
        };
        let paths = || Paths { state: state.clone(), default_downloads: dir.join("downloads") };
        let rows = |e: &Engine| -> Vec<_> {
            e.snapshot().torrents.into_iter().map(|t| (t.state, t.away, t.files_gone)).collect()
        };

        let engine = Engine::start_with(paths(), alone).await.unwrap();
        for path in [disk.join("film.mkv"), pack.clone()] {
            let new = NewTorrent { path: path.to_string_lossy().into_owned(), seed: true, ..Default::default() };
            engine.create_torrent(new).await.unwrap();
        }
        let seeding = (TorrentState::Seeding, false, false);
        until("the files they were made of to be read", || rows(&engine) == [seeding, seeding]).await;
        engine.shutdown().await;
        drop(engine);

        // The disk is there, with something else on it, and the file and the folder
        // are not on it.
        std::fs::write(disk.join("notes.txt"), b"not the torrents'").unwrap();
        std::fs::rename(disk.join("film.mkv"), elsewhere.join("film.mkv")).unwrap();
        std::fs::rename(&pack, elsewhere.join("Pack")).unwrap();
        let engine = Engine::start_with(paths(), alone).await.unwrap();
        let gone = (TorrentState::Error, true, true);
        until("both to stand still for their files", || rows(&engine) == [gone, gone]).await;
        engine.keep_order().await;
        assert_eq!(rows(&engine), [gone, gone]);
        // And now the disk is away too.
        std::fs::rename(&disk, dir.join("disk away")).unwrap();
        engine.keep_order().await;
        let away = (TorrentState::Error, true, false);
        assert_eq!(rows(&engine), [away, away]);
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A torrent that is to be fetched, with nobody to fetch it from: that is said of it,
    /// in the words the apps have theirs by, and of no torrent that is not downloading.
    #[tokio::test(flavor = "multi_thread")]
    async fn why_nothing_is_coming_to_a_torrent_is_said_of_it() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-holdup", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (state, source) = (dir.join("state"), dir.join("source/Gift"));
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(source.join("film.mkv"), vec![9; 100_000]).unwrap();
        let (file, _) = torrent_drive::make(&source, torrent_drive::Making::default(), |_, _| true).unwrap();
        let mut settings = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
        settings.save(&state.join("settings.json")).unwrap();
        let alone = |config: &mut Config| {
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
            config.listen6 = None;
        };
        let engine = Engine::start_with(Paths { state, default_downloads: dir.join("downloads") }, alone).await.unwrap();
        let added = engine.add(AddSource::File(file), AddOptions::default()).await.unwrap();
        let first = |e: &Engine| e.snapshot().torrents.first().map(|t| (t.state, t.holdup));
        let nobody = Holdup { why: HoldupWhy::NoPeers, count: 0 };
        until("it to say that there is nobody", || first(&engine) == Some((TorrentState::Downloading, Some(nobody)))).await;
        assert_eq!(serde_json::to_value(nobody).unwrap(), serde_json::json!({"why": "no_peers", "count": 0}));
        engine.pause(&added.id).await.unwrap();
        assert_eq!(first(&engine), Some((TorrentState::Paused, None)));
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Trackers are asked as everything else is with nothing said of them; from here,
    /// or through a proxy of their own, where that is said: and feeds with them.
    #[test]
    fn trackers_are_asked_as_the_settings_say_apart_from_the_rest() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-proxies", std::process::id()));
        let mut settings = Settings::load(&dir.join("settings.json"), &dir.join("downloads"));
        let config = |settings: &Settings| client_config(settings, &dir, 0).map(|config| (config.proxy, config.trackers_by));
        let proxy = |said: &str| Proxy::parse(said).unwrap();
        assert_eq!(config(&settings).unwrap(), (None, TrackersBy::AsPeers));
        // Trackers alone through a proxy, and everything else from here.
        settings.proxy_trackers = Some(" socks5h://name:word@127.0.0.1:9050 ".to_owned());
        let theirs = TrackersBy::Proxy(proxy("socks5h://name:word@127.0.0.1:9050"));
        assert_eq!(config(&settings).unwrap(), (None, theirs.clone()));
        assert!(web_client(&settings, None).is_ok());
        // A proxy for the rest, and theirs still their own; or none for them at all.
        settings.proxy = Some("http://127.0.0.1:8080".to_owned());
        assert_eq!(config(&settings).unwrap(), (Some(proxy("http://127.0.0.1:8080")), theirs));
        settings.proxy_trackers = Some("Direct".to_owned());
        assert_eq!(config(&settings).unwrap(), (Some(proxy("http://127.0.0.1:8080")), TrackersBy::Directly));
        settings.proxy_trackers = Some("  ".to_owned());
        assert_eq!(config(&settings).unwrap().1, TrackersBy::AsPeers);
        // One that cannot be gone through is said, and not gone around.
        settings.proxy_trackers = Some("ftp://127.0.0.1:21".to_owned());
        let why = config(&settings).unwrap_err().to_string();
        assert!(why.contains("the proxy for trackers in the settings"), "{why}");
        assert!(web_client(&settings, None).is_err() && settings.needs_restart(&Settings { proxy_trackers: None, ..settings.clone() }));
    }

    /// Where that is asked for, a file that is not all here goes by a name that says
    /// so: it is shown by its own all the same, and found where it is. Files a torrent
    /// left by that name are its files when it is added again, and go by their own
    /// once they are read and are all here.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_that_is_not_all_here_is_shown_by_its_own_name_and_found_by_the_one_it_has() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-unfinished", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (state, source) = (dir.join("state"), dir.join("source/Gift"));
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        let film: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(31) >> 3) as u8).collect();
        std::fs::write(source.join("film.mkv"), &film).unwrap();
        std::fs::write(source.join("notes.txt"), vec![7; 100]).unwrap();
        let torrent = torrent_drive::make(&source, torrent_drive::Making::default(), |_, _| true).unwrap().0;
        let mut settings = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
        settings.mark_unfinished = true;
        settings.save(&state.join("settings.json")).unwrap();
        let alone = |config: &mut Config| {
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
            config.listen6 = None;
        };
        let engine = Engine::start_with(Paths { state, default_downloads: dir.join("downloads") }, alone).await.unwrap();
        let until = async |what: &dyn Fn() -> bool| {
            let began = Instant::now();
            while !what() {
                assert!(began.elapsed() < Duration::from_secs(30), "waited too long");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let unfinished = |path: &Path| path.to_string_lossy().ends_with(torrent_drive::UNFINISHED);
        let place = |id: &str| engine.place_of(id, "film.mkv").unwrap();

        // Nothing of it is here: its files are to go by the other name, and are shown
        // by their own, as what they are.
        let added = engine.add(AddSource::File(torrent.clone()), AddOptions::default()).await.unwrap();
        until(&|| unfinished(&place(&added.id))).await;
        let details = engine.details(&added.id).await.unwrap();
        let shown: Vec<_> = details.files.iter().map(|f| (f.path.as_str(), f.kind.is_some())).collect();
        assert_eq!(shown, [("film.mkv", true), ("notes.txt", false)]);
        let left = place(&added.id);
        assert!(!left.exists() && left.parent() == engine.place_of(&added.id, "notes.txt").unwrap().parent());
        engine.remove(&added.id, false).await.unwrap();

        // What it left by that name is there for it when it is added again; and read,
        // and all here, goes by its own.
        std::fs::create_dir_all(left.parent().unwrap()).unwrap();
        std::fs::write(&left, &film).unwrap();
        std::fs::write(left.with_file_name("notes.txt"), vec![7; 100]).unwrap();
        let again = engine.preview(AddSource::File(torrent)).await.unwrap();
        assert_eq!(again.existing_files.len(), 2);
        let over = AddOptions { over_existing: true, ..Default::default() };
        let added = engine.add(AddSource::Previewed(again.id), over).await.unwrap();
        let own = left.with_file_name("film.mkv");
        until(&|| own.exists() && !left.exists()).await;
        until(&|| place(&added.id) == own).await;
        assert!(std::fs::read(&own).unwrap() == film);
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A torrent that is added is given the trackers every new one is given, after
    /// its own, and is added without the files that are not fetched unless asked
    /// for; a private one is given no trackers, and whoever names the files has them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_new_torrent_is_given_the_trackers_all_are_and_not_the_files_nobody_asked_for() {
        assert!(named_so("*.lnk", "Film.LNK") && named_so("thumbs.db", "Thumbs.db") && named_so("*", ""));
        assert!(named_so("s??ple*.m*v", "Sample-720.mkv") && named_so("*a*b", "xaxbab") && named_so("a**", "a"));
        assert!(!named_so("*.lnk", "film.lnk.mkv") && !named_so("?", "") && !named_so("a*b", "ab c") && !named_so("", "a"));
        let ours = vec![vec!["http://own.example/announce".to_owned()]];
        let typed = ["udp://one.example:1/announce\nnot an address\nhttp://own.example/announce\n\nudp://two.example:2/announce".to_owned()];
        let (one, two) = ("udp://one.example:1/announce".to_owned(), "udp://two.example:2/announce".to_owned());
        assert_eq!(with_those_for_new(&ours, &typed, false), [ours[0].clone(), vec![one.clone()], vec![two.clone()]]);
        assert_eq!(with_those_for_new(&ours, &typed, true), ours);

        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-for-new", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (state, source) = (dir.join("state"), dir.join("source/Gift"));
        std::fs::create_dir_all(source.join("Extras")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(source.join("film.mkv"), vec![9; 100_000]).unwrap();
        std::fs::write(source.join("Visit Us.URL"), vec![7; 100]).unwrap();
        std::fs::write(source.join("Extras/Thumbs.db"), vec![5; 100]).unwrap();
        // (One whose peers are its trackers' affair has a tracker, or it is no torrent.)
        let make = |private: bool| {
            let trackers = if private { ours.clone() } else { Vec::new() };
            torrent_drive::make(&source, torrent_drive::Making { private, trackers, ..Default::default() }, |_, _| true).unwrap().0
        };
        let mut settings = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
        settings.trackers_for_new = vec![format!("{one}\n\n{two}")];
        settings.skipped_names = vec!["*.url".to_owned(), " thumbs.db ".to_owned()];
        settings.save(&state.join("settings.json")).unwrap();
        let alone = |config: &mut Config| {
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
            config.listen6 = None;
        };
        let engine = Engine::start_with(Paths { state, default_downloads: dir.join("downloads") }, alone).await.unwrap();
        let chosen = |files: &[FileEntry]| files.iter().filter(|f| f.included).map(|f| f.path.clone()).collect::<Vec<_>>();
        // As it is shown before it is added, and as it is added with nothing said.
        let shown = engine.preview(AddSource::File(make(false))).await.unwrap();
        assert_eq!(chosen(&shown.files), ["film.mkv"]);
        let paused = || AddOptions { paused: true, ..Default::default() };
        let added = engine.add(AddSource::Previewed(shown.id), paused()).await.unwrap();
        let details = engine.details(&added.id).await.unwrap();
        assert_eq!(chosen(&details.files), ["film.mkv"]);
        assert_eq!(details.trackers.iter().map(|t| (t.url.clone(), t.tier)).collect::<Vec<_>>(), [(one, 0), (two, 1)]);
        engine.remove(&added.id, false).await.unwrap();
        // A private one keeps to its own trackers, of which it has one; and whoever
        // names the files that are wanted has them, whatever they are called.
        let all = AddOptions { only_files: Some(vec![0, 1, 2]), ..paused() };
        let added = engine.add(AddSource::File(make(true)), all).await.unwrap();
        let details = engine.details(&added.id).await.unwrap();
        assert_eq!((chosen(&details.files).len(), details.trackers.len(), details.private), (3, 1, true));
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With a network named that everything is to go by, and that network away: the
    /// engine is an engine all the same, says so of itself and of a torrent that is to
    /// be fetched, has no port for anybody to come to and asks nothing of the web.
    #[tokio::test(flavor = "multi_thread")]
    async fn with_the_one_network_away_that_is_said_and_nothing_is_asked_or_sent() {
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-network", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (state, source) = (dir.join("state"), dir.join("source/Gift"));
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(source.join("film.mkv"), vec![9; 100_000]).unwrap();
        let (file, _) = torrent_drive::make(&source, torrent_drive::Making::default(), |_, _| true).unwrap();
        let mut settings = Settings::load(&state.join("settings.json"), &dir.join("downloads"));
        (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
        settings.network = Some(" bs-none0 ".to_owned());
        settings.save(&state.join("settings.json")).unwrap();
        let alone = |config: &mut Config| {
            assert_eq!(config.only_by.as_deref(), Some("bs-none0"));
            config.listen = (Ipv4Addr::LOCALHOST, 0).into();
            config.listen6 = None;
        };
        let engine = Engine::start_with(Paths { state, default_downloads: dir.join("downloads") }, alone).await.unwrap();
        let session = engine.snapshot().session;
        assert!(session.network_away);
        let port = session.listen_port.unwrap();
        assert!(tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_err(), "nobody can come");
        engine.add(AddSource::File(file), AddOptions::default()).await.unwrap();
        let first = |e: &Engine| e.snapshot().torrents.first().map(|t| (t.state, t.holdup));
        let away = Holdup { why: HoldupWhy::NetworkAway, count: 0 };
        until("it to say that the network is away", || first(&engine) == Some((TorrentState::Downloading, Some(away)))).await;
        assert_eq!(serde_json::to_value(away).unwrap(), serde_json::json!({"why": "network_away", "count": 0}));
        // Nothing is asked of the web: not of a server on this machine, either.
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let link = format!("http://127.0.0.1:{}/a.torrent", listener.local_addr().unwrap().port());
        let refused = engine.add(AddSource::Link(link), AddOptions::default()).await.unwrap_err();
        assert!(format!("{refused:#}").contains("is not there"), "{refused:#}");
        let came = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(came.is_err(), "nobody came to the server");
        // Another network is a thing to start again for, and the same one is not.
        let mut other = engine.settings();
        assert!(!engine.started_with.needs_restart(&other));
        other.network = Some("bs-none1".to_owned());
        assert!(engine.started_with.needs_restart(&other));
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two engines on this machine, and a torrent the one makes of files it has and the
    /// other has whole by a link: looked at, added, fetched, read as a stream, moved,
    /// stopped and started, and taken away with its files. Nothing goes past this machine:
    /// no DHT, no router, no network but the loopback one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_torrent_made_by_one_engine_is_had_whole_by_another() {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-two", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = async |name: &str| {
            let state = dir.join(name).join("state");
            std::fs::create_dir_all(&state).unwrap();
            let downloads = dir.join(name).join("downloads");
            let mut settings = Settings::load(&state.join("settings.json"), &downloads);
            (settings.dht, settings.upnp, settings.local_discovery) = (false, false, false);
            settings.save(&state.join("settings.json")).unwrap();
            let trusting = |config: &mut Config| {
                config.listen = (Ipv4Addr::LOCALHOST, 0).into();
                config.listen6 = None;
                config.torrent.trust.this_machine = true;
            };
            Engine::start_with(Paths { state, default_downloads: downloads }, trusting).await.unwrap()
        };
        let first = |e: &Engine| e.snapshot().torrents.first().map(|t| t.state);

        // The one makes a torrent of a folder of its own, and seeds it from there.
        let gift = dir.join("a").join("Gift");
        std::fs::create_dir_all(gift.join("notes")).unwrap();
        let film: Vec<u8> = (0..700_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        std::fs::write(gift.join("film.mkv"), &film).unwrap();
        std::fs::write(gift.join("notes").join("readme.txt"), b"read me ".repeat(200)).unwrap();
        let (a, b) = (engine("a").await, engine("b").await);
        let new = NewTorrent { path: gift.to_string_lossy().into_owned(), seed: true, ..Default::default() };
        let made = a.create_torrent(new).await.unwrap();
        assert!(made.seeding && made.files == 2 && made.name == "Gift", "{made:?}");
        until("the files it was made of to be read", || first(&a) == Some(TorrentState::Seeding)).await;
        assert_eq!(a.place_of(&made.id, "").unwrap(), gift);

        // The other looks at it by a link that names where the one is, and adds it to a
        // folder of its choosing.
        let port = a.snapshot().session.listen_port.unwrap();
        let preview = b.preview(AddSource::Link(format!("{}&x.pe=127.0.0.1:{port}", made.magnet))).await.unwrap();
        assert_eq!((preview.id.as_str(), preview.name.as_str()), (made.id.as_str(), "Gift"));
        let paths: Vec<&str> = preview.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["film.mkv", "notes/readme.txt"]);
        assert!(b.snapshot().torrents.is_empty(), "looking adds nothing");
        let elsewhere = dir.join("b").join("elsewhere");
        let options = AddOptions { folder: Some(elsewhere.to_string_lossy().into_owned()), ..Default::default() };
        let added = b.add(AddSource::Previewed(preview.id.clone()), options).await.unwrap();
        assert!(!added.already_present);
        until("the torrent to come whole", || first(&b) == Some(TorrentState::Seeding)).await;
        let place = b.place_of(&made.id, "film.mkv").unwrap();
        assert_eq!(place, elsewhere.join("Gift").join("film.mkv"));
        // A piece is had when it is seen to be right, which is before it is in its file:
        // the last of them are written a moment after the torrent says it is whole.
        until("what was fetched to be in its file", || std::fs::read(&place).is_ok_and(|there| there == film)).await;
        let details = b.details(&made.id).await.unwrap();
        assert!(details.files.iter().all(|f| f.included && f.progress_bytes == f.length), "{:?}", details.files);
        assert!(details.pieces.iter().all(|&p| p == 255) && details.summary.pieces == vec![255; ROW_MAP]);
        assert_eq!((details.summary.progress_bytes, details.summary.total_bytes), (details.summary.total_bytes, film.len() as u64 + 1600));

        // A file of it, read from the middle as a player reads it, and its address.
        let (mut stream, len) = b.open_stream(&made.id, 0).await.unwrap();
        assert_eq!(len, film.len() as u64);
        stream.seek(std::io::SeekFrom::Start(500_000)).await.unwrap();
        let mut tail = Vec::new();
        stream.read_to_end(&mut tail).await.unwrap();
        assert!(tail == film[500_000..]);
        assert!(b.stream_url(&made.id, 0).unwrap().is_some_and(|url| url.ends_with("/film.mkv")));

        // Its files moved to another folder, which is where it goes on from.
        let moved = b.move_files(&made.id, &dir.join("b").join("moved").to_string_lossy(), false).await.unwrap();
        assert!(moved.moved && moved.moved_files == 2 && moved.left_behind == 0, "{moved:?}");
        let there = dir.join("b").join("moved").join("Gift").join("film.mkv");
        assert!(std::fs::read(&there).unwrap() == film && !place.exists());
        assert_eq!(b.place_of(&made.id, "film.mkv").unwrap(), there);

        // Stopped and started: it has everything still.
        b.pause(&made.id).await.unwrap();
        assert_eq!(first(&b), Some(TorrentState::Completed));
        b.resume(&made.id).await.unwrap();
        until("the torrent to seed again", || first(&b) == Some(TorrentState::Seeding)).await;
        // What came in this run is counted still, though the client counts from nothing
        // each time it is started.
        assert!(b.snapshot().session.downloaded_bytes >= film.len() as u64);

        // Taken away with its files.
        b.remove(&made.id, true).await.unwrap();
        assert!(b.snapshot().torrents.is_empty() && !there.exists());
        assert!(b.details(&made.id).await.is_err());

        a.shutdown().await;
        b.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
