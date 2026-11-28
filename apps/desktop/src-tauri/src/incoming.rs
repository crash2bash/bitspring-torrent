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
    net::{IpAddr, Ipv4Addr},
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
/// where the stranger cannot reach. Only trackers that are plainly somewhere else are kept.
/// (A link a person pastes into the dialog is theirs, and is not touched. And a name that
/// only resolves to a local address passes: that cannot be told without asking.)
///
/// The link is read with the parser the engine reads it with, and what goes on to the
/// engine is written out again from what was kept. A filter that read the link its own way
/// would pass whatever the two readings differ on: `%74r` is `tr` to one and not the other.
fn without_local_trackers(magnet: &str) -> String {
    let Ok(link) = tauri::Url::parse(magnet) else {
        // Not a link to the engine either.
        return magnet.to_owned();
    };
    let all = link.query_pairs().count();
    let kept: Vec<(String, String)> = link
        .query_pairs()
        .filter(|(key, value)| {
            let key = key.to_ascii_lowercase();
            if key == "tr" || key.starts_with("tr.") {
                may_be_asked(value)
            } else if key == "x.pe" {
                // A peer to connect to straight away. The engine does not read these today.
                host_elsewhere(&format!("http://{value}")).is_some()
            } else {
                true
            }
        })
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if kept.len() < all {
        tracing::info!("left out {} tracker(s) from a link the system handed over: not plainly on the internet", all - kept.len());
    }
    let mut out = tauri::Url::parse("magnet:?").expect("a magnet link with nothing in it");
    out.query_pairs_mut().clear().extend_pairs(&kept);
    out.into()
}

/// Whether a tracker named in a stranger's link may be asked: an ordinary tracker address
/// with one reading, at a host that is plainly not on this machine or the network around it.
fn may_be_asked(tracker: &str) -> bool {
    let Ok(url) = tauri::Url::parse(tracker) else {
        return false;
    };
    // What a tracker is asked over. Anything else is not a tracker.
    if !matches!(url.scheme(), "http" | "https" | "udp") {
        return false;
    }
    let Some((_, rest)) = tracker.split_once("://") else {
        return false;
    };
    // A name before the host ("tracker.example@127.0.0.1") and a backslash (a slash to some
    // readers and a letter to others) are how an address is made to look like another one.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains(['@', '\\']) || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    // Read once as it is and once as a web address. The second reading is the one in which
    // an address written oddly ("127.1", "2130706433", "0x7f000001") comes out as what it
    // is; a tracker the two readings place at different hosts is asked nothing.
    let (Some(as_it_is), Some(as_web)) = (url.host_str(), host_elsewhere(&format!("http://{rest}"))) else {
        return false;
    };
    as_it_is.eq_ignore_ascii_case(&as_web) || as_it_is.trim_matches(['[', ']']).eq_ignore_ascii_case(&as_web)
}

/// The host of a web address, if it is not on this machine or on a private network.
fn host_elsewhere(address: &str) -> Option<String> {
    let url = tauri::Url::parse(address).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']).to_owned();
    let local = match host.parse::<IpAddr>() {
        Ok(ip) => is_local_ip(ip),
        Err(_) => {
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            name.is_empty() || name == "localhost" || [".localhost", ".local", ".lan", ".internal", ".home.arpa"].iter().any(|end| name.ends_with(end))
        }
    };
    (!local).then_some(host)
}

