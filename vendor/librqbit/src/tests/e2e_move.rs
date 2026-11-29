//! Ours: moving a torrent's files to another folder ([`crate::Session::move_files`]).

use std::{sync::Arc, time::Duration};

use tokio::time::timeout;

use crate::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ManagedTorrent, MoveProgress, Session, SessionOptions,
    SessionPersistenceConfig, TorrentStatsState, create_torrent,
    spawn_utils::BlockingSpawner,
    tests::test_util::{create_default_random_dir_with_torrents, setup_test_logging},
};

const FILE: usize = 16 * 4096;

async fn session(folder: &std::path::Path, state: Option<&std::path::Path>) -> anyhow::Result<Arc<Session>> {
    Session::new_with_opts(
        folder.into(),
        SessionOptions {
            dht: None,
            persistence: state.map(|folder| SessionPersistenceConfig::Json { folder: Some(folder.to_owned()) }),
            fastresume: state.is_some(),
            listen: None,
            disable_local_service_discovery: true,
            ..Default::default()
        },
    )
    .await
}

fn progress() -> Arc<MoveProgress> {
    Arc::new(MoveProgress::default())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_goes_on_where_its_files_were_moved_to() -> anyhow::Result<()> {
    setup_test_logging();
    let files = create_default_random_dir_with_torrents(3, FILE, Some("test_e2e_move"));
    let torrent = create_torrent(
        files.path(),
        CreateTorrentOptions { piece_length: Some(4096), ..Default::default() },
        &BlockingSpawner::new(1),
    )
    .await?;
    let bytes = torrent.as_bytes()?;
    let state = tempfile::tempdir()?;
    let elsewhere = tempfile::tempdir()?;
    let (first, second) = (elsewhere.path().join("first"), elsewhere.path().join("second/deeper"));

    let s = session(files.path(), Some(state.path())).await?;
    let handle: Arc<ManagedTorrent> = s
        .add_torrent(
            AddTorrent::from_bytes(bytes),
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
    let checked = handle.last_check().unwrap().finished;

    // Running: stopped for the move, moved, and running again, with nothing read anew.
    let p = progress();
    let report = s.move_files(&handle, first.clone(), false, false, p.clone()).await?;
    assert_eq!((report.moved_files, report.moved_bytes, report.found_files), (3, 3 * FILE as u64, 0));
    assert_eq!(p.moved_bytes.load(std::sync::atomic::Ordering::Relaxed), 3 * FILE as u64);
    assert_eq!(handle.output_folder(), first);
    for name in ["0.data", "1.data", "2.data"] {
        assert_eq!(std::fs::metadata(first.join(name))?.len(), FILE as u64);
        assert!(!files.path().join(name).exists(), "{name} is still at the old place");
    }
    assert!(matches!(handle.stats().state, TorrentStatsState::Live), "{:?}", handle.stats().state);
    assert!(handle.stats().finished && !handle.is_moving());
    assert_eq!(handle.last_check().unwrap().finished, checked, "the files were not checked again");

    // And what it has there is what it says it has: checked now, all of it is good.
    s.recheck(&handle).await?;
    timeout(Duration::from_secs(20), handle.wait_until_initialized()).await??;
    let report = handle.last_check().unwrap();
    assert_eq!((report.good_pieces, report.lost_pieces), (report.total_pieces, 0));

    // Stopped: moved, and still stopped. The folder it was in was its own: it is removed.
    s.pause(&handle).await?;
    let report = s.move_files(&handle, second.clone(), true, false, progress()).await?;
    assert_eq!(report.moved_files, 3);
    assert!(handle.is_paused());
    assert!(!first.exists() && second.join("2.data").exists());

    // Where a file of its name is there already, nothing is moved and it stays as it was.
    let taken = elsewhere.path().join("taken");
    std::fs::create_dir_all(&taken)?;
    std::fs::write(taken.join("1.data"), b"somebody's")?;
    let err = s.move_files(&handle, taken.clone(), true, false, progress()).await.unwrap_err();
    assert!(format!("{err:#}").contains("is there already"), "{err:#}");
    assert_eq!(handle.output_folder(), second);
    assert!(second.join("0.data").exists() && !taken.join("0.data").exists());
    // Its files are open again where they were: it starts, whole.
    s.unpause(&handle).await?;
    assert!(matches!(handle.stats().state, TorrentStatsState::Live));
    assert!(handle.stats().finished);

    // A file of its is moved by hand, and the torrent then moved to where that file is.
    // Whose the file there is nobody has said: nothing is moved, nothing is made anew
    // at the old place, and the error says how many such files there are.
    s.pause(&handle).await?;
    let by_hand = elsewhere.path().join("by hand");
    std::fs::create_dir_all(&by_hand)?;
    std::fs::rename(second.join("1.data"), by_hand.join("1.data"))?;
    let err = s.move_files(&handle, by_hand.clone(), true, false, progress()).await.unwrap_err();
    assert_eq!(err.downcast_ref::<crate::FoundFiles>(), Some(&crate::FoundFiles(1)), "{err:#}");
    assert_eq!(handle.output_folder(), second);
    assert!(!second.join("1.data").exists() && !by_hand.join("0.data").exists());
    // Said to be the torrent's: it is taken, the others are moved to it, and checked it
    // is found to be what the torrent has there.
    let report = s.move_files(&handle, by_hand.clone(), true, true, progress()).await?;
    assert_eq!((report.found_files, report.moved_files), (1, 2));
    assert_eq!(handle.output_folder(), by_hand);
    s.recheck(&handle).await?;
    timeout(Duration::from_secs(20), handle.wait_until_initialized()).await??;
    let report = handle.last_check().unwrap();
    assert_eq!((report.good_pieces, report.lost_pieces), (report.total_pieces, 0));
    s.unpause(&handle).await?;

    // While its files are being checked a torrent is not moved.
    s.recheck(&handle).await?;
    if matches!(handle.stats().state, TorrentStatsState::Initializing { .. }) {
        let err = s.move_files(&handle, first.clone(), true, false, progress()).await;
        // (The check of so little may have ended in between; then the move went through.)
        if let Err(err) = err {
            assert!(format!("{err:#}").contains("being checked"), "{err:#}");
        }
    }
    timeout(Duration::from_secs(20), handle.wait_until_initialized()).await??;
    let folder = handle.output_folder();

    // The next time the program starts, the torrent is where its files are.
    drop(handle);
    s.stop().await;
    drop(s);
    let s = session(files.path(), Some(state.path())).await?;
    let handle = s.with_torrents(|t| t.map(|(_, h)| h.clone()).next()).expect("the torrent, put back");
    timeout(Duration::from_secs(20), handle.wait_until_initialized()).await??;
    assert_eq!(handle.output_folder(), folder);
    assert!(handle.stats().finished);
    Ok(())
}
