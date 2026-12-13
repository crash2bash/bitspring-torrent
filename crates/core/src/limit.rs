//! How fast, at the most.
//!
//! What goes is counted against a limit before it goes, and whoever counted it is told
//! how long to wait. Nothing is ever refused: a block is sixteen thousand bytes, and
//! under a limit of a thousand a second it goes all the same, and the next waits sixteen
//! seconds for it. A limit that let nothing through larger than a second of itself would
//! stop a torrent where it was asked to slow one.
//!
//! Each that counts is told a later moment than the one before, so those that wait go in
//! the order they came, and none of them is woken to find another has gone first.
//!
//! A limit that changes while some are waiting changes how long they wait: what they
//! owe is so many bytes, which at the new speed is a different time. [`rescaled`] says
//! what time, for whoever is waiting to work out for itself.

use std::{num::NonZeroU32, time::Duration};

use crate::time::Time;

/// Bytes a second.
pub type Rate = NonZeroU32;

/// How much of what was not used is kept for later, as time: after going without for
/// this long or longer, this much of the limit goes at once. It makes up for those that
/// come a little late for their turn, which without it would be speed lost each time.
pub const SAVED: Duration = Duration::from_millis(200);

/// How long `bytes` take at `rate`.
fn cost(bytes: u64, rate: Rate) -> Duration {
    Duration::from_micros(bytes.saturating_mul(1_000_000) / u64::from(rate.get()))
}

/// A limit, and how much has been counted against it.
#[derive(Debug, Clone)]
pub struct Bucket {
    rate: Option<Rate>,
    /// When everything counted so far will have had its time.
    paid: Time,
}

impl Bucket {
    /// With a limit, or with none.
    pub fn new(rate: Option<Rate>) -> Bucket {
        Bucket { rate, paid: Time::START }
    }

    pub fn rate(&self) -> Option<Rate> {
        self.rate
    }

    /// `bytes` are to go. How long from now until they may: no time, if everything
    /// before them has had its time.
    pub fn take(&mut self, bytes: u32, now: Time) -> Duration {
        let Some(rate) = self.rate else { return Duration::ZERO };
        let saved = Time::from_micros(now.micros().saturating_sub(SAVED.as_micros() as u64));
        let from = self.paid.max(saved);
        self.paid = from + cost(u64::from(bytes), rate);
        from.since(now)
    }

    /// `bytes` that were counted are not to go after all, and their turn had not come:
    /// whoever counts next has it. Nothing is made of it beyond what a limit that went
    /// unused keeps anyway.
    pub fn give_back(&mut self, bytes: u32, now: Time) {
        let Some(rate) = self.rate else { return };
        let cost = cost(u64::from(bytes), rate).as_micros() as u64;
        let least = now.micros().saturating_sub(SAVED.as_micros() as u64);
        self.paid = Time::from_micros(self.paid.micros().saturating_sub(cost).max(least.min(self.paid.micros())));
    }

    /// The limit changes. What is owed stays owed, and takes as long as it does at the
    /// new speed: a limit taken off and put back gives nothing away.
    pub fn set(&mut self, rate: Option<Rate>, now: Time) {
        self.paid = now + rescaled(self.paid.since(now), self.rate, rate);
        self.rate = rate;
    }
}

/// How long is left to wait, of a wait that had `left` to go under one limit, now that
/// the limit is another.
pub fn rescaled(left: Duration, was: Option<Rate>, is: Option<Rate>) -> Duration {
    match (was, is) {
        (_, None) => Duration::ZERO,
        (None, Some(_)) => left,
        (Some(was), Some(is)) => {
            let micros = left.as_micros().saturating_mul(u128::from(was.get())) / u128::from(is.get());
            Duration::from_micros(u64::try_from(micros).unwrap_or(u64::MAX))
        }
    }
}

