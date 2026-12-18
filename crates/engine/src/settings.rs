//! The settings a person changes, kept in `settings.json` in the state folder.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::{
    model::{Category, WatchFolder},
    schedule::Schedule,
};

/// How many folders torrents were saved into of late are kept to be offered again.
const RECENT_FOLDERS: usize = 10;

/// Whether what goes between peers and us is hidden from whoever carries it (a provider
/// that slows BitTorrent down knows it by what is said in the open).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hiding {
    /// Hidden with every peer that will have it so, and in the open with one that will not.
    #[default]
    Preferred,
    /// Hidden or not at all: a peer that will not hide is no peer of ours.
    Required,
    /// In the open with everybody.
    Off,
}

/// What becomes of a torrent that has seeded enough ([`Settings::seeded_then`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeededThen {
    /// It is stopped, and stays in the list with its files.
    #[default]
    Stop,
    /// It is taken off the list; its files stay where they are.
    Remove,
    /// It is taken off the list and its files off the disk.
    RemoveWithFiles,
    /// It goes on, showing what it has a piece at a time ([`crate::Engine::set_super_seed`]):
    /// from now it gives only what the swarm has least of.
    SuperSeed,
}

/// How many peers all the torrents have together, unless the settings say
/// ([`Settings::connections`]).
pub const CONNECTIONS: usize = 500;

/// What a torrent that hardly moves is ([`Settings::slow`]): one that downloads with
/// less than so many bytes a second coming, or has everything with less than so many
/// going, for so many seconds on end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Slow {
    pub download: u32,
    pub upload: u32,
    pub secs: u32,
}

impl Default for Slow {
    fn default() -> Self {
        Slow { download: 2 * 1024, upload: 2 * 1024, secs: 60 }
    }
}