fn is_local_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_broadcast()
                || ip.is_multicast()
                // "This network" (0.0.0.0/8), which a machine takes for itself.
                || a == 0
                // The range providers put their customers in (100.64.0.0/10).
                || (a == 100 && b & 0xc0 == 64)
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            // An IPv4 address carried inside an IPv6 one is still that address.
            let carried = |high: u16, low: u16| is_local_ip(IpAddr::V4(Ipv4Addr::new((high >> 8) as u8, high as u8, (low >> 8) as u8, low as u8)));
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                // Site-local addresses: long retired, still routed inside networks.
                || s[0] & 0xffc0 == 0xfec0
                // "::a.b.c.d", the NAT64 prefix, and 6to4.
                || (s[..6] == [0; 6] && carried(s[6], s[7]))
                || (s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] && carried(s[6], s[7]))
                || (s[0] == 0x2002 && carried(s[1], s[2]))
        }
    }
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

    /// The link's parts as the engine will read them.
    fn parts(link: &str, named: &str) -> Vec<String> {
        let url = tauri::Url::parse(link).unwrap();
        url.query_pairs().filter(|(key, _)| key == named).map(|(_, value)| value.into_owned()).collect()
    }

    const HASH: &str = "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel+%D1%84";

    #[test]
    fn links_from_a_browser() {
        let magnet = format!("{HASH}&tr=udp%3A%2F%2Ftracker.example%3A1337&tr=https://tracker.example.org/announce?key=1%26b");
        for given in [magnet.clone(), format!("  {magnet}\n")] {
            let link = link(&given).unwrap();
            // Written out anew, and saying what it said.
            assert_eq!(parts(&link, "xt"), ["urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10"]);
            assert_eq!(parts(&link, "dn"), ["Sintel ф"]);
            assert_eq!(parts(&link, "tr"), ["udp://tracker.example:1337", "https://tracker.example.org/announce?key=1&b"]);
        }
        assert!(link("MAGNET:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10").is_some());
        assert!(link("https://example.org/sintel.torrent").is_some());
        // What is no link to the engine either is left to it to say so.
        assert_eq!(link("magnet:").as_deref(), Some("magnet:?"));
    }

    #[test]
    fn trackers_a_stranger_may_not_name() {
        let real = ["udp://tracker.example:1337/announce", "https://93.184.216.34/announce", "http://[2606:2800:220:1::1]:6969/announce"];
        let kept: String = real.iter().map(|t| format!("&tr={t}")).collect();
        // What is on this machine or on the network around it is left out, however the
        // address is written; the rest stays.
        for local in [
            "http%3A%2F%2F127.0.0.1%3A8080%2Fadmin%3Freset%3D1",
            "http://localhost:631/",
            "http%3A%2F%2F192.168.0.1%2Fapply.cgi",
            "udp://10.0.0.5:6969",
            "http://172.16.4.4/announce",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.66/",
            "http://0.0.0.0:9000/",
            "http://0.1.2.3/",
            "udp://224.0.0.1:6969",
            "http://printer.local/",
            "http://nas.lan:8080/announce",
            "udp://LOCALHOST.:6969/announce",
            // Numbers that are addresses.
            "http://127.1/",
            "udp://2130706433:6969",
            "http://0x7f000001/",
            "udp://0177.0.0.1:6969",
            // IPv6, and IPv4 inside it.
            "http://[::1]:8080/",
            "http://[fd00::1]/announce",
            "http://[fe80::1]/announce",
            "http://[fec0::1]/announce",
            "http://[::ffff:127.0.0.1]/",
            "http://[::127.0.0.1]/",
            "http://[64:ff9b::c0a8:1]/",
            "http://[2002:c0a8:0001::1]/",
            // An address dressed as another.
            "http://tracker.example@127.0.0.1/",
            "http://tracker.example:pw@10.0.0.1/",
            "http://127.0.0.1%5C@tracker.example/",
            "http://tracker.example%5C.local/",
            // Not what a tracker is asked over.
            "file:///etc/passwd",
            "ftp://tracker.example/announce",
            "gopher://127.0.0.1:6379/_SET%20a%20b",
            "not an address",
            "",
        ] {
            let link = link(&format!("{HASH}&tr={local}{kept}")).unwrap();
            assert_eq!(parts(&link, "tr"), real, "{local}");
        }
    }

    #[test]
    fn a_tracker_named_so_that_only_the_engine_sees_it() {
        let local = "http://127.0.0.1:8080/";
        // The name of the part encoded, in capitals, numbered, broken by a tab (which the
        // parser takes out): the engine reads each of the first three as "tr".
        for named in ["%74r", "t%72", "t\tr", "TR", "tr.1", "Tr.2"] {
            let link = link(&format!("{HASH}&{named}={local}&tr=udp://tracker.example:1337")).unwrap();
            let url = tauri::Url::parse(&link).unwrap();
            assert!(url.query_pairs().all(|(_, value)| !value.contains("127.0.0.1")), "{named}: {link}");
            assert_eq!(parts(&link, "tr"), ["udp://tracker.example:1337"], "{named}");
        }
        // A peer to connect to at once, on this machine: not passed on either.
        let link = link(&format!("{HASH}&x.pe=127.0.0.1:22&x.pe=93.184.216.34:6881")).unwrap();
        assert_eq!(parts(&link, "x.pe"), ["93.184.216.34:6881"]);
        // A name is not looked up: only what says it is local is taken for it.
        assert!(may_be_asked("http://localhost.example.org/") && may_be_asked("udp://10.example.org:6969"));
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