/// How many blocks may be owing by all of a torrent's peers together, under a limit: as
/// much as comes in `seconds` at that speed, and one at the least. More than that asked
/// for would arrive no sooner, and sit in the way: promised by peers that are kept
/// waiting for no fault of theirs, and taken for late.
pub fn owing_at_most(rate: Rate, seconds: f64, block: u32) -> u32 {
    let blocks = (f64::from(rate.get()) * seconds / f64::from(block.max(1))).ceil();
    (blocks as u32).max(1)
}

/// How long a block may be kept from being read under a limit, by the limit and no
/// fault of whoever sent it: the `owing` blocks that may be read before it take their
/// time, and it is itself read no faster than the limit. Twice that, to be past doubt.
pub fn kept_waiting(rate: Rate, owing: u32, block: u32) -> Duration {
    cost((u64::from(owing) + 1) * u64::from(block), rate).saturating_mul(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> Time {
        Time::from_micros(millis * 1000)
    }

    fn rate(bytes: u32) -> Option<Rate> {
        Rate::new(bytes)
    }

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn what_goes_under_a_limit_goes_at_that_speed_and_in_turn() {
        // With no limit nothing waits.
        let mut free = Bucket::new(None);
        assert!((0..100).all(|_| free.take(16_384, at(5)) == Duration::ZERO));

        // A block under a thousand bytes a second goes at once, and the next when the
        // first has had its time; and the one after that, after both.
        let mut slow = Bucket::new(rate(1000));
        assert_eq!(slow.take(16_000, at(0)), Duration::ZERO);
        assert_eq!(slow.take(16_000, at(0)), 16_000 * MS);
        assert_eq!(slow.take(16_000, at(1000)), 31_000 * MS);
        // Which is the limit, over any while: every second for a minute, one that
        // takes what a second is worth waits as long as it takes to stay at it.
        let mut bucket = Bucket::new(rate(50_000));
        let mut now = 0;
        for _ in 0..600 {
            now += bucket.take(5000, at(now)).as_millis() as u64;
        }
        assert_eq!(now, 600 * 100 - 100);
        // Those that come at one moment go one after another, each told so when it came.
        let mut bucket = Bucket::new(rate(10_000));
        let waits: Vec<Duration> = (0..4).map(|_| bucket.take(1000, at(0))).collect();
        assert_eq!(waits, [Duration::ZERO, 100 * MS, 200 * MS, 300 * MS]);
    }

    #[test]
    fn a_little_of_what_was_not_used_is_kept_and_no_more() {
        let mut bucket = Bucket::new(rate(100_000));
        let saved = (100_000 * SAVED.as_millis() / 1000) as u32;
        // After a long while of nothing, what was saved goes at once, with one more
        // behind it that has nothing to wait for, and the next waits its whole time.
        let now = at(3_600_000);
        assert_eq!(bucket.take(saved, now), Duration::ZERO);
        assert_eq!(bucket.take(10_000, now), Duration::ZERO);
        assert_eq!(bucket.take(10_000, now), 100 * MS);
        // One that comes late for its turn has lost nothing by it: a hundred that each
        // take a tenth of a second's worth, each late, are done when they would have
        // been on time, less what was saved before the first.
        let mut bucket = Bucket::new(rate(100_000));
        let mut now = 1000;
        for _ in 0..100 {
            now += bucket.take(10_000, at(now)).as_millis() as u64 + 30;
        }
        assert_eq!(now, 1000 + 99 * 100 + 30 - SAVED.as_millis() as u64);
    }

    #[test]
    fn a_limit_that_changes_changes_how_long_is_waited_and_not_how_much_is_owed() {
        let mut bucket = Bucket::new(rate(1000));
        bucket.take(10_000, at(0));
        assert_eq!(bucket.take(10_000, at(0)), 10_000 * MS);
        // Twenty thousand bytes are owed, and two seconds have passed: eighteen at the
        // old speed, which is nine at twice that.
        bucket.set(rate(2000), at(2000));
        assert_eq!(bucket.take(1, at(2000)), 9000 * MS);
        // One that was waiting works out the same for itself.
        assert_eq!(rescaled(8000 * MS, rate(1000), rate(2000)), 4000 * MS);
        assert_eq!(rescaled(8000 * MS, rate(1000), rate(500)), 16_000 * MS);
        assert_eq!(rescaled(8000 * MS, rate(1000), None), Duration::ZERO);
        assert_eq!(rescaled(Duration::MAX, rate(u32::MAX), rate(1)), Duration::from_micros(u64::MAX));
        // Taken off, nothing waits; put back, nothing was given away, nor is anything
        // owed for what went meanwhile.
        bucket.set(None, at(3000));
        assert_eq!((bucket.rate(), bucket.take(1_000_000, at(3000))), (None, Duration::ZERO));
        bucket.set(rate(1000), at(4000));
        assert_eq!(bucket.take(1000, at(4000)), Duration::ZERO);
        assert_eq!(bucket.take(1000, at(4000)), 1000 * MS);
        // Nothing here falls for want of room in a number.
        let mut bucket = Bucket::new(rate(1));
        for _ in 0..10 {
            bucket.take(u32::MAX, at(0));
        }
        bucket.set(rate(u32::MAX), Time::from_micros(u64::MAX));
        bucket.set(rate(1), at(0));
        bucket.take(u32::MAX, Time::from_micros(u64::MAX));
    }

    #[test]
    fn what_was_counted_and_does_not_go_is_given_back_to_whoever_counts_next() {
        let mut bucket = Bucket::new(rate(1000));
        // Three wait their turns, a second apart, and the second of them goes away.
        assert_eq!(bucket.take(1000, at(0)), Duration::ZERO);
        assert_eq!((bucket.take(1000, at(0)), bucket.take(1000, at(0))), (1000 * MS, 2000 * MS));
        bucket.give_back(1000, at(500));
        // The next to come has the turn that would have been a fourth.
        assert_eq!(bucket.take(1000, at(500)), 1500 * MS);
        // Given back long after its turn would have been, it is no more than what a
        // limit that went unused keeps: nothing is made by counting and not going.
        let mut bucket = Bucket::new(rate(1000));
        bucket.take(1000, at(0));
        for _ in 0..50 {
            bucket.give_back(1000, at(5000));
        }
        assert_eq!((bucket.take(200, at(5000)), bucket.take(1, at(5000))), (Duration::ZERO, Duration::ZERO));
        assert_eq!(bucket.take(1, at(5000)), MS);
        // And of no limit there is nothing to give back.
        let mut bucket = Bucket::new(None);
        bucket.give_back(1000, at(0));
        bucket.set(rate(1000), at(0));
        assert_eq!((bucket.take(200, at(0)), bucket.take(1, at(0))), (Duration::ZERO, 200 * MS));
    }

    #[test]
    fn no_more_is_owing_under_a_limit_than_a_few_seconds_of_it() {
        let blocks = |bytes: u32| owing_at_most(Rate::new(bytes).unwrap(), 3.0, 16_384);
        assert_eq!((blocks(1), blocks(1000), blocks(16_384), blocks(100 * 1024)), (1, 1, 3, 19));
        assert_eq!(blocks(u32::MAX), 786_432);
        assert_eq!(owing_at_most(Rate::new(1000).unwrap(), 3.0, 0), 3000);
        // And a block is not late under it sooner than all of that could be read, and
        // the block itself: which under a small limit is long.
        let kept = |bytes: u32, owing: u32| kept_waiting(Rate::new(bytes).unwrap(), owing, 16_384);
        assert_eq!((kept(16_384, 3), kept(1024, 1), kept(1024, 10)), (8000 * MS, 64_000 * MS, 352_000 * MS));
        assert!(kept(1, u32::MAX) > Duration::from_secs(1 << 40));
    }
}