/// Every field has a default, so a settings file written by an older version still loads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Where new torrents are saved unless another folder is chosen for one.
    pub download_folder: PathBuf,
    /// The port peers connect to. Chosen at random on the first start, then kept: a port
    /// forwarded on the router by hand has to stay the same.
    pub listen_port: u16,
    /// Ask the router to forward the port (UPnP).
    pub upnp: bool,
    /// uTP next to TCP: BitTorrent over UDP, which yields to other traffic on the line.
    pub utp: bool,
    /// Find peers with no tracker.
    pub dht: bool,
    /// Find peers on the local network.
    pub local_discovery: bool,
    /// Ask trackers on this machine and the local network too. Off, no torrent can have
    /// requests sent there: its trackers are whoever made it chose.
    pub local_trackers: bool,
    /// A torrent's trackers are in tiers, as its maker put them: the trackers of a tier
    /// are, as a rule, one tracker at several addresses, and the tiers are others to fall
    /// back on. Off (the default), one tracker of a tier is asked at a time, and the
    /// others when it fails; on, all of them.
    pub announce_every_tracker: bool,
    /// On (the default), every tier is asked; off, only the first that has a tracker
    /// answering, the others in reserve, as the BitTorrent specification has it.
    pub announce_every_tier: bool,
    /// Bytes per second; `None` for no limit.
    pub download_limit: Option<u32>,
    pub upload_limit: Option<u32>,
    /// A second set of speed limits, for the hours the line is wanted for something else,
    /// or is nobody's: bytes per second, `None` for no limit in those hours.
    pub alt_download_limit: Option<u32>,
    pub alt_upload_limit: Option<u32>,
    /// The second set holds now, not the usual one. Switched by hand
    /// ([`crate::Engine::set_alt_limits`]) and by the clock, not with the other settings:
    /// a settings dialog left open over a switch does not undo it when it is saved.
    pub alt_limits: bool,
    /// When the clock switches to the second set and back.
    pub alt_schedule: Schedule,
    /// The categories torrents are put in. Changed with the engine's own calls for them
    /// ([`crate::Engine::save_category`] and the others), not with the other settings.
    pub categories: Vec<Category>,
    /// The folders watched for torrents to add.
    pub watch: Vec<WatchFolder>,
    /// Folders torrents were saved into of late, other than the download folder, the
    /// latest first: offered when the next one is added. Kept by the engine as torrents
    /// are added and moved, not with the other settings.
    pub recent_folders: Vec<PathBuf>,
    /// How many torrents download at once, the rest waiting their turn; `None` for all of
    /// them. Torrents that only seed are not counted.
    pub active_downloads: Option<usize>,
    /// How many torrents that have everything seed at once, the rest waiting their turn
    /// as those that download do; `None` for all of them. Of those waiting, the one
    /// that has given the least of itself goes first.
    pub active_uploads: Option<usize>,
    /// How many torrents run at once, downloading and seeding together; `None` for no
    /// such limit. Those that download come first: what is left is for those that seed.
    pub active_torrents: Option<usize>,
    /// All a file will be long is set aside on its disk when the first of it is
    /// written: on a disk that turns the file is then in one place and not in as many
    /// as its pieces came in, and there is known to be room for all of it. Off (the
    /// default), a file takes what was written of it. On Windows, writing far into a
    /// file set aside so waits for the system to fill all before it with zeros.
    pub preallocate: bool,
    /// A file that is not all here yet goes by its name with `.!bst` after it, and by
    /// its own when the last of it is written: so the folder shows which files are
    /// whole, and nothing takes half a film for the film. Off (the default), every
    /// file goes by its own name from the first. What the engine says of a torrent's
    /// files is by their own names either way. Turned off, the files that went by the
    /// other name are given their own the next time their torrents are opened.
    pub mark_unfinished: bool,
    /// One that runs and hardly moves takes no place among those that download at
    /// once or seed at once, and the next in line goes in its stead: with a few dead
    /// torrents at the head of the line the rest would wait for ever. It still is one
    /// of those that run at all (`active_torrents`). `None` (the default) for every
    /// running torrent taking its place, however it moves.
    pub slow: Option<Slow>,
    /// A torrent that has everything stops seeding when it has given this many times its
    /// size, or has seeded for this many minutes, whichever comes first; `None` for no
    /// such limit. A torrent can have limits of its own, or none, in place of these.
    pub seed_ratio: Option<f32>,
    pub seed_minutes: Option<u32>,
    /// A torrent that has everything, and no rule of its own for how long it seeds, has
    /// also seeded enough when nothing has gone from it to anybody for this many
    /// minutes on end: nobody wants it. Counted while the engine runs, from when the
    /// torrent last gave anything or was started. `None` for no such limit.
    pub seed_idle_minutes: Option<u32>,
    /// What becomes of one that has seeded enough.
    pub seeded_then: SeededThen,
    /// On a phone: the app keeps seeding when it is not on screen, as it keeps
    /// downloading. Off (the default), what only seeds waits for the app to be opened:
    /// a phone's battery and its data are not spent on others unasked.
    pub seed_in_background: bool,
    /// Connected peers per torrent; `None` for the engine's own limit.
    pub peers_per_torrent: Option<usize>,
    /// Connected peers of all the torrents together; `None` for the engine's own limit
    /// ([`CONNECTIONS`]). A router at home keeps count of every connection through
    /// it, and gives up at some thousands: with many torrents it is this, and not what
    /// each may have, that keeps the rest of the house on the network. The places are
    /// evened out between the torrents that want them.
    pub connections: Option<usize>,
    /// To how many peers of one torrent pieces are given at once; `None` for the
    /// engine's own number. More of them, and each gets less of what goes up.
    pub upload_slots: Option<usize>,
    /// To how many peers of all the torrents together pieces are given at once;
    /// `None` for no such limit, each torrent going by its own. With one, the turns
    /// are shared out evenly among the torrents somebody wants something of, none
    /// having more than `upload_slots`; and where there are fewer turns than such
    /// torrents, they have one each turn about, a minute at a time.
    pub upload_slots_all: Option<usize>,
    /// The class all that goes between us and peers is marked with (DSCP, 0 to 63),
    /// for a router that is told to let such a class wait behind calls and games: 8
    /// (CS1) is what is meant to wait behind everything. `None` for no mark. A
    /// system may take the asking and mark nothing: Windows does, without a policy
    /// of its own.
    pub dscp: Option<u8>,
    /// Everything that is gone to, through this proxy: `socks5://[user:password@]host:port`,
    /// or `http://…` for a proxy of the web that is asked to `CONNECT`. With `socks5h://`
    /// or `httph://` it is the proxy that looks names up, and nobody here is asked.
    pub proxy: Option<String>,
    /// How trackers are asked, where that is not as everything else is: a proxy of
    /// their own, written as [`Settings::proxy`] is, or `direct` for from here though
    /// there is a proxy for the rest. Unset, they are asked through that one, if
    /// there is one. Feeds and the addresses of .torrent files, which are as often as
    /// not a tracker's own pages, are asked the way trackers are. For where trackers
    /// cannot be reached from here and peers can: peers are then gone to from here,
    /// as fast as that is. Through a proxy no tracker over UDP is asked.
    pub proxy_trackers: Option<String>,
    /// Everything goes by this network and no other, as by a VPN's tunnel: the name the
    /// system has for it (`utun4`, `wg0`, `Wi-Fi`). While it is away nothing is sent,
    /// nobody can come and nothing is asked of the web; torrents go on when it is back.
    pub network: Option<String>,
    /// What goes between peers and us is hidden: with whoever will, with everybody or
    /// nobody, or not at all.
    pub encryption: Hiding,
    /// The engine does not say what client it is: not to peers, by its name among
    /// them and where the two greet each other, and not to the trackers and web
    /// servers it asks. A tracker that lets in only the clients it knows by name will
    /// not let it in.
    pub anonymous: bool,
    /// A list of addresses to have nothing to do with, kept by somebody else (a
    /// "blocklist"): a file of ranges of addresses, as PeerGuardian wrote them (`.p2p`),
    /// as eMule did (`.dat`), or a range, an address or a network to a line. Nobody at
    /// such an address is connected to, and nobody that comes from one is answered. It
    /// is read at the start and when another file is named
    /// ([`crate::Engine::read_ip_filter_again`] for one that was replaced).
    pub ip_filter: Option<PathBuf>,
    /// Addresses kept out by hand, each an address, a range (`1.2.3.4-1.2.3.9`) or a
    /// network (`1.2.3.0/24`). Changed with the engine's own calls for them
    /// ([`crate::Engine::ban`], [`crate::Engine::unban`]), not with the other settings.
    pub banned: Vec<String>,
    /// Trackers every torrent added from now on is given besides its own, as they
    /// are typed for one torrent: an address to a line, an empty line before the
    /// next tier. They go after the torrent's own tiers. A private torrent is given
    /// none: its peers are its trackers' affair and nobody else's. A line that is
    /// no address is passed over.
    pub trackers_for_new: Vec<String>,
    /// Files that are not fetched unless they are asked for, by their names: each a
    /// name as it is (`Thumbs.db`), or with `*` for any letters and `?` for any one
    /// (`*.lnk`, `*.url`), a capital letter being the same as a small one. A torrent
    /// is shown with such files not chosen ([`crate::Engine::preview`]), and one
    /// added with nothing said of which files are wanted is added without them.
    /// Whoever names the files that are wanted has them, whatever they are called.
    pub skipped_names: Vec<String>,
    /// The program a video is played in while it downloads (it is started with the stream's
    /// address). `None` for BitSpring Video wherever it is installed. The engine only keeps
    /// this; starting the player is the app's business.
    pub video_player: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_folder: PathBuf::new(),
            listen_port: 0,
            upnp: true,
            utp: true,
            dht: true,
            local_discovery: true,
            local_trackers: false,
            announce_every_tracker: false,
            announce_every_tier: true,
            download_limit: None,
            upload_limit: None,
            alt_download_limit: None,
            alt_upload_limit: None,
            alt_limits: false,
            alt_schedule: Schedule::default(),
            categories: Vec::new(),
            watch: Vec::new(),
            recent_folders: Vec::new(),
            active_downloads: None,
            preallocate: false,
            mark_unfinished: false,
            slow: None,
            active_uploads: None,
            active_torrents: None,
            seed_ratio: None,
            seed_minutes: None,
            seed_idle_minutes: None,
            seeded_then: SeededThen::Stop,
            seed_in_background: false,
            peers_per_torrent: None,
            connections: None,
            upload_slots: None,
            upload_slots_all: None,
            dscp: None,
            trackers_for_new: Vec::new(),
            skipped_names: Vec::new(),
            proxy: None,
            proxy_trackers: None,
            network: None,
            encryption: Hiding::default(),
            anonymous: false,
            ip_filter: None,
            banned: Vec::new(),
            video_player: None,
        }
    }
}

