//! The app's backend: the engine, and the commands the interface calls on it.

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod background;
mod incoming;
#[cfg(desktop)]
mod player;
mod speed;

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, RunEvent, State};
use tauri_plugin_fs::{FilePath, FsExt};
use torrent_engine::{AddOptions, AddOutcome, AddSource, Engine, Paths, Preview, Priority, SeedRule, Settings, Snapshot, TorrentDetails};

/// The engine, or why it did not start. The interface shows the reason instead of a list.
struct Backend(Result<Arc<Engine>, String>);

impl Backend {
    fn engine(&self) -> Result<&Arc<Engine>, String> {
        self.0.as_ref().map_err(Clone::clone)
    }
}

type Cmd<T> = Result<T, String>;

// Commands that touch the engine are `async` in Tauri's sense even when they do not await:
// a plain one runs on the main thread, and the list is asked for every second.

/// Errors cross to the interface as text, with their causes: "adding the torrent: ...".
fn text(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

/// A .torrent file is a list of names and hashes: a few megabytes for the largest torrents
/// there are. Anything far beyond that was given this name by mistake.
const LARGEST_TORRENT_FILE: u64 = 64 * 1024 * 1024;

/// Where a torrent comes from, as the interface says it, and as the system does when it hands
/// the app something to open.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub(crate) enum Source {
    /// A magnet link, the address of a .torrent file, or an info hash.
    Link(String),
    /// A .torrent file on this machine: its path, or on Android the `content://` address
    /// another app lends it under.
    Path(String),
    /// A torrent open in the add dialog, by id.
    Previewed(String),
}

impl Source {
    fn read(self, app: &AppHandle) -> Cmd<AddSource> {
        Ok(match self {
            Source::Link(l) => AddSource::Link(l),
            Source::Previewed(id) => AddSource::Previewed(id),
            Source::Path(p) => AddSource::File(read_torrent_file(app, &p).map_err(|e| format!("{p}: {e}"))?),
        })
    }
}

fn read_torrent_file(app: &AppHandle, place: &str) -> std::io::Result<Vec<u8>> {
    // Not a path: only the system can open it, which the file-system plugin asks it to do.
    if place.starts_with("content://") {
        let address = tauri::Url::parse(place).map_err(std::io::Error::other)?;
        return app.fs().read(FilePath::Url(address));
    }
    read_local_torrent_file(std::path::Path::new(place))
}

fn read_local_torrent_file(file: &std::path::Path) -> std::io::Result<Vec<u8>> {
    if std::fs::metadata(file)?.len() > LARGEST_TORRENT_FILE {
        return Err(std::io::Error::other("too large to be a .torrent file"));
    }
    std::fs::read(file)
}

#[derive(Serialize)]
struct SettingsView {
    settings: Settings,
    /// Changes saved earlier are waiting for the app to be started again.
    restart_pending: bool,
}

#[tauri::command(async)]
fn snapshot(backend: State<'_, Backend>) -> Cmd<Snapshot> {
    Ok(backend.engine()?.snapshot())
}

#[tauri::command]
async fn details(backend: State<'_, Backend>, id: String) -> Cmd<TorrentDetails> {
    backend.engine()?.details(&id).await.map_err(text)
}

#[tauri::command]
async fn preview(app: AppHandle, backend: State<'_, Backend>, source: Source) -> Cmd<Preview> {
    tracing::info!("the add dialog looks at {}", match &source {
        Source::Link(_) => "a link",
        Source::Path(_) => "a file",
        Source::Previewed(_) => "a torrent it has seen",
    });
    backend.engine()?.preview(source.read(&app)?).await.map_err(text)
}

/// The files of a torrent open in the add dialog that are already in the folder it would be
/// saved into, by index: asked again when another folder is chosen.
#[tauri::command(async)]
fn existing_files(backend: State<'_, Backend>, id: String, folder: Option<String>) -> Cmd<Vec<usize>> {
    backend.engine()?.existing_files(&id, folder.as_deref()).map_err(text)
}

#[tauri::command(async)]
fn cancel_pending(backend: State<'_, Backend>) -> Cmd<()> {
    backend.engine()?.cancel_pending();
    Ok(())
}

#[tauri::command]
async fn add(app: AppHandle, backend: State<'_, Backend>, source: Source, options: AddOptions) -> Cmd<AddOutcome> {
    backend.engine()?.add(source.read(&app)?, options).await.map_err(text)
}

/// What the system has asked the app to open since this was last called: magnet links and
/// .torrent files, for the add dialog. The interface calls it when it comes up and on every
/// [`incoming::EVENT`].
#[tauri::command]
fn take_incoming(app: AppHandle) -> Vec<Source> {
    incoming::take(&app)
}

