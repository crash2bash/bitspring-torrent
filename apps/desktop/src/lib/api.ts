// The backend, as the interface sees it. Types mirror crates/engine/src/model.rs.
// Outside the app (vite dev in a browser) a stand-in answers instead, so the interface can be
// worked on without a session running.

import { invoke } from "@tauri-apps/api/core";
import { mock } from "./mock";

export const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** `moving`: its files are being moved to another folder, and it goes on as it was after. */
export type TorrentState = "checking" | "downloading" | "seeding" | "queued" | "paused" | "completed" | "moving" | "error";

/** How far a move of a torrent's files has got, in bytes of the files as they are on disk. */
export interface MoveView {
  moved_bytes: number;
  total_bytes: number;
}

/** What a move of a torrent's files came to. */
export interface MoveOutcome {
  /** The folder the files were to go to. */
  folder: string;
  /** The torrent is there now. It is not when it was there already, and when files were
   *  found there that nobody said to take (`found_files`): nothing was done then. */
  moved: boolean;
  moved_files: number;
  moved_bytes: number;
  /** The folder is on another disk: the files were copied there. */
  copied: boolean;
  /** Files of the torrent's names found in the new folder, its own not being where it had
   *  them. Taken when that was asked for: they are being checked then. */
  found_files: number;
  /** Copied files whose originals could not be removed from the old place. */
  left_behind: number;
  /** Nothing was moved: the folder is on another disk, which has not room for the files
   *  (what they take there, with a little to spare, and what it has free; bytes). */
  no_room: { need: number; free: number } | null;
  /** Moved, but the new disk has not room for the rest of the download: so many bytes short. */
  short_by: number | null;
}

/** A place a folder can be chosen in where there is no folder picker (a phone). */
export interface Place {
  kind: "downloads" | "documents" | "app";
  path: string;
}

/** Of a torrent among torrents, and of a file among a torrent's files. */
export type Priority = "low" | "normal" | "high";

/** A folder watched for torrents: a .torrent file put in it (or a .magnet file of links)
    is added by itself. */
export interface WatchFolder {
  folder: string;
  /** The category what is found there is put in, and saved to the folder of. */
  category: string | null;
}

/** Something the engine did by itself that a person will want to know of. */
export type Notice =
  | { kind: "watch_added"; file: string; name: string }
  | { kind: "watch_failed"; file: string; why: string }
  | { kind: "feed_added"; rule: string; title: string }
  | { kind: "feed_failed"; rule: string; title: string; why: string };

/** A feed of torrents (RSS or Atom), asked now and then. */
export interface Feed {
  /** Its address, which is also what it is known by. */
  url: string;
  /** The person's name for it, or the feed's own title. */
  name: string;
  /** The name is the person's. */
  named: boolean;
  /** Newest first. */
  items: FeedItem[];
  /** When it was last asked, seconds since 1970; null before the first time. */
  checked_at: number | null;
  /** What went wrong the last time it was asked. */
  error: string | null;
}

export interface FeedItem {
  id: string;
  title: string;
  /** A magnet link or the address of a .torrent file; null when the entry gives none. */
  torrent: string | null;
  /** The page about it. */
  page: string | null;
  /** Seconds since 1970. */
  published: number | null;
  size: number | null;
  seen_at: number;
  /** It was there the first time the feed was asked: no rule takes it by itself. */
  first_look: boolean;
  read: boolean;
  /** Added to the list, by a rule or by hand. */
  added: boolean;
}

/** What is downloaded from feeds by itself. */
export interface FeedRule {
  name: string;
  on: boolean;
  /** Words a title must have: all of them, any order; `|` is "or", `*` any letters. A regular
      expression with `regex`. Empty: every title. */
  must: string;
  must_not: string;
  regex: boolean;
  /** The feeds it looks at, by address; empty: all of them. */
  feeds: string[];
  /** Each episode of a series once (S01E05), whichever release comes first. */
  once_per_episode: boolean;
  category: string | null;
  folder: string | null;
  paused: boolean;
  /** Seconds since 1970: it takes entries that came after. Kept by the engine. */
  made_at: number;
  /** The episodes it has had. Kept by the engine. */
  episodes: string[];
}

