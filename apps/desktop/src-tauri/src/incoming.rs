//! What the system hands the app to open: a magnet link clicked in a browser, a .torrent file
//! double-clicked in a file manager.
//!
//! It arrives in three ways. On the Mac and on Android the system tells the running app (or
//! starts it and tells it) with an "open" event. On Windows and Linux the link or the path is
//! the program's argument: of this start, or of a second start that the single-instance guard
//! turns away, passing its arguments here. Whichever way, it ends up in the inbox, and the
//! interface is told to come and take it. The inbox is what makes the first case work: the
//! link that started the app arrives before there is an interface to show it in.

use std::{path::Path, sync::Mutex};

use tauri::{AppHandle, Emitter, Manager};

use torrent_engine::incoming::Opened;

use crate::Source;

/// The event that tells the interface the inbox has something.
pub const EVENT: &str = "incoming";

#[derive(Default)]
pub struct Inbox(Mutex<Vec<Source>>);

/// What `item` asks to be opened, if it is something this app opens: the engine's reading
/// (torrent_engine::incoming), as the native apps have it too.
pub fn source_of(item: &str, folder: Option<&Path>) -> Option<Source> {
    Some(match torrent_engine::incoming::source_of(item, folder)? {
        Opened::Link(l) => Source::Link(l),
        Opened::Path(p) => Source::Path(p),
    })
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
