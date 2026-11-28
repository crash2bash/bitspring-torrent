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
    net::IpAddr,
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
    if lower.starts_with("magnet:") {
        return Some(Source::Link(without_local_trackers(item)));
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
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

/// A magnet link without the trackers that are on this machine or on the network around it.
///
/// A magnet link names the trackers to ask about the torrent, and the add dialog asks them
/// as soon as it has the link. A link that comes from outside (a page in a browser) was
/// written by a stranger, who can name any address as a tracker: the router's, a printer's,
/// a program listening on this machine. The request would go there from inside the network,
/// where the stranger cannot reach. Such trackers are left out. (A link a person pastes into
/// the dialog is theirs, and is not touched; nor is a name that only resolves to such an
/// address, which cannot be told without asking.)
fn without_local_trackers(magnet: &str) -> String {
    let Some((head, query)) = magnet.split_once('?') else {
        return magnet.to_owned();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            // "tr", and "tr.1", "tr.2" as some sites number them.
            let key = key.to_ascii_lowercase();
            !(key == "tr" || key.starts_with("tr.")) || !is_local(&unescape(value))
        })
        .collect();
    let dropped = query.split('&').count() - kept.len();
    if dropped > 0 {
        tracing::info!("left out {dropped} tracker(s) at local addresses from a link the system handed over");
    }
    format!("{head}?{}", kept.join("&"))
}

/// Whether a tracker's address is on this machine or on a private network.
fn is_local(tracker: &str) -> bool {
    // Read as a web address whatever it is (udp://, ws://): that is the reading in which an
    // address written oddly ("127.1", "2130706433", "0x7f000001") comes out as what it is.
    let Some((_, rest)) = tracker.split_once("://") else {
        // Not an address at all: nothing will be asked of it.
        return false;
    };
    let Ok(url) = tauri::Url::parse(&format!("http://{rest}")) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match host.parse::<IpAddr>() {
        Ok(ip) => is_local_ip(ip),
        Err(_) => {
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || [".localhost", ".local", ".lan", ".internal", ".home.arpa"].iter().any(|end| name.ends_with(end))
        }
    }
}

fn is_local_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                // The range providers put their customers in (100.64.0.0/10).
                || (a == 100 && b & 0xc0 == 64)
        }
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unspecified() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

/// `%3A` and the like made back into the characters they stand for.
fn unescape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[i], bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                i += 3;
            }
            (b'+', ..) => {
                out.push(b' ');
                i += 1;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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

    #[test]
    fn trackers_a_stranger_may_not_name() {
        let hash = "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel";
        let real = "&tr=udp%3A%2F%2Ftracker.example%3A1337%2Fannounce&tr=https%3A%2F%2F93.184.216.34%2Fannounce";
        // What is on this machine or on the network around it is left out; the rest stays
        // as it was written, to the letter.
        for local in [
            "http%3A%2F%2F127.0.0.1%3A8080%2Fadmin%3Freset%3D1",
            "http://localhost:631/",
            "http%3A%2F%2F192.168.0.1%2Fapply.cgi",
            "udp://10.0.0.5:6969",
            "http://172.16.4.4/announce",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.66/",
            "http://0.0.0.0:9000/",
            "http://[::1]:8080/",
            "http://[fd00::1]/announce",
            "http://[fe80::1]/announce",
            "http://[::ffff:127.0.0.1]/",
            "http://printer.local/",
            "http://127.1/",
            "udp://2130706433:6969",
            "http://0x7f000001/",
            "udp://LOCALHOST.:6969/announce",
            "http://nas.lan:8080/announce",
        ] {
            assert_eq!(link(&format!("{hash}&tr={local}{real}")).unwrap(), format!("{hash}{real}"), "{local}");
        }
        assert_eq!(link(&format!("{hash}&TR.1=http://127.0.0.1/&tr.2=http://10.1.1.1/{real}")).unwrap(), format!("{hash}{real}"));
        // Nothing local: nothing changes. Nor does a link with no trackers, or one that is
        // not put together as links are.
        for whole in [format!("{hash}{real}"), hash.to_owned(), "magnet:".to_owned(), format!("{hash}&tr=not%20an%20address&tr=")] {
            assert_eq!(link(&whole).unwrap(), whole);
        }
        // A name is not looked up: only what says it is local is taken for it.
        assert!(!is_local("http://localhost.example.org/") && !is_local("http://10.example.org/"));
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