export interface FeedsView {
  feeds: Feed[];
  rules: FeedRule[];
  /** How often each feed is asked, in minutes. */
  every_minutes: number;
  /** Whether rules download anything. */
  auto: boolean;
  /** The feeds being asked now, by address. */
  checking: string[];
}

export interface RuleMatch {
  feed: string;
  id: string;
  title: string;
  episode: string | null;
  /** An episode the rule has had already: passed by. */
  had: boolean;
}

/** A torrent to be made of a file or a folder. */
export interface NewTorrent {
  path: string;
  /** Bytes in a piece, a power of two; null for one that suits the size. */
  piece_length: number | null;
  private: boolean;
  /** As typed, an address to a line; an empty line begins the next tier. */
  trackers: string[];
  web_seeds: string[];
  comment: string | null;
  /** A word some private trackers want in the torrent. */
  source: string | null;
  /** Where to write the .torrent file; null to write none. */
  save_to: string | null;
  /** Add it to the list and seed it from where the files are. */
  seed: boolean;
}

export interface CreatedTorrent {
  id: string;
  name: string;
  total_bytes: number;
  piece_length: number;
  pieces: number;
  files: number;
  magnet: string;
  saved_to: string | null;
  seeding: boolean;
}

/** What there is to make a torrent of, before any of it is read. */
export interface SourceMeasure {
  name: string;
  total_bytes: number;
  files: number;
  /** The piece length it would be given by itself. */
  piece_length: number;
}

export interface CreateProgress {
  hashed_bytes: number;
  total_bytes: number;
}

/** A category torrents are put in: one for a torrent at the most. */
export interface Category {
  name: string;
  /** Where a torrent added in it is saved unless another folder is chosen; null for where
      all downloads go. */
  folder: string | null;
}

export interface TorrentSummary {
  id: string;
  order: number;
  name: string;
  /** The category it is in, and the tags on it. */
  category: string | null;
  tags: string[];
  state: TorrentState;
  error: string | null;
  /** It stands still because nothing of its files is where they are kept (a disk that
   * is away); it is as it was by itself when they are back. */
  away?: boolean;
  /** Of one that is away: the folder its files were in is there, without them. They were
   * moved or deleted, and no disk is away. */
  files_gone?: boolean;
  progress_bytes: number;
  total_bytes: number;
  /** Bytes given to others since the torrent was added, over every run. */
  uploaded_bytes: number;
  /** Seconds spent seeding, over every run. */
  seeded_secs: number;
  /** For how long it seeds: by the settings, until stopped, or by limits of its own. */
  seeding: SeedRule;
  /** The limits that hold for it, wherever they come from; null for none. */
  seed_ratio: number | null;
  seed_minutes: number | null;
  /** It has everything and stands stopped with a limit of its seeding reached. */
  seeded_enough: boolean;
  download_speed: number;
  upload_speed: number;
  eta_secs: number | null;
  peers_connected: number;
  peers_seen: number;
  output_folder: string;
  /** Its part of a speed that is divided between torrents, and its place in the queue. */
  priority: Priority;
  /** Its own speed limits, bytes per second; null for none. */
  download_limit: number | null;
  upload_limit: number | null;
  /** What it may use right now of a speed that is being divided; null while nothing is. */
  download_share: number | null;
  upload_share: number | null;
  /** How much of each stretch of the torrent is there, 0-255; empty when not known yet. */
  pieces: number[];
  /** Downloaded from each file's start to its end; otherwise the rarest pieces come first. */
  in_order: boolean;
  /** With everything here, it shows it to its peers a piece at a time ("super seeding"),
   * so that what goes up goes to pieces the others have not. */
  super_seed?: boolean;
  /** What the last check of its files came to since the app started; null if there was none. */
  check: CheckResult | null;
  /** How far the move of its files has got, while its state is `moving`. */
  moving: MoveView | null;
  /** The one reason nothing is coming in, when nothing is and its state is `downloading`. */
  holdup?: Holdup | null;
}

