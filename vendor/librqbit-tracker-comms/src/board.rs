//! Ours (not rqbit's): what is known of each of a torrent's trackers, and the way to
//! change the list and to ask for an announce while they are being asked.
//!
//! The published crate takes a set of addresses when a torrent starts and says nothing
//! back but the peers it was given: which tracker answered, which did not and why, when
//! each is asked next, is known to nobody, and the set cannot be changed. A board is that
//! knowledge, kept for a torrent for as long as it is in the list. Whoever asks the
//! trackers (a "run", from a torrent's start to its stop) writes on it and is told by it
//! when each tracker is due: the moment is the board's, so that somebody asking for an
//! announce now, or a torrent that has just finished, moves it.
//!
//! The trackers are in tiers (BEP 12), as a torrent's maker put them: the trackers of a
//! tier are, as a rule, the same tracker at several addresses, and the tiers are others
//! to fall back on. Of a tier one tracker is asked, the one in use (the first, until
//! another answers in its place), and the others wait in reserve; when it fails, all of
//! them are tried at once, and the first that answers is the one in use from then on.
//! Every tier is asked, or only the first that has a tracker answering (`Tiers`).

use std::time::{Duration, SystemTime};

use parking_lot::Mutex;
use tokio::sync::Notify;
// The runtime's clock, which a test can move by hand.
use tokio::time::Instant;
use url::Url;

use crate::reach;

/// A tracker asked for by hand is not asked sooner than this after it was last asked,
/// unless it named a shortest interval of its own.
const GAP: Duration = Duration::from_secs(60);
/// The same, after a request that failed.
const GAP_AFTER_FAILURE: Duration = Duration::from_secs(10);
/// No tracker is asked more often than this, whatever interval it names.
const SHORTEST_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerState {
    /// Not being asked: the torrent is not running.
    Idle,
    /// To be asked, and not asked yet.
    Waiting,
    /// A request is on its way.
    Asking,
    /// The last request was answered.
    Working,
    /// The last request failed.
    Failed,
    /// Never asked: it is on this machine or the local network.
    Refused,
    /// Never asked: not a kind of tracker we can speak to.
    Unsupported,
    /// Not asked for now: another tracker of its tier is in use, or a tier before its
    /// own has one answering (`Tiers`).
    Standby,
}

/// What of a torrent's tiers of trackers is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tiers {
    /// Every tracker of a tier, and not only the one in use.
    pub every_tracker: bool,
    /// Every tier, and not only the first that has a tracker answering. (The tiers after
    /// it are kept in reserve while it answers, as BEP 12 has it.)
    pub every_tier: bool,
}

impl Default for Tiers {
    /// As qBittorrent asks them: every tier, one tracker of each.
    fn default() -> Self {
        Self {
            every_tracker: false,
            every_tier: true,
        }
    }
}

/// One tracker, as it stands.
#[derive(Debug, Clone)]
pub struct TrackerRow {
    pub url: Url,
    /// Its tier, from 0: the order of the tiers, with none left out.
    pub tier: u32,
    pub state: TrackerState,
    /// What the tracker said besides peers, or what went wrong.
    pub message: Option<String>,
    /// How many peers its last answer had.
    pub peers: Option<u32>,
    /// How many it knows that have the whole torrent, and that do not.
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    /// When it last answered or failed to.
    pub last: Option<SystemTime>,
    /// How long until it is asked again.
    pub next_in: Option<Duration>,
}

/// What a tracker answered.
#[derive(Debug, Default)]
pub(crate) struct Answer {
    pub interval: Duration,
    pub min_interval: Option<Duration>,
    pub peers: u32,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub message: Option<String>,
}

struct Row {
    /// Its own for each line ever written: a tracker taken off and put back is another
    /// line, and whoever was asking the first one finds it gone.
    id: u64,
    url: Url,
    state: TrackerState,
    message: Option<String>,
    peers: Option<u32>,
    seeders: Option<u32>,
    leechers: Option<u32>,
    last: Option<SystemTime>,
    /// When the last request ended, and how soon after that another may be asked for.
    tried: Option<Instant>,
    gap: Duration,
    /// When it is asked next; `None`: as soon as somebody is there to ask.
    next: Option<Instant>,
    /// The run that has somebody asking it.
    run: u64,
    /// It answered in this run, so it thinks of us as one of the torrent's peers.
    knows_us: bool,
    /// Something happened while a request was on its way that it must be told at once.
    hurry: bool,
    /// Its tier. The rows are kept in the order of their tiers, and the tiers are
    /// numbered from 0 with none left out.
    tier: u32,
    /// The tracker of its tier in use: the first to have answered, or the first of the
    /// tier before any has. One of a tier at the most.
    current: bool,
    /// Not to be asked for now (`Inner::arrange`).
    standby: bool,
    /// Asked for by hand while in reserve: asked once all the same.
    forced: bool,
}

