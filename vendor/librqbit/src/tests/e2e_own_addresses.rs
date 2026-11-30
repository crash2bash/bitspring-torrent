//! Ours: a session does not connect to itself (own_addresses.rs).

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tracing::error_span;

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ListenerMode, Session, SessionOptions,
    api::TorrentIdOrHash, create_torrent, listen::ListenerOptions, spawn_utils::BlockingSpawner,
    tests::test_util::{create_default_random_dir_with_torrents, setup_test_logging},
    torrent_state::live::peer::stats::snapshot::{PeerStatsFilter, PeerStatsFilterState},
};

/// A port on this machine that passes every connection on to `to`, as a router passes a
/// connection from outside to the machine its port is forwarded to: the session cannot
/// tell from the address that it is its own. Counts the connections.
async fn relay(to: SocketAddr) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let at = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    tokio::spawn({
        let count = count.clone();
        async move {
            loop {
                let (mut from, _) = listener.accept().await.unwrap();
                count.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    if let Ok(mut to) = tokio::net::TcpStream::connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
                    }
                });
            }
        }
    });
    (at, count)
}

async fn until(what: &str, mut is: impl FnMut() -> bool) {
    for _ in 0..500 {
        if is() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("did not come to: {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_does_not_connect_to_itself() -> anyhow::Result<()> {
    setup_test_logging();
    let files = create_default_random_dir_with_torrents(1, 64 * 1024, Some("test_e2e_own_addresses"));
    let torrent = create_torrent(
        files.path(),
        CreateTorrentOptions { piece_length: Some(16384), ..Default::default() },
        &BlockingSpawner::new(1),
    )
    .await?;

    let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
    let folder = tempfile::tempdir()?;
    let session = Session::new_with_opts(
        folder.path().to_owned(),
        SessionOptions {
            dht: None,
            persistence: None,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (Ipv4Addr::LOCALHOST, port).into(),
                announce_port: Some(port),
                ..Default::default()
            }),
            root_span: Some(error_span!(parent: None, "session", name = "itself")),
            disable_local_service_discovery: true,
            ..Default::default()
        },
    )
    .await?;

    // Two peers that are both this session: at its own address and port, and behind a
    // port that leads to it.
    let own = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let (relayed, connections) = relay(own).await;
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent.as_bytes()?),
            Some(AddTorrentOptions {
                output_folder: Some(folder.path().to_str().unwrap().to_owned()),
                initial_peers: Some(vec![own, relayed]),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await?;
    let state = |addr: SocketAddr| {
        let live = handle.live()?;
        let snapshot = live.per_peer_stats_snapshot(PeerStatsFilter { state: PeerStatsFilterState::All });
        snapshot.peers.get(&addr.to_string()).map(|p| p.state)
    };

    // The one at our own port is never connected to.
    until("our own address passed over", || session.peers_passed_over_as_own() == 1).await;
    assert_eq!(state(own), Some("not needed"));

    // The other is connected to once: the session that is reached answers with its
    // handshake, the address is known for ours from then on, and is not tried again.
    until("the relayed address known for ours", || {
        session.own_addresses().iter().any(|a| a.ip == Ipv4Addr::LOCALHOST && a.itself)
    })
    .await;
    until("the relayed peer let go", || state(relayed) == Some("not needed")).await;
    assert_eq!(connections.load(Ordering::Relaxed), 1);

    // Nor is it connected to when another torrent comes across it.
    let other = create_default_random_dir_with_torrents(1, 64 * 1024, Some("test_e2e_own_addresses_2"));
    let other = create_torrent(
        other.path(),
        CreateTorrentOptions { piece_length: Some(16384), ..Default::default() },
        &BlockingSpawner::new(1),
    )
    .await?;
    let second = session
        .add_torrent(
            AddTorrent::from_bytes(other.as_bytes()?),
            Some(AddTorrentOptions {
                output_folder: Some(folder.path().join("2").to_str().unwrap().to_owned()),
                initial_peers: Some(vec![relayed]),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    second.wait_until_initialized().await?;
    until("the relayed address passed over", || session.peers_passed_over_as_own() == 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(connections.load(Ordering::Relaxed), 1);

    session.delete(TorrentIdOrHash::Id(handle.id()), false).await?;
    session.delete(TorrentIdOrHash::Id(second.id()), false).await?;
    Ok(())
}