/** Why nothing is coming to a torrent that is downloading. */
export interface Holdup {
  why: "no_peers" | "nobody_has_it" | "all_choking" | "peers_silent" | "network_away";
  /** The pieces no peer has, or the peers that do not send or answer; 0 of nobody. */
  count: number;
}

/** For how long a torrent that has everything goes on giving it to others. */
export type SeedRule = { rule: "common" } | { rule: "forever" } | { rule: "own"; ratio: number | null; minutes: number | null };

/** What a check of a torrent's files against its hashes found. */
export interface CheckResult {
  /** Somebody asked for it; otherwise the engine checked on its own. */
  asked: boolean;
  /** When it ended, seconds since 1970. */
  finished_at: number;
  took_ms: number;
  checked_bytes: number;
  total_pieces: number;
  good_pieces: number;
  /** Pieces that were downloaded and are damaged or gone; they are downloaded again. */
  lost_pieces: number;
  lost_bytes: number;
  /** Pieces that are there and were not known to be. */
  found_pieces: number;
  found_bytes: number;
  /** How many files lost something, and the first few of them by path. */
  lost_files: number;
  lost_names: string[];
}

export interface FileEntry {
  index: number;
  path: string;
  length: number;
  progress_bytes: number;
  included: boolean;
  /** Among the torrent's other files: higher ones are downloaded first. */
  priority: Priority;
  /** What a player would make of it; null for a file that is not played. */
  kind: "video" | "audio" | null;
}

export interface PeerEntry {
  address: string;
  client: string | null;
  connection: string | null;
  downloaded_bytes: number;
  uploaded_bytes: number;
}

/** Where a tracker stands: not asked while the torrent is stopped (`idle`), about to be
 *  asked, being asked, answered, failed; not asked for now, another of its tier being in use
 *  or an earlier tier answering (`standby`); or never asked, being on this machine or the
 *  local network (`refused`) or not a kind the engine speaks to (`unsupported`). */
export type TrackerStatus = "idle" | "waiting" | "asking" | "working" | "failed" | "standby" | "refused" | "unsupported";

export type WebSeedStatus = "idle" | "working" | "failed" | "refused" | "unsupported";

/** A server on the web the torrent's files can be had from besides its peers. */
export interface WebSeedEntry {
  url: string;
  status: WebSeedStatus;
  /** What went wrong (English, as it came). */
  message: string | null;
  /** What it has given since the app started. */
  downloaded_bytes: number;
}

export interface TrackerEntry {
  url: string;
  /** Its tier, from 0; the list is in the order of the tiers. */
  tier: number;
  status: TrackerStatus;
  /** What the tracker said besides peers, or what went wrong (English, as it came). */
  message: string | null;
  /** How many peers its last answer had. */
  peers: number | null;
  /** How many peers it knows of with the whole torrent, and without. */
  seeders: number | null;
  leechers: number | null;
  /** How many times the torrent was fetched whole, by its count: known of one that was asked
   *  how the swarm stands, and said. */
  downloaded: number | null;
  /** When it last answered or failed to, seconds since 1970. */
  last_at: number | null;
  /** In how many seconds it is asked again. */
  next_in_secs: number | null;
}

export interface TorrentDetails {
  summary: TorrentSummary;
  files: FileEntry[];
  /** Tier by tier, in the order the torrent names them, those added by hand after. */
  trackers: TrackerEntry[];
  web_seeds: WebSeedEntry[];
  /** A private torrent: its peers come from its trackers and from nowhere else. */
  private: boolean;
  peers: PeerEntry[];
  total_pieces: number;
  piece_length: number;
  /** The whole torrent from its first byte to its last (the summary's map is of the files
      chosen for download only). */
  pieces: number[];
  /** Which of those stretches hold something of the chosen files; empty when all do. */
  pieces_chosen: boolean[];
  play_file: number | null;
}