#[tauri::command]
async fn pause(backend: State<'_, Backend>, ids: Vec<String>) -> Cmd<()> {
    let engine = backend.engine()?;
    for id in ids {
        engine.pause(&id).await.map_err(text)?;
    }
    Ok(())
}

#[tauri::command]
async fn resume(backend: State<'_, Backend>, ids: Vec<String>) -> Cmd<()> {
    let engine = backend.engine()?;
    for id in ids {
        engine.resume(&id).await.map_err(text)?;
    }
    Ok(())
}

#[tauri::command]
async fn remove(backend: State<'_, Backend>, ids: Vec<String>, delete_files: bool) -> Cmd<()> {
    let engine = backend.engine()?;
    for id in ids {
        engine.remove(&id, delete_files).await.map_err(text)?;
    }
    Ok(())
}

#[tauri::command]
async fn set_files(backend: State<'_, Backend>, id: String, files: Vec<usize>) -> Cmd<()> {
    backend.engine()?.set_files(&id, files).await.map_err(text)
}

/// Starts torrents whatever the queue says: a file of one is about to be played.
#[tauri::command]
async fn start_now(backend: State<'_, Backend>, ids: Vec<String>) -> Cmd<()> {
    let engine = backend.engine()?;
    for id in ids {
        engine.start_now(&id).await.map_err(text)?;
    }
    Ok(())
}

/// A torrent's own speed limits, bytes per second; `null` for none.
#[tauri::command(async)]
fn set_torrent_limits(backend: State<'_, Backend>, id: String, download: Option<u32>, upload: Option<u32>) -> Cmd<()> {
    backend.engine()?.set_torrent_limits(&id, download, upload).map_err(text)
}

#[tauri::command(async)]
fn set_priority(backend: State<'_, Backend>, ids: Vec<String>, priority: Priority) -> Cmd<()> {
    let engine = backend.engine()?;
    for id in ids {
        engine.set_priority(&id, priority).map_err(text)?;
    }
    Ok(())
}

#[tauri::command]
async fn set_file_priority(backend: State<'_, Backend>, id: String, files: Vec<usize>, priority: Priority) -> Cmd<()> {
    backend.engine()?.set_file_priority(&id, &files, priority).await.map_err(text)
}

/// Reads the torrents' files again and checks every piece against the torrents' hashes.
/// One that cannot be checked (it is being checked already) does not keep the rest from it.
#[tauri::command]
async fn recheck(backend: State<'_, Backend>, ids: Vec<String>) -> Cmd<()> {
    let engine = backend.engine()?;
    let mut failed = Ok(());
    for id in ids {
        if let Err(e) = engine.recheck(&id).await {
            failed = Err(text(format!("{e:#}")));
        }
    }
    failed
}

/// Moves a torrent's files into another folder, where it goes on as it was. Answers when
/// the move is done, which to another disk is as long as the files are big; how far it is
/// is in the torrent's row meanwhile (`moving`).
#[tauri::command]
async fn move_files(backend: State<'_, Backend>, id: String, folder: String, take_found: bool) -> Cmd<torrent_engine::MoveOutcome> {
    backend.engine()?.move_files(&id, &folder, take_found).await.map_err(|e| text(format!("{e:#}")))
}

/// Calls off a move of a torrent's files that is under way.
#[tauri::command(async)]
fn cancel_move(backend: State<'_, Backend>, id: String) -> Cmd<()> {
    backend.engine()?.cancel_move(&id);
    Ok(())
}

/// Adds trackers to a torrent, as typed: an address to a line, an empty line between
/// tiers, which go after its others. Says how many were new.
#[tauri::command]
async fn add_trackers(backend: State<'_, Backend>, id: String, trackers: Vec<String>) -> Cmd<usize> {
    backend.engine()?.add_trackers(&id, &trackers).await.map_err(text)
}

/// Puts one of a torrent's trackers in another tier (from 0; one past the last for a
/// tier of its own).
#[tauri::command]
async fn set_tracker_tier(backend: State<'_, Backend>, id: String, tracker: String, tier: u32) -> Cmd<()> {
    backend.engine()?.set_tracker_tier(&id, &tracker, tier).await.map_err(text)
}

/// Adds web seeds to a torrent, as typed: an address to a line. Says how many were new.
#[tauri::command]
async fn add_web_seeds(backend: State<'_, Backend>, id: String, web_seeds: Vec<String>) -> Cmd<usize> {
    backend.engine()?.add_web_seeds(&id, &web_seeds).await.map_err(text)
}

