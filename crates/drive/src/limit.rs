//! How fast, at the most: the client all together, and each torrent of its.
//!
//! The core's `limit` says how long what is to go must wait; here is the waiting. A
//! block that comes is counted before it is read from the connection it comes by, so
//! that what a peer sends faster than may be taken stays unread, and the peer finds the
//! connection full and slows down: that is the only word for "slower" there is between
//! peers. A block that goes is counted before it is written.
//!
//! Each is counted twice, against the client's limit and the torrent's, and waits the
//! longer of the two. A limit that changes is felt by those that are waiting already,
//! and not only by whoever comes next; and what waited for its turn and is let go of
//! before it came gives the turn back, or a torrent that stops would leave the others
//! waiting for blocks that are not to go.

use std::{
    future::pending,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

use tokio::{
    sync::{Notify, watch},
    time::sleep_until,
};
use torrent_core::{
    limit::{Bucket, Rate, rescaled},
    time::Time,
};

/// The most that comes and the most that goes, bytes a second, or no limit. It is blocks
/// that are counted, which is all but a little of what goes between peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpeedLimits {
    pub download: Option<Rate>,
    pub upload: Option<Rate>,
}

impl SpeedLimits {
    /// From bytes a second, where nothing is "no limit", as it is written wherever
    /// people set such things.
    pub fn of(download: u32, upload: u32) -> SpeedLimits {
        SpeedLimits { download: Rate::new(download), upload: Rate::new(upload) }
    }
}

/// One limit, and everything counted against it.
struct Limit {
    began: Instant,
    bucket: Mutex<Bucket>,
    /// What it is, and since when: those that wait work out what is left of their
    /// wait as it was then, and not as it is when they come to hear of it.
    rate: watch::Sender<(Option<Rate>, Instant)>,
}

/// Something counted against one limit, and when its turn is.
struct Owed {
    limit: Arc<Limit>,
    bytes: u32,
    until: Instant,
    /// The limit it was worked out under.
    under: Option<Rate>,
    changes: watch::Receiver<(Option<Rate>, Instant)>,
}

impl Limit {
    fn new(rate: Option<Rate>) -> Arc<Limit> {
        let began = Instant::now();
        Arc::new(Limit { began, bucket: Mutex::new(Bucket::new(rate)), rate: watch::Sender::new((rate, began)) })
    }

    fn bucket(&self) -> MutexGuard<'_, Bucket> {
        self.bucket.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn at(&self, now: Instant) -> Time {
        Time::from_micros(now.saturating_duration_since(self.began).as_micros() as u64)
    }

    fn set(&self, rate: Option<Rate>) {
        // Whoever counts meanwhile has either the old limit and is told of the new, or
        // has the new: the two are changed as one.
        let mut bucket = self.bucket();
        let now = Instant::now();
        bucket.set(rate, self.at(now));
        self.rate.send_replace((rate, now));
    }

    fn take(self: &Arc<Self>, bytes: u32) -> Owed {
        let mut bucket = self.bucket();
        let now = Instant::now();
        let until = now + bucket.take(bytes, self.at(now));
        Owed { limit: self.clone(), bytes, until, under: bucket.rate(), changes: self.rate.subscribe() }
    }
}

impl Owed {
    /// The limit changed. What was left of the wait when it did is what it is under
    /// the new one; and what was counted against no limit at all, and has not gone
    /// yet for waiting on another, is counted against the one there is now.
    fn rescale(&mut self) {
        let (is, since) = *self.changes.borrow_and_update();
        if self.under.is_none() && is.is_some() {
            *self = self.limit.take(self.bytes);
        } else {
            self.until = since + rescaled(self.until.saturating_duration_since(since), self.under, is);
            self.under = is;
        }
    }

    /// It is not to go after all: its turn is for whoever counts next. If its turn has
    /// come, there is nothing to give: what is owing now is somebody else's.
    fn give_back(&self) {
        if self.under.is_some() && self.until > Instant::now() {
            let mut bucket = self.limit.bucket();
            bucket.give_back(self.bytes, self.limit.at(Instant::now()));
        }
    }
}

/// The limits of the client, or of one torrent: on what comes, and on what goes.
pub(crate) struct Pair {
    download: Arc<Limit>,
    upload: Arc<Limit>,
}

impl Pair {
    pub(crate) fn new(limits: SpeedLimits) -> Arc<Pair> {
        Arc::new(Pair { download: Limit::new(limits.download), upload: Limit::new(limits.upload) })
    }

