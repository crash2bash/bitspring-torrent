//! Feeds of torrents: reading RSS 2.0 and Atom, keeping what they had, and the rules that
//! download from them by themselves.
//!
//! What a feed is asked for, and when, is the engine's ([`crate::Engine`]); here is what
//! is done with the answer.

use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::Context;
use quick_xml::events::{BytesStart, Event};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use crate::model::{Feed, FeedItem, FeedRule, FeedsView};

/// How many entries of a feed are kept: what it has now and what it had before, newest first.
const ITEMS_KEPT: usize = 300;

/// How often feeds are asked unless the person says otherwise, in minutes.
pub(crate) const EVERY_MINUTES: u32 = 30;

/// The feeds, their entries and the rules, as kept in `rss.json` in the state folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Feeds {
    pub feeds: Vec<Feed>,
    pub rules: Vec<FeedRule>,
    pub every_minutes: u32,
    pub auto: bool,
}

impl Default for Feeds {
    fn default() -> Self {
        Self { feeds: Vec::new(), rules: Vec::new(), every_minutes: EVERY_MINUTES, auto: true }
    }
}

impl Feeds {
    pub fn load(file: &Path) -> Self {
        match std::fs::read(file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!("{}: {e}; starting with no feeds", file.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, file: &Path) -> anyhow::Result<()> {
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self)?).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, file).with_context(|| format!("replacing {}", file.display()))
    }

    pub fn view(&self, checking: Vec<String>) -> FeedsView {
        FeedsView { feeds: self.feeds.clone(), rules: self.rules.clone(), every_minutes: self.every_minutes, auto: self.auto, checking }
    }
}

// ---------------------------------------------------------------- reading a feed

/// What a feed said: its title and its entries, in its order.
#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub title: Option<String>,
    pub items: Vec<Entry>,
}

/// One entry as the feed has it.
#[derive(Debug, Default, Clone)]
pub(crate) struct Entry {
    pub id: Option<String>,
    pub title: String,
    pub link: Option<String>,
    /// Enclosures and Atom links, with their types: where the .torrent file is, as a rule.
    pub enclosures: Vec<(String, Option<String>)>,
    pub magnet: Option<String>,
    pub info_hash: Option<String>,
    pub published: Option<u64>,
    pub size: Option<u64>,
}

impl Entry {
    /// What to add: an enclosure that is a torrent, a magnet link it gives, its link when
    /// that is a torrent, a magnet link made of the info hash it gives; failing all those,
    /// any enclosure, and last of all its link, which may be a page and not a torrent.
    fn torrent(&self) -> Option<String> {
        let is_torrent = |url: &str, kind: Option<&str>| {
            kind.is_some_and(|k| k.eq_ignore_ascii_case("application/x-bittorrent"))
                || url.starts_with("magnet:")
                || url.split(['?', '#']).next().is_some_and(|u| u.to_ascii_lowercase().ends_with(".torrent"))
        };
        let link_is = self.link.as_deref().filter(|l| is_torrent(l, None));
        self.enclosures
            .iter()
            .find(|(url, kind)| is_torrent(url, kind.as_deref()))
            .map(|(url, _)| url.clone())
            .or_else(|| self.magnet.clone())
            .or_else(|| link_is.map(str::to_owned))
            .or_else(|| {
                let hash = self.info_hash.as_deref()?.trim();
                (hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| format!("magnet:?xt=urn:btih:{}", hash.to_ascii_lowercase()))
            })
            .or_else(|| self.enclosures.first().map(|(url, _)| url.clone()))
            .or_else(|| self.link.clone())
    }
}

