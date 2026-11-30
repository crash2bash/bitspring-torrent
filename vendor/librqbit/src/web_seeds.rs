//! Ours (not rqbit's): web seeds, the addresses on the web a torrent's files can be had
//! from besides its peers (BEP 19, the `url-list` of a .torrent file and the `ws=` of a
//! magnet link).
//!
//! Here is what does not depend on a torrent running: the list of a torrent's web seeds
//! with what is known of each, kept for as long as the torrent is in the session, where
//! the list comes from, and how a file's address is made of a web seed's. Asking them
//! is in `torrent_state/live/web_seed.rs`.

use std::path::{Component, Path};

use bencode::BencodeValue;
use buffers::ByteBuf;
use parking_lot::Mutex;
use tokio::sync::Notify;
use url::Url;

/// Where a web seed stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSeedState {
    /// Not asked: the torrent is stopped, or wants nothing just now.
    Idle,
    /// It gave what it was last asked for.
    Working,
    /// It did not (the row's message says why). It is asked again later, unless it
    /// failed too often or gave what is not the torrent's.
    Failed,
    /// It is on this machine or the local network, where no torrent may send requests
    /// unless the session is told that trackers and web seeds there are meant.
    Refused,
    /// Not one that can be asked: not an http(s) address, or a server that does not
    /// give parts of a file.
    Unsupported,
}

/// A web seed and what is known of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSeedRow {
    pub url: Url,
    pub state: WebSeedState,
    /// What went wrong, in the words of whatever said so.
    pub message: Option<String>,
    /// What it has given since the torrent was added to this session: bytes, and the
    /// pieces that were whole with them.
    pub downloaded_bytes: u64,
    pub pieces: u64,
}

/// The web seeds of one torrent.
#[derive(Default)]
pub struct WebSeeds {
    rows: Mutex<Vec<WebSeedRow>>,
    /// The list was changed: whoever asks the seeds looks at it again.
    changed: Notify,
}

impl WebSeeds {
    /// In the order given, each address once.
    pub fn new(urls: impl IntoIterator<Item = Url>) -> Self {
        let seeds = Self::default();
        seeds.add(urls);
        seeds
    }

    pub fn urls(&self) -> Vec<Url> {
        self.rows.lock().iter().map(|r| r.url.clone()).collect()
    }

    pub fn rows(&self) -> Vec<WebSeedRow> {
        self.rows.lock().clone()
    }

    /// Adds the ones that are not there yet; says how many that was.
    pub fn add(&self, urls: impl IntoIterator<Item = Url>) -> usize {
        let mut rows = self.rows.lock();
        let before = rows.len();
        for url in urls {
            if !rows.iter().any(|r| r.url == url) {
                rows.push(WebSeedRow {
                    url,
                    state: WebSeedState::Idle,
                    message: None,
                    downloaded_bytes: 0,
                    pieces: 0,
                });
            }
        }
        let added = rows.len() - before;
        drop(rows);
        if added > 0 {
            self.changed.notify_waiters();
        }
        added
    }

    /// Takes them off the list; says how many were on it.
    pub fn remove(&self, urls: &[Url]) -> usize {
        let mut rows = self.rows.lock();
        let before = rows.len();
        rows.retain(|r| !urls.contains(&r.url));
        let removed = before - rows.len();
        drop(rows);
        if removed > 0 {
            self.changed.notify_waiters();
        }
        removed
    }

    /// Resolves when the list is changed after this was called.
    pub(crate) fn changed(&self) -> impl std::future::Future<Output = ()> + '_ {
        self.changed.notified()
    }

    pub(crate) fn set(&self, url: &Url, state: WebSeedState, message: Option<String>) {
        if let Some(row) = self.rows.lock().iter_mut().find(|r| r.url == *url) {
            row.state = state;
            row.message = message;
        }
    }

    /// It gave so many bytes, and with them a whole piece or not.
    pub(crate) fn gave(&self, url: &Url, bytes: u64, piece: bool) {
        if let Some(row) = self.rows.lock().iter_mut().find(|r| r.url == *url) {
            row.downloaded_bytes += bytes;
            row.pieces += u64::from(piece);
        }
    }

    /// It is not asked any more (the torrent stopped): one that was giving is idle.
    pub(crate) fn rest(&self, url: &Url) {
        if let Some(row) = self.rows.lock().iter_mut().find(|r| r.url == *url)
            && row.state == WebSeedState::Working
        {
            row.state = WebSeedState::Idle;
        }
    }
}

