//! How much to ask of a peer at a time, and when what it owes is late.
//!
//! A peer answers requests one after another. Ask it for too little and it stands idle
//! between its last answer and our next request, a round trip of nothing each time; on a
//! fast link that is most of the speed lost. Ask it for too much and blocks sit promised by
//! a peer that will be minutes getting to them, while others that could send them now are
//! not asked. So each peer is asked for a few seconds' worth of its own measured speed, no
//! more: a fast peer has hundreds of blocks owing, a slow one two.
//!
//! The speed is not known at first, and measuring it once a second is too slow to keep up
//! with a connection that doubles its speed every round trip. So a new peer is asked for
//! one block more with every block it sends, until its speed stops growing.
//!
//! The same measurements say when a block is late: each peer has its own usual time
//! between blocks, and what is late for a peer that sends ten a second is not late for one
//! that sends one in ten seconds. A fixed timeout is wrong for both.

use std::time::Duration;

use crate::{layout::BLOCK, time::Time};

/// The numbers the rules go by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tuning {
    /// How many seconds of a peer's own speed to have asked of it.
    pub queue_seconds: f64,
    /// Never fewer blocks owing than this, however slow the peer.
    pub least: u32,
    /// Never more than this, however fast.
    pub most: u32,
    /// How long to wait for the first block from a peer nothing is known of.
    pub first_wait: Duration,
    /// However regular a peer has been, its block is not late sooner than this.
    pub shortest_wait: Duration,
    /// A peer that keeps us waiting for a block this long has stopped answering, whatever
    /// its pace was. One whose pace is known has stopped when it is three times as long
    /// over a block as it may be before the block is late, which is mostly much sooner.
    pub silence: Duration,
    /// A new peer whose speed grew by less than this, bytes a second, over a second, has
    /// reached its speed.
    pub growth_that_counts: f64,
}

impl Default for Tuning {
    fn default() -> Tuning {
        Tuning {
            queue_seconds: 3.0,
            least: 2,
            // 32 MiB owing: three seconds of 85 Mbit/s from one peer. Faster peers than
            // that are held to it only by the limit they state themselves.
            most: 2000,
            first_wait: Duration::from_secs(10),
            shortest_wait: Duration::from_millis(500),
            silence: Duration::from_secs(30),
            growth_that_counts: 10_000.0,
        }
    }
}

/// What is known of how one peer sends.
#[derive(Debug, Clone)]
pub struct Pace {
    tuning: Tuning,
    /// How many requests the peer said it keeps (`reqq`); more are dropped unanswered.
    their_limit: u32,
    /// Blocks asked for that have neither come nor been given up.
    owed: u32,
    /// Since when the block now due has been waited for: since the one before it came,
    /// or since it was asked for if nothing was owing then.
    waiting_since: Option<Time>,
    /// The usual seconds between blocks, and how far from usual they usually are.
    gap: Option<(f64, f64)>,
    /// Bytes a second, smoothed.
    rate: f64,
    measured_before: f64,
    since_tick: u64,
    last_tick: Option<Time>,
    growing: bool,
    depth: u32,
    /// It stopped answering, and has sent nothing since that was asked of it.
    stopped: bool,
    /// However regular it has been, its block is not late sooner than this: for when
    /// what keeps a block is us and not the peer ([`Pace::kept_waiting`]).
    kept: Duration,
}

impl Pace {
    /// For a peer that keeps `their_limit` requests, if it said how many.
    pub fn new(their_limit: Option<u32>, tuning: Tuning) -> Pace {
        Pace {
            tuning,
            // What clients that do not say have always assumed of each other.
            their_limit: their_limit.unwrap_or(250).max(1),
            owed: 0,
            waiting_since: None,
            gap: None,
            rate: 0.0,
            measured_before: 0.0,
            since_tick: 0,
            last_tick: None,
            growing: true,
            depth: tuning.least,
            stopped: false,
            kept: Duration::ZERO,
        }
    }