/// The text of a feed: in the encoding its XML declaration names (feeds in windows-1251
/// are not rare), UTF-8 when it names none.
fn text_of(bytes: &[u8]) -> Cow<'_, str> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]);
    let declared = head.strip_prefix("<?xml").and_then(|rest| {
        let rest = &rest[..rest.find("?>")?];
        let at = rest.find("encoding")?;
        let value = rest[at + "encoding".len()..].trim_start().strip_prefix('=')?.trim_start();
        let quote = value.chars().next().filter(|c| *c == '"' || *c == '\'')?;
        Some(value[1..].split(quote).next()?.to_owned())
    });
    let encoding = declared.and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes())).unwrap_or(encoding_rs::UTF_8);
    encoding.decode_with_bom_removal(bytes).0
}

/// What an element is called without its namespace's prefix, lower-cased: `torrent:magnetURI`
/// and `magnetURI` are both `magneturi`.
fn local(e: &BytesStart) -> String {
    String::from_utf8_lossy(e.local_name().as_ref()).to_ascii_lowercase()
}

fn attribute(e: &BytesStart, name: &str) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.local_name().as_ref().eq_ignore_ascii_case(name.as_bytes())).and_then(|a| {
        a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok().map(|v| v.trim().to_owned())
    })
}

/// Seconds since 1970 of a date as feeds write it: RFC 2822 in RSS, RFC 3339 in Atom.
fn date(text: &str) -> Option<u64> {
    let text = text.trim();
    chrono::DateTime::parse_from_rfc2822(text)
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(text))
        .ok()
        .and_then(|d| u64::try_from(d.timestamp()).ok())
}

