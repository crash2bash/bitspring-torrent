//! The engine: one BitTorrent session, the torrents in it, and the settings it runs with.

use std::{
    collections::{HashMap, HashSet},
    net::{Ipv6Addr, SocketAddr},
    num::NonZeroU32,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ConnectionOptions, DhtSessionConfig, ListenerMode,
    ListenerOptions, ManagedTorrent, Session, SessionOptions, SessionPersistenceConfig, TorrentStatsState,
    api::{Api, TorrentIdOrHash},
    dht::{DhtPersistenceConfig, Id20},
    limits::LimitsConfig,
};
use tokio::{
    io::{AsyncRead, AsyncSeek},
    sync::Notify,
};

use crate::{
    care::{Book, Care, Priority, SeedRule, seeded_enough},
    media,
    model::*,
    rss::{self, Feeds, Matcher},
    schedule::{self, Followed},
    settings::Settings,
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
    name: String,
    files: Vec<FileEntry>,
    /// Its folder inside the download folder: empty for a single file, which is saved as is.
    subfolder: PathBuf,
    torrent_bytes: Vec<u8>,
    /// Peers met while fetching the description: the download starts with them.
    seen_peers: Vec<SocketAddr>,
    /// The web seeds it names. Those of a magnet link are not in `torrent_bytes`.
    web_seeds: Vec<String>,
}

/// What a torrent has given and how long it has seeded, over every run. The session counts
/// what is given from each start of a torrent anew; here it is added up.
#[derive(Default, Clone, Copy)]
struct Count {
    uploaded: u64,
    seeded_ms: u64,
    /// The session's own count of bytes given when it was last looked at.
    seen: u64,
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
    api: Api,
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
    /// The torrents whose files are being moved, each with how far that has got. They
    /// are stopped for it, and nothing starts, stops, checks or removes them meanwhile.
    moving: Mutex<HashMap<String, Arc<librqbit::MoveProgress>>>,
    /// What was done unasked and not yet told of.
    notices: Mutex<Vec<Notice>>,
    /// Feeds of torrents and the rules that download from them, kept in `rss.json`.
    feeds: Mutex<Feeds>,
    feeds_file: PathBuf,
    /// The feeds being asked now, by address: one asking of a feed at a time.
    checking_feeds: Mutex<HashSet<String>>,
    /// The torrent that is being made of somebody's files, if one is: how far, and the
    /// way to call it off. One at a time.
    making: Mutex<Option<Arc<librqbit::MakeProgress>>>,
    /// The clock that switches the sets of speed limits, as it was last looked at, and when.
    clock: Mutex<(Followed, Instant)>,
    /// One round of keeping order at a time.
    keeping: tokio::sync::Mutex<()>,
    stopped: AtomicBool,
}

/// The hold on the settings of one who is changing them: see [`Engine::settings_to_change`].
/// Taken by reference where the settings are saved, so they are saved by nobody else.
struct ChangingSettings<'a>(#[allow(dead_code)] MutexGuard<'a, ()>);

impl Engine {
    /// Starts the session and picks up the torrents of the last run where they were left.
    /// Call it inside a Tokio runtime.
    pub async fn start(paths: Paths) -> anyhow::Result<Arc<Self>> {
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
        // The set of speed limits the clock says holds now is the one to start with.
        let mut clock = Followed::default();
        let by_the_clock = settings.alt_schedule.on.then(|| settings.alt_schedule.holds(schedule::now().0)).and_then(|says| clock.look(says, false));
        let switched = by_the_clock.is_some_and(|second| std::mem::replace(&mut settings.alt_limits, second) != second);
        // The first start chose a port: keep it.
        if switched || !settings_file.exists() {
            settings.save(&settings_file)?;
        }

        let session = match Session::new_with_opts(settings.download_folder.clone(), session_options(&settings, &paths.state, settings.listen_port)).await {
            Ok(s) => s,
            // Most often the port is taken (a second copy, another client). Any free port is
            // better than no session; the status bar shows the one we got.
            Err(e) => {
                tracing::warn!("starting on port {}: {e:#}; trying any free port", settings.listen_port);
                Session::new_with_opts(settings.download_folder.clone(), session_options(&settings, &paths.state, 0))
                    .await
                    .context("starting the BitTorrent session")?
            }
        };
        let api = Api::new(session.clone(), None);

        // Without it everything but playing from the app still works.
        let streams = match stream::serve(api.clone()).await {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::error!("stream endpoint: {e:#}");
                None
            }
        };

        let engine = Arc::new(Self {
            _owner: owner,
            session,
            api,
            settings_file,
            started_with: settings.clone(),
            settings: RwLock::new(settings),
            changing_settings: Mutex::default(),
            resolved: Mutex::default(),
            cancel_resolving: Notify::new(),
            streams,
            book: Book::open(paths.state.join("torrents.json")),
            order: Mutex::default(),
            disorder: Arc::default(),
            counts: Mutex::new(Counts { of: HashMap::new(), looked: Instant::now(), saved: Instant::now() }),
            rechecking: Mutex::default(),
            moving: Mutex::default(),
            making: Mutex::default(),
            notices: Mutex::default(),
            feeds: Mutex::new(Feeds::load(&paths.state.join("rss.json"))),
            feeds_file: paths.state.join("rss.json"),
            checking_feeds: Mutex::default(),
            clock: Mutex::new((clock, Instant::now())),
            keeping: tokio::sync::Mutex::default(),
            stopped: AtomicBool::new(false),
        });

        // The session knows its torrents' files and not the order we were asked to fetch them in.
        for t in engine.all() {
            let care = engine.book.get(&t.info_hash().as_string());
            t.set_in_order(care.in_order);
            if !care.files.is_empty()
                && let Err(e) = order_files(&t, &care)
            {
                tracing::warn!("the file priorities of {}: {e:#}", t.info_hash().as_string());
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
                    names.push(self.torrent(&outcome.id).ok().and_then(|t| t.name()).unwrap_or(outcome.id));
                }
                anyhow::ensure!(!names.is_empty(), "there is no link in it");
            } else {
                let bytes = tokio::fs::read(file).await.context("reading the file")?;
                let outcome = self.add(AddSource::File(bytes), options()).await?;
                names.push(self.torrent(&outcome.id).ok().and_then(|t| t.name()).unwrap_or(outcome.id));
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
        let response = self.session.http_client().get(url).timeout(FEED_TIMEOUT).send().await.map_err(|e| e.without_url()).context("asking the feed")?;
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
        // First, so nothing is started or stopped by the queue on the way out.
        self.stopped.store(true, Ordering::Relaxed);
        // A move under way is called off: what was moved is put back, and files that
        // were being copied are where they were.
        for progress in self.moving.lock().unwrap().values() {
            progress.cancel();
        }
        let _round = self.keeping.lock().await;
        self.count(true);
        self.session.stop().await;
    }