#[tauri::command]
async fn remove_web_seeds(backend: State<'_, Backend>, id: String, web_seeds: Vec<String>) -> Cmd<usize> {
    backend.engine()?.remove_web_seeds(&id, &web_seeds).await.map_err(text)
}

#[tauri::command]
async fn remove_trackers(backend: State<'_, Backend>, id: String, trackers: Vec<String>) -> Cmd<usize> {
    backend.engine()?.remove_trackers(&id, &trackers).await.map_err(text)
}

/// Asks the torrents' trackers for peers now, or the one tracker named. Says how many
/// trackers will be asked: none of a torrent that is not running.
#[tauri::command]
async fn announce(backend: State<'_, Backend>, ids: Vec<String>, tracker: Option<String>) -> Cmd<usize> {
    let engine = backend.engine()?;
    let mut asked = 0;
    for id in ids {
        asked += engine.announce(&id, tracker.as_deref()).await.map_err(text)?;
    }
    Ok(asked)
}

/// For how long torrents seed: by the settings, until stopped, or by limits of their own.
#[tauri::command(async)]
fn set_seeding(backend: State<'_, Backend>, ids: Vec<String>, rule: SeedRule) -> Cmd<()> {
    let engine = backend.engine()?;
    for id in ids {
        engine.set_seeding(&id, rule).map_err(text)?;
    }
    Ok(())
}

#[tauri::command(async)]
fn set_in_order(backend: State<'_, Backend>, ids: Vec<String>, in_order: bool) -> Cmd<()> {
    let engine = backend.engine()?;
    for id in ids {
        engine.set_in_order(&id, in_order).map_err(text)?;
    }
    Ok(())
}

/// Whether torrents that have everything show it to their peers a piece at a time.
#[tauri::command]
async fn set_super_seed(backend: State<'_, Backend>, ids: Vec<String>, on: bool) -> Cmd<()> {
    let engine = backend.engine()?;
    for id in ids {
        engine.set_super_seed(&id, on).await.map_err(text)?;
    }
    Ok(())
}

/// The speed limits over all torrents, from where they are set without the settings dialog.
#[tauri::command(async)]
fn set_speed_limits(backend: State<'_, Backend>, download: Option<u32>, upload: Option<u32>) -> Cmd<()> {
    backend.engine()?.set_speed_limits(download, upload).map_err(text)
}

/// What the engine did unasked since this was last asked (a torrent added from a watched
/// folder, one that could not be): each thing is told once.
/// The feeds of torrents with their entries, and the rules that download from them.
#[tauri::command(async)]
fn feeds(backend: State<'_, Backend>) -> Cmd<torrent_engine::FeedsView> {
    Ok(backend.engine()?.feeds())
}

/// Adds a feed and asks it at once.
#[tauri::command]
async fn add_feed(backend: State<'_, Backend>, url: String) -> Cmd<()> {
    backend.engine()?.add_feed(&url).await.map_err(text)
}

#[tauri::command(async)]
fn remove_feed(backend: State<'_, Backend>, url: String) -> Cmd<()> {
    backend.engine()?.remove_feed(&url).map_err(text)
}

/// A name of one's own for a feed, or (null) the feed's own title back.
#[tauri::command(async)]
fn rename_feed(backend: State<'_, Backend>, url: String, name: Option<String>) -> Cmd<()> {
    backend.engine()?.rename_feed(&url, name.as_deref()).map_err(text)
}

/// Asks one feed now, or all of them (url null).
#[tauri::command]
async fn refresh_feeds(backend: State<'_, Backend>, url: Option<String>) -> Cmd<()> {
    backend.engine()?.refresh_feeds(url.as_deref()).await;
    Ok(())
}

/// Marks entries read: these of a feed, all of a feed (ids empty), all of all (url null).
#[tauri::command(async)]
fn mark_read(backend: State<'_, Backend>, url: Option<String>, ids: Vec<String>) -> Cmd<()> {
    backend.engine()?.mark_read(url.as_deref(), &ids).map_err(text)
}

#[tauri::command(async)]
fn feed_item_added(backend: State<'_, Backend>, url: String, id: String) -> Cmd<()> {
    backend.engine()?.feed_item_added(&url, &id).map_err(text)
}

#[tauri::command(async)]
fn set_feed_options(backend: State<'_, Backend>, every_minutes: u32, auto: bool) -> Cmd<()> {
    backend.engine()?.set_feed_options(every_minutes, auto).map_err(text)
}