/// Reads an RSS 2.0 or Atom feed. Elements it does not know are passed by.
pub(crate) fn parse(bytes: &[u8]) -> anyhow::Result<Parsed> {
    let text = text_of(bytes);
    let mut reader = quick_xml::Reader::from_str(&text);
    let mut parsed = Parsed::default();
    // The elements we are in, by their local names, and the text of the innermost.
    let mut path: Vec<String> = Vec::new();
    let mut buffer = String::new();
    let mut entry: Option<Entry> = None;
    let mut is_feed = false;

    loop {
        let event = reader.read_event().with_context(|| format!("not a feed: the XML breaks at byte {}", reader.buffer_position()))?;
        match event {
            Event::Start(e) => {
                let name = local(&e);
                if path.is_empty() {
                    anyhow::ensure!(matches!(name.as_str(), "rss" | "feed" | "rdf"), "not a feed: it is <{name}>");
                    is_feed = true;
                }
                if matches!(name.as_str(), "item" | "entry") {
                    entry = Some(Entry::default());
                }
                if let Some(entry) = entry.as_mut() {
                    take_attributes(entry, &name, &e);
                }
                path.push(name);
                buffer.clear();
            }
            Event::Empty(e) => {
                if let Some(entry) = entry.as_mut() {
                    take_attributes(entry, &local(&e), &e);
                }
            }
            Event::Text(t) => buffer.push_str(&t.xml10_content().unwrap_or_default()),
            Event::CData(t) => buffer.push_str(&t.decode().unwrap_or_default()),
            Event::GeneralRef(r) => match r.resolve_char_ref() {
                Ok(Some(c)) => buffer.push(c),
                _ => {
                    let name = r.decode().unwrap_or_default();
                    match quick_xml::escape::resolve_predefined_entity(&name) {
                        Some(s) => buffer.push_str(s),
                        None => {
                            buffer.push('&');
                            buffer.push_str(&name);
                            buffer.push(';');
                        }
                    }
                }
            },
            Event::End(_) => {
                let Some(name) = path.pop() else { break };
                let value = std::mem::take(&mut buffer).trim().to_owned();
                if matches!(name.as_str(), "item" | "entry") {
                    if let Some(done) = entry.take() {
                        parsed.items.push(done);
                    }
                    continue;
                }
                match entry.as_mut() {
                    Some(entry) if !value.is_empty() => match name.as_str() {
                        "title" => entry.title = value,
                        "guid" | "id" => entry.id = Some(value),
                        // Atom's link is in its attributes; RSS's is the text.
                        "link" => entry.link = entry.link.take().or(Some(value)),
                        "magneturi" => entry.magnet = Some(value),
                        "infohash" => entry.info_hash = Some(value),
                        "pubdate" | "published" | "updated" | "date" => {
                            entry.published = entry.published.or_else(|| date(&value));
                        }
                        "contentlength" => entry.size = entry.size.or_else(|| value.parse().ok()),
                        _ => {}
                    },
                    Some(_) => {}
                    // The feed's own title: the first title not in an entry, nor in its image.
                    None if name == "title" && parsed.title.is_none() && !path.iter().any(|p| p == "image") => {
                        parsed.title = Some(value).filter(|v| !v.is_empty());
                    }
                    None => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    anyhow::ensure!(is_feed, "not a feed: there is no RSS or Atom in it");
    Ok(parsed)
}

/// What an element of an entry says in its attributes: an enclosure's address, type and
/// size, an Atom link's.
fn take_attributes(entry: &mut Entry, name: &str, e: &BytesStart) {
    match name {
        "enclosure" => {
            if let Some(url) = attribute(e, "url") {
                entry.enclosures.push((url, attribute(e, "type")));
            }
            entry.size = entry.size.or_else(|| attribute(e, "length")?.parse().ok().filter(|n| *n > 0));
        }
        "link" => {
            let Some(href) = attribute(e, "href") else { return };
            match attribute(e, "rel").as_deref() {
                Some("enclosure") => {
                    entry.enclosures.push((href, attribute(e, "type")));
                    entry.size = entry.size.or_else(|| attribute(e, "length")?.parse().ok().filter(|n| *n > 0));
                }
                None | Some("alternate") => entry.link = entry.link.take().or(Some(href)),
                _ => {}
            }
        }
        _ => {}
    }
}

/// Whether an address is a web page's: http or https.
fn is_web(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// An address as it may be written down where others may read it (a log): without what
/// is a key or a password in it, which the addresses of private trackers' feeds and
/// torrents carry (`?passkey=...`, `user:password@`). A magnet link is its info hash.
pub(crate) fn shown(address: &str) -> String {
    if let Some(rest) = address.strip_prefix("magnet:?") {
        let hash = rest.split('&').find_map(|p| p.strip_prefix("xt=urn:btih:")).unwrap_or("…");
        return format!("magnet:?xt=urn:btih:{hash}");
    }
    match url::Url::parse(address) {
        Ok(mut u) => {
            let hidden = u.query().is_some() || !u.username().is_empty() || u.password().is_some();
            u.set_query(None);
            u.set_fragment(None);
            let _ = u.set_username("");
            let _ = u.set_password(None);
            if hidden { format!("{u}?…") } else { u.to_string() }
        }
        Err(_) => "(an address that does not parse)".to_owned(),
    }
}

/// Takes what a feed said into what is kept of it. Entries it had before keep what is known
/// of them (read, added); new ones go on top in the feed's order. Says which are new.
pub(crate) fn merge(feed: &mut Feed, parsed: Parsed, now: u64) -> Vec<String> {
    let first_look = feed.checked_at.is_none();
    if !feed.named
        && let Some(title) = parsed.title
    {
        feed.name = title;
    }
    let mut fresh = Vec::new();
    let mut new_ids = Vec::new();
    for e in parsed.items {
        let torrent = e.torrent();
        let id = e.id.clone().or_else(|| e.link.clone()).or_else(|| torrent.clone()).unwrap_or_else(|| e.title.clone());
        if id.is_empty() || feed.items.iter().chain(fresh.iter()).any(|i: &FeedItem| i.id == id) {
            continue;
        }
        // A page is opened in the browser when asked for: a web page, and nothing else a
        // feed may name (a file on this machine, another program's scheme).
        let page = e.link.clone().filter(|l| Some(l) != torrent.as_ref() && is_web(l));
        new_ids.push(id.clone());
        fresh.push(FeedItem {
            id,
            title: if e.title.is_empty() { "—".to_owned() } else { e.title },
            torrent,
            page,
            published: e.published,
            size: e.size,
            seen_at: now,
            first_look,
            read: false,
            added: false,
        });
    }
    fresh.append(&mut feed.items);
    fresh.truncate(ITEMS_KEPT);
    feed.items = fresh;
    feed.checked_at = Some(now);
    feed.error = None;
    if first_look { Vec::new() } else { new_ids }
}

// ---------------------------------------------------------------- rules

/// What a title is matched with: a rule's words, or its own regular expression.
enum Condition {
    /// Groups of words, any group to be there whole: each word, made a pattern of its own.
    Words(Vec<Vec<Regex>>),
    Regex(Regex),
}

impl Condition {
    /// `None` for nothing written: no condition.
    fn new(text: &str, regex: bool) -> anyhow::Result<Option<Self>> {
        let case_blind = |source: &str| RegexBuilder::new(source).case_insensitive(true).size_limit(1 << 20).build();
        if regex {
            let text = text.trim();
            return Ok((!text.is_empty()).then(|| case_blind(text)).transpose()?.map(Self::Regex));
        }
        // Words apart are all to be there, in any order; `|` between groups of them is
        // "or"; `*` and `?` stand for any letters, or one. Nothing else is special.
        let groups: Vec<Vec<Regex>> = text
            .split('|')
            .map(|group| {
                group
                    .split_whitespace()
                    .map(|w| case_blind(&regex::escape(w).replace(r"\*", ".*").replace(r"\?", ".")))
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|g| !g.is_empty())
            .collect();
        Ok((!groups.is_empty()).then_some(Self::Words(groups)))
    }

    fn holds(&self, title: &str) -> bool {
        match self {
            Self::Words(groups) => groups.iter().any(|g| g.iter().all(|w| w.is_match(title))),
            Self::Regex(re) => re.is_match(title),
        }
    }
}

/// A rule's conditions, made once and matched with many titles.
pub(crate) struct Matcher {
    must: Option<Condition>,
    must_not: Option<Condition>,
}

impl Matcher {
    pub fn new(rule: &FeedRule) -> anyhow::Result<Self> {
        Ok(Self {
            must: Condition::new(&rule.must, rule.regex).context("what a title must have")?,
            must_not: Condition::new(&rule.must_not, rule.regex).context("what a title must not have")?,
        })
    }

    pub fn matches(&self, title: &str) -> bool {
        self.must.as_ref().is_none_or(|c| c.holds(title)) && !self.must_not.as_ref().is_some_and(|c| c.holds(title))
    }
}

static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\bS(\d{1,2})[ ._-]?E(\d{1,3})(?:[ ._-]?E?(\d{1,3}))?\b|\b(\d{1,2})x(\d{2,3})\b)").unwrap()
});

/// The episode a title is of, the same however a release writes it: "Show.S01E05.1080p",
/// "Show - 1x05" and "Show S1E5" are all "S01E05"; a double episode is "S01E05-E06".
pub(crate) fn episode(title: &str) -> Option<String> {
    let c = EPISODE.captures(title)?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<u32>().ok());
    if let (Some(s), Some(e)) = (n(1), n(2)) {
        return Some(match n(3) {
            Some(to) if to > e => format!("S{s:02}E{e:02}-E{to:02}"),
            _ => format!("S{s:02}E{e:02}"),
        });
    }
    Some(format!("S{:02}E{:02}", n(4)?, n(5)?))
}

/// Whether a rule looks at this feed.
pub(crate) fn rule_looks_at(rule: &FeedRule, feed: &str) -> bool {
    rule.feeds.is_empty() || rule.feeds.iter().any(|f| f == feed)
}

/// The folder a rule's torrents go to, as the engine's `add` takes it.
pub(crate) fn rule_folder(rule: &FeedRule) -> Option<String> {
    rule.folder.as_ref().map(|f: &PathBuf| f.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torrent="http://xmlns.ezrss.it/0.1/">
  <channel>
    <title>Open films &amp; more</title>
    <image><title>Logo</title></image>
    <item>
      <title><![CDATA[Sintel (2010) 1080p]]></title>
      <link>https://example.org/film/sintel</link>
      <guid isPermaLink="false">sintel-1080</guid>
      <pubDate>Tue, 28 Sep 2010 12:00:00 +0000</pubDate>
      <enclosure url="https://example.org/dl/sintel.torrent" length="1234" type="application/x-bittorrent"/>
    </item>
    <item>
      <title>Big Buck Bunny &#8212; 60fps</title>
      <link>magnet:?xt=urn:btih:dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c</link>
    </item>
    <item>
      <title>Tears of Steel</title>
      <link>https://example.org/film/tos</link>
      <torrent:infoHash>209C8226B299B308BEAF2B9CD3FB49212DBD13EC</torrent:infoHash>
      <torrent:contentLength>734003200</torrent:contentLength>
    </item>
  </channel>
</rss>"#;

    #[test]
    fn an_rss_feed() {
        let p = parse(RSS.as_bytes()).unwrap();
        assert_eq!(p.title.as_deref(), Some("Open films & more"));
        let t: Vec<(String, Option<String>)> = p.items.iter().map(|e| (e.title.clone(), e.torrent())).collect();
        assert_eq!(
            t,
            [
                ("Sintel (2010) 1080p".to_owned(), Some("https://example.org/dl/sintel.torrent".to_owned())),
                ("Big Buck Bunny — 60fps".to_owned(), Some("magnet:?xt=urn:btih:dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c".to_owned())),
                ("Tears of Steel".to_owned(), Some("magnet:?xt=urn:btih:209c8226b299b308beaf2b9cd3fb49212dbd13ec".to_owned())),
            ]
        );
        assert_eq!((p.items[0].size, p.items[0].published), (Some(1234), Some(1285675200)));
        assert_eq!(p.items[2].size, Some(734003200));
    }

    #[test]
    fn an_atom_feed_in_windows_1251() {
        let atom = "<?xml version='1.0' encoding='windows-1251'?>\n<feed xmlns=\"http://www.w3.org/2005/Atom\"><title>Раздачи</title>\
            <entry><id>urn:1</id><title>Фильм S02E03 720p</title><updated>2026-11-30T10:00:00+03:00</updated>\
            <link href=\"https://example.org/t/1\"/><link rel=\"enclosure\" type=\"application/x-bittorrent\" length=\"77\" href=\"https://example.org/dl/1\"/></entry></feed>";
        let (bytes, _, _) = encoding_rs::WINDOWS_1251.encode(atom);
        let p = parse(&bytes).unwrap();
        assert_eq!(p.title.as_deref(), Some("Раздачи"));
        let e = &p.items[0];
        assert_eq!((e.title.as_str(), e.id.as_deref(), e.link.as_deref()), ("Фильм S02E03 720p", Some("urn:1"), Some("https://example.org/t/1")));
        assert_eq!((e.torrent().as_deref(), e.size, e.published), (Some("https://example.org/dl/1"), Some(77), Some(1796022000)));
    }

    #[test]
    fn what_is_not_a_feed() {
        assert!(parse(b"<html><body>Not found</body></html>").unwrap_err().to_string().contains("<html>"));
        assert!(parse(b"just text").is_err());
        assert!(parse(b"<rss><channel><item><title>broken</channel>").is_err());
    }

    #[test]
    fn new_entries_and_old_ones() {
        let mut feed = Feed { url: "u".into(), name: "u".into(), named: false, items: vec![], checked_at: None, error: None };
        // The first look: everything is there already, nothing is new.
        assert!(merge(&mut feed, parse(RSS.as_bytes()).unwrap(), 100).is_empty());
        assert_eq!((feed.name.as_str(), feed.items.len()), ("Open films & more", 3));
        assert!(feed.items.iter().all(|i| i.first_look));
        feed.items[0].read = true;
        // Later: one more on top, the others as they were.
        let later = RSS.replace("<item>", "<item><title>Cosmos Laundromat</title><guid>cl</guid></item><item>");
        let later = later.replacen("<item><title>Cosmos Laundromat</title><guid>cl</guid></item>", "", 1);
        let new = merge(&mut feed, parse(later.as_bytes()).unwrap(), 200);
        assert_eq!(new, ["cl"]);
        assert_eq!(feed.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>()[..2], ["cl", "sintel-1080"]);
        assert!(feed.items[1].read && !feed.items[0].first_look && feed.items[0].seen_at == 200);
        // A name of one's own stays.
        feed.named = true;
        feed.name = "Films".into();
        merge(&mut feed, parse(RSS.as_bytes()).unwrap(), 300);
        assert_eq!(feed.name, "Films");
    }

    fn rule(must: &str, must_not: &str, regex: bool) -> Matcher {
        Matcher::new(&FeedRule { must: must.into(), must_not: must_not.into(), regex, ..Default::default() }).unwrap()
    }

    #[test]
    fn what_rules_match() {
        let title = "The.Expanse.S06E03.1080p.WEB.h264-GROUP";
        assert!(rule("", "", false).matches(title));
        assert!(rule("expanse 1080p", "", false).matches(title));
        assert!(rule("1080p expanse", "", false).matches(title));
        assert!(!rule("expanse 720p", "", false).matches(title));
        assert!(rule("expanse 720p | expanse 1080p", "", false).matches(title));
        assert!(rule("the*s06", "", false).matches(title));
        assert!(!rule("expanse", "web | hdtv", false).matches(title));
        assert!(rule("expanse", "hdtv", false).matches(title));
        // Brackets and dots are letters like any, not regular expressions.
        assert!(rule("[EP] (2001)", "", false).matches("Breaking Benjamin [EP] (2001)"));
        assert!(!rule("a.c", "", false).matches("abc"));
        // A rule's own regular expression.
        assert!(rule(r"S0[56]E\d+", "", true).matches(title));
        assert!(!rule(r"^expanse", "", true).matches(title));
        assert!(Matcher::new(&FeedRule { must: "(".into(), regex: true, ..Default::default() }).is_err());
    }

    #[test]
    fn what_is_written_down_of_an_address() {
        assert_eq!(shown("https://tracker.example/rss.php?passkey=SECRET&cat=5"), "https://tracker.example/rss.php?…");
        assert_eq!(shown("https://me:SECRET@feeds.example/a.xml"), "https://feeds.example/a.xml?…");
        assert_eq!(shown("https://feeds.example/a.xml"), "https://feeds.example/a.xml");
        assert_eq!(shown("magnet:?xt=urn:btih:abc&dn=x&tr=https%3A%2F%2Ft.example%2Fannounce%3Fpasskey%3DSECRET"), "magnet:?xt=urn:btih:abc");
        // A feed's link that is not a web page is not kept as one.
        let feed = parse(br#"<rss><channel><item><title>a</title><guid>1</guid><link>file:///etc/passwd</link><enclosure url="magnet:?xt=urn:btih:dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c" type="application/x-bittorrent"/></item></channel></rss>"#).unwrap();
        let mut kept = Feed { url: "u".into(), name: "u".into(), named: false, items: vec![], checked_at: None, error: None };
        merge(&mut kept, feed, 1);
        assert_eq!(kept.items[0].page, None);
    }

    #[test]
    fn episodes_however_written() {
        assert_eq!(episode("Show.S01E05.1080p").as_deref(), Some("S01E05"));
        assert_eq!(episode("Show S1E5 720p").as_deref(), Some("S01E05"));
        assert_eq!(episode("Show - 1x05 [HDTV]").as_deref(), Some("S01E05"));
        assert_eq!(episode("Show.S02E07E08.720p").as_deref(), Some("S02E07-E08"));
        assert_eq!(episode("Show.S02E07-E08").as_deref(), Some("S02E07-E08"));
        assert_eq!(episode("A film (2019) 1920x1080"), None);
        assert_eq!(episode("Sintel 2010"), None);
    }
}