impl Settings {
    /// The saved settings, or the defaults on a first start (or when the file does not parse:
    /// starting with defaults is better than not starting).
    pub(crate) fn load(file: &Path, default_download_folder: &Path) -> Self {
        let mut s: Settings = std::fs::read(file)
            .ok()
            .and_then(|bytes| match serde_json::from_slice(&bytes) {
                Ok(s) => Some(s),
                Err(e) => {
                    tracing::warn!("{}: {e}; starting with default settings", file.display());
                    None
                }
            })
            .unwrap_or_default();
        if s.download_folder.as_os_str().is_empty() {
            s.download_folder = default_download_folder.to_owned();
        }
        if s.listen_port == 0 {
            s.listen_port = random_port();
        }
        s
    }

    pub(crate) fn save(&self, file: &Path) -> anyhow::Result<()> {
        // Written beside and renamed over, so a crash mid-write leaves the old file whole.
        // Each write has a file of its own: two at once (or two programs on one state
        // folder) would otherwise rename the same file, and the second find it gone.
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let n = WRITES.fetch_add(1, Ordering::Relaxed);
        let tmp = file.with_extension(format!("json.{}-{n}.tmp", std::process::id()));
        let written = std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("writing {}", tmp.display()))
            .and_then(|()| std::fs::rename(&tmp, file).with_context(|| format!("replacing {}", file.display())));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written
    }

    /// Puts a folder files were just saved into at the top of the recent ones. The
    /// download folder is always offered and is not one of them. Says whether the list
    /// changed.
    pub(crate) fn remember_folder(&mut self, folder: &Path) -> bool {
        if folder == self.download_folder || self.recent_folders.first().is_some_and(|f| f == folder) {
            return false;
        }
        self.recent_folders.retain(|f| f != folder);
        self.recent_folders.insert(0, folder.to_owned());
        self.recent_folders.truncate(RECENT_FOLDERS);
        true
    }

    /// Whether those that download wait their turn, and whether those that have
    /// everything do: there is a most of them at once, or of all that run.
    pub(crate) fn lines(&self) -> [bool; 2] {
        [self.active_downloads, self.active_uploads].map(|most| most.or(self.active_torrents).is_some())
    }

    /// The speed limits that hold now, down and up: the usual set's, or the second's.
    pub fn speed_limits(&self) -> [Option<u32>; 2] {
        if self.alt_limits { [self.alt_download_limit, self.alt_upload_limit] } else { [self.download_limit, self.upload_limit] }
    }

    /// Whether going from `self` to `new` needs the engine started again. Speed limits, the queue and
    /// the download folder apply at once; everything about the network is set up at start.
    pub fn needs_restart(&self, new: &Settings) -> bool {
        self.listen_port != new.listen_port
            || self.upnp != new.upnp
            || self.utp != new.utp
            || self.dht != new.dht
            || self.local_discovery != new.local_discovery
            || self.local_trackers != new.local_trackers
            || self.announce_every_tracker != new.announce_every_tracker
            || self.announce_every_tier != new.announce_every_tier
            || self.peers_per_torrent != new.peers_per_torrent
            || self.connections != new.connections
            || self.upload_slots != new.upload_slots
            || self.upload_slots_all != new.upload_slots_all
            || self.dscp != new.dscp
            || self.proxy != new.proxy
            || self.proxy_trackers != new.proxy_trackers
            || self.network() != new.network()
            || self.preallocate != new.preallocate
            || self.mark_unfinished != new.mark_unfinished
            || self.encryption != new.encryption
            || self.anonymous != new.anonymous
    }

    /// The one network everything goes by, if one is named.
    pub fn network(&self) -> Option<&str> {
        self.network.as_deref().map(str::trim).filter(|name| !name.is_empty())
    }
}