    /// What it sends may wait this long to be read, by no doing of its own: whoever
    /// drives this takes no more than so much a second from all the peers together.
    /// So long a wait and more is not held against it. When that is over, or is less
    /// than it was, what it owes is waited for as from now: it is not late at once
    /// for what was our doing.
    pub fn kept_waiting(&mut self, kept: Duration, now: Time) {
        if kept < self.kept && self.waiting_since.is_some() {
            self.waiting_since = Some(now);
        }
        self.kept = kept;
    }

    /// What it sent has not been read until now, by no doing of its own: what it
    /// owes is waited for as from now.
    pub fn not_read(&mut self, now: Time) {
        if self.waiting_since.is_some() {
            self.waiting_since = Some(now);
        }
    }

    /// The peer said, late, how many requests it keeps.
    pub fn set_their_limit(&mut self, limit: u32) {
        self.their_limit = limit.max(1);
    }

    /// We asked it for `blocks` more.
    pub fn asked(&mut self, now: Time, blocks: u32) {
        if blocks > 0 && self.owed == 0 {
            self.waiting_since = Some(now);
        }
        self.owed += blocks;
    }

    /// A block of `bytes` came from it.
    pub fn arrived(&mut self, now: Time, bytes: u32) {
        if let Some(since) = self.waiting_since {
            let sample = now.since(since).as_secs_f64();
            // The smoothing TCP uses for its round trips: an eighth of the news each
            // time for the usual, a quarter for how far from usual.
            self.gap = Some(match self.gap {
                None => (sample, sample / 2.0),
                Some((usual, spread)) => {
                    (0.875 * usual + 0.125 * sample, 0.75 * spread + 0.25 * (usual - sample).abs())
                }
            });
        }
        self.owed = self.owed.saturating_sub(1);
        self.waiting_since = (self.owed > 0).then_some(now);
        self.stopped = false;
        self.since_tick += u64::from(bytes);
        if self.growing {
            self.depth = self.bounded(self.depth.saturating_add(1));
        }
    }

    /// `blocks` it owed will not come: it refused them, it choked us, or we gave up.
    pub fn dropped(&mut self, blocks: u32) {
        self.owed = self.owed.saturating_sub(blocks);
        if self.owed == 0 {
            self.waiting_since = None;
        }
    }

    /// To be called about once a second: takes the measure of the second that passed.
    pub fn tick(&mut self, now: Time) {
        // Remembered past the giving up of what it owed, or it would be asked for as
        // much again the moment it owed nothing.
        self.stopped = self.silent(now);
        let Some(last) = self.last_tick.replace(now) else {
            self.since_tick = 0;
            return;
        };
        let passed = now.since(last).as_secs_f64();
        if passed <= 0.0 {
            return;
        }
        let measured = self.since_tick as f64 / passed;
        self.since_tick = 0;
        self.rate = if self.rate == 0.0 { measured } else { 0.7 * self.rate + 0.3 * measured };
        if self.growing && measured - self.measured_before < self.tuning.growth_that_counts {
            self.growing = false;
        }
        self.measured_before = measured;
        if !self.growing {
            let blocks = self.rate * self.tuning.queue_seconds / f64::from(BLOCK);
            self.depth = self.bounded(blocks.ceil().min(f64::from(u32::MAX)) as u32);
        }
    }

    fn bounded(&self, depth: u32) -> u32 {
        depth.max(self.tuning.least).min(self.tuning.most).min(self.their_limit)
    }

    /// How many more blocks to ask it for now.
    pub fn room(&self, now: Time) -> u32 {
        if self.silent(now) {
            // One at a time, to find out when it comes back.
            return u32::from(self.owed == 0);
        }
        self.depth.saturating_sub(self.owed)
    }

    /// How many blocks it owes.
    pub fn owed(&self) -> u32 {
        self.owed
    }

    /// Bytes a second, smoothed over the last few seconds.
    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// How long this peer may take over a block before the block is late.
    pub fn patience(&self) -> Duration {
        let its_own = match self.gap {
            None => self.tuning.first_wait,
            Some((usual, spread)) => Duration::from_secs_f64(usual + 4.0 * spread).max(self.tuning.shortest_wait),
        };
        its_own.max(self.kept)
    }

