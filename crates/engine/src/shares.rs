//! Who gets how much, and who goes first: a speed limit divided between the torrents that
//! are moving, and the line of those that want to download when only so many may at once.
//! Arithmetic only; the engine supplies the numbers every second and applies the answers.

use crate::care::Priority;

/// A torrent's claim on a speed that is being divided.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Claim {
    pub priority: Priority,
    /// Its own limit: no share is larger.
    pub cap: Option<u64>,
    /// Bytes per second it moves now.
    pub speed: u64,
    /// What it was given the last time; `None` the first time it claims.
    pub given: Option<u64>,
}

/// A torrent moving at this much of what it was given would move faster if given more.
const USES_ITS_SHARE: f64 = 0.8;
/// One that is not gets what it moves and this much over, so it can pick up...
const ROOM_TO_GROW: f64 = 1.5;
/// ...and never less than this over, so one that stands still can start.
const LEAST_ROOM: f64 = 64. * 1024.;
/// What it does not use it gives up a tenth at a time, not at once: a torrent takes some
/// seconds to get up to speed (its peers are still being found), and one robbed of its share
/// in the first of them never gets there, because the others have filled the line.
const SLOW_TO_GIVE_UP: f64 = 0.9;
/// No share is nothing: a share of zero would read as "no limit" further down.
const LEAST_SHARE: u64 = 1024;

/// Divides `limit` bytes per second between the claims: by priority, between those that
/// would use more than they get; a torrent whose peers give it less than its share keeps
/// what it uses and some room over, and the rest of its share goes to the others.
pub(crate) fn divide(limit: u64, claims: &[Claim]) -> Vec<u64> {
    let weights: Vec<f64> = claims.iter().map(|c| c.priority.weight()).collect();
    let cap = |c: &Claim| c.cap.map_or(f64::INFINITY, |cap| cap as f64);
    let wants: Vec<f64> = claims
        .iter()
        .map(|c| {
            let speed = c.speed as f64;
            let want = match c.given {
                Some(given) if speed < given as f64 * USES_ITS_SHARE => {
                    (speed * ROOM_TO_GROW).max(speed + LEAST_ROOM).max(given as f64 * SLOW_TO_GIVE_UP)
                }
                _ => f64::INFINITY,
            };
            want.min(cap(c))
        })
        .collect();

    let mut got = pour(limit as f64, &weights, &wants);
    // What nobody asked for is offered round again: a torrent whose peers pick up finds the
    // room at once, without waiting for the next round to be given it.
    let spare = limit as f64 - got.iter().sum::<f64>();
    if spare >= 1. {
        let room: Vec<f64> = claims.iter().zip(&got).map(|(c, g)| cap(c) - g).collect();
        for (g, more) in got.iter_mut().zip(pour(spare, &weights, &room)) {
            *g += more;
        }
    }
    got.into_iter().map(|g| (g as u64).max(LEAST_SHARE)).collect()
}

/// Pours `amount` out by weight. Nobody takes more than their `room`; what one has no room
/// for is poured again between the rest.
fn pour(amount: f64, weights: &[f64], room: &[f64]) -> Vec<f64> {
    let mut got = vec![0.; weights.len()];
    let mut open: Vec<usize> = (0..weights.len()).filter(|&i| room[i] > 0.).collect();
    let mut left = amount;
    while !open.is_empty() && left > 0. {
        let part = left / open.iter().map(|&i| weights[i]).sum::<f64>();
        let (full, rest): (Vec<usize>, Vec<usize>) = open.iter().partition(|&&i| room[i] <= part * weights[i]);
        if full.is_empty() {
            for &i in &rest {
                got[i] = part * weights[i];
            }
            break;
        }
        for &i in &full {
            got[i] = room[i];
            left -= room[i];
        }
        open = rest;
    }
    got
}

/// How much the line seems to carry, where no limit says: the most that has been seen to
/// move at once lately, and a little over, so that more is found if there is more.
#[derive(Debug, Default)]
pub(crate) struct Capacity {
    seen: std::collections::VecDeque<u64>,
}

/// Seconds of memory: long enough to ride out a lull, short enough to follow a swarm that
/// has slowed down for good.
const REMEMBERED: usize = 30;
const HEADROOM: f64 = 1.1;
/// Below this there is nothing worth dividing.
const LEAST_CAPACITY: u64 = 64 * 1024;