/// A random 64-bit number from the standard library's hash seed: enough for picking a port
/// and for the stream endpoint's access key, without a dependency for it.
pub(crate) fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish()
}

/// A port from the dynamic range (49152-65535), away from the ports providers throttle as
/// "BitTorrent" (6881-6889).
fn random_port() -> u16 {
    49152 + (random_u64() % (65536 - 49152)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_of_trackers_in_settings_saved_before_them() {
        // As qBittorrent asks them: every tier, one tracker of each.
        let s: Settings = serde_json::from_str(r#"{"download_folder": "/d", "local_trackers": true}"#).unwrap();
        assert!(s.local_trackers && s.announce_every_tier && !s.announce_every_tracker);
        // Which is what the engine underneath does unless told otherwise.
        let tiers = torrent_drive::Tiers { every_tracker: s.announce_every_tracker, every_tier: s.announce_every_tier };
        assert_eq!(tiers, torrent_drive::Tiers::default());
    }

    #[test]
    fn the_folders_saved_into_of_late() {
        let mut s = Settings { download_folder: "/d".into(), ..Default::default() };
        // Where everything goes anyway is not one of them.
        assert!(!s.remember_folder(Path::new("/d")));
        for n in 0..12 {
            assert!(s.remember_folder(&PathBuf::from(format!("/f{n}"))));
        }
        assert_eq!(s.recent_folders.len(), RECENT_FOLDERS);
        assert_eq!((s.recent_folders[0].to_str(), s.recent_folders[9].to_str()), (Some("/f11"), Some("/f2")));
        // Chosen again, one goes to the top and is there once.
        assert!(s.remember_folder(Path::new("/f5")));
        assert!(!s.remember_folder(Path::new("/f5")));
        assert_eq!(s.recent_folders.iter().filter(|f| f.to_str() == Some("/f5")).count(), 1);
        assert_eq!((s.recent_folders[0].to_str(), s.recent_folders[1].to_str()), (Some("/f5"), Some("/f11")));
    }
}