impl Row {
    fn new(id: u64, url: Url, tier: u32) -> Self {
        Self {
            id,
            url,
            tier,
            current: false,
            standby: false,
            forced: false,
            state: TrackerState::Idle,
            message: None,
            peers: None,
            seeders: None,
            leechers: None,
            last: None,
            tried: None,
            gap: GAP,
            next: None,
            run: 0,
            knows_us: false,
            hurry: false,
        }
    }

    fn never_asked(&self) -> bool {
        matches!(self.state, TrackerState::Refused | TrackerState::Unsupported)
    }
}

#[derive(Default)]
struct Inner {
    rows: Vec<Row>,
    ids: u64,
    /// The run asking the trackers now, when `live`; the last one otherwise.
    run: u64,
    live: bool,
    tiers: Tiers,
}

impl Inner {
    fn row(&mut self, id: u64) -> Option<&mut Row> {
        self.rows.iter_mut().find(|r| r.id == id)
    }

    /// The tiers numbered from 0 again, in their order, with none left out.
    fn renumber(&mut self) {
        let mut last = None;
        let mut tier = 0;
        for r in &mut self.rows {
            if last.is_some_and(|l| l != r.tier) {
                tier += 1;
            }
            last = Some(r.tier);
            r.tier = tier;
        }
    }

    /// Which trackers are asked and which are kept in reserve, from where each stands.
    /// Says whether that changed for any.
    fn arrange(&mut self) -> bool {
        let Tiers { every_tracker, every_tier } = self.tiers;
        let mut changed = false;
        // Whether no tier before this one has a tracker answering.
        let mut none_before = true;
        let mut start = 0;
        while start < self.rows.len() {
            let tier = self.rows[start].tier;
            let end = start + self.rows[start..].iter().take_while(|r| r.tier == tier).count();
            let rows = &mut self.rows[start..end];
            start = end;

            // The tracker in use stays so until it fails or goes. Gone (or none yet):
            // the first of the tier that has not failed.
            if !rows.iter().any(|r| r.current && !r.never_asked()) {
                for r in rows.iter_mut() {
                    r.current = false;
                }
                if let Some(r) = rows.iter_mut().find(|r| !r.never_asked() && r.state != TrackerState::Failed) {
                    r.current = true;
                }
            }
            // A tier fails when what is asked of it does: every tracker of it, or the
            // one in use. Then all of it is asked, each tracker as its last failure has
            // it, and the first to answer is the one in use.
            let failing = if every_tracker {
                rows.iter().all(|r| r.never_asked() || r.state == TrackerState::Failed)
            } else {
                !rows.iter().any(|r| r.current && r.state != TrackerState::Failed)
            };
            let asked = every_tier || none_before;
            none_before &= failing;
            for r in rows.iter_mut() {
                let standby = !r.never_asked() && !(asked && (every_tracker || failing || r.current));
                if r.standby != standby {
                    r.standby = standby;
                    changed = true;
                    // Out of reserve: asked as soon as it may be, not when its last
                    // answer said.
                    if !standby {
                        let now = Instant::now();
                        let may = r.tried.map_or(now, |t| (t + r.gap).max(now));
                        if r.next.is_none_or(|at| may < at) {
                            r.next = Some(may);
                        }
                    }
                }
            }
        }
        changed
    }
}

#[derive(Default)]
pub struct Board {
    inner: Mutex<Inner>,
    /// The list changed, a tracker is due sooner, or a run began: everybody waiting looks
    /// at the board again.
    wake: Notify,
}

/// What kind of tracker an address is, or why it is never asked.
pub(crate) enum Kind {
    Http,
    Udp,
}

pub(crate) fn kind(url: &Url, local_trackers: bool) -> Result<Kind, (TrackerState, String)> {
    let kind = match url.scheme() {
        "http" | "https" => Kind::Http,
        "udp" => Kind::Udp,
        other => {
            return Err((
                TrackerState::Unsupported,
                format!("{other}: not a kind of tracker this program asks"),
            ));
        }
    };
    if !local_trackers && reach::names_local_host(url) {
        return Err((TrackerState::Refused, format!("it is {}", reach::LOCAL)));
    }
    Ok(kind)
}

impl Board {
    /// The trackers in the order given, each once, each in a tier of its own.
    pub fn new(urls: impl IntoIterator<Item = Url>) -> Self {
        let board = Self::default();
        board.add(urls);
        board
    }

    /// The trackers in their tiers, each once (where it is first).
    pub fn tiered<T: IntoIterator<Item = Url>>(tiers: impl IntoIterator<Item = T>) -> Self {
        let board = Self::default();
        board.add_tiers(tiers);
        board
    }

