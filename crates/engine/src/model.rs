//! What the engine tells the apps, and what they ask of it. Plain data, serialised as is to
//! the interface.

use serde::{Deserialize, Serialize};

use crate::care::{Priority, SeedRule};

/// What a torrent is doing, as a person would say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TorrentState {
    /// Checking the files already on disk against the torrent's hashes.
    Checking,
    Downloading,
    /// Has everything it was asked to download and is giving it to others.
    Seeding,
    /// Waiting for its turn: only so many download at once, or seed at once, and others
    /// go first.
    Queued,
    /// Stopped by the user before it had everything.
    Paused,
    /// Stopped by the user with everything downloaded.
    Completed,
    /// Its files are being moved to another folder; it goes on as it was when they are there.
    Moving,
    Error,
}

/// How far a move of a torrent's files has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MoveView {
    pub moved_bytes: u64,
    /// The sizes of the files there are to move, as they are on disk.
    pub total_bytes: u64,
}

/// What a move of a torrent's files came to ([`crate::Engine::move_files`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MoveOutcome {
    /// The folder the files were to go to.
    pub folder: String,
    /// The torrent is there now. It is not when it was there already, and when files
    /// were found there that nobody said to take (`found_files`): nothing was done then.
    pub moved: bool,
    pub moved_files: usize,
    pub moved_bytes: u64,
    /// The folder is on another disk: the files were copied there.
    pub copied: bool,
    /// Files of the torrent's names found in the new folder, where its own were not
    /// where it had them: moved there by hand before, or somebody's own that only share
    /// a name. Taken when that was asked for, they are the torrent's now and are being
    /// checked, and what in them is not the torrent's will be downloaded over.
    pub found_files: usize,
    /// Copied files whose originals could not be removed and are still at the old place.
    pub left_behind: usize,
    /// Nothing was moved: the folder is on another disk, which has not room for the files.
    pub no_room: Option<NoRoom>,
    /// Moved, but the new disk has not room for the rest of the download: this many bytes
    /// short of it.
    pub short_by: Option<u64>,
}

/// What a disk lacks for a torrent's files: what they take there (with a little to spare)
/// and what it has free, bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct NoRoom {
    pub need: u64,
    pub free: u64,
}

/// A folder that is watched for torrents: a .torrent file put in it (or a .magnet file,
/// which is a text file of magnet links, one to a line) is added by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchFolder {
    pub folder: std::path::PathBuf,
    /// The category what is found there is put in, and saved to the folder of.
    #[serde(default)]
    pub category: Option<String>,
}

/// Something the engine did by itself that a person will want to know of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Notice {
    /// A file in a watched folder was added as this torrent.
    WatchAdded { file: String, name: String },
    /// A file in a watched folder could not be added.
    WatchFailed { file: String, why: String },
    /// A rule downloaded an entry of a feed.
    FeedAdded { rule: String, title: String },
    /// A rule matched an entry of a feed that could not be added.
    FeedFailed { rule: String, title: String, why: String },
}

/// A torrent to be made of a file or a folder ([`crate::Engine::create_torrent`]).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct NewTorrent {
    /// The file or the folder. The torrent has its name.
    pub path: String,
    /// Bytes in a piece, a power of two; `None` for one that suits the size.
    pub piece_length: Option<u32>,
    /// Peers come from its trackers and from nowhere else.
    pub private: bool,
    /// The trackers as they are typed, an address to a line; an empty line begins the
    /// next tier.
    pub trackers: Vec<String>,
    /// Servers that have the files, an http(s) address to a line.
    pub web_seeds: Vec<String>,
    pub comment: Option<String>,
    /// A word some private trackers want in the torrent, which makes it theirs alone.
    pub source: Option<String>,
    /// Where to write the .torrent file; `None` to write none.
    pub save_to: Option<String>,
    /// A file there already is not written over: the next free name is taken ("Name 2.torrent").
    /// For a place nobody confirmed replacing (a save dialog asks; a folder picked for the
    /// file by default does not).
    pub keep_existing: bool,
    /// Add it to the list and seed it from where the files are.
    pub seed: bool,
}

