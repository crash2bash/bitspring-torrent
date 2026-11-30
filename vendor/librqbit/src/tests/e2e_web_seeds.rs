//! Ours: a torrent downloaded from web seeds (BEP 19), with no peer anywhere
//! ([`crate::ManagedTorrent::web_seeds`], [`crate::Session::add_web_seeds`]).

use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ManagedTorrent, Session, SessionOptions,
    SessionPersistenceConfig, WebSeedRow, WebSeedState, create_torrent,
    spawn_utils::BlockingSpawner,
    tests::test_util::{create_default_random_dir_with_torrents, setup_test_logging},
};

const FILE: usize = 16 * 4096;

/// A web server on this machine with the folder `root` in it, four times over:
/// under `/pub/` as it should be; under `/whole/` by a server that knows nothing of
/// parts of files and sends the whole one; under `/gone/` not there; and under `/bad/`
/// with every byte a zero.
async fn web_server(root: PathBuf) -> url::Url {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap()).parse().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut conn, _) = listener.accept().await.unwrap();
            let root = root.clone();
            tokio::spawn(async move {
                let mut asked = Vec::new();
                while !asked.ends_with(b"\r\n\r\n") {
                    let mut byte = [0u8];
                    if conn.read_exact(&mut byte).await.is_err() {
                        return;
                    }
                    asked.push(byte[0]);
                }
                let asked = String::from_utf8_lossy(&asked).to_lowercase();
                let path = asked.split(' ').nth(1).unwrap_or_default().to_owned();
                let range = asked.lines().find_map(|l| l.strip_prefix("range: bytes=")).and_then(|r| {
                    let (from, to) = r.trim().split_once('-')?;
                    Some((from.parse::<usize>().ok()?, to.parse::<usize>().ok()?))
                });
                let (kind, file) = path.trim_start_matches('/').split_once('/').unwrap_or_default();
                let answer = match (kind, std::fs::read(root.join(file)), range) {
                    ("gone", ..) | (_, Err(_), _) => (404, "Not Found", Vec::new()),
                    ("whole", Ok(all), _) | (_, Ok(all), None) => (200, "OK", all),
                    (kind, Ok(all), Some((from, to))) if to < all.len() => {
                        let mut part = all[from..=to].to_vec();
                        if kind == "bad" {
                            part.fill(0);
                        }
                        (206, "Partial Content", part)
                    }
                    _ => (416, "Range Not Satisfiable", Vec::new()),
                };
                let head = format!("HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", answer.0, answer.1, answer.2.len());
                let _ = conn.write_all(head.as_bytes()).await;
                let _ = conn.write_all(&answer.2).await;
                let _ = conn.shutdown().await;
            });
        }
    });
    url
}

/// A session that knows no peers and looks for none.
async fn session(folder: &Path, state: Option<&Path>, local: bool) -> anyhow::Result<Arc<Session>> {
    Session::new_with_opts(
        folder.into(),
        SessionOptions {
            dht: None,
            persistence: state.map(|folder| SessionPersistenceConfig::Json { folder: Some(folder.to_owned()) }),
            fastresume: state.is_some(),
            listen: None,
            disable_local_service_discovery: true,
            // The web server of this test is on this machine.
            local_trackers: local,
            ..Default::default()
        },
    )
    .await
}

fn row(handle: &ManagedTorrent, url: &url::Url) -> WebSeedRow {
    handle.web_seeds().into_iter().find(|r| r.url == *url).expect("the web seed is on the list")
}