    /// What of the tiers is asked. Holds at once, for a running torrent too.
    pub fn set_tiers(&self, tiers: Tiers) {
        let changed = {
            let mut g = self.inner.lock();
            g.tiers = tiers;
            g.arrange()
        };
        if changed {
            self.wake.notify_waiters();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.inner.lock().rows.is_empty()
    }

    /// Whether any of the trackers would be asked.
    pub fn has_any_to_ask(&self, local_trackers: bool) -> bool {
        self.inner.lock().rows.iter().any(|r| kind(&r.url, local_trackers).is_ok())
    }

    pub fn urls(&self) -> Vec<Url> {
        self.inner.lock().rows.iter().map(|r| r.url.clone()).collect()
    }

    /// The trackers in their tiers.
    pub fn tiers(&self) -> Vec<Vec<Url>> {
        let g = self.inner.lock();
        let mut tiers: Vec<Vec<Url>> = Vec::new();
        let mut last = None;
        for r in &g.rows {
            if last != Some(r.tier) {
                tiers.push(Vec::new());
                last = Some(r.tier);
            }
            tiers.last_mut().expect("pushed").push(r.url.clone());
        }
        tiers
    }

    pub fn rows(&self) -> Vec<TrackerRow> {
        let now = Instant::now();
        let g = self.inner.lock();
        g.rows
            .iter()
            .map(|r| {
                let waits = g.live && r.standby && !r.forced && r.state != TrackerState::Asking;
                TrackerRow {
                    url: r.url.clone(),
                    tier: r.tier,
                    state: if waits { TrackerState::Standby } else { r.state },
                    message: r.message.clone(),
                    peers: r.peers,
                    seeders: r.seeders,
                    leechers: r.leechers,
                    last: r.last,
                    next_in: match r.state {
                        TrackerState::Waiting | TrackerState::Working | TrackerState::Failed if g.live && !waits => {
                            Some(r.next.map_or(Duration::ZERO, |at| at.saturating_duration_since(now)))
                        }
                        _ => None,
                    },
                }
            })
            .collect()
    }

    /// Adds the trackers that are not there yet, each in a tier of its own after the
    /// others; says how many that was. They are asked at once if the torrent is running.
    pub fn add(&self, urls: impl IntoIterator<Item = Url>) -> usize {
        self.add_tiers(urls.into_iter().map(|url| [url]))
    }

    /// Adds the trackers that are not there yet, in tiers after the others; says how
    /// many that was. They are asked as their tiers are, at once if the torrent is
    /// running.
    pub fn add_tiers<T: IntoIterator<Item = Url>>(&self, tiers: impl IntoIterator<Item = T>) -> usize {
        let mut added = 0;
        {
            let mut g = self.inner.lock();
            let mut tier = g.rows.last().map_or(0, |r| r.tier + 1);
            for urls in tiers {
                let before = added;
                for url in urls {
                    if g.rows.iter().any(|r| r.url == url) {
                        continue;
                    }
                    g.ids += 1;
                    let mut row = Row::new(g.ids, url, tier);
                    if g.live {
                        row.state = TrackerState::Waiting;
                    }
                    g.rows.push(row);
                    added += 1;
                }
                if added > before {
                    tier += 1;
                }
            }
            g.arrange();
        }
        if added > 0 {
            self.wake.notify_waiters();
        }
        added
    }

    /// Puts a tracker in another tier: one there is (from 0), or, one past the last, a
    /// tier of its own after the others. It goes last in that tier. Says whether it is
    /// one of the torrent's.
    pub fn set_tier(&self, url: &Url, tier: u32) -> bool {
        {
            let mut g = self.inner.lock();
            let Some(i) = g.rows.iter().position(|r| &r.url == url) else {
                return false;
            };
            let mut row = g.rows.remove(i);
            // Between the tiers there is room for it: the others' numbers are doubled.
            for r in &mut g.rows {
                r.tier *= 2;
            }
            row.tier = tier.saturating_mul(2);
            row.current = false;
            g.rows.push(row);
            // Stable: it is last of the rows of its tier.
            g.rows.sort_by_key(|r| r.tier);
            g.renumber();
            g.arrange();
        }
        self.wake.notify_waiters();
        true
    }

    /// Takes the trackers off; says how many were there. A tracker that knew of us is
    /// not told: it forgets us by itself when we do not come back.
    pub fn remove(&self, urls: &[Url]) -> usize {
        let removed = {
            let mut g = self.inner.lock();
            let before = g.rows.len();
            g.rows.retain(|r| !urls.contains(&r.url));
            g.renumber();
            g.arrange();
            before - g.rows.len()
        };
        if removed > 0 {
            self.wake.notify_waiters();
        }
        removed
    }

    /// Somebody wants the trackers (or the one) asked now. Says how many will be, and
    /// they are asked as soon as they may be: a tracker says how often it will be asked
    /// at most, and one that did not is given a minute. Nothing, when the torrent is
    /// not running. Of all of them, those in reserve are left so; one named is asked
    /// all the same, once.
    pub fn announce(&self, only: Option<&Url>) -> usize {
        let now = Instant::now();
        let mut asked = 0;
        {
            let mut g = self.inner.lock();
            if !g.live {
                return 0;
            }
            let run = g.run;
            for r in &mut g.rows {
                if r.run != run || r.never_asked() || only.is_some_and(|u| u != &r.url) {
                    continue;
                }
                if r.standby {
                    if only.is_none() {
                        continue;
                    }
                    r.forced = true;
                }
                asked += 1;
                if r.state == TrackerState::Asking {
                    continue;
                }
                let may = r.tried.map_or(now, |t| (t + r.gap).max(now));
                if r.next.is_none_or(|at| may < at) {
                    r.next = Some(may);
                }
            }
        }
        if asked > 0 {
            self.wake.notify_waiters();
        }
        asked
    }

    /// Something the trackers are owed word of at once (the torrent has finished): each
    /// is asked now, and one that is being asked, again when it has answered.
    pub fn announce_now(&self) {
        let now = Instant::now();
        {
            let mut g = self.inner.lock();
            if !g.live {
                return;
            }
            for r in &mut g.rows {
                if r.state == TrackerState::Asking {
                    r.hurry = true;
                } else if !r.standby {
                    r.next = Some(now);
                }
            }
        }
        self.wake.notify_waiters();
    }

    // ---- for whoever asks the trackers

    /// Resolves when the board next changes in a way somebody waiting must look at.
    pub(crate) fn woken(&self) -> tokio::sync::futures::Notified<'_> {
        self.wake.notified()
    }

