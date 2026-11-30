//! When the second set of speed limits holds by the clock: stretches of the day on days
//! of the week.
//!
//! The clock does not hold the limits to itself. It switches between the two sets at the
//! moments a stretch begins and ends, and between those moments the set is whichever was
//! chosen last, by the clock or by hand: a person who switches by hand at noon is not
//! overruled a second later, and is at the next moment the clock has something to say.

use serde::{Deserialize, Serialize};

/// Minutes in a day, and in a week.
const DAY: u32 = 24 * 60;
const WEEK: u32 = 7 * DAY;

/// A stretch of the day, on some days of the week. One that ends before it begins (23:00 to
/// 07:00) ends the next morning, and the days are the ones it begins on. One that ends when
/// it begins is the whole day and night from that time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// Monday first.
    pub days: [bool; 7],
    /// Minutes from midnight, 0 to 1439.
    pub from: u16,
    pub to: u16,
}

impl Span {
    fn holds(&self, minute_of_week: u32) -> bool {
        let (day, minute) = ((minute_of_week / DAY) as usize % 7, minute_of_week % DAY);
        let (from, to) = (u32::from(self.from), u32::from(self.to));
        if from < to {
            self.days[day] && (from..to).contains(&minute)
        } else {
            // Begun today, or begun yesterday and not over yet.
            (self.days[day] && minute >= from) || (self.days[(day + 6) % 7] && minute < to)
        }
    }
}

/// The stretches of the week in which the second set of speed limits holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    /// The sets are switched by the clock. Off, the stretches are kept and not followed.
    pub on: bool,
    pub spans: Vec<Span>,
}

impl Schedule {
    /// What can be followed: times of the day that there are.
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.spans.len() <= 64, "too many stretches in the schedule of the speed limits");
        for span in &self.spans {
            anyhow::ensure!(u32::from(span.from) < DAY && u32::from(span.to) < DAY, "a time of the day is 00:00 to 23:59");
        }
        Ok(())
    }

    /// Whether the clock says the second set holds at this minute of the week (from
    /// Monday 00:00).
    pub fn holds(&self, minute_of_week: u32) -> bool {
        self.on && self.spans.iter().any(|s| s.holds(minute_of_week % WEEK))
    }

    /// In how many minutes the clock next switches away from the set that holds now
    /// (`second`: the second one does), if it ever does. A moment at which the clock
    /// says what holds already is not one: nothing changes at it.
    pub fn next_switch(&self, minute_of_week: u32, second: bool) -> Option<u32> {
        if !self.on {
            return None;
        }
        // The clock has something to say only where a stretch begins or ends.
        self.spans
            .iter()
            .flat_map(|s| (0..7u32).flat_map(move |day| [day * DAY + u32::from(s.from), day * DAY + u32::from(s.to)]))
            .filter(|&at| {
                let (before, after) = (self.holds((at + WEEK - 1) % WEEK), self.holds(at));
                before != after && after != second
            })
            .map(|at| match (at + WEEK - minute_of_week % WEEK) % WEEK {
                // This very minute: it has been followed already, and comes again in a week.
                0 => WEEK,
                ahead => ahead,
            })
            .min()
    }
}

/// The clock as it was last looked at, to tell the moments it switches the sets.
#[derive(Debug, Default)]
pub(crate) struct Followed {
    /// What it said then; `None` before the first look, and while it is not followed.
    said: Option<bool>,
}

impl Followed {
    /// Takes in what the clock says now. Returns the set to switch to (`true`: the second),
    /// if this is a moment the clock switches them: it says something else than at the last
    /// look, or this is the first look, or there was no looking for a while (`slept`: the
    /// machine was asleep, and what was missed meanwhile is made up for by what holds now).
    pub(crate) fn look(&mut self, says: bool, slept: bool) -> Option<bool> {
        let switch = slept || self.said != Some(says);
        self.said = Some(says);
        switch.then_some(says)
    }

    /// The clock is not followed: the next look at it is a first one.
    pub(crate) fn forget(&mut self) {
        self.said = None;
    }
}