/// A torrent that was made.
#[derive(Debug, Clone, Serialize)]
pub struct CreatedTorrent {
    pub id: String,
    pub name: String,
    pub total_bytes: u64,
    pub piece_length: u32,
    pub pieces: u32,
    pub files: usize,
    /// A link to it, with its trackers and web seeds.
    pub magnet: String,
    pub saved_to: Option<String>,
    /// It is in the list now (or was there already), seeding from where its files are.
    pub seeding: bool,
}

/// What there is to make a torrent of, before any of it is read.
#[derive(Debug, Clone, Serialize)]
pub struct SourceMeasure {
    pub name: String,
    pub total_bytes: u64,
    pub files: usize,
    /// The piece length it would be given by itself.
    pub piece_length: u32,
}

/// How far the making of a torrent has got: its files are read and hashed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CreateProgress {
    pub hashed_bytes: u64,
    pub total_bytes: u64,
}

/// A category torrents are put in: one for a torrent at the most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub name: String,
    /// Where a torrent added in this category is saved, unless another folder is chosen
    /// for it; `None` for the folder all downloads go to.
    #[serde(default)]
    pub folder: Option<std::path::PathBuf>,
}

/// One row of the torrent list.
#[derive(Debug, Clone, Serialize)]
pub struct TorrentSummary {
    /// The info hash, in hex. The same torrent keeps it across restarts and machines.
    pub id: String,
    /// The order torrents were added in.
    pub order: usize,
    pub name: String,
    /// The category it is in, and the tags on it.
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub state: TorrentState,
    pub error: Option<String>,
    /// It stands still (`state` is `Error`) for nothing of its files being where they
    /// are kept, having had something of them: a disk that is away. It is not stopped
    /// for that, has what it had, and is as it was by itself when they are there again.
    pub away: bool,
    /// Of one that is `away`: the folder its files were in is there, without them. They
    /// were moved or deleted, and no disk is away; it goes on all the same when they are
    /// back.
    pub files_gone: bool,
    /// Bytes downloaded and verified, of the files chosen for download.
    pub progress_bytes: u64,
    /// Size of what is chosen for download. Counted in whole pieces, so with only some files
    /// chosen it is a little more than those files: a piece shared with a neighbour comes whole.
    pub total_bytes: u64,
    /// Bytes given to others since the torrent was added, over every run of the engine.
    pub uploaded_bytes: u64,
    /// Seconds it has spent seeding (running, with everything asked for there), over
    /// every run.
    pub seeded_secs: u64,
    /// For how long it seeds: by the settings, forever, or by limits of its own.
    pub seeding: SeedRule,
    /// The limits that hold for it, wherever they come from: times its size given, and
    /// minutes of seeding. `None` for none.
    pub seed_ratio: Option<f32>,
    pub seed_minutes: Option<u32>,
    /// It has everything and stands stopped with a limit of its seeding reached.
    pub seeded_enough: bool,
    /// Bytes per second.
    pub download_speed: u64,
    pub upload_speed: u64,
    /// Seconds left at the current speed; `None` when nothing is arriving.
    pub eta_secs: Option<u64>,
    pub peers_connected: u32,
    /// Peers we know of, connected or not.
    pub peers_seen: u32,
    pub output_folder: String,
    /// Among the other torrents: its part of a speed limit that is divided, its place in
    /// the queue.
    pub priority: Priority,
    /// Its own speed limits, bytes per second; `None` for none.
    pub download_limit: Option<u32>,
    pub upload_limit: Option<u32>,
    /// What it may use right now of a speed that is being divided between torrents; `None`
    /// while nothing is divided (no limit, or it is the only one moving).
    pub download_share: Option<u64>,
    pub upload_share: Option<u64>,
    /// The files chosen for download, from the first of them to the last, cut into equal
    /// stretches: how much of each is downloaded, 0-255. With everything asked for there
    /// it is full, whatever else the torrent has. Empty while that is not known yet (the
    /// files are being checked); the interface then draws plain progress.
    pub pieces: Vec<u8>,
    /// Downloaded from each file's start to its end, so that a file can be opened before
    /// it is all there. Otherwise the pieces the fewest peers have come first, which is
    /// what gets a torrent few are sharing finished, and what a swarm lives by.
    pub in_order: bool,
    /// With everything here, it shows it to its peers a piece at a time and does not say
    /// it has it all ("super seeding"): for whoever gives something first, so that what
    /// goes up goes to pieces the others have not. See [`crate::Engine::set_super_seed`].
    pub super_seed: bool,
    /// What the last check of its files came to, in this run of the engine; `None` if
    /// they have not been checked in it.
    pub check: Option<CheckResult>,
    /// How far the move of its files has got, while `state` is [`TorrentState::Moving`].
    pub moving: Option<MoveView>,
    /// The one reason nothing is coming in, when nothing is and `state` is
    /// [`TorrentState::Downloading`]: what a person is told in place of a speed of zero.
    pub holdup: Option<Holdup>,
}