export interface SessionSummary {
  download_speed: number;
  upload_speed: number;
  downloaded_bytes: number;
  uploaded_bytes: number;
  peers_connected: number;
  listen_port: number | null;
  dht_nodes: number | null;
  /** The speed limits that hold over all torrents now, bytes per second; null for none.
      They are of the usual set or of the second one, whichever holds. */
  download_limit: number | null;
  upload_limit: number | null;
  /** The second set of limits holds, not the usual one. */
  alt_limits: boolean;
  /** The limits of the set that does not hold now. */
  other_download_limit: number | null;
  other_upload_limit: number | null;
  /** When the clock next switches to the other set, in seconds since 1970; null when it
      is not followed, or has nothing to switch. */
  alt_switch_at: number | null;
  /** How many torrents may download at once; null for all of them. */
  active_downloads: number | null;
  /** The addresses we are seen at from outside, IPv4 first, the best attested first.
      Peers at them (at our port) are not connected to: they are us. */
  own_addresses: OwnAddress[];
  /** How many peers were not connected to as they were ourselves. */
  peers_passed_over: number;
  /** The router is behind another NAT, a provider's as a rule: nobody on the internet can
      connect to us, whatever port it forwards. */
  provider_nat: boolean;
  /** The one network everything goes by is away: nothing is sent, nobody can come. */
  network_away?: boolean;
  /** How many ranges of addresses are kept out: the list's of the settings and those
      named by hand, those that touch being one. */
  kept_out?: number;
  /** The list of the settings could not be read, or names no address: why. */
  ip_filter_failed?: string | null;
  /** Lines of the list that were not understood. */
  ip_filter_lines_unread?: number;
}

/** Whether a torrent has all that was chosen of it, and so something to show a piece at
    a time. */
export function hasEverything(t: TorrentSummary): boolean {
  return t.total_bytes > 0 && t.progress_bytes >= t.total_bytes && t.state !== "checking" && t.state !== "moving" && t.state !== "error";
}

/** One of the addresses we are seen at, and what says so. */
export interface OwnAddress {
  ip: string;
  /** The router says it is its outside address. */
  router: boolean;
  /** A tracker saw us at it. */
  tracker: boolean;
  /** How many peers said they saw us at it. */
  peers: number;
  /** A connection to it reached this app itself. */
  itself: boolean;
  /** Of a provider's network or another router's, not of the internet. */
  inner: boolean;
}

export interface Snapshot {
  torrents: TorrentSummary[];
  session: SessionSummary;
  /** The categories there are, whether any torrent is in them or not. */
  categories: Category[];
  /** Entries of feeds nobody has looked at yet. */
  feeds_unread: number;
}

export type Source = { kind: "link"; value: string } | { kind: "path"; value: string } | { kind: "previewed"; value: string };

export interface Preview {
  id: string;
  name: string;
  total_bytes: number;
  files: FileEntry[];
  output_folder: string;
  play_file: number | null;
  /** The files, by index, that are in that folder already. */
  existing_files: number[];
}

export interface AddOptions {
  folder: string | null;
  only_files: number[] | null;
  paused: boolean;
  /** Files of the torrent's names that are in the folder already are to be continued,
      what differs in them written over. The engine refuses to add over them without it. */
  over_existing: boolean;
  /** Download it from each file's start to its end. */
  in_order: boolean;
  /** The category to put it in; with no folder chosen it is saved to the category's. */
  category?: string | null;
  tags?: string[];
}

/** A stretch of the day on some days of the week. One that ends before it begins ends the
    next morning; one that ends when it begins is the whole day and night. */
export interface Span {
  /** Monday first. */
  days: boolean[];
  /** Minutes from midnight, 0 to 1439. */
  from: number;
  to: number;
}

/** The stretches of the week in which the second set of speed limits holds. */
export interface Schedule {
  /** The sets are switched by the clock. */
  on: boolean;
  spans: Span[];
}

/** What a torrent that hardly moves is: one that downloads with less than so many bytes a
    second coming, or has everything with less than so many going, for so many seconds on end. */
export interface Slow {
  download: number;
  upload: number;
  secs: number;
}

/** Whether what goes between peers and us is hidden: with whoever will, with everybody or
    nobody, or not at all. */
export type Hiding = "preferred" | "required" | "off";

/** What becomes of a torrent that has seeded enough. */
export type SeededThen = "stop" | "remove" | "remove_with_files" | "super_seed";