/// This minute of the week, from Monday 00:00, by the clock on the wall here, and the
/// second of that minute.
pub(crate) fn now() -> (u32, u32) {
    use chrono::{Datelike, Timelike};
    let now = chrono::Local::now();
    (now.weekday().num_days_from_monday() * DAY + now.hour() * 60 + now.minute(), now.second().min(59))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY_DAY: [bool; 7] = [true; 7];
    const WEEKDAYS: [bool; 7] = [true, true, true, true, true, false, false];

    fn at(day: u32, hour: u32, minute: u32) -> u32 {
        day * DAY + hour * 60 + minute
    }

    /// The days, and from and to as hours and minutes.
    type Stretch = ([bool; 7], (u16, u16), (u16, u16));

    fn schedule(spans: &[Stretch]) -> Schedule {
        Schedule { on: true, spans: spans.iter().map(|&(days, from, to)| Span { days, from: from.0 * 60 + from.1, to: to.0 * 60 + to.1 }).collect() }
    }

    #[test]
    fn a_stretch_of_the_day() {
        let s = schedule(&[(WEEKDAYS, (9, 0), (18, 0))]);
        assert!(!s.holds(at(0, 8, 59)));
        assert!(s.holds(at(0, 9, 0)) && s.holds(at(4, 17, 59)));
        // It ends at its end, and Saturday is not a weekday.
        assert!(!s.holds(at(4, 18, 0)) && !s.holds(at(5, 12, 0)));
        // Off, it is kept and says nothing.
        assert!(!Schedule { on: false, ..s }.holds(at(0, 12, 0)));
    }

    #[test]
    fn over_midnight() {
        // Friday night is Friday's, into Saturday morning; Sunday night is nobody's.
        let s = schedule(&[(WEEKDAYS, (23, 0), (7, 0))]);
        assert!(s.holds(at(4, 23, 30)) && s.holds(at(5, 6, 59)));
        assert!(!s.holds(at(5, 7, 0)) && !s.holds(at(5, 23, 30)) && !s.holds(at(6, 23, 30)));
        // Monday morning belongs to Sunday night, which is not there; Tuesday's to Monday's.
        assert!(!s.holds(at(0, 3, 0)) && s.holds(at(1, 3, 0)));
        // From a time to the same time: all day and night, on its days.
        let s = schedule(&[([false, false, true, false, false, false, false], (6, 0), (6, 0))]);
        assert!(s.holds(at(2, 6, 0)) && s.holds(at(3, 5, 59)) && !s.holds(at(3, 6, 0)) && !s.holds(at(2, 5, 59)));
    }

    #[test]
    fn when_the_clock_switches_next() {
        let s = schedule(&[(EVERY_DAY, (23, 0), (7, 0))]);
        // In the evening, on the usual set: at 23:00. In the night, on the second: at 07:00.
        assert_eq!(s.next_switch(at(0, 21, 0), false), Some(120));
        assert_eq!(s.next_switch(at(0, 23, 30), true), Some(7 * 60 + 30));
        // Switched to the second set by hand in the afternoon: 23:00 changes nothing, 07:00 does.
        assert_eq!(s.next_switch(at(0, 15, 0), true), Some(16 * 60));
        // At the very minute of a switch, the next one is the one after.
        assert_eq!(s.next_switch(at(0, 23, 0), true), Some(8 * 60));
        // Two stretches that meet are one: nothing switches where they do.
        let s = schedule(&[(EVERY_DAY, (8, 0), (12, 0)), (EVERY_DAY, (12, 0), (18, 0))]);
        assert_eq!(s.next_switch(at(2, 9, 0), true), Some(9 * 60));
        // Weekdays only: from Friday evening the next is Monday morning.
        let s = schedule(&[(WEEKDAYS, (9, 0), (18, 0))]);
        assert_eq!(s.next_switch(at(4, 18, 0), false), Some(at(7, 9, 0) - at(4, 18, 0)));
        // All week, or never, or not followed: no switch to wait for.
        assert_eq!(schedule(&[(EVERY_DAY, (0, 0), (0, 0))]).next_switch(at(1, 1, 1), true), None);
        assert_eq!(schedule(&[]).next_switch(at(1, 1, 1), false), None);
        assert_eq!(Schedule { on: false, ..s }.next_switch(at(0, 8, 0), false), None);
    }

    #[test]
    fn the_clock_switches_at_its_moments_only() {
        let mut clock = Followed::default();
        // The first look: what it says holds.
        assert_eq!(clock.look(false, false), Some(false));
        // Nothing new: whatever was set by hand since stays.
        assert_eq!(clock.look(false, false), None);
        // A stretch begins, goes on, and ends.
        assert_eq!(clock.look(true, false), Some(true));
        assert_eq!(clock.look(true, false), None);
        assert_eq!(clock.look(false, false), Some(false));
        // Asleep over a whole stretch: what holds now is set again, by hand or not before.
        assert_eq!(clock.look(false, true), Some(false));
        // Not followed for a while, then followed again: a first look.
        clock.forget();
        assert_eq!(clock.look(false, false), Some(false));
    }

    #[test]
    fn times_that_are_not() {
        assert!(schedule(&[(EVERY_DAY, (23, 59), (0, 0))]).check().is_ok());
        assert!(Schedule { on: true, spans: vec![Span { days: EVERY_DAY, from: 1440, to: 0 }] }.check().is_err());
    }
}
