//! Time, as whoever drives this crate says it is.

use std::{ops::Add, time::Duration};

/// A moment: microseconds since a start of the driver's choosing. Nothing here asks a
/// clock; every call that needs the time is given it, so in a test an hour passes when the
/// test says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Time(u64);

impl Time {
    pub const START: Time = Time(0);

    pub fn from_micros(micros: u64) -> Time {
        Time(micros)
    }

    pub fn micros(&self) -> u64 {
        self.0
    }

    /// How long ago `earlier` was. Nothing, if it is not earlier.
    pub fn since(&self, earlier: Time) -> Duration {
        Duration::from_micros(self.0.saturating_sub(earlier.0))
    }
}

impl Add<Duration> for Time {
    type Output = Time;

    fn add(self, later: Duration) -> Time {
        Time(self.0.saturating_add(u64::try_from(later.as_micros()).unwrap_or(u64::MAX)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments_and_what_lies_between_them() {
        let start = Time::START;
        let later = start + Duration::from_millis(1500);
        assert_eq!(later.micros(), 1_500_000);
        assert_eq!(later.since(start), Duration::from_millis(1500));
        assert_eq!(start.since(later), Duration::ZERO);
        assert_eq!((Time::from_micros(u64::MAX) + Duration::from_secs(1)).micros(), u64::MAX);
    }
}