/// Why nothing is coming to a torrent that is downloading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holdup {
    pub why: HoldupWhy,
    /// How many: the pieces wanted that no peer has, or the peers that do not let us
    /// ask or have stopped answering. Nothing of there being nobody.
    pub count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldupWhy {
    /// There is nobody to ask.
    NoPeers,
    /// Nobody connected has any of what is missing.
    NobodyHasIt,
    /// Peers have it and none of them lets us ask.
    AllChoking,
    /// It has been asked for, and the peers asked have stopped answering.
    PeersSilent,
    /// The one network everything goes by is away: nothing is sent by another.
    NetworkAway,
}

/// What a check of a torrent's files against its hashes found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckResult {
    /// A person asked for it ([`crate::Engine::recheck`]); otherwise the engine checked on
    /// its own: the torrent was added over files already there, or what it sampled of the
    /// files at start did not match what it remembered of them.
    pub asked: bool,
    /// When it ended, in seconds since 1970.
    pub finished_at: u64,
    /// The time spent reading the files, without the time the check stood paused.
    pub took_ms: u64,
    /// Bytes read: the whole torrent, chosen for download or not.
    pub checked_bytes: u64,
    pub total_pieces: u32,
    /// Pieces that are there and whole.
    pub good_pieces: u32,
    /// Pieces that were downloaded and are damaged, or gone with their file. They are
    /// downloaded again when the torrent runs.
    pub lost_pieces: u32,
    pub lost_bytes: u64,
    /// Pieces that are there and whole and were not known to be (a file put back by hand).
    pub found_pieces: u32,
    pub found_bytes: u64,
    /// How many files lost something, and the first few of them by path.
    pub lost_files: usize,
    pub lost_names: Vec<String>,
}

/// A file inside a torrent.
#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    pub index: usize,
    /// Path inside the torrent, with `/` between folders.
    pub path: String,
    pub length: u64,
    /// Bytes of it downloaded and verified.
    pub progress_bytes: u64,
    /// Chosen for download.
    pub included: bool,
    /// Among the torrent's other files: higher ones are downloaded first.
    pub priority: Priority,
    /// What a player would make of it; `None` for a file that is not played (a picture, a
    /// subtitle file, a document).
    pub kind: Option<MediaKind>,
}

/// The two kinds of file a player opens. They go to different players.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Video,
    Audio,
}

/// A peer of one torrent.
#[derive(Debug, Clone, Serialize)]
pub struct PeerEntry {
    pub address: String,
    pub client: Option<String>,
    /// `tcp`, `utp` or `socks`.
    pub connection: Option<String>,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
}

/// Where a tracker stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackerStatus {
    /// Not being asked: the torrent is not running.
    Idle,
    /// To be asked, and not asked yet.
    Waiting,
    /// A request is on its way.
    Asking,
    /// Its last answer was a good one.
    Working,
    /// The last request failed; `message` says how.
    Failed,
    /// Never asked: it is on this machine or the local network (see
    /// [`crate::Settings::local_trackers`]).
    Refused,
    /// Never asked: not a kind of tracker this engine speaks to (a WebTorrent one, say).
    Unsupported,
    /// Not asked for now: another tracker of its tier is in use, or a tier before its own
    /// has one answering (see [`crate::Settings::announce_every_tracker`] and
    /// [`crate::Settings::announce_every_tier`]).
    Standby,
}

