//! Ours: checking a torrent's files again when asked to ([`crate::Session::recheck`]).

use std::{
    io::{Seek, SeekFrom, Write},
    path::Path,
    sync::Arc,
    time::Duration,
};

use tokio::time::timeout;

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ManagedTorrent, Session, SessionOptions,
    TorrentStatsState, create_torrent, spawn_utils::BlockingSpawner,
    tests::test_util::setup_test_logging,
};

use super::test_util::create_default_random_dir_with_torrents;

const PIECE: u32 = 4096;
/// Each of the three files is so many pieces.
const FILE_PIECES: u32 = 16;
const FILE: usize = 16 * 4096;
const PIECES: u32 = 3 * FILE_PIECES;

/// A torrent of three files that are all there, seeding with nobody to seed to.
async fn seeding() -> anyhow::Result<(tempfile::TempDir, Arc<Session>, Arc<ManagedTorrent>)> {
    setup_test_logging();
    let files = create_default_random_dir_with_torrents(3, FILE, Some("test_e2e_recheck"));
    let torrent = create_torrent(
        files.path(),
        CreateTorrentOptions {
            piece_length: Some(PIECE),
            ..Default::default()
        },
        &BlockingSpawner::new(1),
    )
    .await?;
    let session = Session::new_with_opts(
        files.path().into(),
        SessionOptions {
            dht: None,
            persistence: None,
            listen: None,
            disable_local_service_discovery: true,
            ..Default::default()
        },
    )
    .await?;
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent.as_bytes()?),
            Some(AddTorrentOptions {
                output_folder: Some(files.path().to_str().unwrap().to_owned()),
                overwrite: true,
                ..Default::default()
            }),
        )
        .await?
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await?;
    assert!(handle.stats().finished);
    Ok((files, session, handle))
}

/// Writes over a few bytes of a file, where they are.
fn damage(file: &Path, at: u64) {
    let mut f = std::fs::OpenOptions::new().write(true).open(file).unwrap();
    f.seek(SeekFrom::Start(at)).unwrap();
    f.write_all(b"not what the torrent has here").unwrap();
}

async fn checked(handle: &Arc<ManagedTorrent>) -> anyhow::Result<()> {
    timeout(Duration::from_secs(20), handle.wait_until_initialized()).await?
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_was_asked_for() -> anyhow::Result<()> {
    let (files, session, handle) = seeding().await?;
    let pieces = PIECES;

    // The check a torrent gets when it is added: nothing was known, so nothing is lost.
    let first = handle.last_check().expect("the check of the files it was added over");
    assert!(!first.asked);
    assert_eq!((first.total_pieces, first.good_pieces, first.lost_pieces), (pieces, pieces, 0));

    // Nothing wrong: asked for, everything read, nothing lost, and it seeds again.
    session.recheck(&handle).await?;
    checked(&handle).await?;
    let clean = handle.last_check().unwrap();
    assert!(clean.asked);
    assert_eq!(clean.checked_bytes, 3 * FILE as u64);
    assert_eq!((clean.good_pieces, clean.lost_pieces, clean.found_pieces), (pieces, 0, 0));
    assert!(clean.lost_files.is_empty());
    assert!(handle.stats().finished);
    assert!(matches!(handle.stats().state, TorrentStatsState::Live));

    // One piece of the second file damaged, and the third file gone short by a piece and
    // a bit: the report names both files and what each lost.
    damage(&files.path().join("1.data"), 5 * PIECE as u64 + 17);
    let third = files.path().join("2.data");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&third)?
        .set_len(FILE as u64 - PIECE as u64 - 100)?;
    session.recheck(&handle).await?;
    checked(&handle).await?;
    let report = handle.last_check().unwrap();
    assert!(report.asked);
    assert_eq!(report.lost_pieces, 3);
    assert_eq!(report.lost_bytes, 3 * PIECE as u64);
    assert_eq!(report.good_pieces, pieces - 3);
    assert_eq!(report.lost_files, [(1, PIECE as u64), (2, 2 * PIECE as u64)]);
    let stats = handle.stats();
    assert!(!stats.finished);
    assert_eq!(stats.total_bytes - stats.progress_bytes, 3 * PIECE as u64);
    // It was running, so it runs: looking for peers to fetch the three pieces from.
    assert!(matches!(stats.state, TorrentStatsState::Live));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_torrent_is_checked_and_stays_paused() -> anyhow::Result<()> {
    let (files, session, handle) = seeding().await?;
    session.pause(&handle).await?;
    let first = files.path().join("0.data");
    let whole = std::fs::read(&first)?;
    damage(&first, 0);

    session.recheck(&handle).await?;
    assert!(handle.is_paused());
    checked(&handle).await?;
    let report = handle.last_check().unwrap();
    assert_eq!((report.lost_pieces, report.lost_files.clone()), (1, vec![(0, PIECE as u64)]));
    assert!(handle.is_paused());
    assert!(matches!(handle.stats().state, TorrentStatsState::Paused));
    assert!(!handle.stats().finished);

    // Put right by hand, and found so: nothing lost this time, and the piece is back.
    std::fs::write(&first, whole)?;
    session.recheck(&handle).await?;
    checked(&handle).await?;
    let again = handle.last_check().unwrap();
    assert_eq!((again.lost_pieces, again.found_pieces, again.found_bytes), (0, 1, PIECE as u64));
    assert!(handle.stats().finished);
    assert!(handle.is_paused());

    // A second check asked for while one runs is refused, not queued.
    session.recheck(&handle).await?;
    let second = session.recheck(&handle).await;
    checked(&handle).await?;
    if let Err(e) = second {
        assert!(format!("{e:#}").contains("checked already"), "{e:#}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_paused_goes_on_from_where_it_stopped() -> anyhow::Result<()> {
    let (files, session, handle) = seeding().await?;
    damage(&files.path().join("2.data"), 9 * PIECE as u64);

    session.recheck(&handle).await?;
    // Paused at once: before it began, somewhere in it, or after it ended. In every case
    // starting the torrent ends with the whole of it checked once.
    session.pause(&handle).await?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    if let TorrentStatsState::Initializing { paused, running } = handle.stats().state {
        assert!(paused && !running);
    }
    session.unpause(&handle).await?;
    checked(&handle).await?;
    let report = handle.last_check().unwrap();
    assert!(report.asked);
    assert_eq!(report.lost_files, [(2, PIECE as u64)]);
    assert_eq!(report.good_pieces, PIECES - 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_torrent_started_while_it_is_checked() -> anyhow::Result<()> {
    let (_files, session, handle) = seeding().await?;
    session.pause(&handle).await?;
    session.recheck(&handle).await?;
    // Started while the check runs (or just after): either way it ends up running.
    session.unpause(&handle).await?;
    checked(&handle).await?;
    assert!(!handle.is_paused());
    timeout(Duration::from_secs(5), async {
        while !matches!(handle.stats().state, TorrentStatsState::Live) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}
