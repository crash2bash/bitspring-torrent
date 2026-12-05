//! Links that come from outside, written by a stranger: a magnet link clicked in a browser.
//! What such a link may make the engine ask, and of whom. Shared by the apps (through
//! [`crate::incoming`], and the C door's `outside_link`), so that every front end reads a
//! stranger's link the same way, by the parser the engine itself reads links with.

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
pub fn without_local_trackers(magnet: &str) -> String {
    let Ok(link) = url::Url::parse(magnet) else {
        // Not a link to the engine either.
        return magnet.to_owned();
    };
    let all = link.query_pairs().count();
    let kept: Vec<(String, String)> = link
        .query_pairs()
        .filter(|(key, value)| {
            let key = key.to_ascii_lowercase();
            // A web seed ("ws") is asked like a tracker, by whoever wrote the link.
            if key == "tr" || key.starts_with("tr.") || key == "ws" {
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
    let mut out = url::Url::parse("magnet:?").expect("a magnet link with nothing in it");
    out.query_pairs_mut().clear().extend_pairs(&kept);
    out.into()
}

/// Whether a tracker named in a stranger's link may be asked: an ordinary tracker address
/// with one reading, at a host that is plainly not on this machine or the network around it.
pub fn may_be_asked(tracker: &str) -> bool {
    let Ok(url) = url::Url::parse(tracker) else {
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

/// The host of a web address, if it is not on this machine or on a private network (by the
/// engine's reading of those, which is the one it asks trackers by).
fn host_elsewhere(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    let host = url.host_str()?.trim_matches(['[', ']']).to_owned();
    (!crate::is_local_host(&host)).then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_not_looked_up() {
        // Only what says it is local is taken for it; a name that only resolves to a local
        // address cannot be told without asking.
        assert!(may_be_asked("http://localhost.example.org/") && may_be_asked("udp://10.example.org:6969"));
        assert!(!may_be_asked("http://127.0.0.1:8080/") && !may_be_asked("udp://192.168.1.1:6969"));
    }

    #[test]
    fn local_trackers_and_web_seeds_are_left_out() {
        let link = without_local_trackers("magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&tr=http://127.0.0.1:8080/&ws=http://192.168.1.1/f/&tr=udp://tracker.example:1337");
        assert!(!link.contains("127.0.0.1") && !link.contains("192.168.1.1"), "{link}");
        assert!(link.contains("tracker.example"), "{link}");
    }
}