impl Capacity {
    /// Takes this second's total and says what there seems to be to divide.
    pub fn estimate(&mut self, total: u64) -> u64 {
        if self.seen.len() == REMEMBERED {
            self.seen.pop_front();
        }
        self.seen.push_back(total);
        let peak = self.seen.iter().copied().max().unwrap_or(0);
        ((peak as f64 * HEADROOM) as u64).max(LEAST_CAPACITY)
    }

    pub fn forget(&mut self) {
        self.seen.clear();
    }
}

/// A torrent that wants to download, or one that has everything and wants to seed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct InLine {
    pub priority: Priority,
    /// Of one that seeds: how many thousandths of its size it has given. Nothing, of
    /// one that downloads.
    pub given: u64,
    /// The order torrents were added in.
    pub order: usize,
    pub running: bool,
    /// Started past the queue: runs, and takes no place.
    pub out_of_turn: bool,
    /// It runs and hardly moves, and the settings have such a one take no place among
    /// those that download or seed at once: only among those that run at all.
    pub slow: bool,
}

/// Which of the torrents in line run now (`true`), when `places` may at once, and
/// `most` with those that are slow, which take none of the places. Higher priority goes
/// first and takes the place of a lower one that is running; among equals one that is
/// running keeps its place, after that the one that has given the least of itself goes
/// first (of those that seed: the swarm has had least of it), and after that the older.
pub(crate) fn line_up(places: Option<usize>, most: Option<usize>, line: &[InLine]) -> Vec<bool> {
    if places.is_none() && most.is_none() {
        return vec![true; line.len()];
    }
    let mut turn: Vec<usize> = (0..line.len()).filter(|&i| !line[i].out_of_turn).collect();
    turn.sort_by_key(|&i| (std::cmp::Reverse(line[i].priority), !line[i].running, line[i].given, line[i].order));
    let mut runs: Vec<bool> = line.iter().map(|l| l.out_of_turn).collect();
    let (mut taken, mut running) = (0, 0);
    for i in turn {
        if most.is_some_and(|most| running >= most) {
            break;
        }
        let place = !line[i].slow;
        if place && places.is_some_and(|places| taken >= places) {
            continue;
        }
        runs[i] = true;
        taken += usize::from(place);
        running += 1;
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use Priority::*;

    const KIB: u64 = 1024;

    /// A torrent that would take anything it is given.
    fn hungry(priority: Priority) -> Claim {
        Claim { priority, cap: None, speed: 0, given: None }
    }

    #[test]
    fn by_priority_between_those_that_want_more() {
        assert_eq!(divide(700 * KIB, &[hungry(High), hungry(Normal), hungry(Low)]), [400 * KIB, 200 * KIB, 100 * KIB]);
        assert_eq!(divide(600 * KIB, &[hungry(Normal), hungry(Normal)]), [300 * KIB, 300 * KIB]);
        assert_eq!(divide(500 * KIB, &[hungry(Normal)]), [500 * KIB]);
        assert!(divide(500 * KIB, &[]).is_empty());
    }

    #[test]
    fn what_one_does_not_use_goes_to_the_others() {
        // The high one's peers give it 40 KiB/s of the 400 it was given. It lets go of what
        // it does not use a tenth at a time, and the low one gets that instead of its fifth...
        let mut slow = Claim { priority: High, cap: None, speed: 40 * KIB, given: Some(400 * KIB) };
        assert_eq!(divide(500 * KIB, &[slow, hungry(Low)]), [360 * KIB, 140 * KIB]);
        // ...until it is left with what it moves and the least room over.
        for _ in 0..30 {
            slow.given = Some(divide(500 * KIB, &[slow, hungry(Low)])[0]);
        }
        let got = divide(500 * KIB, &[slow, hungry(Low)]);
        assert_eq!(got, [104 * KIB, 396 * KIB]);

        // Once it moves at what it was given, it is given its whole share again.
        let picked_up = Claim { speed: 100 * KIB, ..slow };
        assert_eq!(divide(500 * KIB, &[picked_up, hungry(Low)]), [400 * KIB, 100 * KIB]);
    }

    #[test]
    fn nobody_gets_more_than_their_own_limit() {
        let capped = Claim { cap: Some(50 * KIB), ..hungry(High) };
        assert_eq!(divide(700 * KIB, &[capped, hungry(Normal), hungry(Low)]), [50 * KIB, 433 * KIB + 341, 216 * KIB + 682]);
        // All of them capped below the limit: the limit is not what holds them.
        assert_eq!(divide(700 * KIB, &[capped, Claim { cap: Some(10 * KIB), ..hungry(Low) }]), [50 * KIB, 10 * KIB]);
    }

    #[test]
    fn what_nobody_asked_for_is_offered_again() {
        // Two torrents standing still under a limit: each is offered its share of all of
        // it, so whichever starts moving has the room.
        let idle = Claim { priority: Normal, cap: None, speed: 0, given: Some(300 * KIB) };
        assert_eq!(divide(600 * KIB, &[idle, idle]), [300 * KIB, 300 * KIB]);
    }

    #[test]
    fn no_share_is_nothing() {
        let got = divide(2 * KIB, &[hungry(High), hungry(Low), hungry(Low), hungry(Low), hungry(Low)]);
        assert!(got.iter().all(|&g| g >= LEAST_SHARE), "{got:?}");
    }

    #[test]
    fn what_the_line_seems_to_carry() {
        let mut c = Capacity::default();
        assert_eq!(c.estimate(0), LEAST_CAPACITY);
        assert_eq!(c.estimate(1000 * KIB), 1100 * KIB);
        // A lull does not bring it down at once...
        assert_eq!(c.estimate(200 * KIB), 1100 * KIB);
        // ...a swarm that has slowed down for good does.
        for _ in 0..REMEMBERED {
            c.estimate(200 * KIB);
        }
        assert_eq!(c.estimate(200 * KIB), 220 * KIB);
    }

    fn in_line(priority: Priority, order: usize, running: bool) -> InLine {
        InLine { priority, given: 0, order, running, out_of_turn: false, slow: false }
    }

    #[test]
    fn the_line() {
        // No limit on how many: everybody runs.
        assert_eq!(line_up(None, None, &[in_line(Low, 0, false), in_line(High, 1, false)]), [true, true]);
        // Two places, three equals: the oldest two.
        assert_eq!(line_up(Some(2), None, &[in_line(Normal, 2, false), in_line(Normal, 0, false), in_line(Normal, 1, false)]), [false, true, true]);
        // Among equals the one that is running is not stopped for an older one.
        assert_eq!(line_up(Some(1), None, &[in_line(Normal, 0, false), in_line(Normal, 1, true)]), [false, true]);
        // A higher priority takes the place of a lower one that is running.
        assert_eq!(line_up(Some(1), None, &[in_line(Normal, 0, true), in_line(High, 1, false)]), [false, true]);
        assert_eq!(line_up(Some(2), None, &[in_line(Low, 0, true), in_line(Normal, 1, true), in_line(High, 2, false)]), [false, true, true]);
        // No places at all: nobody, but for what was started past the line.
        let past = InLine { out_of_turn: true, ..in_line(Low, 5, false) };
        assert_eq!(line_up(Some(0), None, &[in_line(High, 0, true), past]), [false, true]);
        // And it takes nobody's place.
        assert_eq!(line_up(Some(1), None, &[past, in_line(Normal, 0, false), in_line(Normal, 1, false)]), [true, true, false]);
        // Of those that seed, the one that has given the least of itself goes first,
        // whichever is older: but not in the place of one that is seeding.
        // One that runs and hardly moves takes no place: the next goes in its stead,
        // and it is not stopped for that. But no more run at all than may.
        let slow = |order| InLine { slow: true, ..in_line(Normal, order, true) };
        assert_eq!(line_up(Some(1), None, &[slow(0), in_line(Normal, 1, false), in_line(Normal, 2, false)]), [true, true, false]);
        assert_eq!(line_up(Some(1), Some(2), &[slow(0), slow(1), in_line(Normal, 2, false)]), [true, true, false]);
        assert_eq!(line_up(Some(2), Some(1), &[in_line(Normal, 0, true), in_line(Normal, 1, true)]), [true, false]);
        assert_eq!(line_up(None, Some(1), &[in_line(Normal, 0, false), in_line(High, 1, false)]), [false, true]);
        let seed = |given, order, running| InLine { given, ..in_line(Normal, order, running) };
        assert_eq!(line_up(Some(1), None, &[seed(2000, 0, false), seed(300, 1, false)]), [false, true]);
        assert_eq!(line_up(Some(1), None, &[seed(2000, 0, true), seed(300, 1, false)]), [true, false]);
    }
}