/// A tracker of one torrent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrackerEntry {
    pub url: String,
    /// Its tier, from 0, with none left out; the list is in the order of the tiers.
    pub tier: u32,
    pub status: TrackerStatus,
    /// What the tracker said besides peers, or what went wrong, in its own or the
    /// engine's words (English).
    pub message: Option<String>,
    /// How many peers its last answer had.
    pub peers: Option<u32>,
    /// How many peers it knows of with the whole torrent, and without: as it said with
    /// its last answer, or, of one that says nothing of it there, as it said when it
    /// was asked how the swarm stands.
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    /// How many times the torrent was fetched whole, by its count: known of one that
    /// was asked how the swarm stands and said (a "scrape").
    pub downloaded: Option<u32>,
    /// When it last answered or failed to, in seconds since 1970.
    pub last_at: Option<u64>,
    /// In how many seconds it is asked again; 0: any moment now.
    pub next_in_secs: Option<u64>,
}

/// Where a web seed stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WebSeedStatus {
    /// Not asked: the torrent is stopped, or wants nothing just now.
    Idle,
    /// It gave what it was last asked for.
    Working,
    /// It did not; `message` says why. It is asked again later, unless it failed too
    /// often or gave what is not the torrent's.
    Failed,
    /// Never asked: it is on this machine or the local network (see
    /// [`crate::Settings::local_trackers`], which is for web seeds too).
    Refused,
    /// Never asked: not an http(s) address, or a server that does not give parts of a file.
    Unsupported,
}

/// A web seed of one torrent: an address on the web its files can be had from besides
/// its peers (BEP 19).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebSeedEntry {
    pub url: String,
    pub status: WebSeedStatus,
    /// What went wrong, in the server's or the engine's words (English).
    pub message: Option<String>,
    /// What it has given since the engine started: bytes, of pieces that came whole.
    pub downloaded_bytes: u64,
}

/// Everything about one torrent, for the details panel.
#[derive(Debug, Clone, Serialize)]
pub struct TorrentDetails {
    pub summary: TorrentSummary,
    pub files: Vec<FileEntry>,
    /// In the order the torrent names them, those added by hand after.
    pub trackers: Vec<TrackerEntry>,
    pub web_seeds: Vec<WebSeedEntry>,
    /// A private torrent: its peers come from its trackers and from nowhere else.
    pub private: bool,
    pub peers: Vec<PeerEntry>,
    pub total_pieces: u32,
    pub piece_length: u32,
    /// The whole torrent from its first byte to its last, in finer stretches than
    /// `summary.pieces`: how much of each is on disk, 0-255.
    pub pieces: Vec<u8>,
    /// Which of those stretches hold something of the files chosen for download; empty
    /// when every file is chosen. The rest is not waited for.
    pub pieces_chosen: Vec<bool>,
    /// The file "play" opens for the torrent as a whole: the first video (else the first sound
    /// file) among those chosen for download, in reading order; `None` when there is none.
    /// See [`crate::media::pick_playable_file`].
    pub play_file: Option<usize>,
}