    pub(crate) fn set(&self, limits: SpeedLimits) {
        self.download.set(limits.download);
        self.upload.set(limits.upload);
    }

    pub(crate) fn limits(&self) -> SpeedLimits {
        SpeedLimits { download: self.download.bucket().rate(), upload: self.upload.bucket().rate() }
    }
}

/// How much a disk is given to write, at the least, before peers are held back for
/// it: more than that waiting, and it is behind.
pub(crate) const DISK_BEHIND: u64 = 32 << 20;

/// How much a torrent's disk has been given and has neither written nor let go of
/// yet. What comes from peers faster than the disk takes it waits in memory, and
/// there is no end to that but this one: past so much, no block is read from anybody
/// until the disk has caught up with half of it. What is left unread is what tells a
/// peer to send no faster, as with a limit on speed.
pub(crate) struct Behind {
    standing: Mutex<Standing>,
    caught_up: Notify,
}

struct Standing {
    /// Which of the torrent's disks is counted: it has another after its files are
    /// read again, and what is said of the one before is nothing to this.
    disk: u64,
    waiting: u64,
    most: u64,
    held: bool,
    /// Peers were held back, for however short a time, since that was last asked.
    since: bool,
}

impl Behind {
    pub(crate) fn new() -> Arc<Behind> {
        let standing = Standing { disk: 0, waiting: 0, most: DISK_BEHIND, held: false, since: false };
        Arc::new(Behind { standing: Mutex::new(standing), caught_up: Notify::new() })
    }

    fn standing(&self) -> MutexGuard<'_, Standing> {
        self.standing.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A disk begins, with nothing given it, which is behind with more than `most`
    /// waiting. Gives what it is to be called by when it is spoken of.
    pub(crate) fn begin(&self, most: u64) -> u64 {
        let mut standing = self.standing();
        let since = standing.since || standing.held;
        *standing = Standing { disk: standing.disk + 1, waiting: 0, most, held: false, since };
        self.caught_up.notify_waiters();
        standing.disk
    }

    /// The disk was given so much to write.
    pub(crate) fn given(&self, disk: u64, bytes: u64) {
        let mut standing = self.standing();
        if standing.disk == disk {
            standing.waiting = standing.waiting.saturating_add(bytes);
            standing.held |= standing.waiting > standing.most;
            standing.since |= standing.held;
        }
    }

    /// The disk has written so much of what it was given, or let go of it.
    pub(crate) fn done(&self, disk: u64, bytes: u64) {
        let mut standing = self.standing();
        if standing.disk == disk {
            standing.waiting = standing.waiting.saturating_sub(bytes);
            if standing.held && standing.waiting <= standing.most / 2 {
                (standing.held, standing.since) = (false, true);
                self.caught_up.notify_waiters();
            }
        }
    }

    /// The disk is no more: nobody waits for one that will write nothing.
    pub(crate) fn ended(&self, disk: u64) {
        let mut standing = self.standing();
        if standing.disk == disk {
            // And what is said of it after this is of no disk there is: given it
            // now, a piece would wait for ever to be written.
            let (most, since) = (standing.most, standing.since || standing.held);
            *standing = Standing { disk: disk + 1, waiting: 0, held: false, most, since };
            self.caught_up.notify_waiters();
        }
    }

    /// Whether peers are held back, or were for however short a time since this was
    /// last asked, or until a moment before it: a block that waited to be read while
    /// nobody looked waited all the same.
    pub(crate) fn held_since_asked(&self) -> bool {
        let mut standing = self.standing();
        std::mem::take(&mut standing.since) || standing.held
    }

    /// How much waits to be written, and whether peers are held back for it.
    pub(crate) fn stands(&self) -> (u64, bool) {
        let standing = self.standing();
        (standing.waiting, standing.held)
    }

    /// Waits until the disk is not behind: no time at all, as a rule.
    pub(crate) async fn room(&self) {
        loop {
            // Listened for from before it is looked at, so that nothing is missed between.
            let caught_up = self.caught_up.notified();
            tokio::pin!(caught_up);
            caught_up.as_mut().enable();
            if !self.standing().held {
                return;
            }
            caught_up.await;
        }
    }
}

/// What a torrent's connections count against: the client's limits and its own, and
/// how far behind its disk is.
#[derive(Clone)]
pub(crate) struct Through {
    pub client: Arc<Pair>,
    pub torrent: Arc<Pair>,
    pub disk: Arc<Behind>,
}

