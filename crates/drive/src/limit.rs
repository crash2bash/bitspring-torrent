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
//! and not only by whoever comes next.

use std::{
    future::pending,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

use tokio::{sync::watch, time::sleep_until};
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
    rate: watch::Sender<Option<Rate>>,
}

/// What is left of a wait under one limit.
struct Owed {
    until: Instant,
    /// The limit it was worked out under.
    under: Option<Rate>,
    changes: watch::Receiver<Option<Rate>>,
}

impl Limit {
    fn new(rate: Option<Rate>) -> Limit {
        Limit { began: Instant::now(), bucket: Mutex::new(Bucket::new(rate)), rate: watch::Sender::new(rate) }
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
        bucket.set(rate, self.at(Instant::now()));
        self.rate.send_replace(rate);
    }

    fn take(&self, bytes: u32) -> Option<Owed> {
        let mut bucket = self.bucket();
        let now = Instant::now();
        let wait = bucket.take(bytes, self.at(now));
        (!wait.is_zero()).then(|| Owed { until: now + wait, under: bucket.rate(), changes: self.rate.subscribe() })
    }
}

/// The limits of the client, or of one torrent: on what comes, and on what goes.
pub(crate) struct Pair {
    download: Limit,
    upload: Limit,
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

/// What a torrent's connections count against: the client's limits and its own.
#[derive(Clone)]
pub(crate) struct Through {
    pub client: Arc<Pair>,
    pub torrent: Arc<Pair>,
}

impl Through {
    /// With no limit on anything.
    #[cfg(test)]
    pub(crate) fn nothing() -> Through {
        Through { client: Pair::new(SpeedLimits::default()), torrent: Pair::new(SpeedLimits::default()) }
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

/// A wait for a turn, under the client's limit and the torrent's.
pub(crate) struct Wait {
    owed: [Option<Owed>; 2],
}

impl Wait {
    fn of(owed: [Option<Owed>; 2]) -> Option<Wait> {
        owed.iter().any(Option::is_some).then_some(Wait { owed })
    }

    /// Waits it out: the longer of the two, as each stands when its limit changes.
    /// Let go of and taken up again, it goes on from where it was.
    pub(crate) async fn over(&mut self) {
        /// A limit changed: what was left of the wait is what it is under the new one.
        async fn changed(owed: &mut Option<Owed>) {
            let Some(owed) = owed else { return pending().await };
            if owed.changes.changed().await.is_err() {
                // Nobody is left to change it.
                return pending().await;
            }
            let (now, is) = (Instant::now(), *owed.changes.borrow_and_update());
            owed.until = now + rescaled(owed.until.saturating_duration_since(now), owed.under, is);
            owed.under = is;
        }
        loop {
            let Some(until) = self.owed.iter().flatten().map(|owed| owed.until).max() else { return };
            let [first, second] = &mut self.owed;
            tokio::select! {
                () = sleep_until(until.into()) => return,
                () = changed(first) => {}
                () = changed(second) => {}
            }
        }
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
            let through = Through {
                client: Pair::new(SpeedLimits::of(client, 0)),
                torrent: Pair::new(SpeedLimits::of(0, torrent)),
            };
            // The client's is on what comes here and the torrent's on what goes: each
            // is felt only by its own.
            let (coming, going) = (client != 0, torrent != 0);
            let took = taking(&through, 6, 10_000, true).await;
            assert!(if coming { near(took, 500 * 100_000 / client as u64) } else { took < Duration::from_millis(50) });
            let took = taking(&through, 6, 10_000, false).await;
            assert!(if going { near(took, 500 * 100_000 / torrent as u64) } else { took < Duration::from_millis(50) });
        }
        let both =
            Through { client: Pair::new(SpeedLimits::of(400_000, 0)), torrent: Pair::new(SpeedLimits::of(100_000, 0)) };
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
        let through =
            Through { client: Pair::new(SpeedLimits::of(1000, 0)), torrent: Pair::new(SpeedLimits::default()) };
        assert!(through.coming(30_000).is_none());
        let mut wait = through.coming(1).expect("thirty seconds");
        let waiting = tokio::spawn(async move { wait.over().await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        through.client.set(SpeedLimits::default());
        timeout(Duration::from_secs(2), waiting).await.expect("no longer waited for").unwrap();
        assert_eq!(through.client.limits(), SpeedLimits::default());

        // Ten seconds' wait, at a limit that is then made ten times what it was: a second.
        let through =
            Through { client: Pair::new(SpeedLimits::default()), torrent: Pair::new(SpeedLimits::of(0, 1000)) };
        assert!(through.going(10_000).is_none());
        let mut wait = through.going(1).expect("ten seconds");
        let began = Instant::now();
        through.torrent.set(SpeedLimits::of(0, 10_000));
        wait.over().await;
        assert!(near(began.elapsed(), 1000), "{:?}", began.elapsed());
        // And one that was being waited out and was let go of goes on where it was.
        let through =
            Through { client: Pair::new(SpeedLimits::of(0, 10_000)), torrent: Pair::new(SpeedLimits::default()) };
        assert!(through.going(1000).is_none());
        let mut wait = through.going(5000).expect("a tenth of a second");
        let mut wait_again = through.going(1).expect("half a second more");
        let began = Instant::now();
        assert!(timeout(Duration::from_millis(30), wait_again.over()).await.is_err());
        wait.over().await;
        wait_again.over().await;
        assert!(near(began.elapsed(), 600), "{:?}", began.elapsed());
    }
}