/// The session as a whole, for the status bar.
#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    pub download_speed: u64,
    pub upload_speed: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub peers_connected: u32,
    /// The port other peers reach us on, if we are listening.
    pub listen_port: Option<u16>,
    pub dht_nodes: Option<usize>,
    /// The speed limits that hold over all torrents now, bytes per second; `None` for
    /// none. They are of the usual set or of the second one, whichever holds.
    pub download_limit: Option<u32>,
    pub upload_limit: Option<u32>,
    /// The second set of limits holds, not the usual one.
    pub alt_limits: bool,
    /// The limits of the set that does not hold now.
    pub other_download_limit: Option<u32>,
    pub other_upload_limit: Option<u32>,
    /// When the clock next switches to the other set, in seconds since 1970; `None` when
    /// it is not followed, or has nothing to switch.
    pub alt_switch_at: Option<u64>,
    /// How many torrents may download at once; `None` for all of them.
    pub active_downloads: Option<usize>,
    /// The addresses we are seen at from outside, as far as is known: IPv4 first, the
    /// best attested first. Peers at them (at our port) are not connected to: they are us.
    pub own_addresses: Vec<OwnAddress>,
    /// How many peers were not connected to as they were ourselves.
    pub peers_passed_over: u64,
    /// The router is behind another NAT, a provider's as a rule: its outside address is
    /// not of the internet, or it will not say it (as miniupnpd does with such an
    /// address). Nobody on the internet can connect to us then, whatever port the router
    /// forwards; our own connections out work as ever.
    pub provider_nat: bool,
    /// The one network everything goes by (the `network` of the settings) is away:
    /// nothing is sent, nobody can come, and torrents go on when it is back.
    pub network_away: bool,
    /// How many ranges of addresses are kept out: by the list of the settings
    /// (`ip_filter`) and by hand (`banned`), those that touch being one.
    pub kept_out: usize,
    /// The list of the settings could not be read, or nothing in it is an address: why.
    /// Nobody is kept out by it.
    pub ip_filter_failed: Option<String>,
    /// Lines of the list that were not read: neither a range of addresses nor a line
    /// that says nothing.
    pub ip_filter_lines_unread: usize,
}

/// One of the addresses we are seen at, and what says so.
#[derive(Debug, Clone, Serialize)]
pub struct OwnAddress {
    pub ip: String,
    /// The router says it is its outside address (UPnP).
    pub router: bool,
    /// A tracker saw us at it.
    pub tracker: bool,
    /// How many peers said they saw us at it.
    pub peers: usize,
    /// A connection to it reached this app itself.
    pub itself: bool,
    /// An address of a provider's network or of another router, not of the internet. A
    /// router with such an outside address is behind another NAT: nobody on the internet
    /// can connect to us through it, whatever port it forwards.
    pub inner: bool,
}

/// The list and the session at one moment: what the interface redraws from every second.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub torrents: Vec<TorrentSummary>,
    pub session: SessionSummary,
    /// The categories there are, whether any torrent is in them or not.
    pub categories: Vec<Category>,
    /// Entries of feeds nobody has looked at yet.
    pub feeds_unread: usize,
}

/// Where a torrent comes from.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub enum AddSource {
    /// A magnet link, or the http(s) address of a .torrent file.
    Link(String),
    /// The contents of a .torrent file.
    File(Vec<u8>),
    /// A torrent already looked at with [`crate::Engine::preview`], by its id. Adding it this
    /// way does not ask the network for its description a second time.
    Previewed(String),
}

/// A torrent looked at but not added: what the "add torrent" dialog shows.
#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub id: String,
    pub name: String,
    pub total_bytes: u64,
    pub files: Vec<FileEntry>,
    /// Where it would be saved with no folder chosen.
    pub output_folder: String,
    pub play_file: Option<usize>,
    /// The files, by index, that are in that folder already (see
    /// [`crate::Engine::existing_files`]).
    pub existing_files: Vec<usize>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AddOptions {
    /// The folder to save into; the default one when `None`. A torrent of several files gets a
    /// folder of its own inside it either way.
    pub folder: Option<String>,
    /// Files to download; all of them when `None`.
    pub only_files: Option<Vec<usize>>,
    /// Add it without starting.
    #[serde(default)]
    pub paused: bool,
    /// Files of the torrent's names that are in the folder already are to be continued: the
    /// parts of them that match the torrent are kept, the rest is written over. Without it
    /// a torrent is not added where such files are: they may be somebody's own files that
    /// only share a name with the torrent's.
    #[serde(default)]
    pub over_existing: bool,
    /// Download it from each file's start to its end (see [`TorrentSummary::in_order`]).
    #[serde(default)]
    pub in_order: bool,
    /// The category to put it in (made if there is none of the name). With no folder
    /// chosen, it is saved to the category's folder, if that has one.
    #[serde(default)]
    pub category: Option<String>,
    /// Tags to put on it.
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddOutcome {
    pub id: String,
    /// It was in the list already; nothing was added.
    pub already_present: bool,
}

/// A feed of torrents (RSS or Atom) the engine looks at now and then.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Feed {
    /// Its address, which is also what it is known by.
    pub url: String,
    /// What it is called: what the person named it, or the feed's own title.
    pub name: String,
    /// The name is the person's, and the feed's own title does not replace it.
    #[serde(default)]
    pub named: bool,
    /// Newest first, as the feed has them; those it has dropped are kept a while.
    #[serde(default)]
    pub items: Vec<FeedItem>,
    /// When it was last asked, in seconds since 1970.
    #[serde(default)]
    pub checked_at: Option<u64>,
    /// What went wrong the last time it was asked; `None` when it answered.
    #[serde(default)]
    pub error: Option<String>,
}

