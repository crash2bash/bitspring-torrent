//! Swarms lived through in memory: whether a torrent comes down, how near to as fast as
//! its peers can send, and what a peer that lies or stalls costs.

use std::{sync::Arc, time::Duration};

use torrent_core::{
    BLOCK, Layout,
    sim::{Manner, Spec, Swarm},
    time::Time,
    torrent::Why,
};

const MIB: u64 = 1024 * 1024;

/// A torrent of one file, in pieces of 256 KiB.
fn layout(size: u64) -> Arc<Layout> {
    Arc::new(Layout::end_to_end(16 * BLOCK, [size]).unwrap())
}

fn seconds(seconds: f64) -> Time {
    Time::START + Duration::from_secs_f64(seconds)
}

fn took(swarm: &Swarm, node: usize) -> f64 {
    swarm.finished_at(node).expect("it finished").since(Time::START).as_secs_f64()
}

#[test]
fn one_peer_gives_and_one_takes_as_fast_as_the_one_can_give() {
    let layout = layout(64 * MIB);
    let mut swarm = Swarm::new(layout.clone());
    let seed = swarm.add(Spec::seed(&layout));
    let leech = swarm.add(Spec::leech(&layout));
    swarm.connect(seed, leech);
    assert!(swarm.run_until(seconds(600.0), Swarm::all_finished), "not done in ten minutes");
    // 64 MiB at 1 MiB a second is 64 seconds, were nothing sent but blocks and no time
    // lost in asking for them.
    let took = took(&swarm, leech);
    assert!(took < 64.0 * 1.03, "{took}");
    assert_eq!(swarm.torrent(leech).downloaded(), 64 * MIB);
    assert_eq!(swarm.torrent(leech).wasted(), 0);
    // With everything here and the other a seed, there is nothing more to say to it.
    assert!(swarm.closed(leech).contains(&(seed, Why::NothingToTrade)));
}

/// A seed and so many peers with nothing, each connected to all the others.
fn crowd(size: u64, leeches: usize, seed: u64) -> (Swarm, Vec<usize>) {
    let layout = layout(size);
    let mut swarm = Swarm::new(layout.clone());
    let mut spec = Spec::seed(&layout);
    spec.config.seed = seed;
    swarm.add(spec);
    let leeches = (0..leeches)
        .map(|_| {
            let mut spec = Spec::leech(&layout);
            spec.config.seed = seed;
            swarm.add(spec)
        })
        .collect();
    swarm.connect_all();
    (swarm, leeches)
}

#[test]
fn a_crowd_comes_all_at_once_to_one_seed() {
    let (mut swarm, leeches) = crowd(32 * MIB, 20, 1);
    assert!(swarm.run_until(seconds(3600.0), Swarm::all_finished), "not done in an hour");
    let times: Vec<f64> = leeches.iter().map(|leech| took(&swarm, *leech)).collect();
    let (first, last) = (times.iter().copied().fold(f64::MAX, f64::min), times.iter().copied().fold(0.0, f64::max));
    let wasted: u64 = leeches.iter().map(|leech| swarm.torrent(*leech).wasted()).sum();
    let twice: u64 = leeches.iter().map(|leech| swarm.torrent(*leech).asked_twice()).sum();
    let gave = swarm.torrent(0).uploaded();
    eprintln!(
        "first {first:.1} s, last {last:.1} s, seed gave {} MiB, wasted {} KiB, asked twice {} KiB",
        gave / MIB,
        wasted / 1024,
        twice / 1024
    );
    // The seed alone needs 32 seconds to give one copy, and nobody can be done sooner.
    // With that copy spread well the rest is the crowd's own doing: all of them done
    // within half as long again, the seed having given little more than the one copy.
    assert!(first > 32.0 && last < 48.0, "{first} to {last}");
    assert!(gave < 48 * MIB, "{gave}");
    // And of 640 MiB fetched, no more than a fiftieth for nothing.
    assert!(leeches.iter().all(|leech| swarm.torrent(*leech).downloaded() == 32 * MIB));
    assert!(wasted < 640 * MIB / 50, "{wasted}");
}