impl Through {
    /// With no limit on anything.
    #[cfg(test)]
    pub(crate) fn nothing() -> Through {
        Through::of(Pair::new(SpeedLimits::default()), Pair::new(SpeedLimits::default()))
    }

    /// Under these limits, with a disk that is not behind.
    pub(crate) fn of(client: Arc<Pair>, torrent: Arc<Pair>) -> Through {
        Through { client, torrent, disk: Behind::new() }
    }

    /// Something for the disk is about to be made that came from nowhere: not before
    /// the disk has room for it.
    pub(crate) async fn room(&self) {
        self.disk.room().await;
    }

    /// So many bytes of a block are about to be read: not before the disk has room
    /// for it, nor faster than may be. The disk is looked at before the wait for a
    /// turn, so that no turn is taken to wait with; and after it, since it may have
    /// fallen behind meanwhile, with what the others read.
    pub(crate) async fn turn_to_come(&self, bytes: usize) {
        self.disk.room().await;
        if let Some(mut turn) = self.coming(bytes) {
            turn.over().await;
            self.disk.room().await;
        }
    }

    /// So many bytes of a block are about to be read. The wait, if there is one.
    pub(crate) fn coming(&self, bytes: usize) -> Option<Wait> {
        let bytes = u32::try_from(bytes).unwrap_or(u32::MAX);
        Wait::of([self.client.download.take(bytes), self.torrent.download.take(bytes)])
    }

    /// So many bytes of a block are about to be written. The wait, if there is one.
    pub(crate) fn going(&self, bytes: usize) -> Option<Wait> {
        let bytes = u32::try_from(bytes).unwrap_or(u32::MAX);
        Wait::of([self.client.upload.take(bytes), self.torrent.upload.take(bytes)])
    }

    /// The most that comes for this torrent, by whichever limit is the lower: the
    /// client's being for `sharing` torrents that fetch at once, each has that part.
    pub(crate) fn download(&self, sharing: usize) -> Option<Rate> {
        let sharing = u32::try_from(sharing.max(1)).unwrap_or(u32::MAX);
        let shared = self.client.limits().download.map(|rate| Rate::new(rate.get() / sharing).unwrap_or(Rate::MIN));
        match (shared, self.torrent.limits().download) {
            (Some(one), Some(other)) => Some(one.min(other)),
            (one, other) => one.or(other),
        }
    }
}

/// A wait for a turn, under the client's limit and the torrent's. Dropped before it
/// is over, it gives the turn back.
pub(crate) struct Wait {
    owed: [Owed; 2],
    over: bool,
}

impl Wait {
    /// Nothing, where neither limit keeps it waiting: it goes, and there is no more
    /// to be said of it.
    fn of(owed: [Owed; 2]) -> Option<Wait> {
        let now = Instant::now();
        // Made only where there is a wait: one made and let go of gives its turn back.
        owed.iter().any(|owed| owed.until > now).then(|| Wait { owed, over: false })
    }

    /// Waits it out: the longer of the two, as each stands when its limit changes.
    /// Let go of and taken up again, it goes on from where it was.
    pub(crate) async fn over(&mut self) {
        async fn changed(owed: &mut Owed) {
            if owed.changes.changed().await.is_err() {
                // Nobody is left to change it.
                return pending().await;
            }
            owed.rescale();
        }
        while !self.over {
            let until = self.owed[0].until.max(self.owed[1].until);
            let [first, second] = &mut self.owed;
            // A limit that changed is heard of before the wait is taken to be over: or
            // one set while this waited under the other might never be counted against.
            tokio::select! {
                biased;
                () = changed(first) => {}
                () = changed(second) => {}
                () = sleep_until(until.into()) => self.over = true,
            }
        }
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        if !self.over {
            self.owed.iter().for_each(Owed::give_back);
        }
    }
}