    /// Whether the block it should send next is late, by its own usual pace.
    pub fn late(&self, now: Time) -> bool {
        self.waiting_since.is_some_and(|since| now.since(since) > self.patience())
    }

    /// How long the block it should send next has been waited for; nothing if it owes none.
    pub fn waited(&self, now: Time) -> Option<Duration> {
        self.waiting_since.map(|since| now.since(since))
    }

    /// How long it may keep us waiting for a block before it is taken to have stopped
    /// answering: long enough that a peer which is only late is not mistaken for one.
    pub fn gives_up_after(&self) -> Duration {
        // Never sooner than we may ourselves have kept its block waiting: one kept so
        // for longer than any peer is waited for has not stopped answering by that.
        (self.patience() * 3).min(self.tuning.silence).max(self.kept)
    }

    /// Whether it has stopped answering, and not begun again. Such a peer is asked for
    /// one block at a time, and for common ones ([`crate::picker::Order::Commonest`]).
    pub fn silent(&self, now: Time) -> bool {
        self.stopped || self.waiting_since.is_some_and(|since| now.since(since) > self.gives_up_after())
    }

    /// How long until a block arrives that has `ahead` blocks before it in what this peer
    /// owes; with nothing before it, a block asked for now.
    pub fn expected_wait(&self, ahead: u32) -> Duration {
        match self.gap {
            None => self.tuning.first_wait,
            Some((usual, _)) => Duration::from_secs_f64(usual * (f64::from(ahead) + 1.0)),
        }
    }
}

/// Whether a block one peer owes is worth asking of a second peer as well.
///
/// `theirs` is how long the peer that owes it is expected to be, `ours` how long the peer
/// that could be asked would be, `late` whether the one that owes it is past its own usual
/// time already, and `pressing` whether something waits for this block in particular: a
/// stream, or a piece that lacks only it.
///
/// Every yes costs another peer an upload nobody needed if both answer, so the answer is
/// yes only when waiting is clearly the worse deal.
pub fn worth_asking_twice(theirs: Duration, ours: Duration, late: bool, pressing: bool) -> bool {
    // A late peer's "expected" means little: it has already broken its own average.
    if late {
        return ours < theirs.max(Duration::from_secs(1)) * 4;
    }
    // On time, but something waits and the other peer is at least twice as quick.
    pressing && ours * 2 < theirs
}

/// How much may be asked for twice: a share of everything downloaded, so that the cost of
/// impatience to the swarm stays small and known, and a little to start with, so that a
/// small torrent's last block can be asked twice too.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Allowance {
    share: f64,
    start: u64,
    spent: u64,
}

impl Default for Allowance {
    fn default() -> Allowance {
        Allowance::new(0.02, 64 * u64::from(BLOCK))
    }
}

impl Allowance {
    pub fn new(share: f64, start: u64) -> Allowance {
        Allowance { share, start, spent: 0 }
    }

    /// Whether `bytes` more may be asked for twice, with `downloaded` bytes fetched so far.
    pub fn allows(&self, downloaded: u64, bytes: u32) -> bool {
        (self.spent + u64::from(bytes)) as f64 <= self.start as f64 + self.share * downloaded as f64
    }

    pub fn spend(&mut self, bytes: u32) {
        self.spent += u64::from(bytes);
    }