export interface Settings {
  download_folder: string;
  listen_port: number;
  upnp: boolean;
  utp: boolean;
  dht: boolean;
  local_discovery: boolean;
  /** Trackers on this machine and the local network are asked too. */
  local_trackers: boolean;
  /** Every tracker of a tier is asked, not only the one in use. */
  announce_every_tracker: boolean;
  /** Every tier is asked, not only the first with a tracker answering. */
  announce_every_tier: boolean;
  /** Bytes per second; null for no limit. */
  download_limit: number | null;
  upload_limit: number | null;
  /** A second set of speed limits; null for no limit while it holds. */
  alt_download_limit: number | null;
  alt_upload_limit: number | null;
  /** The second set holds now. Not saved with the settings: switched with `setAltLimits`,
      and by the clock. */
  alt_limits: boolean;
  /** When the clock switches to the second set and back. */
  alt_schedule: Schedule;
  /** The folders watched for torrents to add. */
  watch: WatchFolder[];
  /** Folders torrents were saved into of late, other than the download folder, the
      latest first. Kept as torrents are added and moved, not saved with the settings. */
  recent_folders: string[];
  /** How many torrents download at once, the rest waiting their turn; null for all. */
  active_downloads: number | null;
  /** How many that have everything seed at once; null for all of them. */
  active_uploads: number | null;
  /** How many run at once, downloading and seeding together; null for no such limit. */
  active_torrents: number | null;
  /** All a file will be long is set aside on its disk from the first. From the next start. */
  preallocate: boolean;
  /** A file that is not all here yet goes by its name with ".!bst" after it, and by its own
      when the last of it is written. From the next start. */
  mark_unfinished: boolean;
  /** One that runs and hardly moves takes no place in the line; null for every running
      one taking its place. */
  slow: Slow | null;
  /** A torrent that has everything stops seeding at this many times its size given, or
      after this many minutes of seeding; null for no such limit. */
  seed_ratio: number | null;
  seed_minutes: number | null;
  /** One that has given nothing to anybody for so many minutes has seeded enough too. */
  seed_idle_minutes: number | null;
  /** What becomes of one that has seeded enough. */
  seeded_then: SeededThen;
  /** On a phone: seeding goes on while the app is not on screen, as downloading does. */
  seed_in_background: boolean;
  peers_per_torrent: number | null;
  /** Peers of all the torrents together; null for the engine's own number. From the next start. */
  connections: number | null;
  /** To how many peers of one torrent pieces are given at once. From the next start. */
  upload_slots: number | null;
  /** To how many peers of all the torrents together pieces are given at once; null for no
      such limit. From the next start. */
  upload_slots_all: number | null;
  /** The class what goes between peers and us is marked with (DSCP, 0 to 63); null for no
      mark. From the next start. Windows marks nothing without a policy of its own. */
  dscp: number | null;
  /** Trackers every torrent added from now on is given besides its own: an address each,
      and an empty one before the next tier. */
  trackers_for_new: string[];
  /** Names of files that are not fetched unless asked for: as they are, or with * and ?. */
  skipped_names: string[];
  proxy: string | null;
  /** How trackers are asked, where that is not as everything else is: a proxy of their own,
      written as `proxy` is, or "direct". Feeds and .torrent files fetched by a link go the
      same way. From the next start. */
  proxy_trackers: string | null;
  /** Everything goes by this network and no other (a VPN's, by the system's name for
      it); null for whichever the system sends by. */
  network?: string | null;
  /** Whether what goes between peers and us is hidden. From the next start. */
  encryption: Hiding;
  /** The engine does not say what client it is. From the next start. */
  anonymous: boolean;
  /** A file of addresses to have nothing to do with, kept by somebody else; null for none. */
  ip_filter: string | null;
  /** Addresses kept out by hand. Changed with `ban` and `unban`, not saved with the settings. */
  banned: string[];
  /** The program videos are watched in; null for BitSpring Video wherever it is installed. */
  video_player: string | null;
}

export interface SpeedWording {
  /** The units' names from bytes up. */
  units: string[];
  /** A size made into a speed, with the size at `{size}`. */
  per_second: string;
  decimal: string;
}