    /// A run begins: every tracker is to be asked. Whoever was asking before stops.
    pub(crate) fn begin(&self) -> u64 {
        let run = {
            let mut g = self.inner.lock();
            g.run += 1;
            g.live = true;
            for r in &mut g.rows {
                r.state = TrackerState::Waiting;
                r.message = None;
                r.next = None;
                r.tried = None;
                r.gap = GAP;
                r.knows_us = false;
                r.hurry = false;
                r.forced = false;
            }
            g.arrange();
            g.run
        };
        self.wake.notify_waiters();
        run
    }

    /// The run is over. Says which trackers know of us and are to be told we have
    /// stopped: none, if another run has begun since, for to them we have not.
    pub(crate) fn end(&self, run: u64) -> Vec<Url> {
        let mut g = self.inner.lock();
        if g.run != run || !g.live {
            return Vec::new();
        }
        g.live = false;
        let mut to_tell = Vec::new();
        for r in &mut g.rows {
            if std::mem::take(&mut r.knows_us) {
                to_tell.push(r.url.clone());
            }
            if !r.never_asked() {
                r.state = TrackerState::Idle;
            }
            r.next = None;
            r.hurry = false;
        }
        to_tell
    }

    /// Whether nobody has begun asking the trackers since the run ended.
    pub(crate) fn is_stopped_since(&self, run: u64) -> bool {
        let g = self.inner.lock();
        g.run == run && !g.live
    }

    /// The trackers nobody in this run is asking yet; they are this caller's now.
    pub(crate) fn take_unasked(&self, run: u64) -> Vec<(u64, Url)> {
        let mut g = self.inner.lock();
        if g.run != run {
            return Vec::new();
        }
        g.rows
            .iter_mut()
            .filter(|r| r.run != run)
            .map(|r| {
                r.run = run;
                (r.id, r.url.clone())
            })
            .collect()
    }

    /// Waits until the tracker is due. `false`: it is no longer this caller's to ask (it
    /// was taken off the list, or another run has begun).
    pub(crate) async fn due(&self, id: u64, run: u64) -> bool {
        loop {
            let woken = self.wake.notified();
            tokio::pin!(woken);
            // Before looking: a change made between the look and the wait must wake us.
            woken.as_mut().enable();
            let at = {
                let mut g = self.inner.lock();
                if g.run != run {
                    return false;
                }
                match g.row(id) {
                    // In reserve: until it is not.
                    Some(r) if r.standby && !r.forced => None,
                    Some(r) => Some(r.next),
                    None => return false,
                }
            };
            match at {
                None => woken.await,
                Some(Some(at)) if at > Instant::now() => {
                    tokio::select! {
                        _ = tokio::time::sleep_until(at) => {}
                        _ = &mut woken => {}
                    }
                }
                Some(_) => return true,
            }
        }
    }

