//! What can wait is done together.
//!
//! A phone's radio is awake for some seconds after anything is sent, and it is those
//! seconds that cost: a hundred small things, each said when it happens to be due, keep
//! it awake all day, and the same hundred said in one breath wake it once. So where it
//! is asked for, what can wait waits for a beat that is the same for everything there
//! is, of every torrent: counted from when the client began, so that nothing has to
//! agree with anything else on when that is.
//!
//! What cannot wait does not: this is asked only by what knows it can.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// The longest it is from one beat to the next, however long is asked for: what can
/// wait cannot wait for ever. A tracker forgets whoever it has not heard from in a
/// while past what it said, and a node of the DHT those it has not heard from in this
/// long.
pub(crate) const LONGEST: Duration = Duration::from_secs(15 * 60);

/// The beat, if there is one, and when it is counted from. Every copy is the same one.
#[derive(Clone)]
pub(crate) struct Beat {
    began: Instant,
    /// How long from one to the next, in thousandths of a second: 0, and there is none.
    every: Arc<AtomicU64>,
}

impl Default for Beat {
    /// None: each thing when it is due.
    fn default() -> Beat {
        Beat::new(Instant::now(), None)
    }
}

impl Beat {
    pub fn new(began: Instant, every: Option<Duration>) -> Beat {
        let beat = Beat { began, every: Arc::default() };
        beat.set(every);
        beat
    }

    /// From now it is this long from one to the next, and no longer than the
    /// longest it may be; or there is none. What is waited for already is waited for
    /// as it was.
    pub fn set(&self, every: Option<Duration>) {
        let every = every.map_or(0, |every| every.min(LONGEST).as_millis() as u64);
        self.every.store(every, Ordering::Relaxed);
    }

    /// How long from one to the next, and how long after the first `at` is, both in
    /// thousandths of a second.
    fn counted(&self, at: Instant) -> Option<(u128, u128)> {
        let every = self.every.load(Ordering::Relaxed);
        (every > 0).then(|| (u128::from(every), at.saturating_duration_since(self.began).as_millis()))
    }

    fn after(&self, millis: u128) -> Option<Instant> {
        self.began.checked_add(Duration::from_millis(u64::try_from(millis).ok()?))
    }

    /// For what can wait: the first beat that is not before `due`. Never sooner than
    /// `due`, and `due` itself where there is no beat.
    pub fn later(&self, due: Instant) -> Instant {
        let Some((every, since)) = self.counted(due) else { return due };
        self.after(since.div_ceil(every) * every).map_or(due, |beat| beat.max(due))
    }

    /// For what cannot be late: the last beat that is not after `due`, if that is
    /// yet to come. Never later than `due`, and `due` itself where there is no beat
    /// or none between now and then.
    pub fn sooner(&self, due: Instant, now: Instant) -> Instant {
        let Some((every, since)) = self.counted(due) else { return due };
        self.after(since / every * every).filter(|beat| *beat > now).map_or(due, |beat| beat.min(due))
    }

    /// For what can wait, and not for ever: the first beat that is not before `due`.
    /// Or the one just before it, if `due` is no more than `slack` after that one:
    /// what is done on a beat is done a moment after it, and is due on a beat again
    /// all the same. Or, if the first that is not before `due` is after `no_later`,
    /// the last beat before `due`. No beat that is not after `since`, when it was
    /// last done; and `due` itself where there is no beat, or none between.
    pub fn by(&self, due: Instant, slack: Duration, no_later: Instant, since: Instant) -> Instant {
        let Some((every, at)) = self.counted(due) else { return due };
        let before = self.after(at / every * every).filter(|before| *before > since);
        if let Some(before) = before.filter(|before| due.saturating_duration_since(*before) <= slack) {
            return before.min(due);
        }
        let on = self.later(due);
        if on <= no_later { on } else { self.sooner(due.min(no_later), since) }
    }