/// Waits for what is said of a web seed to be so.
async fn until(handle: &ManagedTorrent, url: &url::Url, what: &str, is_so: impl Fn(&WebSeedRow) -> bool) {
    for _ in 0..600 {
        if is_so(&row(handle, url)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}: {:?}", row(handle, url));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_from_web_seeds_alone() -> anyhow::Result<()> {
    setup_test_logging();
    let files = create_default_random_dir_with_torrents(3, FILE, Some("test_e2e_web_seeds"));
    let torrent = create_torrent(
        files.path(),
        CreateTorrentOptions { piece_length: Some(4096), ..Default::default() },
        &BlockingSpawner::new(1),
    )
    .await?;
    let bytes = torrent.as_bytes()?;
    let name = files.path().file_name().unwrap().to_str().unwrap().to_owned();

    let web = web_server(files.path().parent().unwrap().to_owned()).await;
    let (good, whole, gone, bad) = (web.join("pub/")?, web.join("whole/")?, web.join("gone/")?, web.join("bad/")?);

    let (state, downloads) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let s = session(downloads.path(), Some(state.path()), true).await?;
    let handle = s
        .add_torrent(
            AddTorrent::from_bytes(bytes.clone()),
            Some(AddTorrentOptions { web_seeds: Some(vec![bad.to_string()]), overwrite: true, ..Default::default() }),
        )
        .await?
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await?;

    // A web seed that gives other bytes than the torrent's: three pieces of it, each
    // found out by its hash, and it is asked no more. Nothing of it is kept.
    until(&handle, &bad, "the one that gives other data is found out", |r| r.state == WebSeedState::Failed).await;
    assert!(row(&handle, &bad).message.unwrap().contains("not what the torrent has"));
    assert_eq!((row(&handle, &bad).pieces, handle.stats().progress_bytes), (0, 0));

    // The others are added while the torrent runs. One has the files, and the torrent
    // comes from it whole, with no peer anywhere.
    assert_eq!(s.add_web_seeds(&handle, vec![gone.clone(), whole.clone(), good.clone(), good.clone()]).await, 3);
    tokio::time::timeout(Duration::from_secs(30), handle.wait_until_completed()).await??;
    for file in ["0.data", "1.data", "2.data"] {
        assert_eq!(std::fs::read(downloads.path().join(&name).join(file))?, std::fs::read(files.path().join(file))?, "{file}");
    }
    let total = 3 * FILE as u64;
    let given = row(&handle, &good);
    assert_eq!((given.pieces, given.downloaded_bytes, given.message), (total / 4096, total, None));
    // With nothing left to ask it for, it is idle.
    until(&handle, &good, "the one that gave everything is idle", |r| r.state == WebSeedState::Idle).await;

    // The one where the files are not says so, in the server's words.
    let missing = row(&handle, &gone);
    assert_eq!(missing.state, WebSeedState::Failed);
    assert!(missing.message.as_deref().unwrap().contains("404"), "{missing:?}");
    // The one whose server sends a whole file when asked for a part of it is of no use.
    assert_eq!(row(&handle, &whole).state, WebSeedState::Unsupported);

    // The list is the torrent's own, saved with it: taken from, and there the next time.
    assert_eq!(s.remove_web_seeds(&handle, &[whole.clone()]).await, 1);
    drop(handle);
    s.stop().await;
    drop(s);
    let s = session(downloads.path(), Some(state.path()), true).await?;
    let handle = s.with_torrents(|t| t.map(|(_, h)| h.clone()).next()).expect("the torrent, put back");
    let urls: Vec<url::Url> = handle.web_seeds().into_iter().map(|r| r.url).collect();
    assert_eq!(urls, vec![bad, gone, good.clone()]);
    drop(handle);
    s.stop().await;

    // A session that was not told that servers on this machine are meant asks none
    // there, whatever a torrent names: nothing is downloaded, and the row says why.
    let elsewhere = tempfile::tempdir()?;
    let s = session(elsewhere.path(), None, false).await?;
    let handle = s
        .add_torrent(AddTorrent::from_bytes(bytes), Some(AddTorrentOptions { web_seeds: Some(vec![good.to_string()]), overwrite: true, ..Default::default() }))
        .await?
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await?;
    until(&handle, &good, "one on this machine is not asked", |r| r.state == WebSeedState::Refused).await;
    assert_eq!(handle.stats().progress_bytes, 0);
    Ok(())
}
