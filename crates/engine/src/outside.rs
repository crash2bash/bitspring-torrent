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
/// would pass whatever the two readings differ on: `%74r` is `tr` to one and not the
/// other, and `x.pe.1` is a peer to one and nothing to the other.
pub fn without_local_trackers(magnet: &str) -> String {
    let Ok(mut link) = torrent_core::magnet::Magnet::parse(magnet) else {
        // Not a link to the engine either.
        return magnet.to_owned();
    };
    let all = link.trackers.len() + link.web_seeds.len() + link.exact_sources.len() + link.peers.len();
    // A web seed and a place the torrent's file is to be had at are asked as a tracker
    // is, of whoever wrote the link; a peer is gone to straight away.
    for asked in [&mut link.trackers, &mut link.web_seeds, &mut link.exact_sources] {
        asked.retain(|address| may_be_asked(address));
    }
    link.peers.retain(|peer| host_elsewhere(&format!("http://{peer}")).is_some());
    let kept = link.trackers.len() + link.web_seeds.len() + link.exact_sources.len() + link.peers.len();
    if kept < all {
        tracing::info!("left out {} address(es) from a link the system handed over: not plainly on the internet", all - kept);
    }
    link.to_link()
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

/// Whether a host, as an address has it written, is this machine or the local network by
/// its look alone: an address written out that not anybody could go to, or a name of the
/// kinds that are only ever local, or one that may be read as an address written short.
/// (What another name points to is found out when a tracker is asked.)
pub fn is_local_host(host: &str) -> bool {
    use torrent_core::reach::{Reach, ends_in_a_number, local_by_its_look, reach};
    let host = host.trim_matches(['[', ']']);
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => reach(ip) != Reach::World,
        Err(_) => host.is_empty() || local_by_its_look(host) || ends_in_a_number(host),
    }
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

    #[test]
    fn what_the_engine_reads_in_a_link_is_what_is_filtered() {
        // Numbered, in capitals, escaped: each is read by the engine as what it is, and so
        // left out here as that.
        let hash = "08ada5a7a6183aae1e09d831df6748d566095a10";
        let link = without_local_trackers(&format!(
            "MAGNET:?xt=urn:btih:{hash}&X.PE.1=192.168.1.20:6881&x.pe=10.0.0.1:51413&ws.2=http://127.0.0.1/f&TR.3=http%3A%2F%2F192.168.1.1%2Fannounce&xs=http://localhost/a.torrent&x.pe=203.0.113.5:6881&x.pe=93.184.216.34:6881"
        ));
        let read = torrent_core::magnet::Magnet::parse(&link).unwrap();
        assert!(read.trackers.is_empty() && read.web_seeds.is_empty() && read.exact_sources.is_empty(), "{link}");
        // Of the peers, the one anybody could go to: not those of a network of somebody's
        // own, nor one at an address kept for writing examples with, where nobody is.
        assert_eq!(read.peers, ["93.184.216.34:6881"]);
        assert_eq!(ids_of(&read), hash);
        // What is no link to the engine is passed on as it is: it goes nowhere there either.
        assert_eq!(without_local_trackers("magnet:?dn=nothing"), "magnet:?dn=nothing");
    }

    fn ids_of(link: &torrent_core::magnet::Magnet) -> String {
        torrent_core::ids::to_hex(&link.info_hash.id())
    }
}