#[cfg(test)]
mod behind {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    #[tokio::test]
    async fn peers_are_held_back_while_the_disk_is_behind_and_until_it_has_caught_up_with_half() {
        let behind = Behind::new();
        let waits = async |behind: &Behind| timeout(Duration::from_millis(50), behind.room()).await.is_err();
        let disk = behind.begin(1000);
        // Up to what it may have waiting, nobody waits; past it, everybody does.
        behind.given(disk, 1000);
        assert!(!waits(&behind).await && behind.stands() == (1000, false));
        behind.given(disk, 1);
        assert!(waits(&behind).await && behind.stands() == (1001, true));
        // Not until half of it is written: or peers would be let go and held by turns.
        behind.done(disk, 500);
        assert!(waits(&behind).await);
        let waiting = tokio::spawn({
            let behind = behind.clone();
            async move { behind.room().await }
        });
        tokio::task::yield_now().await;
        behind.done(disk, 1);
        timeout(Duration::from_secs(5), waiting).await.expect("let go at once").unwrap();
        assert_eq!(behind.stands(), (500, false));
        // What is said of a disk that is no more is nothing to the one there is: and
        // one that ends holds nobody back, whatever it was given.
        let next = behind.begin(1000);
        behind.given(disk, 5000);
        behind.done(disk, 5000);
        assert_eq!(behind.stands(), (0, false));
        behind.given(next, 5000);
        assert!(waits(&behind).await);
        behind.ended(disk);
        assert!(waits(&behind).await);
        behind.ended(next);
        assert!(!waits(&behind).await && behind.stands() == (0, false));
        // Nor is anything given to one that has ended waited for: nobody will write it.
        behind.given(next, 5000);
        assert_eq!(behind.stands(), (0, false));
        // Held back and let go between two askings: said once, at the next, and at
        // the one after a hold is over, which was until a moment before it.
        let brief = behind.begin(1000);
        assert!(behind.held_since_asked() && !behind.held_since_asked());
        behind.given(brief, 1001);
        behind.done(brief, 1001);
        assert!(behind.stands() == (0, false) && behind.held_since_asked() && !behind.held_since_asked());
        behind.given(brief, 1001);
        assert!(behind.held_since_asked() && behind.held_since_asked());
        behind.done(brief, 1001);
        assert!(behind.held_since_asked() && !behind.held_since_asked());
        // More is let go of than was given: nothing waits, and not less than nothing.
        let last = behind.begin(1000);
        behind.given(last, 5);
        behind.done(last, 7);
        assert_eq!(behind.stands(), (0, false));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    /// How long so many takes of so much each take, one after another.
    async fn taking(through: &Through, times: usize, bytes: usize, coming: bool) -> Duration {
        let began = Instant::now();
        for _ in 0..times {
            let wait = if coming { through.coming(bytes) } else { through.going(bytes) };
            if let Some(mut wait) = wait {
                wait.over().await;
            }
        }
        began.elapsed()
    }

    /// About so long: less by no more than what a limit that went unused keeps for
    /// later, and more by no more than a machine with other things to do is late.
    fn near(took: Duration, millis: u64) -> bool {
        let kept = torrent_core::limit::SAVED + Duration::from_millis(20);
        took + kept >= Duration::from_millis(millis) && took < Duration::from_millis(millis + 150)
    }

    #[tokio::test]
    async fn what_comes_and_goes_waits_the_longer_of_the_clients_limit_and_the_torrents() {
        let none = Through::nothing();
        assert!(taking(&none, 1000, 16_384, true).await < Duration::from_millis(50));
        assert_eq!(none.download(3), None);

        // Six of a tenth of a second's worth take half a second: what goes first is not
        // waited for. By the client's limit, by the torrent's, by the lower.
        for (client, torrent) in [(100_000, 0), (0, 100_000), (100_000, 400_000), (1_000_000, 100_000)] {
            let through = Through::of(Pair::new(SpeedLimits::of(client, 0)), Pair::new(SpeedLimits::of(0, torrent)));
            // The client's is on what comes here and the torrent's on what goes: each
            // is felt only by its own.
            let (coming, going) = (client != 0, torrent != 0);
            let took = taking(&through, 6, 10_000, true).await;
            assert!(if coming { near(took, 500 * 100_000 / client as u64) } else { took < Duration::from_millis(50) });
            let took = taking(&through, 6, 10_000, false).await;
            assert!(if going { near(took, 500 * 100_000 / torrent as u64) } else { took < Duration::from_millis(50) });
        }
        let both = Through::of(Pair::new(SpeedLimits::of(400_000, 0)), Pair::new(SpeedLimits::of(100_000, 0)));
        assert!(near(taking(&both, 11, 10_000, true).await, 1000));
        // Of the client's limit a torrent has its part, and all of its own at the most.
        assert_eq!(
            (both.download(1), both.download(2), both.download(8)),
            (Rate::new(100_000), Rate::new(100_000), Rate::new(50_000))
        );
        assert_eq!(both.download(usize::MAX), Rate::new(1));
    }

    #[tokio::test]
    async fn a_limit_that_changes_is_felt_by_those_that_wait_already() {
        // Half a minute's wait: and the limit is taken off.
        let through = Through::of(Pair::new(SpeedLimits::of(1000, 0)), Pair::new(SpeedLimits::default()));
        assert!(through.coming(30_000).is_none());
        let mut wait = through.coming(1).expect("thirty seconds");
        let waiting = tokio::spawn(async move { wait.over().await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        through.client.set(SpeedLimits::default());
        timeout(Duration::from_secs(2), waiting).await.expect("no longer waited for").unwrap();
        assert_eq!(through.client.limits(), SpeedLimits::default());

        // Ten seconds' wait, at a limit that is then made ten times what it was: a second.
        let through = Through::of(Pair::new(SpeedLimits::default()), Pair::new(SpeedLimits::of(0, 1000)));
        assert!(through.going(10_000).is_none());
        let mut wait = through.going(1).expect("ten seconds");
        let began = Instant::now();
        through.torrent.set(SpeedLimits::of(0, 10_000));
        wait.over().await;
        assert!(near(began.elapsed(), 1000), "{:?}", began.elapsed());
        // What waits under one limit is counted against the other when that is set,
        // though there was none when it came: taken off the first, it waits still.
        let through = Through::of(Pair::new(SpeedLimits::default()), Pair::new(SpeedLimits::of(0, 1000)));
        assert!(through.going(60_000).is_none());
        let mut waits = [through.going(5000).expect("a minute"), through.going(5000).expect("and more")];
        through.client.set(SpeedLimits::of(0, 10_000));
        through.torrent.set(SpeedLimits::default());
        let began = Instant::now();
        for wait in &mut waits {
            wait.over().await;
        }
        assert!(near(began.elapsed(), 500), "{:?}", began.elapsed());
        // And one that was being waited out and was let go of goes on where it was.
        let through = Through::of(Pair::new(SpeedLimits::of(0, 10_000)), Pair::new(SpeedLimits::default()));
        assert!(through.going(1000).is_none());
        let mut wait = through.going(5000).expect("a tenth of a second");
        let mut wait_again = through.going(1).expect("half a second more");
        let began = Instant::now();
        assert!(timeout(Duration::from_millis(30), wait_again.over()).await.is_err());
        wait.over().await;
        wait_again.over().await;
        assert!(near(began.elapsed(), 600), "{:?}", began.elapsed());
    }

    #[tokio::test]
    async fn what_waited_for_a_turn_and_is_let_go_of_leaves_nobody_waiting_behind_it() {
        // A torrent with ten blocks waiting to go stops: each would have been a second
        // of the client's limit, and another torrent's block goes as if they had not been.
        let client = Pair::new(SpeedLimits::of(0, 16_000));
        let stops = Through::of(client.clone(), Pair::new(SpeedLimits::default()));
        let stays = Through::of(client, Pair::new(SpeedLimits::default()));
        assert!(stops.going(16_000).is_none());
        let waits: Vec<Wait> = (0..10).map(|_| stops.going(16_000).expect("a turn to wait for")).collect();
        let mut behind = stays.going(16_000).expect("eleven seconds");
        assert!(timeout(Duration::from_millis(100), behind.over()).await.is_err());
        drop(behind);
        drop(waits);
        let began = Instant::now();
        let mut wait = stays.going(16_000).expect("the second that is left of the first block");
        wait.over().await;
        assert!(near(began.elapsed(), 900), "{:?}", began.elapsed());
        // One that was waited out is not given back, whenever it is let go of.
        drop(wait);
        assert!(near(taking(&stays, 1, 1, false).await, 1000));

        // Nor is one whose turn under the client's limit came long ago, and which
        // waits on under its torrent's: what is owing there by then is another's.
        let client = Pair::new(SpeedLimits::of(0, 32_000));
        let slow = Through::of(client.clone(), Pair::new(SpeedLimits::of(0, 1000)));
        let other = Through::of(client, Pair::new(SpeedLimits::default()));
        assert!(slow.going(16_000).is_none());
        let waits_on = slow.going(16_000).expect("half a second, and then sixteen");
        tokio::time::sleep(Duration::from_millis(550)).await;
        let mut wait = other.going(16_000).expect("the rest of a second");
        drop(waits_on);
        let began = Instant::now();
        wait.over().await;
        taking(&other, 1, 1, false).await;
        assert!(near(began.elapsed(), 950), "{:?}", began.elapsed());
    }
}