    // ---------------------------------------------------------------- reading

    pub fn snapshot(&self) -> Snapshot {
        let mut torrents: Vec<TorrentSummary> =
            self.session.with_torrents(|all| all.map(|(_, t)| self.summarize(t, ROW_MAP)).collect());
        torrents.sort_by_key(|t| t.order);

        let stats = self.session.stats_snapshot();
        let dht = self.session.get_dht().map(|d| d.stats());
        let settings = self.settings.read().unwrap();
        let [download_limit, upload_limit] = settings.speed_limits();
        let (minute, second) = schedule::now();
        let alt_switch_at = settings.alt_schedule.next_switch(minute, settings.alt_limits).map(|minutes| {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            now - u64::from(second) + u64::from(minutes) * 60
        });
        let feeds_unread = self.feeds.lock().unwrap().feeds.iter().flat_map(|f| &f.items).filter(|i| !i.read).count();
        let own_addresses: Vec<OwnAddress> = self
            .session
            .own_addresses()
            .into_iter()
            .map(|a| OwnAddress {
                ip: a.ip.to_string(),
                router: a.router,
                tracker: a.tracker,
                peers: a.peers,
                itself: a.itself,
                inner: librqbit::is_local_address(a.ip),
            })
            .collect();
        Snapshot {
            feeds_unread,
            categories: settings.categories.clone(),
            torrents,
            session: SessionSummary {
                download_speed: stats.download_speed.as_bytes(),
                upload_speed: stats.upload_speed.as_bytes(),
                downloaded_bytes: stats.counters.fetched_bytes,
                uploaded_bytes: stats.counters.uploaded_bytes,
                peers_connected: stats.peers.live,
                listen_port: self.session.announce_port(),
                dht_nodes: dht.map(|d| d.routing_table_size + d.routing_table_size_v6),
                download_limit,
                upload_limit,
                alt_limits: settings.alt_limits,
                other_download_limit: if settings.alt_limits { settings.download_limit } else { settings.alt_download_limit },
                other_upload_limit: if settings.alt_limits { settings.upload_limit } else { settings.alt_upload_limit },
                alt_switch_at,
                active_downloads: settings.active_downloads,
                own_addresses: own_addresses.clone(),
                peers_passed_over: self.session.peers_passed_over_as_own(),
                provider_nat: self.session.router_hides_its_address()
                    || own_addresses.iter().any(|a| a.router && a.inner),
            },
        }
    }

    /// Bytes per second, down and up, over all torrents. Costs nothing next to `snapshot`:
    /// for what shows a speed and no list.
    pub fn speeds(&self) -> (u64, u64) {
        let stats = self.session.stats_snapshot();
        (stats.download_speed.as_bytes(), stats.upload_speed.as_bytes())
    }

    pub fn details(&self, id: &str) -> anyhow::Result<TorrentDetails> {
        let torrent = self.torrent(id)?;
        let summary = self.summarize(&torrent, ROW_MAP);
        let stats = torrent.stats();
        let only = torrent.only_files();
        let care = self.book.get(id);

        let (files, total_pieces, piece_length) = torrent
            .with_metadata(|m| {
                let files = m
                    .file_infos
                    .iter()
                    .enumerate()
                    .map(|(index, f)| {
                        let path = slash_path(&f.relative_filename);
                        FileEntry {
                            index,
                            kind: media::kind(&path),
                            path,
                            length: f.len,
                            progress_bytes: stats.file_progress.get(index).copied().unwrap_or(0),
                            included: only.as_ref().is_none_or(|o| o.contains(&index)),
                            priority: care.files.get(&index).copied().unwrap_or_default(),
                        }
                    })
                    .collect::<Vec<_>>();
                (files, m.lengths().total_pieces(), m.lengths().default_piece_length())
            })
            .unwrap_or_default();

        let trackers = torrent.trackers().into_iter().map(tracker_entry).collect();
        let web_seeds = torrent.web_seeds().into_iter().map(web_seed_entry).collect();
        let private = torrent.with_metadata(|m| m.info.info().private).unwrap_or(false);

        // Peers are known only while the torrent is running.
        let mut peers: Vec<PeerEntry> = self
            .api
            .api_peer_stats(torrent_id(id)?, Default::default())
            .map(|snapshot| {
                snapshot
                    .peers
                    .into_iter()
                    .map(|(address, p)| PeerEntry {
                        address,
                        client: p.client_name,
                        connection: p.conn_kind.map(|k| format!("{k:?}").to_lowercase()),
                        downloaded_bytes: p.counters.fetched_bytes,
                        uploaded_bytes: p.counters.uploaded_bytes,
                    })
                    .collect()
            })
            .unwrap_or_default();
        peers.sort_by(|a, b| b.downloaded_bytes.cmp(&a.downloaded_bytes).then_with(|| a.address.cmp(&b.address)));

        Ok(TorrentDetails {
            play_file: media::pick_playable_file(&files),
            pieces: self.piece_map(&torrent, summary.state, DETAILS_MAP, true),
            pieces_chosen: chosen_pieces(&torrent).map(|chosen| chosen_stretches(&chosen, DETAILS_MAP)).unwrap_or_default(),
            summary,
            files,
            trackers,
            web_seeds,
            private,
            peers,
            total_pieces,
            piece_length,
        })
    }

    // ---------------------------------------------------------------- adding