/// Makes a rule, or changes the one called `was`.
#[tauri::command(async)]
fn save_rule(backend: State<'_, Backend>, rule: torrent_engine::FeedRule, was: Option<String>) -> Cmd<()> {
    backend.engine()?.save_rule(rule, was.as_deref()).map_err(text)
}

#[tauri::command(async)]
fn remove_rule(backend: State<'_, Backend>, name: String) -> Cmd<()> {
    backend.engine()?.remove_rule(&name).map_err(text)
}

/// The entries there are now that a rule matches.
#[tauri::command(async)]
fn match_rule(backend: State<'_, Backend>, rule: torrent_engine::FeedRule) -> Cmd<Vec<torrent_engine::RuleMatch>> {
    backend.engine()?.match_rule(&rule).map_err(text)
}

#[tauri::command(async)]
fn take_notices(backend: State<'_, Backend>) -> Cmd<Vec<torrent_engine::Notice>> {
    Ok(backend.engine()?.take_notices())
}

/// What there is to make a torrent of at a path: its name, size and number of files.
#[tauri::command(async)]
fn measure_source(backend: State<'_, Backend>, path: String) -> Cmd<torrent_engine::SourceMeasure> {
    backend.engine()?.measure_source(&path).map_err(|e| text(format!("{e:#}")))
}

/// Makes a torrent of a file or a folder. Takes as long as reading it does.
#[tauri::command]
async fn create_torrent(backend: State<'_, Backend>, new: torrent_engine::NewTorrent) -> Cmd<torrent_engine::CreatedTorrent> {
    backend.engine()?.create_torrent(new).await.map_err(|e| text(format!("{e:#}")))
}

/// How far the torrent that is being made has got; `null` when none is.
#[tauri::command(async)]
fn creating(backend: State<'_, Backend>) -> Cmd<Option<torrent_engine::CreateProgress>> {
    Ok(backend.engine()?.creating())
}

#[tauri::command(async)]
fn cancel_create(backend: State<'_, Backend>) -> Cmd<()> {
    backend.engine()?.cancel_create();
    Ok(())
}

/// Puts torrents in a category (made if there is none of the name), or in none.
#[tauri::command(async)]
fn set_category(backend: State<'_, Backend>, ids: Vec<String>, category: Option<String>) -> Cmd<()> {
    backend.engine()?.set_category(&ids, category.as_deref()).map_err(text)
}

/// Puts tags on torrents and takes tags off them.
#[tauri::command(async)]
fn set_tags(backend: State<'_, Backend>, ids: Vec<String>, add: Vec<String>, remove: Vec<String>) -> Cmd<()> {
    backend.engine()?.set_tags(&ids, &add, &remove).map_err(text)
}

/// Makes a category, or gives one that is there another folder (`null`: the folder all
/// downloads go to).
#[tauri::command(async)]
fn save_category(backend: State<'_, Backend>, name: String, folder: Option<String>) -> Cmd<()> {
    backend.engine()?.save_category(&name, folder.as_deref()).map_err(text)
}

#[tauri::command(async)]
fn rename_category(backend: State<'_, Backend>, from: String, to: String) -> Cmd<()> {
    backend.engine()?.rename_category(&from, &to).map_err(text)
}

#[tauri::command(async)]
fn remove_category(backend: State<'_, Backend>, name: String) -> Cmd<()> {
    backend.engine()?.remove_category(&name).map_err(text)
}

/// Takes a folder off those saved into of late, or all of them (`folder` null).
#[tauri::command(async)]
fn forget_folders(backend: State<'_, Backend>, folder: Option<String>) -> Cmd<()> {
    backend.engine()?.forget_folders(folder.as_deref()).map_err(text)
}

/// Switches to the second set of speed limits, or back to the usual one, by hand.
#[tauri::command(async)]
fn set_alt_limits(backend: State<'_, Backend>, second: bool) -> Cmd<()> {
    backend.engine()?.set_alt_limits(second).map_err(text)
}

#[tauri::command(async)]
fn stream_url(backend: State<'_, Backend>, id: String, file: usize) -> Cmd<String> {
    backend
        .engine()?
        .stream_url(&id, file)
        .map_err(text)?
        .ok_or_else(|| "the stream endpoint is not running".to_owned())
}

/// The phone's own Downloads folder, given the app's (`.../Android/data/<app>/files/Download`
/// under the same storage), when the app may write there: Android 11 and later let an app
/// make files in it without asking; on 9 and 10 that takes a permission, and the app's
/// own folder is kept.
#[cfg(target_os = "android")]
fn public_downloads(own: &std::path::Path) -> Option<std::path::PathBuf> {
    shared_folder(own, "Download")
}