    pub(crate) fn asking(&self, id: u64) {
        if let Some(r) = self.inner.lock().row(id) {
            r.state = TrackerState::Asking;
            r.hurry = false;
            r.forced = false;
        }
    }

    /// The tracker answered. `forced`: the interval to use whatever the tracker named.
    pub(crate) fn answered(&self, id: u64, answer: Answer, forced: Option<Duration>) {
        let now = Instant::now();
        let mut g = self.inner.lock();
        let Some(r) = g.row(id) else { return };
        let tier = r.tier;
        // As the published crate has it: the shortest interval the tracker allows, when
        // it names one.
        let interval = forced
            .unwrap_or(answer.min_interval.unwrap_or(answer.interval))
            .max(SHORTEST_INTERVAL);
        r.state = TrackerState::Working;
        r.message = answer.message;
        r.peers = Some(answer.peers);
        r.seeders = answer.seeders;
        r.leechers = answer.leechers;
        r.last = Some(SystemTime::now());
        r.tried = Some(now);
        r.gap = answer.min_interval.unwrap_or(GAP).min(interval);
        r.next = Some(if r.hurry { now } else { now + interval });
        r.knows_us = true;
        // The tracker in use of its tier, if that one is not answering.
        let taken = g.rows.iter().any(|o| {
            o.tier == tier && o.id != id && o.current && !o.never_asked() && o.state != TrackerState::Failed
        });
        if !taken {
            for o in g.rows.iter_mut().filter(|o| o.tier == tier) {
                o.current = o.id == id;
            }
        }
        if g.arrange() {
            drop(g);
            self.wake.notify_waiters();
        }
    }

    pub(crate) fn failed(&self, id: u64, message: String, again_in: Duration) {
        let now = Instant::now();
        let mut g = self.inner.lock();
        let Some(r) = g.row(id) else { return };
        r.state = TrackerState::Failed;
        r.message = Some(message);
        r.peers = None;
        r.seeders = None;
        r.leechers = None;
        r.last = Some(SystemTime::now());
        r.tried = Some(now);
        r.gap = GAP_AFTER_FAILURE.min(again_in);
        r.next = Some(if r.hurry { now + r.gap } else { now + again_in });
        if g.arrange() {
            drop(g);
            self.wake.notify_waiters();
        }
    }