    /// Whether this is when what takes a while is done: for `long` from each beat,
    /// and always where there is none.
    pub fn is_on(&self, now: Instant, long: Duration) -> bool {
        self.counted(now).is_none_or(|(every, since)| since % every < long.as_millis())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_can_wait_is_for_the_next_beat_and_what_cannot_be_late_for_the_one_before() {
        let began = Instant::now();
        let at = |millis: u64| began + Duration::from_millis(millis);
        // With none, each thing is when it is due, and it is always the time.
        let beat = Beat::new(began, None);
        assert_eq!((beat.later(at(1234)), beat.sooner(at(1234), at(0))), (at(1234), at(1234)));
        assert!(beat.is_on(at(999_999), Duration::ZERO));
        // Every minute: later is the next, sooner the last before, and what is due
        // on one is on it.
        let other = beat.clone();
        other.set(Some(Duration::from_secs(60)));
        assert_eq!(beat.later(at(1)), at(60_000));
        assert_eq!(beat.later(at(60_000)), at(60_000));
        assert_eq!(beat.later(at(60_001)), at(120_000));
        // (Within a thousandth of a second of one is on it: and never sooner for that.)
        let just_after = began + Duration::from_micros(60_000_400);
        assert_eq!((beat.later(just_after), beat.later(at(60_001))), (just_after, at(120_000)));
        assert_eq!(beat.sooner(at(119_999), at(0)), at(60_000));
        assert_eq!(beat.sooner(at(120_000), at(0)), at(120_000));
        // None between now and then: when it is due, and not a beat that is past.
        assert_eq!(beat.sooner(at(119_999), at(60_000)), at(119_999));
        assert_eq!(beat.sooner(at(59_000), at(10)), at(59_000));
        // What cannot wait for ever: done a second after a beat, and due a quarter
        // of an hour on, it is done on that beat and not the one after; and where
        // the next is too far off, on the one before it was due.
        let (second, minutes) = (Duration::from_secs(1), |minutes: u64| Duration::from_secs(60 * minutes));
        beat.set(Some(minutes(15)));
        let done = began + minutes(15) + second;
        assert_eq!(beat.by(done + minutes(15), minutes(1), done + minutes(20), done), began + minutes(30));
        let done = began + minutes(4);
        assert_eq!(beat.by(done + minutes(15), minutes(1), done + minutes(20), done), began + minutes(15));
        assert_eq!(beat.by(done + minutes(2), minutes(1), done + minutes(20), done), began + minutes(15));
        // What is due on a beat is done on it, and not on one before for being
        // allowed to be a moment late: every half a minute, and due in two minutes.
        beat.set(Some(Duration::from_secs(30)));
        let done = began + minutes(15) + second;
        assert_eq!(beat.by(done + minutes(2), minutes(1), done + minutes(20), done), began + minutes(17));
        beat.set(Some(minutes(15)));
        // With no beat between, when it is due; and with none at all.
        let done = began + minutes(16);
        assert_eq!(beat.by(done + minutes(2), minutes(1), done + minutes(5), done), done + minutes(2));
        beat.set(None);
        assert_eq!(beat.by(done + minutes(15), minutes(1), done + minutes(20), done), done + minutes(15));
        beat.set(Some(Duration::from_secs(60)));
        // What was due before there was a client is due at once, and no sooner.
        assert_eq!(beat.later(began), began);
        // For so long from each, it is the time.
        let long = Duration::from_secs(20);
        assert!(beat.is_on(at(0), long) && beat.is_on(at(19_999), long) && beat.is_on(at(60_500), long));
        assert!(!beat.is_on(at(20_000), long) && !beat.is_on(at(59_999), long));
        // No longer than the longest it may be, however long is said.
        beat.set(Some(Duration::MAX));
        assert_eq!(beat.later(at(1)), began + LONGEST);
        // What is so far off that there is no such moment is when it is due.
        let far = began + Duration::from_secs(u64::MAX / 2000);
        assert!(beat.later(far) >= far && beat.sooner(far, began) <= far);
        // And none again, or one of no length, which is none.
        beat.set(Some(Duration::ZERO));
        assert_eq!(beat.later(at(1)), at(1));
    }
}