/// A folder of the phone's shared storage (`Download`, `Documents`), the one the app's own
/// folder is under, when the app may make files in it.
#[cfg(target_os = "android")]
fn shared_folder(own: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    let own = own.to_str()?;
    let storage = &own[..own.find("/Android/data/")?];
    let folder = std::path::Path::new(storage).join(name);
    let probe = folder.join(".bitspring-torrent-probe");
    std::fs::create_dir_all(&probe).ok()?;
    let _ = std::fs::remove_dir(&probe);
    Some(folder)
}

/// A place files can be saved in, for choosing a folder where there is no folder picker
/// the engine can use (a phone).
#[derive(Serialize)]
struct Place {
    /// "downloads", "documents" or "app": what the interface calls it.
    kind: &'static str,
    path: String,
}

/// The places a folder can be chosen in on a phone: its Downloads and Documents where the
/// app may write there, and the app's own folder, which is always there (and goes with
/// the app). On a computer, its Downloads and Documents.
#[tauri::command]
fn folder_places(app: AppHandle) -> Vec<Place> {
    let paths = app.path();
    let place = |kind, path: std::path::PathBuf| Place { kind, path: path.to_string_lossy().into_owned() };
    let mut out = Vec::new();
    #[cfg(target_os = "android")]
    if let Ok(own) = paths.download_dir() {
        if let Some(d) = shared_folder(&own, "Download") {
            out.push(place("downloads", d));
        }
        if let Some(d) = shared_folder(&own, "Documents") {
            out.push(place("documents", d));
        }
        out.push(place("app", own));
    }
    #[cfg(not(target_os = "android"))]
    {
        if let Ok(d) = paths.download_dir() {
            out.push(place("downloads", d));
        }
        if let Ok(d) = paths.document_dir() {
            out.push(place("documents", d));
        }
    }
    out
}

/// Where a file or a folder of a torrent is on disk: `path` as the details give it, empty
/// for the torrent's own folder.
#[tauri::command(async)]
fn place_of(backend: State<'_, Backend>, id: String, path: String) -> Cmd<String> {
    Ok(backend.engine()?.place_of(&id, &path).map_err(text)?.to_string_lossy().into_owned())
}

/// Opens a file or a folder of a torrent with what the system opens it with. Only the
/// torrent's own files and folders can be named, which the page cannot get around, only
/// once they are on disk, and only what is looked at, listened to or read (may_open.rs):
/// anything else is for whoever knows what it is to open from its folder.
#[tauri::command(async)]
fn open_place(app: AppHandle, backend: State<'_, Backend>, id: String, path: String) -> Cmd<()> {
    use tauri_plugin_opener::OpenerExt;
    let place = backend.engine()?.place_of(&id, &path).map_err(text)?;
    if !place.exists() {
        return Err("it is not on disk yet".to_owned());
    }
    let to_open = path
        .split('/')
        .all(torrent_engine::may_open::plain)
        .then(|| torrent_engine::may_open::to_open(&place))
        .flatten()
        .ok_or("it is not of a kind that is opened from here (it may be a program): show it in its folder")?;
    app.opener().open_path(to_open.to_string_lossy(), None::<&str>).map_err(text)
}

/// Shows a file or a folder of a torrent in the file manager, picked out in its folder;
/// one not on disk yet, the nearest folder of it that is.
#[tauri::command(async)]
fn reveal_place(app: AppHandle, backend: State<'_, Backend>, id: String, path: String) -> Cmd<()> {
    use tauri_plugin_opener::OpenerExt;
    let engine = backend.engine()?;
    let folder = engine.place_of(&id, "").map_err(text)?;
    let mut place = engine.place_of(&id, &path).map_err(text)?;
    while !place.exists() && place != folder && place.pop() {}
    if !place.exists() {
        return Err("nothing of it is on disk yet".to_owned());
    }
    app.opener().reveal_item_in_dir(&place).map_err(text)
}

/// Puts the app behind the others, as Home would: what a phone's Back does with nothing
/// open, so that the downloads go on, where closing the app would end them.
#[tauri::command]
fn to_background(window: tauri::WebviewWindow) -> Cmd<()> {
    #[cfg(target_os = "android")]
    window
        .with_webview(|w| {
            w.jni_handle().exec(|env, activity, _| {
                if let Err(e) = env.call_method(activity, "moveTaskToBack", "(Z)Z", &[jni::objects::JValue::Bool(1)]) {
                    tracing::warn!("could not put the app behind the others: {e}");
                }
            })
        })
        .map_err(text)?;
    #[cfg(not(target_os = "android"))]
    let _ = window;
    Ok(())
}