#[test]
fn a_peer_that_lies_is_found_out_and_nobody_else_is_blamed() {
    let layout = layout(16 * MIB);
    let mut swarm = Swarm::new(layout.clone());
    let honest = swarm.add(Spec::seed(&layout));
    let other = swarm.add(Spec::seed(&layout));
    let liar = swarm.add(Spec { manner: Manner::Lies { every: 40 }, ..Spec::seed(&layout) });
    let leech = swarm.add(Spec::leech(&layout));
    for peer in [honest, other, liar] {
        swarm.connect(peer, leech);
    }
    assert!(swarm.run_until(seconds(600.0), Swarm::all_finished), "not done in ten minutes");
    let torrent = swarm.torrent(leech);
    eprintln!(
        "took {:.1} s, wasted {} KiB, closed {:?}",
        took(&swarm, leech),
        torrent.wasted() / 1024,
        swarm.closed(leech)
    );
    // Pieces came from all three mixed together, so a bad piece named nobody: the liar
    // was named by what was different when each piece was fetched again without it.
    let lied: Vec<usize> =
        swarm.closed(leech).iter().filter(|(_, why)| *why == Why::Lied).map(|(peer, _)| *peer).collect();
    assert_eq!(lied, [liar]);
    // It cost the pieces that were wrong before it was caught, and little time.
    assert!(torrent.wasted() <= 12 * 16 * u64::from(BLOCK), "{}", torrent.wasted());
    assert!(took(&swarm, leech) < 9.0);
}

#[test]
fn a_peer_that_stops_sending_holds_nothing_up() {
    let layout = layout(64 * MIB);
    let mut swarm = Swarm::new(layout.clone());
    let seed = swarm.add(Spec::seed(&layout));
    // Half of everything is from each, and this one stops a little short of its half:
    // with what it was asked for and will never send, that is the last of the torrent.
    let staller = swarm.add(Spec { manner: Manner::Stalls { after: 1900 }, ..Spec::seed(&layout) });
    let leech = swarm.add(Spec::leech(&layout));
    swarm.connect(seed, leech);
    swarm.connect(staller, leech);
    assert!(swarm.run_until(seconds(600.0), Swarm::all_finished), "not done in ten minutes");
    let torrent = swarm.torrent(leech);
    eprintln!(
        "took {:.1} s, wasted {} KiB, asked twice {} KiB",
        took(&swarm, leech),
        torrent.wasted() / 1024,
        torrent.asked_twice() / 1024
    );
    // It stopped at about 30 seconds, with 4.6 MiB still to come that the other peer then
    // had to send alone: 34.3 seconds, had the other known at once. Waiting for a fixed
    // half minute of silence instead, and then for each block it still owed, is the
    // minute at 99% that every user of a torrent client knows.
    assert!(took(&swarm, leech) < 36.0, "{}", took(&swarm, leech));
    assert_eq!(torrent.wasted(), 0);
}

#[test]
fn a_slow_peer_does_not_set_the_pace_at_the_end() {
    let layout = layout(64 * MIB);
    let mut swarm = Swarm::new(layout.clone());
    let fast = swarm.add(Spec { up: 4.0 * MIB as f64, ..Spec::seed(&layout) });
    let slow = swarm.add(Spec { up: 64.0 * 1024.0, ..Spec::seed(&layout) });
    let leech = swarm.add(Spec::leech(&layout));
    swarm.connect(fast, leech);
    swarm.connect(slow, leech);
    assert!(swarm.run_until(seconds(600.0), Swarm::all_finished), "not done in ten minutes");
    let torrent = swarm.torrent(leech);
    let ideal = 64.0 / (4.0 + 1.0 / 16.0);
    eprintln!(
        "took {:.2} s of {ideal:.2}, wasted {} KiB, asked twice {} KiB",
        took(&swarm, leech),
        torrent.wasted() / 1024,
        torrent.asked_twice() / 1024
    );
    // The slow one is asked for what it can send in a few seconds and no more, so the
    // last blocks are not all waiting on it; and the few that are, the fast one sends too.
    assert!(took(&swarm, leech) < ideal * 1.05, "{}", took(&swarm, leech));
    assert!(torrent.wasted() <= 16 * u64::from(BLOCK));
}

#[test]
fn peers_that_know_no_fast_extension_trade_all_the_same() {
    let layout = layout(16 * MIB);
    let mut swarm = Swarm::new(layout.clone());
    let old = |spec: Spec| Spec { hello: Default::default(), ..spec };
    swarm.add(old(Spec::seed(&layout)));
    for _ in 0..8 {
        swarm.add(old(Spec::leech(&layout)));
    }
    swarm.connect_all();
    assert!(swarm.run_until(seconds(3600.0), Swarm::all_finished), "not done in an hour");
    let last = (1..9).map(|leech| took(&swarm, leech)).fold(0.0, f64::max);
    eprintln!("last {last:.1} s");
    // 16 seconds for the seed's one copy; without the fast extension a peer that chokes
    // another takes back all it was asked for, and it costs some of the time.
    assert!(last < 32.0, "{last}");
}

