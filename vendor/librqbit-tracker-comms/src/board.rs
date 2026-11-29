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
}

/// One tracker, as it stands.
#[derive(Debug, Clone)]
pub struct TrackerRow {
    pub url: Url,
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
}

impl Row {
    fn new(id: u64, url: Url) -> Self {
        Self {
            id,
            url,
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
}

impl Inner {
    fn row(&mut self, id: u64) -> Option<&mut Row> {
        self.rows.iter_mut().find(|r| r.id == id)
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
    /// The trackers in the order given, each once.
    pub fn new(urls: impl IntoIterator<Item = Url>) -> Self {
        let board = Self::default();
        board.add(urls);
        board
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

    pub fn rows(&self) -> Vec<TrackerRow> {
        let now = Instant::now();
        let g = self.inner.lock();
        g.rows
            .iter()
            .map(|r| TrackerRow {
                url: r.url.clone(),
                state: r.state,
                message: r.message.clone(),
                peers: r.peers,
                seeders: r.seeders,
                leechers: r.leechers,
                last: r.last,
                next_in: match r.state {
                    TrackerState::Waiting | TrackerState::Working | TrackerState::Failed if g.live => {
                        Some(r.next.map_or(Duration::ZERO, |at| at.saturating_duration_since(now)))
                    }
                    _ => None,
                },
            })
            .collect()
    }

    /// Adds the trackers that are not there yet; says how many that was. They are asked
    /// at once if the torrent is running.
    pub fn add(&self, urls: impl IntoIterator<Item = Url>) -> usize {
        let mut added = 0;
        {
            let mut g = self.inner.lock();
            for url in urls {
                if g.rows.iter().any(|r| r.url == url) {
                    continue;
                }
                g.ids += 1;
                let mut row = Row::new(g.ids, url);
                if g.live {
                    row.state = TrackerState::Waiting;
                }
                g.rows.push(row);
                added += 1;
            }
        }
        if added > 0 {
            self.wake.notify_waiters();
        }
        added
    }

    /// Takes the trackers off; says how many were there. A tracker that knew of us is
    /// not told: it forgets us by itself when we do not come back.
    pub fn remove(&self, urls: &[Url]) -> usize {
        let removed = {
            let mut g = self.inner.lock();
            let before = g.rows.len();
            g.rows.retain(|r| !urls.contains(&r.url));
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
    /// not running.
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
                } else {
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
            }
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
                    Some(r) => r.next,
                    None => return false,
                }
            };
            match at {
                Some(at) if at > Instant::now() => {
                    tokio::select! {
                        _ = tokio::time::sleep_until(at) => {}
                        _ = &mut woken => {}
                    }
                }
                _ => return true,
            }
        }
    }

    pub(crate) fn asking(&self, id: u64) {
        if let Some(r) = self.inner.lock().row(id) {
            r.state = TrackerState::Asking;
            r.hurry = false;
        }
    }

    /// The tracker answered. `forced`: the interval to use whatever the tracker named.
    pub(crate) fn answered(&self, id: u64, answer: Answer, forced: Option<Duration>) {
        let now = Instant::now();
        let mut g = self.inner.lock();
        let Some(r) = g.row(id) else { return };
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
    }

    /// The tracker is one that is never asked.
    pub(crate) fn never(&self, id: u64, state: TrackerState, message: String) {
        if let Some(r) = self.inner.lock().row(id) {
            r.state = state;
            r.message = Some(message);
            r.next = None;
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
}