/// Starts the video player on a file of a torrent, to watch it while it downloads.
#[tauri::command]
async fn play(backend: State<'_, Backend>, id: String, file: usize) -> Cmd<()> {
    let engine = backend.engine()?;
    let address = engine.stream_url(&id, file).map_err(text)?.ok_or("the stream endpoint is not running")?;
    #[cfg(desktop)]
    {
        let chosen = engine.settings().video_player;
        // Finding the player reads folders and starting it waits a moment: off the async threads.
        tauri::async_runtime::spawn_blocking(move || player::start(&player::find(chosen.as_deref())?, &address))
            .await
            .map_err(text)?
    }
    #[cfg(mobile)]
    {
        let _ = address;
        Err("starting a player from here is not there yet on a phone".to_owned())
    }
}

#[tauri::command(async)]
fn get_settings(backend: State<'_, Backend>) -> Cmd<SettingsView> {
    let engine = backend.engine()?;
    Ok(SettingsView { settings: engine.settings(), restart_pending: engine.restart_pending() })
}

/// Saves the settings. Returns whether some of them wait for a restart. A setting the
/// page does not know of, having been made before it was, stays as it is.
#[tauri::command(async)]
fn update_settings(backend: State<'_, Backend>, settings: serde_json::Value) -> Cmd<bool> {
    backend.engine()?.update_settings_given(settings).map_err(text)
}

/// Addresses kept out by hand from now: an address, a range or a network each.
#[tauri::command(async)]
fn ban(backend: State<'_, Backend>, addresses: Vec<String>) -> Cmd<()> {
    backend.engine()?.ban(&addresses).map_err(text)
}

/// Addresses kept out by hand let in again.
#[tauri::command(async)]
fn unban(backend: State<'_, Backend>, addresses: Vec<String>) -> Cmd<()> {
    backend.engine()?.unban(&addresses).map_err(text)
}

/// The list of addresses to keep out, read again from its file: for one that was replaced
/// by a newer. What it came to is in the snapshot.
#[tauri::command(async)]
fn read_ip_filter_again(backend: State<'_, Backend>) -> Cmd<()> {
    backend.engine()?.read_ip_filter_again();
    Ok(())
}

/// The OS's languages, most wanted first. The web view's own list is the browser engine's
/// idea of them, which on some systems is just "en-US".
#[tauri::command]
fn system_locales() -> Vec<String> {
    sys_locale::get_locales().collect()
}

