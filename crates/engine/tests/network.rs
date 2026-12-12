//! The engine against the real network: a public, freely licensed torrent (Blender's "Sintel").
//! Ignored by default, since it needs the internet and peers who have the torrent:
//!
//!     cargo test -p torrent-engine --test network -- --ignored

use std::{path::PathBuf, time::Duration};

use torrent_engine::{AddOptions, AddSource, Engine, Paths, Priority, TorrentState};

const SINTEL: &str = "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel\
    &tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce&tr=udp%3A%2F%2Fexplodie.org%3A6969";
const SINTEL_ID: &str = "08ada5a7a6183aae1e09d831df6748d566095a10";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("torrent-engine-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..240 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the internet"]
async fn a_torrent_from_magnet_link_to_removal() {
    let state = scratch("state");
    let downloads = scratch("downloads");
    let elsewhere = scratch("elsewhere");
    let engine = Engine::start(Paths { state: state.clone(), default_downloads: downloads.clone() }).await.unwrap();

    // Looking at it: the description comes from peers.
    let preview = engine.preview(AddSource::Link(SINTEL.into())).await.unwrap();
    assert_eq!(preview.id, SINTEL_ID);
    assert_eq!(preview.name, "Sintel");
    assert_eq!(preview.files.len(), 11);
    assert_eq!(preview.output_folder, downloads.join("Sintel").to_string_lossy());
    let film = preview.files.iter().find(|f| f.path == "Sintel.mp4").unwrap().index;
    let subtitles = preview.files.iter().find(|f| f.path == "Sintel.ru.srt").unwrap().index;
    assert_eq!(preview.play_file, Some(film));
    assert!(engine.snapshot().torrents.is_empty(), "a preview adds nothing");

    // Adding it: one small file, into a folder other than the default one, without starting.
    // A file of the torrent's name is in the folder already, and it is not the torrent's:
    // the torrent is not added over it until that is asked for.
    let somebodys = elsewhere.join("Sintel").join("poster.jpg");
    std::fs::create_dir_all(somebodys.parent().unwrap()).unwrap();
    std::fs::write(&somebodys, b"somebody's own picture").unwrap();
    let folder = Some(elsewhere.to_string_lossy().into_owned());
    let poster = preview.files.iter().find(|f| f.path == "poster.jpg").unwrap().index;
    assert!(preview.existing_files.is_empty(), "nothing of it is in the default folder");
    assert_eq!(engine.existing_files(&preview.id, folder.as_deref()).unwrap(), vec![poster]);
    let options = AddOptions { folder: folder.clone(), only_files: Some(vec![subtitles]), paused: true, over_existing: false, in_order: false, ..Default::default() };
    let refused = engine.add(AddSource::Previewed(preview.id.clone()), options).await.unwrap_err();
    assert!(format!("{refused:#}").contains("already in"), "{refused:#}");
    assert_eq!(std::fs::read(&somebodys).unwrap(), b"somebody's own picture");
    assert!(engine.snapshot().torrents.is_empty(), "a refusal adds nothing");
    std::fs::remove_file(&somebodys).unwrap();

    let options = AddOptions { folder, only_files: Some(vec![subtitles]), paused: true, over_existing: false, in_order: false, ..Default::default() };
    let added = engine.add(AddSource::Previewed(preview.id.clone()), options).await.unwrap();
    assert_eq!((added.id.as_str(), added.already_present), (SINTEL_ID, false));
    // It checks the folder for files of an earlier download first, then waits to be started.
    until("the check of existing files", || engine.snapshot().torrents[0].state == TorrentState::Paused).await;
    let row = engine.snapshot().torrents.into_iter().next().unwrap();
    assert_eq!(row.output_folder, elsewhere.join("Sintel").to_string_lossy());
    // The pieces the subtitles lie in, not the 129 MB of the whole torrent.
    assert!(row.total_bytes < 1_000_000, "only the subtitles are asked for: {}", row.total_bytes);

    // Running it.
    engine.resume(SINTEL_ID).await.unwrap();
    until("the subtitles to arrive", || engine.snapshot().torrents[0].state == TorrentState::Seeding).await;
    let on_disk = elsewhere.join("Sintel").join("Sintel.ru.srt");
    assert!(on_disk.metadata().unwrap().len() > 1000);
    let details = engine.details(SINTEL_ID).await.unwrap();
    assert_eq!(details.files.iter().filter(|f| f.included).map(|f| f.index).collect::<Vec<_>>(), vec![subtitles]);
    assert!(details.files[subtitles].progress_bytes == details.files[subtitles].length);
    assert!(!details.trackers.is_empty());
    assert!(!details.pieces.is_empty() && details.pieces.contains(&0), "most of the map is still dark");

    // Asking for more: the torrent goes back to downloading.
    let poster = details.files.iter().find(|f| f.path == "poster.jpg").unwrap().index;
    engine.set_files(SINTEL_ID, vec![subtitles, poster]).await.unwrap();
    let arrived = async {
        loop {
            let d = engine.details(SINTEL_ID).await.unwrap();
            if d.files[poster].progress_bytes == d.files[poster].length {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(120), arrived).await.expect("waited too long for the poster to arrive");

    // A file nobody asked to download is not read: the apps offer to play only those chosen,
    // leaving one out meaning "do not fetch this".
    assert!(engine.open_stream(SINTEL_ID, film).await.is_err(), "a file that is not chosen is not read");
    // Chosen, it is: the address answers, and reading the film's first bytes makes the engine
    // fetch them before the rest.
    engine.set_files(SINTEL_ID, vec![subtitles, poster, film]).await.unwrap();
    let url = engine.stream_url(SINTEL_ID, film).unwrap().unwrap();
    assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/Sintel.mp4"), "{url}");
    let (mut stream, len) = engine.open_stream(SINTEL_ID, film).await.unwrap();
    assert_eq!(len, 129_241_752);
    let mut head = [0u8; 12];
    tokio::time::timeout(Duration::from_secs(60), tokio::io::AsyncReadExt::read_exact(&mut stream, &mut head))
        .await
        .expect("the film's first piece within a minute")
        .unwrap();
    assert_eq!(&head[4..8], b"ftyp", "an MP4 starts with its type box");
    drop(stream);

    // How it is to be treated: a limit of its own, a priority, a file to fetch before the rest.
    engine.set_torrent_limits(SINTEL_ID, Some(256 * 1024), None).unwrap();
    engine.set_priority(SINTEL_ID, Priority::High).unwrap();
    engine.set_file_priority(SINTEL_ID, &[film], Priority::High).await.unwrap();
    assert!(engine.set_file_priority(SINTEL_ID, &[999], Priority::High).await.is_err(), "no such file");
    let row = engine.snapshot().torrents.into_iter().next().unwrap();
    assert_eq!((row.priority, row.download_limit, row.upload_limit), (Priority::High, Some(256 * 1024), None));
    assert_eq!(engine.details(SINTEL_ID).await.unwrap().files[film].priority, Priority::High);

    // Stopping and starting.
    engine.pause(SINTEL_ID).await.unwrap();
    assert!(matches!(engine.snapshot().torrents[0].state, TorrentState::Paused | TorrentState::Completed));
    engine.pause(SINTEL_ID).await.unwrap();

    // A second engine start finds the torrent where it was left.
    engine.shutdown().await;
    drop(engine);
    let engine = Engine::start(Paths { state, default_downloads: downloads }).await.unwrap();
    let row = engine.snapshot().torrents.into_iter().next().expect("the torrent after a restart");
    assert_eq!(row.id, SINTEL_ID);
    assert_eq!(row.output_folder, elsewhere.join("Sintel").to_string_lossy());
    // And treats it as it was told to.
    assert_eq!((row.priority, row.download_limit), (Priority::High, Some(256 * 1024)));
    assert_eq!(engine.details(SINTEL_ID).await.unwrap().files[film].priority, Priority::High);

    // With one download at a time and nothing ahead of it, it runs; it waits when there
    // is no place at all... which no setting says, so: one place, and it has it.
    let mut settings = engine.settings();
    settings.active_downloads = Some(1);
    engine.update_settings(settings).unwrap();
    until("the files to be looked over after the restart", || engine.snapshot().torrents[0].state != TorrentState::Checking).await;
    engine.set_files(SINTEL_ID, vec![subtitles, poster, film]).await.unwrap();
    engine.resume(SINTEL_ID).await.unwrap();
    until("the only torrent to take the only place", || engine.snapshot().torrents[0].state == TorrentState::Downloading).await;

    // Adding what is there already says so.
    let again = engine.preview(AddSource::Link(SINTEL_ID.into())).await.unwrap_err();
    assert!(format!("{again:#}").contains("already in the list"), "{again:#}");

    // Removing it with its files.
    engine.remove(SINTEL_ID, true).await.unwrap();
    assert!(engine.snapshot().torrents.is_empty());
    assert!(!on_disk.exists(), "the files went with it");
    assert!(engine.details(SINTEL_ID).await.is_err());
    engine.shutdown().await;
}