    /// The tracker is one that is never asked.
    pub(crate) fn never(&self, id: u64, state: TrackerState, message: String) {
        let mut g = self.inner.lock();
        let Some(r) = g.row(id) else { return };
        r.state = state;
        r.message = Some(message);
        r.next = None;
        r.standby = false;
        if g.arrange() {
            drop(g);
            self.wake.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        s.parse().unwrap()
    }

    fn answer(interval: u64, min: Option<u64>) -> Answer {
        Answer {
            interval: Duration::from_secs(interval),
            min_interval: min.map(Duration::from_secs),
            peers: 7,
            seeders: Some(3),
            leechers: Some(4),
            message: None,
        }
    }

    #[test]
    fn the_list_in_order_each_once() {
        let a = url("udp://a.example:6969/announce");
        let b = url("https://b.example/announce");
        let board = Board::new([b.clone(), a.clone(), b.clone()]);
        assert_eq!(board.urls(), [b.clone(), a.clone()]);
        assert_eq!(board.add([a.clone(), url("udp://c.example:1")]), 1);
        assert_eq!(board.urls().len(), 3);
        assert_eq!(board.remove(&[b.clone(), url("udp://nobody.example:1")]), 1);
        assert_eq!(board.urls(), [a, url("udp://c.example:1")]);
        // Nobody is asking: nothing to say of when, and nobody to ask now.
        assert!(board.rows().iter().all(|r| r.state == TrackerState::Idle && r.next_in.is_none()));
        assert_eq!(board.announce(None), 0);
    }

    #[test]
    fn which_trackers_are_asked() {
        assert!(kind(&url("udp://tracker.example:6969"), false).is_ok());
        assert!(kind(&url("https://tracker.example/announce"), false).is_ok());
        let (state, _) = kind(&url("wss://tracker.example"), false).err().unwrap();
        assert_eq!(state, TrackerState::Unsupported);
        let (state, why) = kind(&url("http://192.168.1.1/announce"), false).err().unwrap();
        assert_eq!(state, TrackerState::Refused);
        assert!(why.contains(reach::LOCAL));
        assert!(kind(&url("http://192.168.1.1/announce"), true).is_ok());

        let board = Board::new([url("wss://tracker.example"), url("http://localhost/announce")]);
        assert!(!board.has_any_to_ask(false));
        assert!(board.has_any_to_ask(true));
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_from_its_beginning_to_its_end() {
        let a = url("udp://a.example:6969/announce");
        let b = url("https://b.example/announce");
        let board = Board::new([a.clone(), b.clone()]);

        let run = board.begin();
        let mine = board.take_unasked(run);
        assert_eq!(mine.len(), 2);
        assert!(board.take_unasked(run).is_empty(), "each tracker has one asker");
        let (ida, idb) = (mine[0].0, mine[1].0);
        assert!(board.rows().iter().all(|r| r.state == TrackerState::Waiting));

        // Never asked: due at once.
        assert!(board.due(ida, run).await);
        board.asking(ida);
        assert_eq!(board.rows()[0].state, TrackerState::Asking);
        board.answered(ida, answer(1800, None), None);
        let row = &board.rows()[0];
        assert_eq!((row.state, row.peers, row.seeders, row.leechers), (TrackerState::Working, Some(7), Some(3), Some(4)));
        assert_eq!(row.next_in, Some(Duration::from_secs(1800)));

        assert!(board.due(idb, run).await);
        board.asking(idb);
        board.failed(idb, "no answer".into(), Duration::from_secs(40));
        let row = &board.rows()[1];
        assert_eq!((row.state, row.message.as_deref()), (TrackerState::Failed, Some("no answer")));
        assert_eq!(row.next_in, Some(Duration::from_secs(40)));

        // Due when its time comes, and not before.
        let started = Instant::now();
        assert!(board.due(idb, run).await);
        assert_eq!(started.elapsed(), Duration::from_secs(40));

        // Only the tracker that answered is told we stopped.
        assert_eq!(board.end(run), [a]);
        assert!(board.is_stopped_since(run));
        assert!(board.rows().iter().all(|r| r.state == TrackerState::Idle && r.next_in.is_none()));
        // The run is over for whoever was asking.
        let next = board.begin();
        assert!(!board.due(ida, run).await);
        assert!(board.end(run).is_empty(), "a run that is not the last one ends nothing");
        assert!(!board.is_stopped_since(run));
        assert_eq!(board.take_unasked(next).len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn asked_for_by_hand() {
        let a = url("udp://a.example:6969/announce");
        let b = url("https://b.example/announce");
        let board = Board::new([a.clone(), b.clone()]);
        let run = board.begin();
        let mine = board.take_unasked(run);
        let (ida, idb) = (mine[0].0, mine[1].0);

        // One that named no shortest interval may be asked again after a minute.
        board.asking(ida);
        board.answered(ida, answer(1800, None), None);
        // One that did, when it says.
        board.asking(idb);
        board.answered(idb, answer(1800, Some(300)), None);
        assert_eq!(board.rows()[1].next_in, Some(Duration::from_secs(300)));

        tokio::time::advance(Duration::from_secs(20)).await;
        assert_eq!(board.announce(Some(&a)), 1);
        assert_eq!(board.rows()[0].next_in, Some(Duration::from_secs(40)));
        assert_eq!(board.rows()[1].next_in, Some(Duration::from_secs(280)), "the other was not asked for");

        tokio::time::advance(Duration::from_secs(100)).await;
        assert_eq!(board.announce(None), 2);
        assert_eq!(board.rows()[0].next_in, Some(Duration::ZERO));
        assert_eq!(board.rows()[1].next_in, Some(Duration::from_secs(180)), "not sooner than it allows");

        // Asking again does not put a tracker off.
        assert_eq!(board.announce(None), 2);
        assert_eq!(board.rows()[1].next_in, Some(Duration::from_secs(180)));

        // After a failure, soon.
        board.asking(ida);
        board.failed(ida, "no answer".into(), Duration::from_secs(600));
        assert_eq!(board.announce(Some(&a)), 1);
        assert_eq!(board.rows()[0].next_in, Some(GAP_AFTER_FAILURE));
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_asker_is_woken() {
        let a = url("udp://a.example:6969/announce");
        let board = std::sync::Arc::new(Board::new([a.clone()]));
        let run = board.begin();
        let id = board.take_unasked(run)[0].0;
        board.asking(id);
        board.answered(id, answer(1800, None), None);

        let waiting = tokio::spawn({
            let board = board.clone();
            async move { board.due(id, run).await }
        });
        tokio::time::advance(Duration::from_secs(90)).await;
        assert!(!waiting.is_finished());
        board.announce(None);
        assert!(waiting.await.unwrap(), "asked for after its minute: due now");

        // The torrent finished while the tracker was being asked: once more, at once.
        board.asking(id);
        board.announce_now();
        board.answered(id, answer(1800, None), None);
        assert_eq!(board.rows()[0].next_in, Some(Duration::ZERO));
        board.asking(id);
        board.answered(id, answer(1800, None), None);
        assert_eq!(board.rows()[0].next_in, Some(Duration::from_secs(1800)));
        board.announce_now();
        assert_eq!(board.rows()[0].next_in, Some(Duration::ZERO));

        // Taken off the list: whoever waits for it is told so; put back, it is another's.
        board.asking(id);
        board.answered(id, answer(1800, None), None);
        let waiting = tokio::spawn({
            let board = board.clone();
            async move { board.due(id, run).await }
        });
        tokio::task::yield_now().await;
        assert_eq!(board.remove(&[a.clone()]), 1);
        assert!(!waiting.await.unwrap());
        assert_eq!(board.add([a]), 1);
        let again = board.take_unasked(run);
        assert_eq!(again.len(), 1);
        assert_ne!(again[0].0, id);
        assert_eq!(board.rows()[0].state, TrackerState::Waiting);
        // What the first asker still says goes nowhere.
        board.failed(id, "late".into(), Duration::from_secs(1));
        assert_eq!(board.rows()[0].state, TrackerState::Waiting);
    }

    fn states(board: &Board) -> Vec<TrackerState> {
        board.rows().iter().map(|r| r.state).collect()
    }

    /// Whether the tracker is due within a second (the clock moves by itself here).
    async fn due_soon(board: &Board, id: u64, run: u64) -> bool {
        tokio::time::timeout(Duration::from_secs(1), board.due(id, run)).await.is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn one_tracker_of_a_tier_and_the_others_in_reserve() {
        use TrackerState::*;
        let [a, b, c, d] = ["udp://a.example:1", "udp://b.example:1", "udp://c.example:1", "udp://d.example:1"].map(url);
        let board = Board::tiered([vec![a.clone(), b.clone(), c.clone()], vec![d.clone()]]);
        assert_eq!(board.rows().iter().map(|r| r.tier).collect::<Vec<_>>(), [0, 0, 0, 1]);
        assert_eq!(board.tiers(), [vec![a.clone(), b.clone(), c.clone()], vec![d.clone()]]);
        // Not running: nothing is in reserve, nothing is asked.
        assert_eq!(states(&board), [Idle, Idle, Idle, Idle]);

        let run = board.begin();
        let ids: Vec<u64> = board.take_unasked(run).into_iter().map(|(id, _)| id).collect();
        // The first of each tier.
        assert_eq!(states(&board), [Waiting, Standby, Standby, Waiting]);
        assert!(due_soon(&board, ids[0], run).await);
        assert!(!due_soon(&board, ids[1], run).await, "in reserve");
        assert_eq!(board.rows()[1].next_in, None);

        // It fails: all the others of its tier are tried at once.
        board.asking(ids[0]);
        board.failed(ids[0], "no answer".into(), Duration::from_secs(40));
        assert_eq!(states(&board), [Failed, Waiting, Waiting, Waiting]);
        assert!(due_soon(&board, ids[1], run).await && due_soon(&board, ids[2], run).await);
        board.asking(ids[1]);
        board.asking(ids[2]);
        // The first to answer is the one in use; the other goes back in reserve, and so
        // does the one that failed.
        board.answered(ids[2], answer(1800, None), None);
        assert_eq!(states(&board), [Standby, Asking, Working, Waiting]);
        board.answered(ids[1], answer(1800, None), None);
        assert_eq!(states(&board), [Standby, Standby, Working, Waiting]);
        assert!(!due_soon(&board, ids[0], run).await, "the one that failed is not tried again");
        // The order is the torrent's still.
        assert_eq!(board.tiers()[0], [a.clone(), b.clone(), c.clone()]);

        // The one in use fails: the others come out of reserve, each as soon as it may.
        tokio::time::advance(Duration::from_secs(100)).await;
        board.asking(ids[2]);
        board.failed(ids[2], "no answer".into(), Duration::from_secs(40));
        assert_eq!(states(&board), [Failed, Working, Failed, Waiting]);
        assert_eq!(board.rows()[0].next_in, Some(Duration::ZERO), "its 40 s are long over");
        assert_eq!(board.rows()[1].next_in, Some(Duration::ZERO), "not in the 1800 s it was given");

        // Taken off while in use: the first of the tier that has not failed.
        board.answered(ids[1], answer(1800, None), None);
        assert_eq!(states(&board), [Standby, Working, Standby, Waiting]);
        assert_eq!(board.remove(&[b.clone()]), 1);
        assert_eq!(states(&board), [Failed, Failed, Waiting], "none has not failed: all are tried");
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_tier_answering_and_no_other() {
        use TrackerState::*;
        let [a, b, c] = ["udp://a.example:1", "udp://b.example:1", "udp://c.example:1"].map(url);
        let board = Board::tiered([vec![a.clone()], vec![b.clone()], vec![c.clone()]]);
        board.set_tiers(Tiers { every_tracker: false, every_tier: false });
        let run = board.begin();
        let ids: Vec<u64> = board.take_unasked(run).into_iter().map(|(id, _)| id).collect();
        assert_eq!(states(&board), [Waiting, Standby, Standby]);

        board.asking(ids[0]);
        board.failed(ids[0], "no answer".into(), Duration::from_secs(40));
        assert_eq!(states(&board), [Failed, Waiting, Standby]);
        board.asking(ids[1]);
        board.answered(ids[1], answer(1800, None), None);
        assert_eq!(states(&board), [Failed, Working, Standby]);
        // The first tier is tried again as its failure has it, and when it answers, the
        // tier after it goes back in reserve.
        assert!(!due_soon(&board, ids[0], run).await);
        tokio::time::advance(Duration::from_secs(40)).await;
        assert!(due_soon(&board, ids[0], run).await);
        board.asking(ids[0]);
        board.answered(ids[0], answer(1800, None), None);
        assert_eq!(states(&board), [Working, Standby, Standby]);

        // Every tier: all of them.
        board.set_tiers(Tiers { every_tracker: false, every_tier: true });
        assert_eq!(states(&board), [Working, Working, Waiting]);
        assert!(board.rows()[1].next_in.unwrap() < GAP, "out of reserve: a minute after its answer at the most");
    }

    #[tokio::test(start_paused = true)]
    async fn every_tracker_of_a_tier() {
        use TrackerState::*;
        let [a, b] = ["udp://a.example:1", "udp://b.example:1"].map(url);
        let board = Board::tiered([vec![a.clone(), b.clone()]]);
        let run = board.begin();
        let ids: Vec<u64> = board.take_unasked(run).into_iter().map(|(id, _)| id).collect();
        assert_eq!(states(&board), [Waiting, Standby]);
        board.set_tiers(Tiers { every_tracker: true, every_tier: true });
        assert_eq!(states(&board), [Waiting, Waiting]);
        assert!(due_soon(&board, ids[1], run).await);
        board.set_tiers(Tiers::default());
        assert_eq!(states(&board), [Waiting, Standby]);

        // One in reserve asked for by hand is asked, once; all of them asked for leave
        // it in reserve.
        assert_eq!(board.announce(None), 1);
        assert_eq!(board.announce(Some(&b)), 1);
        assert_eq!(states(&board), [Waiting, Waiting]);
        assert!(due_soon(&board, ids[1], run).await);
        board.asking(ids[1]);
        board.answered(ids[1], answer(1800, None), None);
        assert_eq!(states(&board), [Waiting, Standby]);
        assert!(!due_soon(&board, ids[1], run).await);

        // Trackers of a kind never asked are passed over.
        let board = Board::tiered([vec![url("wss://w.example"), a.clone()]]);
        let run = board.begin();
        let ids: Vec<u64> = board.take_unasked(run).into_iter().map(|(id, _)| id).collect();
        assert_eq!(states(&board), [Waiting, Standby]);
        board.never(ids[0], Unsupported, "wss".into());
        assert_eq!(states(&board), [Unsupported, Waiting]);
    }

    #[test]
    fn trackers_put_in_other_tiers() {
        let [a, b, c, d, e] = ["udp://a.example:1", "udp://b.example:1", "udp://c.example:1", "udp://d.example:1", "udp://e.example:1"].map(url);
        let board = Board::tiered([vec![a.clone(), b.clone()], vec![c.clone(), a.clone()], vec![]]);
        assert_eq!(board.tiers(), [vec![a.clone(), b.clone()], vec![c.clone()]], "each once, where it is first");

        // Added: after the others, a tier to a list, and one to an address when single.
        assert_eq!(board.add_tiers([vec![d.clone(), b.clone()]]), 1);
        assert_eq!(board.add([e.clone()]), 1);
        assert_eq!(board.tiers(), [vec![a.clone(), b.clone()], vec![c.clone()], vec![d.clone()], vec![e.clone()]]);

        // Into a tier there is, last in it; into one of its own after the others.
        assert!(board.set_tier(&a, 2));
        assert_eq!(board.tiers(), [vec![b.clone()], vec![c.clone()], vec![d.clone(), a.clone()], vec![e.clone()]]);
        assert!(board.set_tier(&b, 4));
        assert_eq!(board.tiers(), [vec![c.clone()], vec![d.clone(), a.clone()], vec![e.clone()], vec![b.clone()]], "its own tier went");
        assert!(board.set_tier(&c, 0), "where it is already");
        assert!(!board.set_tier(&url("udp://nobody.example:1"), 0));

        // A tier emptied is gone, and the numbers close up.
        assert_eq!(board.remove(&[e]), 1);
        assert_eq!(board.rows().iter().map(|r| r.tier).collect::<Vec<_>>(), [0, 1, 1, 2]);
    }
}
