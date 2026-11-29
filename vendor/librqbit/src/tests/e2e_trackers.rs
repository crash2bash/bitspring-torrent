//! Ours: a torrent's trackers as something that can be looked at, added to and asked
//! ([`crate::ManagedTorrent::trackers`], [`crate::Session::add_trackers`]).

use std::{
    collections::BTreeSet,
    net::Ipv4Addr,
    sync::Arc,
    time::Duration,
};

use parking_lot::Mutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use tracing::error_span;

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ListenerMode, Session, SessionOptions, TrackerState,
    create_torrent,
    listen::ListenerOptions,
    spawn_utils::BlockingSpawner,
    tests::test_util::{create_default_random_dir_with_torrents, setup_test_logging},
};

/// What a tracker was told: by the peer on which port, and of what.
type Told = Arc<Mutex<Vec<(u16, String)>>>;

/// A tracker on this machine. It gives each peer that asks the others it has heard of.
async fn tracker() -> (url::Url, Told) {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}/announce", listener.local_addr().unwrap()).parse().unwrap();
    let told: Told = Default::default();
    tokio::spawn({
        let told = told.clone();
        async move {
            let mut peers = BTreeSet::new();
            loop {
                let (mut conn, _) = listener.accept().await.unwrap();
                let mut asked = Vec::new();
                while !asked.ends_with(b"\r\n\r\n") {
                    let mut byte = [0u8];
                    if conn.read_exact(&mut byte).await.is_err() {
                        break;
                    }
                    asked.push(byte[0]);
                }
                let asked = String::from_utf8_lossy(&asked).into_owned();
                let field = |name: &str| {
                    asked
                        .split(['?', '&', ' '])
                        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
                        .unwrap_or_default()
                        .to_owned()
                };
                let port: u16 = field("port").parse().unwrap_or_default();
                let event = field("event");
                let mut body = b"d8:intervali1800e5:peers".to_vec();
                let others: Vec<u16> = peers.iter().copied().filter(|p| *p != port).collect();
                body.extend(format!("{}:", others.len() * 6).bytes());
                for other in others {
                    body.extend([127, 0, 0, 1]);
                    body.extend(other.to_be_bytes());
                }
                body.push(b'e');
                if event == "stopped" {
                    peers.remove(&port);
                } else {
                    peers.insert(port);
                }
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = conn.write_all(head.as_bytes()).await;
                let _ = conn.write_all(&body).await;
                let _ = conn.shutdown().await;
                told.lock().push((port, event));
            }
        }
    });
    (url, told)
}

/// `listen`: the port to take peers on, and to tell trackers of.
async fn session(name: &'static str, folder: &std::path::Path, listen: Option<u16>) -> Arc<Session> {
    Session::new_with_opts(
        folder.to_owned(),
        SessionOptions {
            dht: None,
            persistence: None,
            listen: listen.map(|port| ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: (Ipv4Addr::LOCALHOST, port).into(),
                // (A port on this machine is not one a session tells of by itself.)
                announce_port: Some(port),
                ..Default::default()
            }),
            root_span: Some(error_span!(parent: None, "session", name)),
            disable_local_service_discovery: true,
            // The tracker is on this machine.
            local_trackers: true,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn until(what: &str, mut is: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if is() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("did not come to: {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tracker_added_to_a_torrent_that_finds_nobody() -> anyhow::Result<()> {
    setup_test_logging();
    let (url, told) = tracker().await;
    let said = |port: u16, event: &str| told.lock().iter().any(|(p, e)| *p == port && e == event);

    let files = create_default_random_dir_with_torrents(2, 256 * 1024, Some("test_e2e_trackers"));
    let torrent = create_torrent(
        files.path(),
        CreateTorrentOptions { piece_length: Some(16384), ..Default::default() },
        &BlockingSpawner::new(1),
    )
    .await?;
    let bytes = torrent.as_bytes()?;

    // One has the torrent and is known to the tracker.
    let seeder_port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
    let seeder = session("seeder", files.path(), Some(seeder_port)).await;
    let seeding = seeder
        .add_torrent(
            AddTorrent::from_bytes(bytes.clone()),
            Some(AddTorrentOptions {
                output_folder: Some(files.path().to_str().unwrap().to_owned()),
                overwrite: true,
                trackers: Some(vec![url.to_string()]),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    seeding.wait_until_initialized().await?;
    until("the seeder known to the tracker", || said(seeder_port, "started")).await;
    until("the answer written down", || seeding.trackers()[0].state == TrackerState::Working).await;
    let row = seeding.trackers().remove(0);
    assert_eq!((row.url.clone(), row.peers), (url.clone(), Some(0)));
    assert!(row.next_in.is_some_and(|n| n > Duration::from_secs(1700)), "{row:?}");

    // The other has the torrent's file and no way to find anybody.
    let folder = tempfile::tempdir()?;
    let downloader = session("downloader", folder.path(), None).await;
    let downloading = downloader
        .add_torrent(
            AddTorrent::from_bytes(bytes),
            Some(AddTorrentOptions {
                output_folder: Some(folder.path().to_str().unwrap().to_owned()),
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    downloading.wait_until_initialized().await?;
    assert!(downloading.trackers().is_empty());
    assert_eq!(downloading.announce(None), 0);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(downloading.stats().progress_bytes, 0);

    // Given the tracker while it runs, it asks at once, is told of the seeder, and
    // downloads; the tracker hears that it has completed without waiting to be asked.
    assert_eq!(downloader.add_trackers(&downloading, vec![url.clone()]).await, 1);
    assert_eq!(downloader.add_trackers(&downloading, vec![url.clone()]).await, 0);
    timeout(Duration::from_secs(30), downloading.wait_until_completed()).await??;
    // (It does not listen: it tells the tracker the port a session without one says.)
    let downloader_port = told.lock().iter().map(|(p, _)| *p).find(|p| *p != seeder_port).unwrap();
    assert!(said(downloader_port, "started"));
    until("the tracker told of the end", || said(downloader_port, "completed")).await;
    assert_eq!(told.lock().iter().filter(|(_, e)| e == "completed").count(), 1);
    let row = downloading.trackers().remove(0);
    assert_eq!((row.state, row.peers), (TrackerState::Working, Some(1)), "{row:?}");

    // Asked by hand, it will be asked: when the tracker's minute is over.
    until("the last answer written down", || downloading.trackers()[0].next_in.is_some_and(|n| n > Duration::from_secs(1700))).await;
    assert_eq!(downloading.announce(None), 1);
    assert!(downloading.trackers()[0].next_in.unwrap() <= Duration::from_secs(60));

    // The seeder stops: the tracker is told so. It starts again: told so, anew.
    seeder.pause(&seeding).await?;
    until("the tracker told the seeder stopped", || said(seeder_port, "stopped")).await;
    assert_eq!(seeding.trackers()[0].state, TrackerState::Idle);
    let before = told.lock().iter().filter(|t| **t == (seeder_port, "started".to_owned())).count();
    seeder.unpause(&seeding).await?;
    until("the tracker told the seeder is back", || {
        told.lock().iter().filter(|t| **t == (seeder_port, "started".to_owned())).count() > before
    })
    .await;
    // It was whole from the start: it has completed nothing.
    assert!(!said(seeder_port, "completed"));

    // Taken off, the tracker is gone from the list and is asked no more.
    assert_eq!(downloader.remove_trackers(&downloading, &[url.clone()]).await, 1);
    assert!(downloading.trackers().is_empty());
    assert_eq!(downloading.announce(None), 0);
    Ok(())
}
