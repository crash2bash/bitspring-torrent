//! What the system hands the app to open: a magnet link clicked in a browser, a .torrent file
//! double-clicked in a file manager.
//!
//! It arrives in three ways. On the Mac and on Android the system tells the running app (or
//! starts it and tells it) with an "open" event. On Windows and Linux the link or the path is
//! the program's argument: of this start, or of a second start that the single-instance guard
//! turns away, passing its arguments here. Whichever way, it ends up in the inbox, and the
//! interface is told to come and take it. The inbox is what makes the first case work: the
//! link that started the app arrives before there is an interface to show it in.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

use tauri::{AppHandle, Emitter, Manager};

use crate::Source;

/// The event that tells the interface the inbox has something.
pub const EVENT: &str = "incoming";

#[derive(Default)]
pub struct Inbox(Mutex<Vec<Source>>);

/// What `item` asks to be opened, if it is something this app opens. Everything else a
/// program is started with (options, the Mac's old `-psn_` argument) is nothing.
///
/// `folder` is where a path that does not start at the root is counted from: the folder the
/// program was started in.
pub fn source_of(item: &str, folder: Option<&Path>) -> Option<Source> {
    let item = item.trim();
    let lower = item.to_ascii_lowercase();
    if lower.starts_with("magnet:") || lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(Source::Link(item.to_owned()));
    }
    // Android's name for a file another app lets us read. It is not a path and stays as it is.
    if lower.starts_with("content://") {
        return Some(Source::Path(item.to_owned()));
    }
    let path = if lower.starts_with("file://") {
        tauri::Url::parse(item).ok()?.to_file_path().ok()?
    } else if item.contains("://") {
        // An address of a kind we do not open, whatever its last letters are.
        return None;
    } else if lower.ends_with(".torrent") && !item.starts_with('-') {
        PathBuf::from(item)
    } else {
        return None;
    };
    let path = match folder {
        Some(folder) if path.is_relative() => folder.join(path),
        _ => path,
    };
    Some(Source::Path(path.to_string_lossy().into_owned()))
}

/// Puts what the system asked for into the inbox and calls the interface (and the person:
/// the window comes to the front).
pub fn deliver<S: AsRef<str>>(app: &AppHandle, items: impl IntoIterator<Item = S>, folder: Option<&Path>) {
    let sources: Vec<Source> = items.into_iter().filter_map(|item| source_of(item.as_ref(), folder)).collect();
    if sources.is_empty() {
        return;
    }
    tracing::info!("asked to open {} torrent(s)", sources.len());
    app.state::<Inbox>().0.lock().unwrap().extend(sources);
    // Nobody listening yet (the app is still starting) is fine: the interface empties the
    // inbox when it comes up.
    let _ = app.emit(EVENT, ());
    #[cfg(desktop)]
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Everything waiting, oldest first. The inbox is empty afterwards.
pub fn take(app: &AppHandle) -> Vec<Source> {
    std::mem::take(&mut *app.state::<Inbox>().0.lock().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(item: &str) -> Option<String> {
        match source_of(item, None)? {
            Source::Link(l) => Some(l),
            _ => None,
        }
    }

    fn path(item: &str, folder: Option<&str>) -> Option<String> {
        match source_of(item, folder.map(Path::new))? {
            Source::Path(p) => Some(p),
            _ => None,
        }
    }

    #[test]
    fn links_from_a_browser() {
        let magnet = "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel&tr=udp%3A%2F%2Ftracker.example%3A1337";
        assert_eq!(link(magnet).as_deref(), Some(magnet));
        assert_eq!(link(&format!("  {magnet}\n")).as_deref(), Some(magnet));
        assert!(link("MAGNET:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10").is_some());
        assert!(link("https://example.org/sintel.torrent").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn files_from_a_file_manager() {
        // The Mac names the file with an address; spaces and letters outside ASCII come encoded.
        assert_eq!(path("file:///Users/me/Downloads/My%20film%20%D1%84.torrent", None).as_deref(), Some("/Users/me/Downloads/My film ф.torrent"));
        // Windows and Linux give the path as it is.
        assert_eq!(path("/home/me/a.torrent", Some("/elsewhere")).as_deref(), Some("/home/me/a.torrent"));
        assert_eq!(path("A.TORRENT", Some("/home/me")).as_deref(), Some("/home/me/A.TORRENT"));
        assert_eq!(path("downloads/a.torrent", Some("/home/me")).as_deref(), Some("/home/me/downloads/a.torrent"));
    }

    #[test]
    fn a_file_android_lends_us() {
        let lent = "content://com.android.providers.downloads.documents/document/msf%3A42";
        assert_eq!(path(lent, Some("/")).as_deref(), Some(lent));
    }

    #[test]
    fn everything_else_a_program_is_started_with() {
        for other in ["", "--verbose", "-psn_0_12345", "notes.txt", "/home/me/film.mkv", "--file=a.torrent", "ftp://example.org/a.torrent", "file://remote-host/share/a.torrent"] {
            assert!(source_of(other, Some(Path::new("/home/me"))).is_none(), "{other}");
        }
    }
}