export interface SettingsView {
  settings: Settings;
  restart_pending: boolean;
}

export interface Api {
  snapshot(): Promise<Snapshot>;
  details(id: string): Promise<TorrentDetails>;
  preview(source: Source): Promise<Preview>;
  /** The files of a torrent open in the add dialog that are already in `folder` (the default
      one if null), by index. */
  existingFiles(id: string, folder: string | null): Promise<number[]>;
  cancelPending(): Promise<void>;
  add(source: Source, options: AddOptions): Promise<{ id: string; already_present: boolean }>;
  pause(ids: string[]): Promise<void>;
  resume(ids: string[]): Promise<void>;
  remove(ids: string[], deleteFiles: boolean): Promise<void>;
  setFiles(id: string, files: number[]): Promise<void>;
  /** Starts torrents whatever the queue says: a file of one is about to be played. */
  startNow(ids: string[]): Promise<void>;
  /** A torrent's own speed limits, bytes per second; null for none. */
  setTorrentLimits(id: string, download: number | null, upload: number | null): Promise<void>;
  setPriority(ids: string[], priority: Priority): Promise<void>;
  setFilePriority(id: string, files: number[], priority: Priority): Promise<void>;
  /** Reads the torrents' files again and checks every piece against the torrent's hashes. */
  recheck(ids: string[]): Promise<void>;
  /** Moves a torrent's files into another folder (a torrent of several files keeps its own
   *  folder inside it). Resolves when the move is done; rejects, with nothing moved, when it
   *  fails or is called off. */
  moveFiles(id: string, folder: string, takeFound?: boolean): Promise<MoveOutcome>;
  cancelMove(id: string): Promise<void>;
  /** Adds trackers to a torrent, as typed (an address to a line, an empty line between
   *  tiers, which go after its others); resolves to how many were new. */
  addTrackers(id: string, trackers: string[]): Promise<number>;
  /** Puts a tracker in another tier: one there is (from 0), or one past the last for a tier
   *  of its own. */
  setTrackerTier(id: string, tracker: string, tier: number): Promise<void>;
  removeTrackers(id: string, trackers: string[]): Promise<number>;
  /** Adds web seeds, as typed (an address to a line); says how many were new. */
  addWebSeeds(id: string, webSeeds: string[]): Promise<number>;
  removeWebSeeds(id: string, webSeeds: string[]): Promise<number>;
  /** Asks the torrents' trackers for peers now, or the one named. Resolves to how many will
   *  be asked: none of a torrent that is not running. */
  announce(ids: string[], tracker?: string): Promise<number>;
  /** Whether torrents are downloaded from each file's start to its end. */
  setInOrder(ids: string[], inOrder: boolean): Promise<void>;
  /** Whether torrents that have everything show it to their peers a piece at a time. */
  setSuperSeed(ids: string[], on: boolean): Promise<void>;
  /** What the engine did unasked since this was last asked; each thing is told once. */
  takeNotices(): Promise<Notice[]>;
  feeds(): Promise<FeedsView>;
  /** Adds a feed and asks it at once; one that does not answer is kept, with why. */
  addFeed(url: string): Promise<void>;
  removeFeed(url: string): Promise<void>;
  /** A name of one's own, or (null) the feed's own title back. */
  renameFeed(url: string, name: string | null): Promise<void>;
  /** Asks one feed now, or all of them (null). */
  refreshFeeds(url: string | null): Promise<void>;
  /** Marks entries read: these of a feed, all of a feed (ids empty), all of every feed (url null). */
  markRead(url: string | null, ids: string[]): Promise<void>;
  /** An entry was added by hand: shown as added from then on. */
  feedItemAdded(url: string, id: string): Promise<void>;
  setFeedOptions(everyMinutes: number, auto: boolean): Promise<void>;
  /** Makes a rule, or changes the one called `was`. */
  saveRule(rule: FeedRule, was: string | null): Promise<void>;
  removeRule(name: string): Promise<void>;
  /** The entries there are now that a rule matches, newest first. */
  matchRule(rule: FeedRule): Promise<RuleMatch[]>;
  /** What there is to make a torrent of at a path: a file or a folder. */
  measureSource(path: string): Promise<SourceMeasure>;
  /** Makes a torrent: every byte of the files is read, which takes as long as that does. */
  createTorrent(torrent: NewTorrent): Promise<CreatedTorrent>;
  /** How far the torrent that is being made has got; null when none is. */
  creating(): Promise<CreateProgress | null>;
  cancelCreate(): Promise<void>;
  /** Puts torrents in a category (made if there is none of the name), or in none. */
  setCategory(ids: string[], category: string | null): Promise<void>;
  /** Puts tags on torrents and takes tags off them. */
  setTags(ids: string[], add: string[], remove: string[]): Promise<void>;
  /** Makes a category, or gives one that is there another folder (null: where all downloads go). */
  saveCategory(name: string, folder: string | null): Promise<void>;
  renameCategory(from: string, to: string): Promise<void>;
  /** Does away with a category; the torrents in it are in none. */
  removeCategory(name: string): Promise<void>;
  /** Takes a folder off those saved into of late, or all of them (null). */
  forgetFolders(folder: string | null): Promise<void>;
  /** For how long torrents seed once they have everything. */
  setSeeding(ids: string[], rule: SeedRule): Promise<void>;
  /** The speed limits over all torrents, without the rest of the settings: those of the
      set that holds now. */
  setSpeedLimits(download: number | null, upload: number | null): Promise<void>;
  /** Switches to the second set of speed limits, or back to the usual one, by hand: until
      the next switch, by hand or by the clock. */
  setAltLimits(second: boolean): Promise<void>;
  /** Magnet links and .torrent files the system asked the app to open since the last call. */
  takeIncoming(): Promise<Source[]>;
  streamUrl(id: string, file: number): Promise<string>;
  /** Where a file or a folder of a torrent is on disk: `path` as the details give it, empty
      for the torrent's own folder. */
  placeOf(id: string, path: string): Promise<string>;
  /** Where a folder can be chosen on a phone: its Downloads and Documents, the app's own. */
  folderPlaces(): Promise<Place[]>;
  /** Puts the app behind the others, downloads going on (a phone's Back with nothing open). */
  toBackground(): Promise<void>;
  /** Opens a file or a folder of a torrent with what the system opens it with. */
  openPlace(id: string, path: string): Promise<void>;
  /** Shows a file or a folder of a torrent in the file manager, picked out in its folder
      (the nearest folder of it that is on disk, when it is not yet). */
  revealPlace(id: string, path: string): Promise<void>;
  /** Starts the video player on this file. Rejects when there is no player to start. */
  play(id: string, file: number): Promise<void>;
  getSettings(): Promise<SettingsView>;
  /** Saves the settings named, the rest staying as the engine has them. Resolves to
      whether some of what was changed since the start waits for a restart. */
  updateSettings(settings: Partial<Settings>): Promise<boolean>;
  /** Keeps addresses out by hand from now: an address, a range or a network each. */
  ban(addresses: string[]): Promise<void>;
  /** Lets addresses kept out by hand in again. */
  unban(addresses: string[]): Promise<void>;
  /** Reads the list of addresses to keep out again from its file, for one that was
      replaced by a newer. What it came to is in the next snapshot. */
  readIpFilterAgain(): Promise<void>;
  systemLocales(): Promise<string[]>;
  /** How a speed is written in the interface's language, for where the backend shows one. */
  speedWording(wording: SpeedWording): Promise<void>;
}