    /// Looks at a torrent without adding it: its name, size and files, for the "add" dialog.
    /// For a magnet link this waits for the description to come from the network.
    pub async fn preview(&self, source: AddSource) -> anyhow::Result<Preview> {
        let r = self.resolve(source).await?;
        let folder = self.settings().download_folder.join(&r.subfolder);
        Ok(Preview {
            existing_files: existing(&folder, &r.files),
            id: r.id.clone(),
            name: r.name.clone(),
            total_bytes: r.files.iter().map(|f| f.length).sum(),
            play_file: media::pick_playable_file(&r.files),
            files: r.files.clone(),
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
        let opts = AddTorrentOptions {
            paused: options.paused,
            only_files: options.only_files,
            // The session opens files that exist only when told it may write over them, and
            // it reopens the torrent's own files on every resume: so it is always told so.
            // What stands between it and somebody's files is the check above.
            overwrite: true,
            output_folder: Some(folder.to_string_lossy().into_owned()),
            initial_peers: Some(r.seen_peers.clone()),
            web_seeds: Some(r.web_seeds.clone()),
            ..Default::default()
        };
        let response = self
            .session
            .add_torrent(AddTorrent::from_bytes(r.torrent_bytes.clone()), Some(opts))
            .await
            .context("adding the torrent")?;
        self.resolved.lock().unwrap().remove(&r.id);
        if options.in_order && matches!(response, AddTorrentResponse::Added(..)) {
            self.set_in_order(&r.id, true)?;
        }
        if matches!(response, AddTorrentResponse::Added(..)) {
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
        match response {
            AddTorrentResponse::Added(..) => Ok(AddOutcome { id: r.id.clone(), already_present: false }),
            AddTorrentResponse::AlreadyManaged(..) => Ok(AddOutcome { id: r.id.clone(), already_present: true }),
            AddTorrentResponse::ListOnly(_) => bail!("the torrent was listed instead of added"),
        }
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
        let add = match source {
            AddSource::Previewed(id) => {
                return self.resolved.lock().unwrap().get(&id).cloned().context("this torrent is no longer open in the add dialog");
            }
            AddSource::File(bytes) => AddTorrent::from_bytes(bytes),
            AddSource::Link(link) => AddTorrent::from_url(normalize_link(&link)?),
        };
        let opts = AddTorrentOptions { list_only: true, ..Default::default() };
        let response = tokio::select! {
            r = self.session.add_torrent(add, Some(opts)) => r.context("reading the torrent")?,
            _ = self.cancel_resolving.notified() => bail!("cancelled"),
            _ = tokio::time::sleep(DESCRIPTION_TIMEOUT) => bail!(
                "no peer answered with this torrent's description in {} s; it may have no one sharing it",
                DESCRIPTION_TIMEOUT.as_secs()
            ),
        };
        let list = match response {
            AddTorrentResponse::ListOnly(l) => l,
            AddTorrentResponse::AlreadyManaged(_, t) | AddTorrentResponse::Added(_, t) => {
                bail!("\"{}\" is already in the list", t.name().unwrap_or_else(|| t.info_hash().as_string()))
            }
        };

        let id = list.info_hash.as_string();
        // Listing does not look at what the session already has; say it now, not after the
        // person has chosen files and a folder for a torrent that will not be added.
        if let Some(t) = self.session.get(TorrentIdOrHash::Hash(list.info_hash)) {
            bail!("\"{}\" is already in the list", t.name().unwrap_or_else(|| id.clone()));
        }
        let files: Vec<FileEntry> = list
            .info
            .iter_file_details()
            .enumerate()
            .map(|(index, d)| {
                let path = d.filename.to_vec().join("/");
                FileEntry {
                    index,
                    kind: media::kind(&path),
                    path,
                    length: d.len,
                    progress_bytes: 0,
                    included: list.only_files.as_ref().is_none_or(|o| o.contains(&index)),
                    priority: Priority::default(),
                }
            })
            .collect();
        // The session decided where it would put the torrent inside its own folder: the part
        // it added is the torrent's own folder, which we keep under whatever folder is chosen.
        let subfolder = list.output_folder.strip_prefix(&self.started_with.download_folder).map(Path::to_owned).unwrap_or_default();
        let name = list
            .info
            .name()
            .map(|n| n.into_owned())
            .or_else(|| files.first().map(|f| f.path.clone()))
            .unwrap_or_else(|| id.clone());

        let r = Arc::new(Resolved {
            id: id.clone(),
            name,
            files,
            subfolder,
            torrent_bytes: list.torrent_bytes.to_vec(),
            seen_peers: list.seen_peers,
            web_seeds: list.web_seeds.iter().map(|u| u.to_string()).collect(),
        });
        let mut cache = self.resolved.lock().unwrap();
        // Dialogs closed without adding leave their torrents here; a few is all we keep.
        if cache.len() >= 8 {
            cache.clear();
        }
        cache.insert(id, r.clone());
        Ok(r)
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
        // A paused torrent that is being checked is paused already, and the check is not.
        let checking = matches!(t.stats().state, TorrentStatsState::Initializing { running: true, .. });
        if !t.is_paused() || checking {
            self.session.pause(&t).await?;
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
        let broken = matches!(stats.state, TorrentStatsState::Error);
        let queued = self.settings().active_downloads.is_some();
        if !t.is_paused() && !broken {
            // Running; "now" still means the queue is not to stop it.
            if now && queued && !stats.finished {
                self.book.change(id, |c| c.out_of_turn = true);
            }
            return Ok(());
        }
        // Nothing to download: the queue has no say.
        if broken || stats.finished {
            // Asked to seed with its limit reached: it seeds until it is stopped by hand,
            // and is not stopped again at the next look.
            if stats.finished {
                let (uploaded, seeded_secs) = self.counted(id);
                let care = self.book.get(id);
                if seeded_enough(uploaded, stats.total_bytes, seeded_secs, self.seed_limits(&care)) {
                    self.book.change(id, |c| c.seed_on = true);
                }
            }
            return self.session.unpause(&t).await;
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
        self.not_moving(id)?;
        self.session.delete(torrent_id(id)?, delete_files).await?;
        self.book.forget(id);
        self.counts.lock().unwrap().of.remove(id);
        self.rechecking.lock().unwrap().remove(id);
        self.order.lock().unwrap().shares.remove(id);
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
        self.session.recheck(&t).await.context("checking the files")?;
        self.rechecking.lock().unwrap().insert(id.to_owned());
        self.disorder.notify_one();
        Ok(())
    }

    // ---------------------------------------------------------------- moving the files

    /// Moves a torrent's files into another folder, where the torrent goes on from where
    /// it was: nothing is downloaded or checked again. `folder` is the folder to save
    /// into, as when a torrent is added: a torrent of several files keeps its own folder
    /// inside it. A running torrent is stopped for the move and started after it.
    ///
    /// On the same disk that is at once; to another disk the files are copied, which
    /// takes as long as they are big ([`TorrentSummary::moving`] says how far it is, and
    /// [`Engine::cancel_move`] calls it off). No file is lost if it fails or is called
    /// off: the torrent stays where it was. No file in the new folder is written over:
    /// if one of the torrent's names is there, nothing is moved, unless the torrent's own
    /// file is not where it was, in which case the one found is taken for it and the
    /// torrent's files are checked.
    pub async fn move_files(&self, id: &str, folder: &str, take_found: bool) -> anyhow::Result<MoveOutcome> {
        let t = self.torrent(id)?;
        let base = PathBuf::from(folder);
        anyhow::ensure!(base.is_absolute(), "not a folder: {folder}");
        let from = t.output_folder();
        // A torrent of several files is in a folder of its own, which goes with it.
        let own = t.with_metadata(|m| m.file_infos.len() > 1).unwrap_or(false);
        let to = match from.file_name() {
            Some(name) if own => base.join(name),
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
        let progress = Arc::new(librqbit::MoveProgress::default());
        {
            let mut moving = self.moving.lock().unwrap();
            anyhow::ensure!(!moving.contains_key(id), "its files are being moved already");
            moving.insert(id.to_owned(), progress.clone());
        }
        let moved = self.session.move_files(&t, to.clone(), own, take_found, progress).await;
        self.moving.lock().unwrap().remove(id);
        self.disorder.notify_one();
        // Files of its names are there, and whose they are is not ours to say.
        if let Err(e) = &moved
            && let Some(&librqbit::FoundFiles(found_files)) = e.downcast_ref()
        {
            return Ok(MoveOutcome { found_files, ..nothing(&to) });
        }
        // Nor is there room for them there.
        if let Err(e) = &moved
            && let Some(&librqbit::NoRoom { need, free }) = e.downcast_ref()
        {
            return Ok(MoveOutcome { no_room: Some(NoRoom { need, free }), ..nothing(&to) });
        }
        let report = moved.with_context(|| format!("moving the files to {}", to.display()))?;
        tracing::info!("{id}: {} file(s), {} bytes moved to {}", report.moved_files, report.moved_bytes, to.display());
        self.remember_folder(Path::new(folder));
        if report.found_files > 0 {
            // Files nobody has looked at: what is in them is found out now.
            if let Err(e) = self.recheck(id).await {
                tracing::warn!("checking {id} after its files were found in {}: {e:#}", to.display());
            }
        }
        // What the copies will take there as they are filled in, against what the new
        // disk has left after them.
        let short_by = report.room_left.filter(|left| *left < report.to_grow).map(|left| report.to_grow - left);
        Ok(MoveOutcome {
            folder: to.to_string_lossy().into_owned(),
            moved: true,
            moved_files: report.moved_files,
            moved_bytes: report.moved_bytes,
            copied: report.copied,
            found_files: report.found_files,
            left_behind: report.left_behind.len(),
            no_room: None,
            short_by,
        })
    }

    /// Calls off the move of a torrent's files, if one is under way: what was moved is
    /// put back, and [`Engine::move_files`] ends with an error saying so.
    pub fn cancel_move(&self, id: &str) {
        if let Some(progress) = self.moving.lock().unwrap().get(id) {
            progress.cancel();
        }
    }

    /// An error if the torrent's files are being moved: it is left alone until they are there.
    fn not_moving(&self, id: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.moving.lock().unwrap().contains_key(id), "its files are being moved");
        Ok(())
    }

    // ---------------------------------------------------------------- trackers

    /// Adds trackers to a torrent, as they are typed: an address to a line, an empty
    /// line between tiers. They go in tiers after its others. Says how many were not
    /// among its trackers yet. A running torrent asks them at once, as their tiers are
    /// asked, and they stay with the torrent over restarts.
    pub async fn add_trackers(&self, id: &str, trackers: &[String]) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        let tiers = tracker_tiers(trackers)?
            .into_iter()
            .map(|tier| tier.iter().map(|u| u.parse()).collect::<Result<Vec<url::Url>, _>>())
            .collect::<Result<Vec<_>, _>>()?;
        Ok(self.session.add_tracker_tiers(&t, tiers).await)
    }

    /// Puts one of a torrent's trackers in another tier: one of its tiers (from 0), or,
    /// one past the last, a tier of its own after them. It goes last in that tier.
    pub async fn set_tracker_tier(&self, id: &str, tracker: &str, tier: u32) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        let url: url::Url = tracker.trim().parse().with_context(|| format!("not an address: {tracker}"))?;
        let tiers = t.trackers().last().map_or(0, |r| r.tier + 1);
        anyhow::ensure!(tier <= tiers, "the torrent has {tiers} tiers of trackers");
        anyhow::ensure!(self.session.set_tracker_tier(&t, &url, tier).await, "not one of the torrent's trackers: {url}");
        Ok(())
    }

    /// Takes trackers off a torrent; says how many were among them.
    pub async fn remove_trackers(&self, id: &str, trackers: &[String]) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        let urls = tracker_urls(trackers)?;
        Ok(self.session.remove_trackers(&t, &urls).await)
    }

    /// Adds web seeds to a torrent, each an http(s) address on a line of its own or in a
    /// list: servers its files can be had from besides its peers. Says how many were not
    /// among its web seeds yet. A running torrent asks them at once, and they stay with
    /// the torrent over restarts.
    pub async fn add_web_seeds(&self, id: &str, web_seeds: &[String]) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        let urls = tracker_urls(web_seeds)?;
        if let Some(other) = urls.iter().find(|u| !matches!(u.scheme(), "http" | "https")) {
            bail!("a web seed is an http or https address: {other}");
        }
        Ok(self.session.add_web_seeds(&t, urls).await)
    }

    /// Takes web seeds off a torrent; says how many were among them.
    pub async fn remove_web_seeds(&self, id: &str, web_seeds: &[String]) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        let urls = tracker_urls(web_seeds)?;
        Ok(self.session.remove_web_seeds(&t, &urls).await)
    }