#[test]
fn one_seed_with_four_turns_serves_twelve_that_cannot_help_each_other() {
    let layout = layout(8 * MIB);
    let mut swarm = Swarm::new(layout.clone());
    let seed = swarm.add(Spec::seed(&layout));
    let leeches: Vec<usize> = (0..12).map(|_| swarm.add(Spec::leech(&layout))).collect();
    for leech in &leeches {
        swarm.connect(seed, *leech);
    }
    assert!(swarm.run_until(seconds(3600.0), Swarm::all_finished), "not done in an hour");
    let mut times: Vec<f64> = leeches.iter().map(|leech| took(&swarm, *leech)).collect();
    times.sort_by(f64::total_cmp);
    eprintln!("{times:.0?}");
    // Twelve copies of 8 MiB from one uplink of 1 MiB a second are 96 seconds whatever is
    // done; done right, none of the uplink stands idle and nobody waits for ever.
    assert!(times[11] < 99.0, "{times:?}");
    // And four at a time means the first are done when a third of it is.
    assert!(times[0] < 40.0, "{times:?}");
}

#[test]
fn the_same_swarm_lives_the_same_life_twice() {
    let life = |seed: u64| {
        let (mut swarm, _) = crowd(8 * MIB, 10, seed);
        assert!(swarm.run_until(seconds(3600.0), Swarm::all_finished));
        (swarm.fingerprint(), swarm.now())
    };
    assert_eq!(life(7), life(7));
    assert_ne!(life(7), life(8));
}

#[test]
fn why_nothing_comes() {
    use torrent_core::torrent::Holdup;
    let layout = layout(32 * MIB);
    let mut swarm = Swarm::new(layout.clone());
    let seed = swarm.add(Spec::seed(&layout));
    let a = swarm.add(Spec::leech(&layout));
    let b = swarm.add(Spec::leech(&layout));
    assert_eq!(swarm.torrent(a).holdup(swarm.now()), Some(Holdup::NoPeers));
    swarm.connect_all();
    swarm.run_for(Duration::from_secs(5));
    assert_eq!(swarm.torrent(a).holdup(swarm.now()), None, "it is coming");

    // The only peer with everything goes, having given a third of it.
    swarm.leave_at(seconds(10.0), seed);
    swarm.run_for(Duration::from_secs(60));
    assert!(!swarm.all_finished());
    // The two that are left have given each other all they had, and both lack the same.
    let (have_a, have_b) = (swarm.torrent(a).have().count(), swarm.torrent(b).have().count());
    assert_eq!(have_a, have_b);
    let missing = layout.piece_count() - have_a;
    assert!(missing > 0 && have_a > 20, "{have_a} of {}", layout.piece_count());
    assert_eq!(swarm.torrent(a).holdup(swarm.now()), Some(Holdup::NobodyHasIt { pieces: missing }));

    // A peer with everything that gives to nobody.
    let mut miser = Spec::seed(&layout);
    miser.config.upload_slots = 0;
    let miser = swarm.add(miser);
    swarm.connect(miser, a);
    swarm.run_for(Duration::from_secs(30));
    assert_eq!(swarm.torrent(a).holdup(swarm.now()), Some(Holdup::AllChoking { peers: 1 }));
    assert_eq!(swarm.torrent(b).holdup(swarm.now()), Some(Holdup::NobodyHasIt { pieces: missing }));

    // And one that gives: both are done, the second through the first.
    let giver = swarm.add(Spec::seed(&layout));
    swarm.connect(giver, a);
    let limit = swarm.now() + Duration::from_secs(120);
    assert!(swarm.run_until(limit, |swarm| swarm.finished_at(a).is_some() && swarm.finished_at(b).is_some()));
    assert_eq!(swarm.torrent(b).holdup(swarm.now()), None);
}

#[test]
fn what_is_played_comes_in_the_order_it_is_played() {
    use torrent_core::picker::Order;
    let layout = layout(32 * MIB);
    let mut swarm = Swarm::new(layout.clone());
    let seed = swarm.add(Spec::seed(&layout));
    let viewer = swarm.add(Spec::leech(&layout));
    swarm.torrent_mut(viewer).set_order(Order::InOrder);
    swarm.connect(seed, viewer);
    // After ten seconds, ten seconds' worth of the beginning is here, and next to
    // nothing of anything else.
    swarm.run_for(Duration::from_secs(10));
    let have = swarm.torrent(viewer).have();
    let run = (0..layout.piece_count()).take_while(|piece| have.get(*piece)).count() as u32;
    eprintln!("{run} pieces from the start, {} in all", have.count());
    assert!(run >= 34, "{run}");
    assert!(have.count() - run <= 1);
}