const real: Api = {
  snapshot: () => invoke("snapshot"),
  details: (id) => invoke("details", { id }),
  preview: (source) => invoke("preview", { source }),
  existingFiles: (id, folder) => invoke("existing_files", { id, folder }),
  cancelPending: () => invoke("cancel_pending"),
  add: (source, options) => invoke("add", { source, options }),
  pause: (ids) => invoke("pause", { ids }),
  resume: (ids) => invoke("resume", { ids }),
  remove: (ids, deleteFiles) => invoke("remove", { ids, deleteFiles }),
  setFiles: (id, files) => invoke("set_files", { id, files }),
  startNow: (ids) => invoke("start_now", { ids }),
  setTorrentLimits: (id, download, upload) => invoke("set_torrent_limits", { id, download, upload }),
  setPriority: (ids, priority) => invoke("set_priority", { ids, priority }),
  setFilePriority: (id, files, priority) => invoke("set_file_priority", { id, files, priority }),
  recheck: (ids) => invoke("recheck", { ids }),
  moveFiles: (id, folder, takeFound = false) => invoke("move_files", { id, folder, takeFound }),
  cancelMove: (id) => invoke("cancel_move", { id }),
  addTrackers: (id, trackers) => invoke("add_trackers", { id, trackers }),
  setTrackerTier: (id, tracker, tier) => invoke("set_tracker_tier", { id, tracker, tier }),
  removeTrackers: (id, trackers) => invoke("remove_trackers", { id, trackers }),
  addWebSeeds: (id, webSeeds) => invoke("add_web_seeds", { id, webSeeds }),
  removeWebSeeds: (id, webSeeds) => invoke("remove_web_seeds", { id, webSeeds }),
  announce: (ids, tracker) => invoke("announce", { ids, tracker: tracker ?? null }),
  setInOrder: (ids, inOrder) => invoke("set_in_order", { ids, inOrder }),
  setSuperSeed: (ids, on) => invoke("set_super_seed", { ids, on }),
  setSeeding: (ids, rule) => invoke("set_seeding", { ids, rule }),
  setSpeedLimits: (download, upload) => invoke("set_speed_limits", { download, upload }),
  setAltLimits: (second) => invoke("set_alt_limits", { second }),
  takeNotices: () => invoke("take_notices"),
  feeds: () => invoke("feeds"),
  addFeed: (url) => invoke("add_feed", { url }),
  removeFeed: (url) => invoke("remove_feed", { url }),
  renameFeed: (url, name) => invoke("rename_feed", { url, name }),
  refreshFeeds: (url) => invoke("refresh_feeds", { url }),
  markRead: (url, ids) => invoke("mark_read", { url, ids }),
  feedItemAdded: (url, id) => invoke("feed_item_added", { url, id }),
  setFeedOptions: (everyMinutes, auto) => invoke("set_feed_options", { everyMinutes, auto }),
  saveRule: (rule, was) => invoke("save_rule", { rule, was }),
  removeRule: (name) => invoke("remove_rule", { name }),
  matchRule: (rule) => invoke("match_rule", { rule }),
  measureSource: (path) => invoke("measure_source", { path }),
  createTorrent: (torrent) => invoke("create_torrent", { new: torrent }),
  creating: () => invoke("creating"),
  cancelCreate: () => invoke("cancel_create"),
  setCategory: (ids, category) => invoke("set_category", { ids, category }),
  setTags: (ids, add, remove) => invoke("set_tags", { ids, add, remove }),
  saveCategory: (name, folder) => invoke("save_category", { name, folder }),
  renameCategory: (from, to) => invoke("rename_category", { from, to }),
  removeCategory: (name) => invoke("remove_category", { name }),
  forgetFolders: (folder) => invoke("forget_folders", { folder }),
  takeIncoming: () => invoke("take_incoming"),
  streamUrl: (id, file) => invoke("stream_url", { id, file }),
  placeOf: (id, path) => invoke("place_of", { id, path }),
  folderPlaces: () => invoke("folder_places"),
  toBackground: () => invoke("to_background"),
  openPlace: (id, path) => invoke("open_place", { id, path }),
  revealPlace: (id, path) => invoke("reveal_place", { id, path }),
  play: (id, file) => invoke("play", { id, file }),
  getSettings: () => invoke("get_settings"),
  updateSettings: (settings) => invoke("update_settings", { settings }),
  ban: (addresses) => invoke("ban", { addresses }),
  unban: (addresses) => invoke("unban", { addresses }),
  readIpFilterAgain: () => invoke("read_ip_filter_again"),
  systemLocales: () => invoke("system_locales"),
  speedWording: (wording) => invoke("speed_wording", { wording }),
};

export const api: Api = inTauri ? real : mock;

/** What a failed command says, as text for the interface. */
export function message(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
}