/// The addresses as they are written, those that are addresses.
pub(crate) fn parse(urls: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<Url> {
    urls.into_iter()
        .filter_map(|u| Url::parse(u.as_ref().trim()).ok())
        .collect()
}

/// The web seeds a .torrent file names: its `url-list`, one address or a list of them.
pub(crate) fn of_torrent(torrent_bytes: &[u8]) -> Vec<Url> {
    let Ok(BencodeValue::Dict(torrent)) = bencode::dyn_from_bytes::<ByteBuf>(torrent_bytes)
    else {
        return Vec::new();
    };
    let text = |v: &BencodeValue<ByteBuf>| match v {
        BencodeValue::Bytes(b) => std::str::from_utf8(b.0).ok().map(str::to_owned),
        _ => None,
    };
    match torrent.get(&ByteBuf(b"url-list")) {
        Some(BencodeValue::List(list)) => parse(list.iter().filter_map(text)),
        Some(one) => parse(text(one)),
        None => Vec::new(),
    }
}

/// The web seeds a magnet link names: its `ws=` parts.
pub(crate) fn of_magnet(link: &str) -> Vec<Url> {
    let Ok(link) = Url::parse(link) else {
        return Vec::new();
    };
    parse(
        link.query_pairs()
            .filter(|(key, _)| key == "ws")
            .map(|(_, value)| value.into_owned()),
    )
}

/// Where a web seed has a file of the torrent. A web seed of a torrent of several
/// files is a folder: the torrent's name is under it, and the file's path under that.
/// One of a single file is the file itself, unless it ends in a slash and is the
/// folder the file is in. `None` for a path that is not one inside the torrent.
pub(crate) fn file_url(
    seed: &Url,
    torrent_name: Option<&str>,
    several_files: bool,
    path_in_torrent: &Path,
) -> Option<Url> {
    let folder = several_files || seed.path().ends_with('/');
    if !folder {
        return Some(seed.clone());
    }
    let mut url = seed.clone();
    {
        let mut segments = url.path_segments_mut().ok()?;
        segments.pop_if_empty();
        if several_files {
            segments.push(torrent_name?);
        }
        for part in path_in_torrent.components() {
            match part {
                Component::Normal(part) => segments.push(part.to_str()?),
                _ => return None,
            };
        }
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn where_a_file_is() {
        let file = |seed: &str, several, path: &str| {
            file_url(&url(seed), Some("My Torrent"), several, Path::new(path))
                .map(|u| u.to_string())
        };
        // A single file: the address is the file, or the folder it is in.
        assert_eq!(file("http://a.example/pub/file.iso", false, "file.iso").unwrap(), "http://a.example/pub/file.iso");
        assert_eq!(file("http://a.example/pub/", false, "file.iso").unwrap(), "http://a.example/pub/file.iso");
        // Several: the torrent's name, then the path, whether the address ends in a slash
        // or not; what an address cannot have in it as it is, is written as it can.
        let wanted = "http://a.example/pub/My%20Torrent/Extras/a%20%231.mkv";
        assert_eq!(file("http://a.example/pub/", true, "Extras/a #1.mkv").unwrap(), wanted);
        assert_eq!(file("http://a.example/pub", true, "Extras/a #1.mkv").unwrap(), wanted);
        // What the address asks with stays.
        assert_eq!(file("http://a.example/get/?key=1", false, "f.bin").unwrap(), "http://a.example/get/f.bin?key=1");
        // A path that leads out of the torrent is not asked for.
        assert_eq!(file("http://a.example/pub/", true, "../../etc/passwd"), None);
        assert_eq!(file("http://a.example/pub/", true, "/etc/passwd"), None);
    }

    #[test]
    fn named_by_a_torrent_file() {
        let one = b"d8:announce18:http://t.example/a8:url-list21:http://a.example/pub/e";
        assert_eq!(of_torrent(one), vec![url("http://a.example/pub/")]);
        let several = b"d8:url-listl21:http://a.example/pub/22:https://b.example/pub/9:not a urlee";
        assert_eq!(of_torrent(several), vec![url("http://a.example/pub/"), url("https://b.example/pub/")]);
        assert!(of_torrent(b"d8:announce18:http://t.example/ae").is_empty());
        assert!(of_torrent(b"not a torrent").is_empty());
    }

    #[test]
    fn named_by_a_magnet_link() {
        let link = "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel&ws=https%3A%2F%2Fa.example%2Fpub%2F&tr=udp%3A%2F%2Ft.example%3A1337&ws=http://b.example/f.mp4";
        assert_eq!(of_magnet(link), vec![url("https://a.example/pub/"), url("http://b.example/f.mp4")]);
        assert!(of_magnet("magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10").is_empty());
    }

    #[test]
    fn the_list() {
        let seeds = WebSeeds::new([url("http://a.example/"), url("http://b.example/"), url("http://a.example/")]);
        assert_eq!(seeds.urls(), vec![url("http://a.example/"), url("http://b.example/")]);
        assert_eq!(seeds.add([url("http://b.example/"), url("http://c.example/")]), 1);
        seeds.set(&url("http://a.example/"), WebSeedState::Working, None);
        seeds.gave(&url("http://a.example/"), 100, false);
        seeds.gave(&url("http://a.example/"), 28, true);
        seeds.set(&url("http://b.example/"), WebSeedState::Failed, Some("HTTP 404".into()));
        // The torrent stops: one that was giving is idle, one that failed still says why.
        for u in seeds.urls() {
            seeds.rest(&u);
        }
        let rows = seeds.rows();
        assert_eq!((rows[0].state, rows[0].downloaded_bytes, rows[0].pieces), (WebSeedState::Idle, 128, 1));
        assert_eq!((rows[1].state, rows[1].message.as_deref()), (WebSeedState::Failed, Some("HTTP 404")));
        assert_eq!(seeds.remove(&[url("http://a.example/"), url("http://x.example/")]), 1);
        assert_eq!(seeds.urls().len(), 2);
    }
}