/// One entry of a feed: as a rule a torrent, with what is said of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedItem {
    /// What the feed knows it by (its guid, or its address when it has none).
    pub id: String,
    pub title: String,
    /// What to add: a magnet link or the address of a .torrent file.
    #[serde(default)]
    pub torrent: Option<String>,
    /// The page about it, where the feed gives one.
    #[serde(default)]
    pub page: Option<String>,
    /// When it was published, in seconds since 1970, where the feed says.
    #[serde(default)]
    pub published: Option<u64>,
    #[serde(default)]
    pub size: Option<u64>,
    /// When this engine first saw it, in seconds since 1970.
    pub seen_at: u64,
    /// It was in the feed the first time the feed was asked: it is not new, and no rule
    /// downloads it by itself.
    #[serde(default)]
    pub first_look: bool,
    #[serde(default)]
    pub read: bool,
    /// It was added to the list, by a rule or by hand.
    #[serde(default)]
    pub added: bool,
}

/// What is downloaded from feeds by itself: entries whose title the rule matches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedRule {
    /// What it is known by; one rule to a name.
    pub name: String,
    pub on: bool,
    /// What a title must have. Words apart must all be in it, in any order; `|` between
    /// them is "or"; `*` stands for anything. Nothing here: every title. With `regex`, a
    /// regular expression instead. Letters' case does not matter either way.
    pub must: String,
    /// What a title must not have, in the same words; nothing here: nothing is kept out.
    pub must_not: String,
    pub regex: bool,
    /// The feeds it looks at, by address; none: all of them.
    pub feeds: Vec<String>,
    /// One episode of a series once: the same "S01E05" in another release is passed by.
    pub once_per_episode: bool,
    /// Where what it downloads goes: a category, a folder (the category's, or the
    /// download folder, when none), and whether it is added stopped.
    pub category: Option<String>,
    pub folder: Option<std::path::PathBuf>,
    pub paused: bool,
    /// When it was made, in seconds since 1970: it takes what came after.
    pub made_at: u64,
    /// The episodes it has downloaded, when it downloads each once.
    pub episodes: Vec<String>,
}

impl Default for FeedRule {
    fn default() -> Self {
        Self {
            name: String::new(),
            on: true,
            must: String::new(),
            must_not: String::new(),
            regex: false,
            feeds: Vec::new(),
            once_per_episode: false,
            category: None,
            folder: None,
            paused: false,
            made_at: 0,
            episodes: Vec::new(),
        }
    }
}

/// The feeds, their entries and the rules, for the feeds' page.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeedsView {
    pub feeds: Vec<Feed>,
    pub rules: Vec<FeedRule>,
    /// How often each feed is asked, in minutes.
    pub every_minutes: u32,
    /// Whether the rules download anything at all.
    pub auto: bool,
    /// The feeds being asked right now, by address.
    pub checking: Vec<String>,
}

/// An entry a rule matches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleMatch {
    pub feed: String,
    pub id: String,
    pub title: String,
    /// The episode it is, as the rule sees it ("S01E05"), when it is one.
    pub episode: Option<String>,
    /// It would be passed by as an episode the rule has downloaded already.
    pub had: bool,
}