/// The interface says how it writes a speed, at start and when its language changes.
#[tauri::command]
fn speed_wording(shown: State<speed::Shown>, wording: speed::Wording) {
    shown.set(wording);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .init();

    #[cfg_attr(mobile, allow(unused_mut))]
    let mut builder = tauri::Builder::default();
    #[cfg(desktop)]
    {
        // A second start is turned away; what it was started with comes here instead.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            incoming::deliver(app, args.iter().skip(1), Some(std::path::Path::new(&cwd)));
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }));
    }

    builder
        .manage(incoming::Inbox::default())
        .manage(speed::Shown::default())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        // Declares the app as one that opens magnet links (in the bundle, and on Android in
        // the manifest). The links themselves come as "open" events and arguments, below.
        .plugin(tauri_plugin_deep_link::init())
        .setup(|app| {
            let paths = app.path();
            let engine = paths
                .app_data_dir()
                .map_err(text)
                .and_then(|state| {
                    // No Downloads folder (a bare Linux session): a folder of our own.
                    let default_downloads = paths.download_dir().unwrap_or_else(|_| state.join("downloads"));
                    // A phone's Downloads, where its files app and players find them, and
                    // not the app's own folder there, which goes when the app goes.
                    #[cfg(target_os = "android")]
                    let default_downloads = public_downloads(&default_downloads).unwrap_or(default_downloads);
                    tauri::async_runtime::block_on(Engine::start(Paths { state, default_downloads })).map_err(text)
                });
            if let Err(e) = &engine {
                eprintln!("the engine did not start: {e}");
            }
            app.manage(Backend(engine));
            #[cfg(desktop)]
            speed::show(app.handle());
            // A phone stops an app it cannot see, unless a service of it is at work.
            #[cfg(target_os = "android")]
            background::keep(app.handle());
            // Linux starts the program with the link or the file as its argument.
            #[cfg(desktop)]
            incoming::deliver(app.handle(), std::env::args().skip(1), std::env::current_dir().ok().as_deref());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            snapshot,
            details,
            preview,
            existing_files,
            cancel_pending,
            add,
            pause,
            resume,
            remove,
            set_files,
            start_now,
            set_torrent_limits,
            set_priority,
            set_file_priority,
            recheck,
            move_files,
            cancel_move,
            add_trackers,
            set_tracker_tier,
            remove_trackers,
            add_web_seeds,
            remove_web_seeds,
            announce,
            set_in_order,
            set_super_seed,
            set_seeding,
            set_speed_limits,
            set_alt_limits,
            take_notices,
            feeds,
            add_feed,
            remove_feed,
            rename_feed,
            refresh_feeds,
            mark_read,
            feed_item_added,
            set_feed_options,
            save_rule,
            remove_rule,
            match_rule,
            measure_source,
            create_torrent,
            creating,
            cancel_create,
            set_category,
            set_tags,
            save_category,
            rename_category,
            remove_category,
            forget_folders,
            take_incoming,
            stream_url,
            place_of,
            folder_places,
            to_background,
            open_place,
            reveal_place,
            play,
            get_settings,
            update_settings,
            ban,
            unban,
            read_ip_filter_again,
            system_locales,
            speed_wording,
        ])
        .build(tauri::generate_context!())
        .expect("error while building the application")
        .run(|app, event| match event {
            // Android (and iOS) say what to open this way, whether the app was running or was
            // started for it.
            #[cfg(any(target_os = "ios", target_os = "android"))]
            RunEvent::Opened { urls } => incoming::deliver(app, urls.iter().map(|u| u.as_str()), None),
            // Android takes the window of an app swiped away from the recent ones; while
            // something downloads (the background service runs), the app goes on without it,
            // and is given a window again when it is opened.
            #[cfg(target_os = "android")]
            RunEvent::ExitRequested { api, code: None, .. } if background::at_work() => {
                tracing::info!("the window is gone; going on in the background");
                api.prevent_exit();
                background::window_when_opened(app);
            }
            // Resume data is written on the way out, so the next start does not re-check files.
            RunEvent::Exit => {
                if let Ok(engine) = app.state::<Backend>().engine() {
                    tauri::async_runtime::block_on(engine.shutdown());
                }
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A move as src/lib/api.ts reads it: the state of a torrent whose files are being
    /// moved, and what a move came to (`MoveOutcome`).
    #[test]
    fn a_move_as_the_interface_reads_it() {
        assert_eq!(serde_json::to_value(torrent_engine::TorrentState::Moving).unwrap(), "moving");
        let view = torrent_engine::MoveView { moved_bytes: 3, total_bytes: 9 };
        assert_eq!(serde_json::to_value(view).unwrap(), serde_json::json!({"moved_bytes": 3, "total_bytes": 9}));
        let outcome = torrent_engine::MoveOutcome { folder: "/there/Name".into(), moved: true, moved_files: 2, moved_bytes: 9, copied: true, found_files: 0, left_behind: 1, no_room: None, short_by: Some(7) };
        let json = serde_json::to_value(&outcome).unwrap();
        assert_eq!((json["folder"].as_str(), json["moved"].as_bool()), (Some("/there/Name"), Some(true)));
        assert_eq!((json["copied"].as_bool(), json["left_behind"].as_u64()), (Some(true), Some(1)));
        assert_eq!((json["no_room"].is_null(), json["short_by"].as_u64()), (true, Some(7)));
        let refused = torrent_engine::MoveOutcome { moved: false, no_room: Some(torrent_engine::NoRoom { need: 10, free: 4 }), short_by: None, ..outcome };
        assert_eq!(serde_json::to_value(&refused).unwrap()["no_room"], serde_json::json!({"need": 10, "free": 4}));
    }

    /// A tracker as src/lib/api.ts reads it (`TrackerEntry`).
    #[test]
    fn a_tracker_as_the_interface_reads_it() {
        let row = torrent_engine::TrackerEntry {
            url: "wss://tracker.example/".into(),
            tier: 2,
            status: torrent_engine::TrackerStatus::Unsupported,
            message: None,
            peers: Some(3),
            seeders: None,
            leechers: None,
            downloaded: None,
            last_at: None,
            next_in_secs: Some(0),
        };
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(json["status"], "unsupported");
        assert_eq!(json["tier"], 2);
        assert_eq!(serde_json::to_value(torrent_engine::TrackerStatus::Standby).unwrap(), "standby");
        assert_eq!(json["peers"], 3);
        assert_eq!(json["next_in_secs"], 0);
        assert!(json["seeders"].is_null() && json["message"].is_null());
    }

    /// The shapes src/lib/api.ts sends: a mismatch here fails at run time, in the add dialog.
    #[test]
    fn what_the_interface_sends() {
        let link: Source = serde_json::from_str(r#"{"kind":"link","value":"magnet:?xt=urn:btih:abc"}"#).unwrap();
        assert!(matches!(link, Source::Link(l) if l.starts_with("magnet:")));
        let path: Source = serde_json::from_str(r#"{"kind":"path","value":"/tmp/a.torrent"}"#).unwrap();
        assert!(matches!(path, Source::Path(p) if p == "/tmp/a.torrent"));
        let seen: Source = serde_json::from_str(r#"{"kind":"previewed","value":"08ada5a7"}"#).unwrap();
        assert!(matches!(seen, Source::Previewed(id) if id == "08ada5a7"));
        // And back: what the system asked to open goes to the interface in the same shape.
        assert_eq!(serde_json::to_string(&Source::Path("/tmp/a.torrent".into())).unwrap(), r#"{"kind":"path","value":"/tmp/a.torrent"}"#);

        let options: AddOptions = serde_json::from_str(r#"{"folder":null,"only_files":[0,5],"paused":true}"#).unwrap();
        assert_eq!((options.folder, options.only_files, options.paused), (None, Some(vec![0, 5]), true));
        // Writing over files that are there already is never the default: it is asked for.
        assert!(!options.over_existing);
        assert!(!options.in_order);
        let over: AddOptions = serde_json::from_str(r#"{"folder":"/d","only_files":null,"paused":false,"over_existing":true}"#).unwrap();
        assert!(over.over_existing);
        let in_order: AddOptions = serde_json::from_str(r#"{"folder":null,"only_files":null,"paused":false,"in_order":true}"#).unwrap();
        assert!(in_order.in_order);

        // Settings as the settings dialog saves them, limits in bytes per second.
        let settings: Settings = serde_json::from_str(
            r#"{"download_folder":"/d","listen_port":50000,"upnp":true,"utp":false,"dht":true,"local_discovery":true,
                "download_limit":null,"upload_limit":524288,"peers_per_torrent":null,"proxy":null}"#,
        )
        .unwrap();
        assert_eq!((settings.listen_port, settings.upload_limit, settings.utp), (50000, Some(524288), false));
        // Saved by a version that had no queue: all of them download at once, as they did.
        assert_eq!(settings.active_downloads, None);
        // Nor any word on trackers at home: none is asked.
        assert!(!settings.local_trackers);
        assert_eq!((settings.seed_ratio, settings.seed_minutes), (None, None));
        // Nor a second set of speed limits: there is none, and no clock switches to it.
        assert_eq!((settings.alt_download_limit, settings.alt_limits, settings.alt_schedule.on), (None, false, false));
        // The second set and its schedule, as the dialog saves them: times in minutes
        // from midnight, the days from Monday.
        let scheduled: Settings = serde_json::from_str(
            r#"{"download_folder":"/d","alt_download_limit":307200,"alt_upload_limit":null,
                "alt_schedule":{"on":true,"spans":[{"days":[true,true,true,true,true,false,false],"from":1380,"to":420}]}}"#,
        )
        .unwrap();
        assert_eq!(scheduled.alt_download_limit, Some(307200));
        // Friday at 23:30 it holds, and on Saturday morning still; on Saturday night it does not.
        let at = |day: u32, hour: u32, minute: u32| day * 1440 + hour * 60 + minute;
        assert!(scheduled.alt_schedule.holds(at(4, 23, 30)) && scheduled.alt_schedule.holds(at(5, 6, 0)));
        assert!(!scheduled.alt_schedule.holds(at(5, 23, 30)));
        let queued: Settings = serde_json::from_str(r#"{"download_folder":"/d","active_downloads":3}"#).unwrap();
        assert_eq!(queued.active_downloads, Some(3));

        // A priority, as the switch in the details panel sends it.
        assert_eq!(serde_json::from_str::<Priority>(r#""high""#).unwrap(), Priority::High);
    }

    #[test]
    fn torrent_files_from_disk() {
        let dir = std::env::temp_dir().join(format!("torrent-desktop-test-{}-files", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let small = dir.join("small.torrent");
        std::fs::write(&small, b"d4:infod4:name1:aee").unwrap();
        assert_eq!(read_local_torrent_file(&small).unwrap(), b"d4:infod4:name1:aee");

        // A film given the name of a torrent file is not read into memory to find that out.
        // (The file takes no room on disk: it is all hole.)
        let huge = dir.join("huge.torrent");
        std::fs::File::create(&huge).unwrap().set_len(LARGEST_TORRENT_FILE + 1).unwrap();
        let e = read_local_torrent_file(&huge).unwrap_err();
        assert!(e.to_string().contains("too large"), "{e}");

        assert!(read_local_torrent_file(&dir.join("gone.torrent")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