    /// Asks a torrent's trackers for peers now, all of them or the one named; says how
    /// many will be asked. Each is asked as soon as it allows: a tracker names the
    /// shortest time between two requests, and one that did not is given a minute. A
    /// torrent that is not running asks nobody.
    pub fn announce(&self, id: &str, tracker: Option<&str>) -> anyhow::Result<usize> {
        let t = self.torrent(id)?;
        let only = tracker.map(|u| u.trim().parse::<url::Url>().with_context(|| format!("not an address: {u}"))).transpose()?;
        Ok(t.announce(only.as_ref()))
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

    /// Whether the torrent is downloaded from each file's start to its end, and not the
    /// rarest pieces first (see [`TorrentSummary::in_order`]).
    pub fn set_in_order(&self, id: &str, in_order: bool) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        self.book.change(id, |c| c.in_order = in_order);
        t.set_in_order(in_order);
        Ok(())
    }

    /// Chooses which files to download. Files already there stay.
    pub async fn set_files(&self, id: &str, files: Vec<usize>) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        self.not_moving(id)?;
        self.session.update_only_files(&t, &files.into_iter().collect::<HashSet<_>>()).await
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
        let m = librqbit::measure_for_torrent(&source_path(path)?)?;
        Ok(SourceMeasure { name: m.name, total_bytes: m.total_bytes, files: m.files, piece_length: m.piece_length })
    }

    /// Makes a torrent of a file or a folder: reads and hashes every byte of it (on
    /// several threads; [`Engine::creating`] says how far that has got), writes the
    /// .torrent file where asked, and, asked to, adds the torrent to the list to seed
    /// from where the files are. The files in a folder go in the order of their names,
    /// so the same folder makes the same torrent anywhere.
    pub async fn create_torrent(&self, new: NewTorrent) -> anyhow::Result<CreatedTorrent> {
        let path = source_path(&new.path)?;
        let trackers = tracker_tiers(&new.trackers)?;
        let web_seeds = tracker_urls(&new.web_seeds)?;
        if let Some(other) = web_seeds.iter().find(|u| !matches!(u.scheme(), "http" | "https")) {
            bail!("a web seed is an http or https address: {other}");
        }
        if new.private && trackers.is_empty() {
            bail!("a private torrent needs a tracker: its peers come from nowhere else");
        }
        let save_to = new.save_to.as_deref().map(str::trim).filter(|p| !p.is_empty()).map(PathBuf::from);
        if let Some(file) = &save_to {
            anyhow::ensure!(file.is_absolute(), "not a place for a file: {}", file.display());
        }
        let options = librqbit::MakeTorrentOptions {
            piece_length: new.piece_length,
            private: new.private,
            trackers: trackers.clone(),
            web_seeds: web_seeds.iter().map(|u| u.to_string()).collect(),
            comment: new.comment,
            source: new.source,
            created_by: Some(format!("BitSpring Torrent {}", env!("CARGO_PKG_VERSION"))),
            creation_date: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs()),
        };
        let progress = Arc::new(librqbit::MakeProgress::default());
        {
            let mut making = self.making.lock().unwrap();
            anyhow::ensure!(making.is_none(), "a torrent is being made already");
            *making = Some(progress.clone());
        }
        let made = tokio::task::spawn_blocking({
            let path = path.clone();
            move || librqbit::make_torrent(&path, &options, &progress)
        })
        .await;
        *self.making.lock().unwrap() = None;
        let made = made.context("making the torrent")??;
        let id = made.info_hash.as_string();
        tracing::info!("made {id}: {}, {} piece(s) of {} bytes", made.name, made.pieces, made.piece_length);

        let save_to = match &save_to {
            Some(file) if new.keep_existing => Some(write_new(file, &made.bytes).with_context(|| format!("writing {}", file.display()))?),
            Some(file) => {
                // Written beside and renamed over, as everything that is kept.
                let tmp = file.with_extension("torrent.tmp");
                std::fs::write(&tmp, &made.bytes).and_then(|()| std::fs::rename(&tmp, file)).with_context(|| format!("writing {}", file.display()))?;
                Some(file.clone())
            }
            None => None,
        };
        let seeding = if new.seed {
            // The files are where they were read: the folder of a torrent of several is
            // the folder it was made of, which has its name.
            let folder = path.parent().context("the files are in no folder")?.to_string_lossy().into_owned();
            self.add(AddSource::File(made.bytes.clone()), AddOptions { folder: Some(folder), over_existing: true, ..Default::default() }).await.is_ok() || self.torrent(&id).is_ok()
        } else {
            false
        };

        let part = |text: &str| url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
        let mut magnet = format!("magnet:?xt=urn:btih:{id}&dn={}", part(&made.name));
        for tracker in trackers.iter().flatten() {
            magnet.push_str(&format!("&tr={}", part(tracker)));
        }
        for seed in &web_seeds {
            magnet.push_str(&format!("&ws={}", part(seed.as_str())));
        }
        Ok(CreatedTorrent {
            id,
            name: made.name,
            total_bytes: made.total_bytes,
            piece_length: made.piece_length,
            pieces: made.pieces,
            files: made.files,
            magnet,
            saved_to: save_to.map(|f| f.to_string_lossy().into_owned()),
            seeding,
        })
    }

    /// How far the torrent that is being made has got, if one is.
    pub fn creating(&self) -> Option<CreateProgress> {
        self.making.lock().unwrap().as_ref().map(|p| CreateProgress { hashed_bytes: p.hashed_bytes.load(Ordering::Relaxed), total_bytes: p.total_bytes.load(Ordering::Relaxed) })
    }

    /// Calls off the making of a torrent, if one is being made: nothing is written.
    pub fn cancel_create(&self) {
        if let Some(progress) = self.making.lock().unwrap().as_ref() {
            progress.cancel();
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
    pub fn set_file_priority(&self, id: &str, files: &[usize], priority: Priority) -> anyhow::Result<()> {
        let t = self.torrent(id)?;
        let count = t.with_metadata(|m| m.file_infos.len())?;
        if let Some(f) = files.iter().find(|&&f| f >= count) {
            bail!("no file {f} in the torrent");
        }
        let care = self.book.change(id, |c| {
            for &f in files {
                if priority == Priority::Normal {
                    c.files.remove(&f);
                } else {
                    c.files.insert(f, priority);
                }
            }
        });
        order_files(&t, &care)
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
        self.line_up().await;
        self.count(false);
        self.stop_seeding().await;
        self.share_out();
    }

    /// Adds what was given and seeded since the last round to each torrent's count, and
    /// writes the counts down now and then (`now`: at once).
    fn count(&self, now: bool) {
        let torrents = self.all();
        let mut counts = self.counts.lock().unwrap();
        let round = counts.looked.elapsed();
        counts.looked = Instant::now();
        let round_ms = if round > LONGEST_ROUND { 0 } else { round.as_millis() as u64 };
        for t in &torrents {
            let id = t.info_hash().as_string();
            let stats = t.stats();
            let count = counts.of.entry(id).or_insert_with_key(|id| {
                let care = self.book.get(id);
                Count { uploaded: care.uploaded, seeded_ms: care.seeded_secs * 1000, seen: 0 }
            });
            // The session's count starts over with every start of the torrent.
            let given = if stats.live.is_some() { stats.uploaded_bytes } else { 0 };
            count.give(given);
            if stats.live.is_some() && stats.finished {
                count.seeded_ms += round_ms;
            }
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
    /// seeded for so long, by their own limits or the settings'. One a person started
    /// with its limit reached is theirs to stop.
    async fn stop_seeding(&self) {
        for t in self.all() {
            let stats = t.stats();
            if stats.live.is_none() || !stats.finished {
                continue;
            }
            let id = t.info_hash().as_string();
            let care = self.book.get(&id);
            let (uploaded, seeded_secs) = self.counted(&id);
            if care.seed_on || !seeded_enough(uploaded, stats.total_bytes, seeded_secs, self.seed_limits(&care)) {
                continue;
            }
            match self.session.pause(&t).await {
                Ok(()) => tracing::info!("{id} has seeded enough ({uploaded} bytes given, {seeded_secs} s) and is stopped"),
                Err(e) => tracing::warn!("stopping {id}, which has seeded enough: {e:#}"),
            }
        }
    }

    /// The queue. Torrents that want to download are those with something left to fetch
    /// that no person has stopped; of them, as many run as the settings say, by priority.
    async fn line_up(&self) {
        let places = self.settings().active_downloads;
        let mut line = Vec::new();
        let mut seats = Vec::new();
        for t in self.all() {
            let id = t.info_hash().as_string();
            let care = self.book.get(&id);
            let stats = t.stats();
            let stopped = t.is_paused();
            let broken = matches!(stats.state, TorrentStatsState::Error);
            // Stopped for a move of its files: it is started again when they are there.
            if self.moving.lock().unwrap().contains_key(&id) {
                continue;
            }
            // A check somebody asked for is not a download, and takes nobody's place: the
            // queue looks at the torrent again when it is known what it has.
            {
                let mut rechecking = self.rechecking.lock().unwrap();
                if rechecking.contains(&id) {
                    if matches!(stats.state, TorrentStatsState::Initializing { .. }) {
                        continue;
                    }
                    rechecking.remove(&id);
                }
            }
            if stats.finished || broken {
                // Nothing left to wait for. One the queue had stopped goes on to seed.
                if care.waiting || care.out_of_turn {
                    self.book.change(&id, |c| {
                        c.waiting = false;
                        c.out_of_turn = false;
                    });
                    if care.waiting && stopped && !broken {
                        let _ = self.session.unpause(&t).await;
                    }
                }
                continue;
            }
            // Stopped by a person: not in the line at all.
            if stopped && !care.waiting {
                continue;
            }
            line.push(InLine { priority: care.priority, order: t.id(), running: !stopped, out_of_turn: care.out_of_turn });
            seats.push((t, id, stopped));
        }
        for ((t, id, stopped), runs) in seats.into_iter().zip(shares::line_up(places, &line)) {
            let done = if runs && stopped {
                self.session.unpause(&t).await.map(|()| false)
            } else if !runs && !stopped {
                self.session.pause(&t).await.map(|()| true)
            } else {
                continue;
            };
            match done {
                Ok(waiting) => drop(self.book.change(&id, |c| c.waiting = waiting)),
                Err(e) => tracing::warn!("the queue could not {} {id}: {e:#}", if runs { "start" } else { "hold" }),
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
            .filter_map(|t| {
                let stats = t.stats();
                let live = stats.live?;
                let id = t.info_hash().as_string();
                Some(Moving {
                    care: self.book.get(&id),
                    id,
                    speeds: [live.download_speed.as_bytes(), live.upload_speed.as_bytes()],
                    downloading: !stats.finished,
                })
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

        let bps = |share: Option<u64>, own: Option<u32>| {
            let limit = share.map(|s| s.min(u64::from(u32::MAX)) as u32).or(own);
            limit.and_then(NonZeroU32::new)
        };
        for t in &torrents {
            let id = t.info_hash().as_string();
            let care = self.book.get(&id);
            let share = shares.get(&id).copied().unwrap_or_default();
            let limits = &t.shared().ratelimits;
            limits.set_download_bps(bps(share[DOWN], care.download_limit));
            limits.set_upload_bps(bps(share[UP], care.upload_limit));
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
        let stream = self.torrent(id)?.stream(file).await?;
        let len = stream.len();
        Ok((stream, len))
    }

    /// The same stream as an address on this machine, for a player that opens URLs (HTTP with
    /// range requests). `None` if the stream endpoint could not start.
    pub fn stream_url(&self, id: &str, file: usize) -> anyhow::Result<Option<String>> {
        let t = self.torrent(id)?;
        let name = t.with_metadata(|m| m.file_infos.get(file).map(|f| slash_path(&f.relative_filename)))?.context("no such file in the torrent")?;
        Ok(self.streams.as_ref().map(|s| s.url(id, file, name.rsplit('/').next().unwrap_or(&name))))
    }

    /// Where a file or a folder of a torrent is on disk, named by its path as the details
    /// give it (`/` between folders; empty for the torrent's own folder). Nothing that is
    /// not one of the torrent's files, or a folder of them, can be named this way: what the
    /// interface opens or shows goes through here.
    pub fn place_of(&self, id: &str, path: &str) -> anyhow::Result<PathBuf> {
        let t = self.torrent(id)?;
        let folder = t.output_folder().to_owned();
        if path.is_empty() {
            return Ok(folder);
        }
        t.with_metadata(|m| place_in(&folder, m.file_infos.iter().map(|f| slash_path(&f.relative_filename)), path))?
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
        let limits = new.speed_limits();
        self.session.ratelimits.set_download_bps(limits[DOWN].and_then(NonZeroU32::new));
        self.session.ratelimits.set_upload_bps(limits[UP].and_then(NonZeroU32::new));
        self.session.set_tracker_tiers(new.tracker_tiers());
        let restart = self.started_with.needs_restart(&new);
        *self.settings.write().unwrap() = new;
        self.share_out();
        self.disorder.notify_one();
        Ok(restart)
    }

    /// Whether settings saved since the start are waiting for a restart.
    pub fn restart_pending(&self) -> bool {
        self.started_with.needs_restart(&self.settings.read().unwrap())
    }

    fn all(&self) -> Vec<Arc<ManagedTorrent>> {
        self.session.with_torrents(|all| all.map(|(_, t)| t.clone()).collect())
    }

    fn torrent(&self, id: &str) -> anyhow::Result<Arc<ManagedTorrent>> {
        self.session.get(torrent_id(id)?).context("no such torrent")
    }

    /// How much of a torrent is on disk, in `stretches` equal steps: of the whole torrent
    /// from its first byte to its last (`whole`), or of the files chosen for download,
    /// from the first of them to the last.
    fn piece_map(&self, t: &Arc<ManagedTorrent>, state: TorrentState, stretches: usize, whole: bool) -> Vec<u8> {
        match state {
            // Everything asked for is there, which is the common case: it costs nothing.
            // Of the whole torrent that is everything only with every file chosen.
            TorrentState::Seeding | TorrentState::Completed if !whole || t.only_files().is_none() => vec![255; stretches],
            TorrentState::Checking => Vec::new(),
            _ => self
                .api
                .api_dump_haves(TorrentIdOrHash::Hash(t.info_hash()))
                .map(|(have, pieces)| {
                    let have = have.as_raw_slice();
                    match chosen_pieces(t).filter(|_| !whole) {
                        Some(chosen) => {
                            let asked: Vec<usize> = (0..pieces as usize).filter(|&i| chosen.get(i).copied().unwrap_or(true)).collect();
                            stretch_fill(asked.len(), stretches, |i| has_piece(have, asked[i]))
                        }
                        None => stretch_fill(pieces as usize, stretches, |i| has_piece(have, i)),
                    }
                })
                .unwrap_or_default(),
        }
    }

    fn summarize(&self, t: &Arc<ManagedTorrent>, map: usize) -> TorrentSummary {
        let mut s = summarize(t);
        let care = self.book.get(&s.id);
        // Held by the queue. (One held while its files were being checked is there too:
        // the session goes on with the check when the torrent's turn comes.)
        if s.state == TorrentState::Paused && care.waiting {
            s.state = TorrentState::Queued;
        }
        // Stopped for a move of its files, whatever it was doing before.
        if let Some(progress) = self.moving.lock().unwrap().get(&s.id) {
            s.state = TorrentState::Moving;
            s.moving = Some(MoveView {
                moved_bytes: progress.moved_bytes.load(Ordering::Relaxed),
                total_bytes: progress.total_bytes.load(Ordering::Relaxed),
            });
        }
        s.in_order = care.in_order;
        (s.uploaded_bytes, s.seeded_secs) = self.counted(&s.id);
        s.seeding = care.seeding;
        (s.seed_ratio, s.seed_minutes) = self.seed_limits(&care);
        s.seeded_enough = s.state == TorrentState::Completed && seeded_enough(s.uploaded_bytes, s.total_bytes, s.seeded_secs, (s.seed_ratio, s.seed_minutes));
        s.check = t.last_check().map(|report| {
            let names = t
                .with_metadata(|m| {
                    report
                        .lost_files
                        .iter()
                        .take(LOST_NAMES)
                        .filter_map(|(file, _)| m.file_infos.get(*file).map(|f| slash_path(&f.relative_filename)))
                        .collect()
                })
                .unwrap_or_default();
            CheckResult {
                asked: report.asked,
                finished_at: report.finished.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                took_ms: report.took.as_millis() as u64,
                checked_bytes: report.checked_bytes,
                total_pieces: report.total_pieces,
                good_pieces: report.good_pieces,
                lost_pieces: report.lost_pieces,
                lost_bytes: report.lost_bytes,
                found_pieces: report.found_pieces,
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
        // A row's map is of what was asked for: with one file of two chosen and there, it is full.
        s.pieces = self.piece_map(t, s.state, map, false);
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
/// when all of its files are, or it has no description yet.
fn chosen_pieces(t: &Arc<ManagedTorrent>) -> Option<Vec<bool>> {
    let only = t.only_files()?;
    t.with_metadata(|m| pieces_of(m.lengths().total_pieces() as usize, only.iter().filter_map(|&f| m.file_infos.get(f)).map(|f| f.piece_range.start as usize..f.piece_range.end as usize)))
        .ok()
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

fn session_options(s: &Settings, state: &Path, port: u16) -> SessionOptions {
    SessionOptions {
        dht: s.dht.then(|| DhtSessionConfig {
            bootstrap_addrs: None,
            port: None,
            // Its default is a per-user folder the OS names; Android has none it would find.
            persistence: Some(DhtPersistenceConfig { dump_interval: None, config_filename: Some(state.join("dht.json")) }),
        }),
        fastresume: true,
        persistence: Some(SessionPersistenceConfig::Json { folder: Some(state.join("session")) }),
        listen: Some(ListenerOptions {
            mode: if s.utp { ListenerMode::TcpAndUtp } else { ListenerMode::TcpOnly },
            listen_addr: (Ipv6Addr::UNSPECIFIED, port).into(),
            enable_upnp_port_forwarding: s.upnp,
            ..Default::default()
        }),
        connect: Some(ConnectionOptions { proxy_url: s.proxy.clone().filter(|p| !p.trim().is_empty()), enable_tcp: true, peer_opts: None }),
        ratelimits: LimitsConfig {
            download_bps: s.speed_limits()[DOWN].and_then(NonZeroU32::new),
            upload_bps: s.speed_limits()[UP].and_then(NonZeroU32::new),
        },
        peer_limit: s.peers_per_torrent,
        disable_local_service_discovery: !s.local_discovery,
        local_trackers: s.local_trackers,
        tracker_tiers: s.tracker_tiers(),
        client_name_and_version: Some(format!("BitSpring Torrent {}", env!("CARGO_PKG_VERSION"))),
        ..Default::default()
    }
}

fn summarize(t: &Arc<ManagedTorrent>) -> TorrentSummary {
    let stats = t.stats();
    let state = match stats.state {
        // A check that was stopped with its torrent: the torrent is stopped, and says so.
        TorrentStatsState::Initializing { paused: true, running: false } => TorrentState::Paused,
        TorrentStatsState::Initializing { .. } => TorrentState::Checking,
        TorrentStatsState::Live if stats.finished => TorrentState::Seeding,
        TorrentStatsState::Live => TorrentState::Downloading,
        TorrentStatsState::Paused if stats.finished => TorrentState::Completed,
        TorrentStatsState::Paused => TorrentState::Paused,
        TorrentStatsState::Error => TorrentState::Error,
    };
    let (download_speed, upload_speed, peers_connected, peers_seen) = match &stats.live {
        Some(l) => (
            l.download_speed.as_bytes(),
            l.upload_speed.as_bytes(),
            l.snapshot.peer_stats.live,
            l.snapshot.peer_stats.seen,
        ),
        None => (0, 0, 0, 0),
    };
    let left = stats.total_bytes.saturating_sub(stats.progress_bytes);
    TorrentSummary {
        id: t.info_hash().as_string(),
        order: t.id(),
        name: t.name().unwrap_or_else(|| t.info_hash().as_string()),
        category: None,
        tags: Vec::new(),
        state,
        error: stats.error,
        progress_bytes: stats.progress_bytes,
        total_bytes: stats.total_bytes,
        uploaded_bytes: stats.uploaded_bytes,
        seeded_secs: 0,
        seeding: SeedRule::Common,
        seed_ratio: None,
        seed_minutes: None,
        seeded_enough: false,
        download_speed,
        upload_speed,
        eta_secs: (state == TorrentState::Downloading && download_speed > 0).then(|| left / download_speed),
        peers_connected,
        peers_seen,
        output_folder: t.output_folder().to_string_lossy().into_owned(),
        priority: Priority::default(),
        download_limit: None,
        upload_limit: None,
        download_share: None,
        upload_share: None,
        pieces: Vec::new(),
        in_order: false,
        check: None,
        moving: None,
    }
}

/// Tells the session the order to fetch a torrent's files in: the higher priorities first,
/// each priority a tier of its own, so that nothing of a lower one is asked for while a
/// peer has something of a higher one. Within a tier the files are by name, which is the
/// order they come in when the torrent is downloaded in order.
fn order_files(t: &Arc<ManagedTorrent>, care: &Care) -> anyhow::Result<()> {
    let mut files: Vec<(usize, PathBuf)> =
        t.with_metadata(|m| m.file_infos.iter().enumerate().map(|(i, f)| (i, f.relative_filename.clone())).collect())?;
    files.sort_by(|a, b| a.1.cmp(&b.1));
    let priority = |file: usize| care.files.get(&file).copied().unwrap_or_default();
    let tiers = [Priority::High, Priority::Normal, Priority::Low]
        .map(|tier| files.iter().map(|(i, _)| *i).filter(|&i| priority(i) == tier).collect::<Vec<usize>>());
    t.set_file_order(tiers.into_iter().filter(|tier| !tier.is_empty()).collect())
}

/// The files of a torrent, by index, that exist in `folder` already.
fn existing(folder: &Path, files: &[FileEntry]) -> Vec<usize> {
    files.iter().filter(|f| folder.join(&f.path).exists()).map(|f| f.index).collect()
}

fn torrent_id(id: &str) -> anyhow::Result<TorrentIdOrHash> {
    Ok(TorrentIdOrHash::Hash(Id20::from_str(id).ok().context("not a torrent id")?))
}

/// The addresses in what a person typed or pasted: one to a line, blank lines between
/// them or not (as tracker lists are passed around).
fn tracker_urls(typed: &[String]) -> anyhow::Result<Vec<url::Url>> {
    typed
        .iter()
        .flat_map(|t| t.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let url: url::Url = line.parse().ok().with_context(|| format!("not an address: {line}"))?;
            anyhow::ensure!(url.has_host(), "not an address: {line}");
            Ok(url)
        })
        .collect()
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

fn web_seed_entry(row: librqbit::WebSeedRow) -> WebSeedEntry {
    use librqbit::WebSeedState as S;
    WebSeedEntry {
        url: row.url.to_string(),
        status: match row.state {
            S::Idle => WebSeedStatus::Idle,
            S::Working => WebSeedStatus::Working,
            S::Failed => WebSeedStatus::Failed,
            S::Refused => WebSeedStatus::Refused,
            S::Unsupported => WebSeedStatus::Unsupported,
        },
        message: row.message,
        downloaded_bytes: row.downloaded_bytes,
    }
}

fn tracker_entry(row: librqbit::TrackerRow) -> TrackerEntry {
    use librqbit::TrackerState as S;
    TrackerEntry {
        url: row.url.to_string(),
        tier: row.tier,
        status: match row.state {
            S::Idle => TrackerStatus::Idle,
            S::Waiting => TrackerStatus::Waiting,
            S::Asking => TrackerStatus::Asking,
            S::Working => TrackerStatus::Working,
            S::Failed => TrackerStatus::Failed,
            S::Refused => TrackerStatus::Refused,
            S::Unsupported => TrackerStatus::Unsupported,
            S::Standby => TrackerStatus::Standby,
        },
        message: row.message,
        peers: row.peers,
        seeders: row.seeders,
        leechers: row.leechers,
        last_at: row.last.and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()),
        // Rounded up: "in 0 s" is for a tracker that is due.
        next_in_secs: row.next_in.map(|d| d.as_secs() + u64::from(d.subsec_nanos() > 0)),
    }
}

/// A path inside a torrent with `/` between folders, whatever the OS writes.
/// Where `path` is under `folder`, if it is one of `files` (paths with `/` between
/// folders) or a folder of them.
fn place_in(folder: &Path, mut files: impl Iterator<Item = String>, path: &str) -> Option<PathBuf> {
    files
        .any(|file| file == path || file.strip_prefix(path).is_some_and(|rest| rest.starts_with('/')))
        .then(|| path.split('/').fold(folder.to_owned(), |p, part| p.join(part)))
}

fn slash_path(p: &Path) -> String {
    p.iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// What people paste: a magnet link, the address of a .torrent file, or a bare info hash.
fn normalize_link(link: &str) -> anyhow::Result<String> {
    let link = link.trim();
    if link.len() == 40 && link.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(format!("magnet:?xt=urn:btih:{link}"));
    }
    let lower = link.to_ascii_lowercase();
    if lower.starts_with("magnet:") || lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(link.to_owned());
    }
    bail!("not a magnet link, a .torrent address or an info hash")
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
        let mut count = Count { uploaded: 100, seeded_ms: 0, seen: 0 };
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
        assert_eq!(normalize_link(&format!("  {hash}\n")).unwrap(), format!("magnet:?xt=urn:btih:{hash}"));
        assert!(normalize_link(&format!("MAGNET:?xt=urn:btih:{hash}")).is_ok());
        assert!(normalize_link("https://example.org/a.torrent").is_ok());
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
}
