//! Holepunching (BEP 55) between three sessions on this machine: two that know nothing of
//! each other, and a third that both are connected to. (There is no NAT between them, so what
//! is tested is everything but the NAT: the messages, the relay, and two peers connecting to
//! each other at the same moment and ending up with one connection, not none.)

use std::{
    net::{Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use tracing::error_span;

use crate::{
    AddTorrent, AddTorrentOptions, ConnectionOptions, ListenerMode, ManagedTorrent, Session, SessionOptions, create_torrent,
    limits::LimitsConfig,
    listen::ListenerOptions,
    spawn_utils::BlockingSpawner,
    tests::test_util::{create_default_random_dir_with_torrents, setup_test_logging},
};

async fn session(name: &'static str, port: u16, folder: &std::path::Path) -> Arc<Session> {
    Session::new_with_opts(
        folder.to_owned(),
        SessionOptions {
            dht: None,
            // uTP only, as between two peers behind NATs: each is known by its UDP address.
            listen: Some(ListenerOptions {
                mode: ListenerMode::UtpOnly,
                listen_addr: (Ipv4Addr::LOCALHOST, port).into(),
                ..Default::default()
            }),
            connect: Some(ConnectionOptions { enable_tcp: false, ..Default::default() }),
            root_span: Some(error_span!(parent: None, "session", name)),
            disable_local_service_discovery: true,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_peers_are_introduced_by_a_third() {
    setup_test_logging();
    let seeded = create_default_random_dir_with_torrents(1, 4 * 1000 * 1000, Some("rqbit_holepunch"));
    let torrent = create_torrent(seeded.path(), Default::default(), &BlockingSpawner::new(1)).await.unwrap();
    let bytes = torrent.as_bytes().unwrap();

    let relay_addr: SocketAddr = (Ipv4Addr::LOCALHOST, 15201).into();
    let a_addr: SocketAddr = (Ipv4Addr::LOCALHOST, 15202).into();
    let b_addr: SocketAddr = (Ipv4Addr::LOCALHOST, 15203).into();

    // The relay has the whole torrent.
    let relay = session("relay", relay_addr.port(), seeded.path()).await;
    let relay_torrent = relay
        .add_torrent(
            AddTorrent::TorrentFileBytes(bytes.clone()),
            Some(AddTorrentOptions { overwrite: true, output_folder: Some(seeded.path().to_str().unwrap().to_owned()), ..Default::default() }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    until("the relay to be seeding", || relay_torrent.live().is_some()).await;

    // The other two know of the relay and of nobody else, and take their time downloading:
    // peers that have everything have nothing to say to each other and part.
    let slowly = LimitsConfig { download_bps: NonZeroU32::new(32 * 1024), upload_bps: None };
    let mut others: Vec<(Arc<Session>, Arc<ManagedTorrent>, tempfile::TempDir)> = Vec::new();
    for (name, addr) in [("a", a_addr), ("b", b_addr)] {
        let folder = tempfile::TempDir::with_prefix("rqbit_holepunch_peer").unwrap();
        let s = session(name, addr.port(), folder.path()).await;
        let t = s
            .add_torrent(
                AddTorrent::TorrentFileBytes(bytes.clone()),
                Some(AddTorrentOptions { initial_peers: Some(vec![relay_addr]), ratelimits: slowly, ..Default::default() }),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        others.push((s, t, folder));
    }
    let (a, b) = (others[0].1.clone(), others[1].1.clone());
    until("both to be talking to the relay", || {
        [&a, &b].iter().all(|t| t.live().is_some_and(|l| l.is_talking_to(relay_addr)))
    })
    .await;
    let (a, b, r) = (a.live().unwrap(), b.live().unwrap(), relay_torrent.live().unwrap());
    // (The relay tells nobody of peers that connected to it, so neither has heard of the other.)
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!a.is_talking_to(b_addr) && !b.is_talking_to(a_addr));

    // A cannot reach B (so it believes) and asks to be introduced.
    until("the relay to have said it does holepunch", || {
        a.ask_for_rendezvous(b_addr);
        a.holepunch_stats().asked.load(Ordering::Relaxed) == 1
    })
    .await;
    until("the two to be talking to each other", || a.is_talking_to(b_addr) && b.is_talking_to(a_addr)).await;

    // Each connected to the other at the relay's word, at the same moment: one of the two
    // connections was kept by both, and it stays.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(a.is_talking_to(b_addr) && b.is_talking_to(a_addr), "the connection did not last");
    let count = |s: &crate::torrent_state::live::holepunch::HolepunchStats| {
        [&s.asked, &s.told, &s.connected, &s.relayed].map(|n| n.load(Ordering::Relaxed))
    };
    // (Not "once", and not a alone: b hears of a from the relay as well, and when its own
    // attempt at a fails before the hole is there, it asks to be introduced too. The
    // relay introduces them each time it is asked.)
    let [asked, told, connected, relayed] = count(r.holepunch_stats());
    assert_eq!([asked, told, connected], [0, 0, 0], "the relay only introduces");
    let [a_asked, a_told, ..] = count(a.holepunch_stats());
    let [b_asked, b_told, ..] = count(b.holepunch_stats());
    assert!(a_asked >= 1, "a asked");
    assert!(a_told >= 1 && b_told >= 1, "both were told to connect ({a_told}, {b_told})");
    assert_eq!(relayed, a_asked + b_asked, "the relay introduced them as many times as it was asked");
    assert!(count(a.holepunch_stats())[2] + count(b.holepunch_stats())[2] >= 1, "nobody counted the connection");
}