    /// The bytes asked for twice so far.
    pub fn spent(&self) -> u64 {
        self.spent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> Time {
        Time::START + Duration::from_millis(millis)
    }

    /// A peer that sends a block every `gap_ms`, kept asked, for `seconds`; ticked each second.
    fn run(pace: &mut Pace, from_ms: u64, gap_ms: u64, seconds: u64) -> u64 {
        let mut now = from_ms;
        let end = from_ms + seconds * 1000;
        let mut next_tick = from_ms;
        while now < end {
            if now >= next_tick {
                pace.tick(at(now));
                next_tick += 1000;
            }
            let room = pace.room(at(now));
            pace.asked(at(now), room);
            now += gap_ms;
            pace.arrived(at(now), BLOCK);
        }
        now
    }

    #[test]
    fn it_is_waited_for_no_longer_than_is_said_unless_it_is_we_that_keep_it_waiting() {
        // One whose first block took a quarter of a minute is slow, by all that is
        // known of it: its next is late after longer than anybody is waited for, and
        // it is taken to have stopped when that long has passed and no later.
        let mut pace = Pace::new(None, Tuning::default());
        pace.asked(at(0), 2);
        pace.arrived(at(15_000), BLOCK);
        pace.arrived(at(60_000), BLOCK);
        pace.asked(at(60_000), 1);
        let silence = Tuning::default().silence;
        assert!(pace.patience() > silence, "{:?}", pace.patience());
        assert_eq!(pace.gives_up_after(), silence);
        // Kept waiting by us for longer than that, it has that long.
        pace.kept_waiting(silence * 3, at(60_000));
        assert_eq!((pace.patience(), pace.gives_up_after()), (silence * 3, silence * 3));
        assert!(!pace.silent(at(60_000) + silence * 3) && pace.silent(at(60_001) + silence * 3));
        // And when we keep it no more, it is waited for as from then.
        pace.kept_waiting(Duration::ZERO, at(200_000));
        assert_eq!(pace.gives_up_after(), silence);
        assert!(!pace.silent(at(200_000) + silence) && pace.silent(at(200_001) + silence));
    }

    #[test]
    fn a_new_peer_is_asked_for_more_with_every_block() {
        let mut pace = Pace::new(None, Tuning::default());
        assert_eq!(pace.room(at(0)), 2);
        pace.asked(at(0), 2);
        assert_eq!(pace.room(at(0)), 0);
        pace.arrived(at(50), BLOCK);
        // One came, and one more may be owing than before: room for two.
        assert_eq!(pace.room(at(50)), 2);
        pace.asked(at(50), 2);
        pace.arrived(at(60), BLOCK);
        pace.arrived(at(70), BLOCK);
        assert_eq!(pace.owed(), 1);
        assert_eq!(pace.room(at(70)), 4);
    }

    #[test]
    fn then_for_three_seconds_of_its_speed() {
        let mut pace = Pace::new(Some(1000), Tuning::default());
        // A block every 10 ms: 100 blocks a second, 1.6 MB/s.
        let now = run(&mut pace, 0, 10, 20);
        let rate = pace.rate();
        assert!((1_500_000.0..1_700_000.0).contains(&rate), "{rate}");
        let depth = pace.room(at(now)) + pace.owed();
        assert!((290..=310).contains(&depth), "{depth}");
    }

    #[test]
    fn never_more_than_the_peer_keeps() {
        let mut pace = Pace::new(Some(40), Tuning::default());
        let now = run(&mut pace, 0, 1, 10);
        assert_eq!(pace.room(at(now)) + pace.owed(), 40);
        pace.set_their_limit(0);
        pace.tick(at(now + 1000));
        assert!(pace.room(at(now + 1000)) + pace.owed() >= 1, "a limit of nothing is not believed");

        let mut unlimited = Pace::new(Some(u32::MAX), Tuning::default());
        let now = run(&mut unlimited, 0, 1, 60);
        assert_eq!(unlimited.room(at(now)) + unlimited.owed(), Tuning::default().most);
    }

    #[test]
    fn a_slow_peer_is_asked_for_little() {
        let mut pace = Pace::new(None, Tuning::default());
        // A block every four seconds: 4 KiB/s.
        let now = run(&mut pace, 0, 4000, 60);
        assert_eq!(pace.room(at(now)) + pace.owed(), 2);
    }

    #[test]
    fn late_is_by_the_peers_own_pace() {
        let mut quick = Pace::new(None, Tuning::default());
        let now = run(&mut quick, 0, 100, 20);
        quick.asked(at(now), 1);
        assert!(!quick.late(at(now + 400)));
        assert!(quick.late(at(now + 600)), "half a second is long for a peer that takes a tenth");
        assert_eq!(quick.patience(), Tuning::default().shortest_wait);

        let mut slow = Pace::new(None, Tuning::default());
        let now = run(&mut slow, 0, 3000, 60);
        slow.asked(at(now), 1);
        assert!(!slow.late(at(now + 3000)), "and three seconds are not for one that takes three");
        assert!(slow.late(at(now + 20_000)));

        let mut unknown = Pace::new(None, Tuning::default());
        unknown.asked(at(0), 1);
        assert!(!unknown.late(at(9_000)));
        assert!(unknown.late(at(11_000)));
        assert!(!Pace::new(None, Tuning::default()).late(at(99_000)), "nothing owed, nothing late");
    }

    #[test]
    fn a_peer_that_stopped_answering() {
        let mut pace = Pace::new(None, Tuning::default());
        let now = run(&mut pace, 0, 10, 5);
        pace.asked(at(now), pace.room(at(now)));
        let owed = pace.owed();
        assert!(owed > 10);
        // It sent a block every ten milliseconds: a second without one is only late, and
        // two are an answer.
        assert!(pace.late(at(now + 1_000)) && !pace.silent(at(now + 1_000)));
        assert!(pace.silent(at(now + 2_000)));
        assert_eq!(pace.room(at(now + 31_000)), 0);
        // One that takes five seconds over a block is given more than fifteen; one that
        // nothing is known of, the half minute.
        let mut slow = Pace::new(None, Tuning::default());
        let then = run(&mut slow, 0, 5000, 20);
        slow.asked(at(then), 1);
        assert!(!slow.silent(at(then + 15_000)) && slow.silent(at(then + 31_000)));
        let mut unknown = Pace::new(None, Tuning::default());
        unknown.asked(at(0), 1);
        assert!(!unknown.silent(at(29_000)) && unknown.silent(at(31_000)));
        // What it owed is given up; it is tried with one block at a time.
        pace.dropped(owed);
        assert!(!pace.silent(at(now + 31_000)), "it owes nothing now");
        pace.asked(at(now + 31_000), 1);
        assert_eq!(pace.room(at(now + 70_000)), 0);
        pace.arrived(at(now + 70_000), BLOCK);
        assert!(pace.room(at(now + 70_000)) >= 1, "and it is back");
    }

    #[test]
    fn how_long_a_block_will_be() {
        let mut pace = Pace::new(None, Tuning::default());
        assert_eq!(pace.expected_wait(5), Tuning::default().first_wait);
        run(&mut pace, 0, 100, 30);
        let first = pace.expected_wait(0).as_secs_f64();
        let tenth = pace.expected_wait(9).as_secs_f64();
        assert!((0.09..0.11).contains(&first), "{first}");
        assert!((0.9..1.1).contains(&tenth), "{tenth}");
    }

    #[test]
    fn when_a_block_is_asked_for_twice() {
        let ms = Duration::from_millis;
        // Late, and somebody quicker is at hand.
        assert!(worth_asking_twice(ms(2000), ms(100), true, false));
        // Late, but the other would take far longer still.
        assert!(!worth_asking_twice(ms(2000), ms(60_000), true, false));
        // On time: only if something waits for it and the other is twice as quick.
        assert!(!worth_asking_twice(ms(2000), ms(100), false, false));
        assert!(worth_asking_twice(ms(2000), ms(900), false, true));
        assert!(!worth_asking_twice(ms(2000), ms(1500), false, true));
    }

    #[test]
    fn asking_twice_has_a_budget() {
        let mut allowance = Allowance::new(0.02, u64::from(BLOCK));
        assert!(allowance.allows(0, BLOCK), "the first is free");
        allowance.spend(BLOCK);
        assert!(!allowance.allows(0, BLOCK));
        assert!(!allowance.allows(49 * u64::from(BLOCK), BLOCK));
        assert!(allowance.allows(50 * u64::from(BLOCK), BLOCK), "a fiftieth of what was fetched");
        assert_eq!(allowance.spent(), u64::from(BLOCK));
    }
}
