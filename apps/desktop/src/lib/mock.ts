// A stand-in backend for working on the interface in a browser (vite dev outside the app).
// A handful of torrents in every state, moving a little each second.

import type { Api, Category, CreateProgress, Feed, FeedItem, FeedRule, FeedsView, FileEntry, Priority, Settings, TorrentDetails, TorrentSummary, TrackerEntry, WebSeedEntry } from "./api";
import { holds, minuteOfWeekNow, nextSwitch } from "./schedule";

const MIB = 1024 * 1024;
const GIB = 1024 * MIB;

/** A map as a real download leaves it: a solid start, scattered pieces, a little of the end. */
function scattered(n: number, done: number): number[] {
  return Array.from({ length: n }, (_, i) => {
    const x = i / n;
    if (x < done * 0.8) return 255;
    if (x > 0.97) return 255;
    const noise = Math.abs(Math.sin(i * 12.9898) * 43758.5453) % 1;
    return noise < done * 0.6 ? Math.round(80 + noise * 175) : 0;
  });
}

function torrent(order: number, name: string, state: TorrentSummary["state"], total: number, done: number, extra: Partial<TorrentSummary> = {}): TorrentSummary {
  return {
    id: order.toString(16).padStart(40, "a"),
    order,
    name,
    category: null,
    tags: [],
    state,
    error: null,
    progress_bytes: Math.round(total * done),
    total_bytes: total,
    uploaded_bytes: 0,
    seeded_secs: 0,
    seeding: { rule: "common" },
    seed_ratio: null,
    seed_minutes: null,
    seeded_enough: false,
    download_speed: 0,
    upload_speed: 0,
    eta_secs: null,
    peers_connected: 0,
    peers_seen: 0,
    output_folder: `/Users/me/Downloads/${name}`,
    priority: "normal",
    download_limit: null,
    upload_limit: null,
    download_share: null,
    upload_share: null,
    pieces: state === "checking" ? [] : done >= 1 ? Array(64).fill(255) : scattered(64, done),
    in_order: false,
    check: null,
    moving: null,
    ...extra,
  };
}

/** The torrent of which only some files were chosen for download. */
const partly = (t: TorrentSummary) => t.name.startsWith("Big Buck Bunny");

let torrents: TorrentSummary[] = [
  torrent(1, "Sintel (2010) 4K", "downloading", 5.2 * GIB, 0.42, { category: "Films", tags: ["4K", "Blender"], download_speed: 6.9 * MIB, upload_speed: 310 * 1024, eta_secs: 452, peers_connected: 38, peers_seen: 612, uploaded_bytes: 0.3 * GIB, priority: "high" }),
  torrent(2, "Big Buck Bunny 1080p 60fps", "seeding", 355 * MIB, 1, { category: "Films", tags: ["Blender"], upload_speed: 1.2 * MIB, peers_connected: 9, peers_seen: 140, uploaded_bytes: 1.9 * GIB, seeded_secs: 5 * 3600 + 720 }),
  torrent(3, "ubuntu-26.10-desktop-amd64.iso", "downloading", 6.1 * GIB, 0.07, { category: "Linux", download_speed: 820 * 1024, eta_secs: 7300, peers_connected: 12, peers_seen: 95, priority: "low", download_limit: MIB }),
  torrent(8, "Spring (2019) Blender Open Movie", "queued", 1.4 * GIB, 0.02),
  torrent(4, "Tears of Steel (2012)", "paused", 1.7 * GIB, 0.63),
  torrent(5, "Cosmos Laundromat - First Cycle", "completed", 2.4 * GIB, 1, { uploaded_bytes: 4.9 * GIB, seeded_secs: 31 * 3600, seeding: { rule: "own", ratio: 2, minutes: null } }),
  torrent(6, "Elephants Dream [FLAC soundtrack]", "checking", 412 * MIB, 0.3),
  torrent(7, "archlinux-2026.11.01-x86_64.iso", "error", 1.3 * GIB, 0.18, { error: "No space left on device (os error 28)" }),
];

/** For trying the interface on lists as long as real ones get: `?torrents=5000` adds so
    many torrents, `?files=20000` a torrent of so many files in folders. */
const asked = (key: string) => Math.max(0, Number(new URLSearchParams(globalThis.location?.search ?? "").get(key)) || 0);
const STATES: TorrentSummary["state"][] = ["downloading", "seeding", "paused", "completed", "queued"];
for (let i = 0; i < asked("torrents"); i++) {
  const state = STATES[i % STATES.length];
  const done = state === "downloading" || state === "paused" || state === "queued" ? ((i * 37) % 100) / 100 : 1;
  torrents.push(
    torrent(100 + i, `Generated torrent ${String(i + 1).padStart(5, "0")} [${["1080p", "FLAC", "ISO", "EPUB"][i % 4]}]`, state, (1 + ((i * 13) % 40)) * 97 * MIB, done, {
      id: (0x100000 + i).toString(16).padStart(40, "c"),
      download_speed: state === "downloading" ? ((i * 31) % 900) * 1024 : 0,
      upload_speed: state === "seeding" ? ((i * 17) % 300) * 1024 : 0,
      peers_connected: state === "downloading" || state === "seeding" ? i % 23 : 0,
    }),
  );
}
const HUGE = "Generated pack of many files";
if (asked("files") > 0) torrents.push(torrent(99, HUGE, "downloading", 80 * GIB, 0.3, { id: "d".repeat(40), download_speed: 4 * MIB, peers_connected: 20 }));

/** A torrent of `n` files: a hundred to a folder, folders inside folders. */
function many(n: number): FileEntry[] {
  return Array.from({ length: n }, (_, i) => {
    const length = (1 + ((i * 7) % 50)) * MIB;
    return {
      index: i,
      path: `Part ${String(Math.floor(i / 1000) + 1).padStart(2, "0")}/Folder ${String(Math.floor(i / 100) + 1).padStart(3, "0")}/File ${String(i + 1).padStart(6, "0")}.mkv`,
      length,
      progress_bytes: i % 3 === 0 ? length : 0,
      included: true,
      priority: "normal",
      kind: "video",
    };
  });
}

const files = (name: string, total: number): FileEntry[] => name === HUGE ? many(asked("files")) : [
  { index: 0, path: `${name}.mkv`, length: Math.round(total * 0.985), progress_bytes: Math.round(total * 0.4), included: true, priority: "normal", kind: "video" },
  { index: 1, path: `${name}.en.srt`, length: 48_000, progress_bytes: 48_000, included: true, priority: "normal", kind: null },
  { index: 2, path: `${name}.ru.srt`, length: 52_000, progress_bytes: 52_000, included: true, priority: "normal", kind: null },
  { index: 3, path: `Extras/Making of.mp4`, length: Math.round(total * 0.015), progress_bytes: 0, included: false, priority: "normal", kind: "video" },
  { index: 4, path: `Extras/Soundtrack.flac`, length: Math.round(total * 0.01), progress_bytes: 0, included: true, priority: "normal", kind: "audio" },
];

/** Whether a file is one of those not fetched unasked, by its name: the settings' names,
    with * for any letters and ? for any one, a capital letter the same as a small one. */
function skipped(path: string): boolean {
  const name = path.split("/").pop() ?? path;
  return settings.skipped_names.some((pattern) => {
    const like = pattern.trim().replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, ".");
    return like !== "" && new RegExp(`^${like}$`, "i").test(name);
  });
}

/** A discography: albums in folders of their own, one in two discs, with what goes with
    the tracks. Enough files that a flat list of them is no use. */
function discography(): FileEntry[] {
  const albums: [string, number, number][] = [
    ["[2001] Breaking Benjamin [EP]", 5, 0],
    ["[2002] Saturate", 12, 0],
    ["[2004] We Are Not Alone", 11, 0],
    ["[2006] Phobia", 13, 0],
    ["[2009] Dear Agony", 12, 0],
    ["[2011] Shallow Bay - The Best Of", 14, 2],
    ["[2015] Dark Before Dawn", 13, 0],
    ["[2018] Ember", 13, 0],
    ["[2019] Aurora", 13, 0],
  ];
  const out: FileEntry[] = [];
  const add = (path: string, length: number, kind: FileEntry["kind"]) => out.push({ index: out.length, path, length, progress_bytes: 0, included: true, priority: "normal", kind });
  for (const [album, tracks, discs] of albums) {
    for (let disc = 0; disc < Math.max(1, discs); disc++) {
      const folder = discs ? `${album}/CD${disc + 1}` : album;
      for (let n = 1; n <= tracks; n++) add(`${folder}/${String(n).padStart(2, "0")} - Track ${n}.flac`, (20 + ((n * 7) % 13)) * MIB, "audio");
      add(`${folder}/${album.slice(7)}.cue`, 900, null);
      add(`${folder}/${album.slice(7)}.log`, 2_300, null);
    }
    add(`${album}/Cover.jpg`, 31_000, null);
  }
  add("Breaking Benjamin.nfo", 4_200, null);
  return out;
}

/** The priorities files were given, torrent by torrent. */
const filePriorities = new Map<string, Map<number, Priority>>();
/** The files chosen for download, torrent by torrent, once that has been changed. */
const fileChoices = new Map<string, Set<number>>();

const WEIGHT: Record<Priority, number> = { low: 1, normal: 2, high: 4 };

/** The limits for all torrents divided between those downloading, by priority: the engine's
    rule, without its care for who can use how much. */
function shareOut() {
  for (const way of ["download", "upload"] as const) {
    const limit = inForce()[`${way}_limit`];
    const moving = torrents.filter((t) => (way === "download" ? t.state === "downloading" : t.state === "downloading" || t.state === "seeding"));
    const parts = moving.reduce((a, t) => a + WEIGHT[t.priority], 0);
    for (const t of torrents) {
      const mine = moving.includes(t) && limit != null && moving.length > 1 ? Math.round((limit * WEIGHT[t.priority]) / parts) : null;
      const own = t[`${way}_limit`];
      t[`${way}_share`] = mine != null && own != null ? Math.min(mine, own) : mine;
      // What holds it shows in what it moves.
      const held = Math.min(t[`${way}_share`] ?? Infinity, own ?? Infinity, moving.includes(t) && moving.length === 1 ? (limit ?? Infinity) : Infinity);
      if (t[`${way}_speed`] > held) t[`${way}_speed`] = Math.round(held * 0.97);
    }
  }
}

/** The torrent that is being made, and whether that was called off. */
let making: CreateProgress | null = null;
let madeOff = false;
const torrent_ = torrent;

/** The categories, one of them with a folder of its own. */
/** Feeds of torrents: a series in two qualities, a distribution's releases, and one that
    does not answer. */
const NOW = Math.floor(Date.now() / 1000);
function feedItem(id: string, title: string, hoursAgo: number, size: number | null, extra: Partial<FeedItem> = {}): FeedItem {
  return { id, title, torrent: `magnet:?xt=urn:btih:${id.padEnd(40, "0").slice(0, 40)}`, page: `https://example.org/t/${id}`, published: NOW - hoursAgo * 3600, size, seen_at: NOW - hoursAgo * 3600, first_look: hoursAgo > 30, read: hoursAgo > 30, added: false, ...extra };
}
let feeds: FeedsView = {
  every_minutes: 30,
  auto: true,
  checking: [],
  feeds: [
    {
      url: "https://showrss.example/user/12345.rss",
      name: "Open series",
      named: false,
      checked_at: NOW - 600,
      error: null,
      items: [
        feedItem("a6", "The.Blender.Open.Series.S02E06.1080p.WEB.h264-SPRITE", 2, 1.9 * GIB),
        feedItem("b6", "The.Blender.Open.Series.S02E06.720p.WEB.h264-SPRITE", 2, 980 * MIB),
        feedItem("a5", "The.Blender.Open.Series.S02E05.1080p.WEB.h264-SPRITE", 26, 1.8 * GIB, { added: true, read: true }),
        feedItem("b5", "The.Blender.Open.Series.S02E05.720p.WEB.h264-SPRITE", 26, 950 * MIB, { read: true }),
        feedItem("c1", "Cosmos Laundromat S01E01 First Cycle 2160p", 50, 4.2 * GIB),
        feedItem("a4", "The.Blender.Open.Series.S02E04.1080p.WEB.h264-SPRITE", 170, 1.8 * GIB),
        feedItem("b4", "The.Blender.Open.Series.S02E04.720p.WEB.h264-SPRITE", 170, 940 * MIB),
      ],
    },
    {
      url: "https://distrowatch.com/news/torrents.xml",
      name: "DistroWatch - Torrents",
      named: false,
      checked_at: NOW - 1200,
      error: null,
      items: [
        feedItem("d1", "ubuntu-26.10-desktop-amd64.iso.torrent", 5, 6.1 * GIB),
        feedItem("d2", "Fedora-Workstation-Live-44-1.6.x86_64.iso.torrent", 9, 2.3 * GIB),
        feedItem("d3", "archlinux-2026.11.01-x86_64.iso.torrent", 40, 1.3 * GIB),
        feedItem("d4", "debian-14.1.0-amd64-netinst.iso.torrent", 60, 760 * MIB),
      ],
    },
    { url: "https://tracker.example/rss/private?key=…", name: "Private tracker", named: true, checked_at: NOW - 300, error: "the server answered 403 Forbidden", items: [] },
  ],
  rules: [
    { name: "Blender series in 1080p", on: true, must: "blender open series 1080p", must_not: "", regex: false, feeds: ["https://showrss.example/user/12345.rss"], once_per_episode: true, category: "Films", folder: null, paused: false, made_at: NOW - 30 * 3600, episodes: ["S02E05"] },
  ],
};

/** The engine's rule, in short: words all there, `|` for "or", `*` for any letters. */
function ruleMatches(rule: FeedRule, title: string): boolean {
  const test = (text: string) => {
    if (rule.regex) return text.trim() ? new RegExp(text, "i").test(title) : null;
    const groups = text.split("|").map((g) => g.split(/\s+/).filter(Boolean)).filter((g) => g.length);
    if (!groups.length) return null;
    const word = (w: string) => new RegExp(w.replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*").replace(/\?/g, "."), "i");
    return groups.some((g) => g.every((w) => word(w).test(title)));
  };
  return test(rule.must) !== false && test(rule.must_not) !== true;
}
function episodeOf(title: string): string | null {
  const m = /\bS(\d{1,2})[ ._-]?E(\d{1,3})\b/i.exec(title) ?? null;
  return m ? `S${m[1].padStart(2, "0")}E${m[2].padStart(2, "0")}` : null;
}

let categories: Category[] = [
  { name: "Films", folder: "/Volumes/Big/Films" },
  { name: "Linux", folder: null },
  { name: "Music", folder: null },
];

/** The speed limits that hold now: the usual set's, or the second's. */
function inForce(): { download_limit: number | null; upload_limit: number | null } {
  return settings.alt_limits ? { download_limit: settings.alt_download_limit, upload_limit: settings.alt_upload_limit } : { download_limit: settings.download_limit, upload_limit: settings.upload_limit };
}

/** When the clock next switches the set, as the engine says it: seconds since 1970. */
function switchAt(): number | null {
  const ahead = nextSwitch(settings.alt_schedule, minuteOfWeekNow(), settings.alt_limits);
  const now = new Date();
  return ahead == null ? null : Math.floor(now.getTime() / 1000) - now.getSeconds() + ahead * 60;
}

let settings: Settings = {
  download_folder: "/Users/me/Downloads",
  listen_port: 58342,
  upnp: true,
  utp: true,
  dht: true,
  local_discovery: true,
  local_trackers: false,
  announce_every_tracker: false,
  announce_every_tier: true,
  download_limit: null,
  upload_limit: 512 * 1024,
  alt_download_limit: 2 * MIB,
  alt_upload_limit: 100 * 1024,
  alt_limits: false,
  alt_schedule: { on: true, spans: [{ days: [true, true, true, true, true, false, false], from: 9 * 60, to: 18 * 60 }] },
  watch: [{ folder: "/Users/me/Downloads/Torrents", category: "Films" }],
  recent_folders: ["/Volumes/Big/Music", "/Users/me/Movies", "/Volumes/Big/Films/Seen it twice and would again"],
  active_downloads: 2,
  active_uploads: null,
  active_torrents: null,
  preallocate: false,
  mark_unfinished: false,
  slow: null,
  seed_ratio: 6,
  seed_minutes: null,
  seed_idle_minutes: null,
  seeded_then: "stop",
  seed_in_background: false,
  peers_per_torrent: null,
  connections: null,
  upload_slots: null,
  upload_slots_all: null,
  dscp: null,
  trackers_for_new: [],
  skipped_names: [],
  proxy: null,
  proxy_trackers: null,
  network: null,
  encryption: "preferred",
  anonymous: false,
  ip_filter: null,
  banned: ["203.0.113.0/24"],
  video_player: null,
};

/** The limits that hold for each torrent, and the seeders that reach theirs stopped. */
function stepSeeding() {
  for (const t of torrents) {
    const own = t.seeding.rule === "own" ? t.seeding : null;
    t.seed_ratio = t.seeding.rule === "common" ? settings.seed_ratio : (own?.ratio ?? null);
    t.seed_minutes = t.seeding.rule === "common" ? settings.seed_minutes : (own?.minutes ?? null);
    if (t.state === "seeding") {
      t.seeded_secs += 1;
      t.uploaded_bytes += t.upload_speed;
    }
    const enough = (t.seed_ratio != null && t.uploaded_bytes >= t.seed_ratio * t.total_bytes) || (t.seed_minutes != null && t.seeded_secs >= t.seed_minutes * 60);
    if (t.state === "seeding" && enough && !seedOn.has(t.id)) Object.assign(t, { state: "completed", upload_speed: 0, peers_connected: 0 });
    t.seeded_enough = t.state === "completed" && enough;
  }
}

/** Torrents somebody started with their limit reached: they seed until stopped by hand. */
const seedOn = new Set<string>();

function step() {
  stepSeeding();
  stepChecks();
  shareOut();
  for (const t of torrents) {
    if (t.state !== "downloading") continue;
    t.progress_bytes = Math.min(t.total_bytes, t.progress_bytes + t.download_speed);
    const done = t.progress_bytes / t.total_bytes;
    t.pieces = scattered(64, done);
    t.eta_secs = Math.round((t.total_bytes - t.progress_bytes) / t.download_speed);
    if (done >= 1) Object.assign(t, { state: "seeding", download_speed: 0, eta_secs: null, pieces: Array(64).fill(255) });
  }
}

/** Checks of files that are running: what each torrent was doing before, and how far it had got. */
// Each torrent's trackers, made up when first looked at; `next_at` is when one is asked again,
// `current` marks the one of its tier in use.
type MockTracker = Omit<TrackerEntry, "next_in_secs"> & { next_at: number; current?: boolean };
const trackerLists = new Map<string, MockTracker[]>();
const running = (t: TorrentSummary) => t.state === "downloading" || t.state === "seeding";

function trackersOf(id: string): MockTracker[] {
  let list = trackerLists.get(id);
  if (!list) {
    const now = Date.now();
    const ago = (secs: number) => Math.round(now / 1000) - secs;
    // A tier of two addresses of one tracker (the second in reserve), and three tiers of one.
    list = [
      { url: "udp://tracker.opentrackr.org:1337/announce", tier: 0, current: true, status: "working", message: null, peers: 200, seeders: 298, leechers: 107, downloaded: 4812, last_at: ago(412), next_at: now + 3291_000 },
      { url: "udp://open.tracker.cl:1337/announce", tier: 0, status: "working", message: null, peers: 50, seeders: 53, leechers: 25, downloaded: null, last_at: ago(1395), next_at: now + 405_000 },
      { url: "https://tracker.example.org/announce?passkey=4f2a", tier: 1, status: "failed", message: "error sending request: client error (Connect): dns error: failed to lookup address information", peers: null, seeders: null, leechers: null, downloaded: null, last_at: ago(31), next_at: now + 49_000 },
      { url: "udp://explodie.org:6969/announce", tier: 2, status: "working", message: null, peers: 50, seeders: 53, leechers: 25, downloaded: 1377, last_at: ago(95), next_at: now + 2005_000 },
      { url: "wss://tracker.btorrent.xyz/", tier: 3, status: "unsupported", message: null, peers: null, seeders: null, leechers: null, downloaded: null, last_at: null, next_at: 0 },
      { url: "http://192.168.1.1/announce", tier: 4, status: "refused", message: null, peers: null, seeders: null, leechers: null, downloaded: null, last_at: null, next_at: 0 },
    ];
    trackerLists.set(id, list);
  }
  return list;
}

/** The web seeds of each torrent. One torrent comes with two: one that gives, one whose
    server does not have the files. */
const webSeedLists = new Map<string, WebSeedEntry[]>();
function webSeedsOf(t: TorrentSummary): WebSeedEntry[] {
  if (!webSeedLists.has(t.id)) {
    webSeedLists.set(
      t.id,
      t.name.startsWith("Sintel")
        ? [
            { url: "https://download.blender.org/demo/movies/", status: "working", message: null, downloaded_bytes: 0 },
            { url: "https://mirror.example.org/films/", status: "failed", message: "HTTP 404 Not Found", downloaded_bytes: 0 },
          ]
        : [],
    );
  }
  const list = webSeedLists.get(t.id)!;
  for (const r of list) {
    // Asked only while there is something to download: one that gives, gives a little more.
    if (r.status === "working" || r.status === "idle") r.status = t.state === "downloading" ? "working" : "idle";
    if (r.status === "working") r.downloaded_bytes += 1.4 * MIB;
  }
  return structuredClone(list);
}

const neverAsked = (r: MockTracker) => r.status === "refused" || r.status === "unsupported";

/** The trackers kept in reserve, as the engine's board has them: of a tier, all but the one
    in use unless it failed; of the tiers, those after the first answering when not every tier
    is asked. */
function inReserve(list: MockTracker[]): Set<MockTracker> {
  const reserve = new Set<MockTracker>();
  let noneBefore = true;
  for (const tier of [...new Set(list.map((r) => r.tier))]) {
    const rows = list.filter((r) => r.tier === tier);
    if (!rows.some((r) => r.current && !neverAsked(r))) {
      rows.forEach((r) => (r.current = false));
      const first = rows.find((r) => !neverAsked(r) && r.status !== "failed");
      if (first) first.current = true;
    }
    const failing = settings.announce_every_tracker
      ? rows.every((r) => neverAsked(r) || r.status === "failed")
      : !rows.some((r) => r.current && r.status !== "failed");
    const asked = settings.announce_every_tier || noneBefore;
    noneBefore &&= failing;
    for (const r of rows) if (!neverAsked(r) && !(asked && (settings.announce_every_tracker || failing || r.current))) reserve.add(r);
  }
  return reserve;
}

/** The tiers numbered from 0 again, with none left out. */
function renumber(list: MockTracker[]) {
  const order = [...new Set(list.map((r) => r.tier))];
  for (const r of list) r.tier = order.indexOf(r.tier);
}

/** The trackers as the engine would give them now: asked when due, idle while the torrent is stopped. */
function trackersNow(t: TorrentSummary): TrackerEntry[] {
  const now = Date.now();
  const reserve = inReserve(trackersOf(t.id));
  return trackersOf(t.id).map((r) => {
    const never = neverAsked(r);
    if (!never && reserve.has(r)) {
      const { next_at, current, ...row } = r;
      return { ...row, status: running(t) ? "standby" : "idle", next_in_secs: null };
    }
    if (!never && running(t) && now >= r.next_at) {
      // Asked: the one that failed fails again, the others answer.
      const failed = r.url.includes("example.org");
      Object.assign(r, failed ? { status: "failed" } : { status: "working", peers: r.peers ?? 34, seeders: r.seeders ?? 12, leechers: r.leechers ?? 5 }, { last_at: Math.round(now / 1000), next_at: now + (failed ? 80_000 : 1800_000) });
    }
    const { next_at, current, ...row } = r;
    if (never) return { ...row, next_in_secs: null };
    if (!running(t)) return { ...row, status: "idle", next_in_secs: null };
    return { ...row, next_in_secs: Math.max(0, Math.ceil((next_at - now) / 1000)) };
  });
}

// The moves of files that were called off and have not stopped yet.
const movesOff = new Set<string>();

const checks = new Map<string, { was: TorrentSummary["state"]; had: number; speeds: [number, number]; started: number }>();

/** A check reads a few hundred megabytes a step and then says what it found: on every
    third one, a couple of damaged pieces. */
let checksDone = 0;
function stepChecks() {
  for (const [id, c] of checks) {
    const t = torrents.find((x) => x.id === id);
    if (!t) {
      checks.delete(id);
      continue;
    }
    t.progress_bytes = Math.min(t.total_bytes, t.progress_bytes + 900 * MIB);
    if (t.progress_bytes < t.total_bytes) continue;
    checks.delete(id);
    const damaged = ++checksDone % 3 === 0 ? 2 : 0;
    const pieces = Math.round(t.total_bytes / (2 * MIB));
    const lost = damaged * 2 * MIB;
    const had = Math.max(0, c.had - lost);
    t.check = {
      asked: true,
      finished_at: Math.round(Date.now() / 1000),
      took_ms: Date.now() - c.started,
      checked_bytes: t.total_bytes,
      total_pieces: pieces,
      good_pieces: Math.round(had / (2 * MIB)),
      lost_pieces: damaged,
      lost_bytes: lost,
      found_pieces: 0,
      found_bytes: 0,
      lost_files: damaged ? 1 : 0,
      lost_names: damaged ? [`${t.name}.mkv`] : [],
    };
    // It goes on as it was; one that was whole and is not any more has something to fetch.
    const state = damaged && c.was === "seeding" ? "downloading" : damaged && c.was === "completed" ? "paused" : c.was;
    Object.assign(t, { state, progress_bytes: had, download_speed: state === "downloading" ? Math.max(c.speeds[0], MIB) : 0, upload_speed: c.speeds[1], pieces: had >= t.total_bytes ? Array(64).fill(255) : scattered(64, had / t.total_bytes) });
  }
}

const find = (id: string) => {
  const t = torrents.find((x) => x.id === id);
  if (!t) throw "no such torrent";
  return t;
};

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

export const mock: Api = {
  async snapshot() {
    step();
    const sum = (k: "download_speed" | "upload_speed" | "peers_connected") => torrents.reduce((a, t) => a + t[k], 0);
    return {
      feeds_unread: feeds.feeds.flatMap((f) => f.items).filter((i) => !i.read).length,
      categories: structuredClone(categories),
      torrents: structuredClone(torrents),
      session: {
        download_speed: sum("download_speed"),
        upload_speed: sum("upload_speed"),
        downloaded_bytes: 14.2 * GIB,
        uploaded_bytes: 9.6 * GIB,
        peers_connected: sum("peers_connected"),
        listen_port: settings.listen_port,
        dht_nodes: 384,
        ...inForce(),
        alt_limits: settings.alt_limits,
        other_download_limit: settings.alt_limits ? settings.download_limit : settings.alt_download_limit,
        other_upload_limit: settings.alt_limits ? settings.upload_limit : settings.alt_upload_limit,
        alt_switch_at: switchAt(),
        active_downloads: settings.active_downloads,
        own_addresses: [
          { ip: "31.146.76.65", router: false, tracker: true, peers: 14, itself: false, inner: false },
          { ip: "2a02:2149:8a3c:5e00::1f", router: false, tracker: false, peers: 3, itself: false, inner: false },
        ],
        peers_passed_over: 2,
        provider_nat: true,
        // A list that is there is one of a quarter of a million lines, three of them odd.
        kept_out: settings.banned.length + (settings.ip_filter ? 231_847 : 0),
        ip_filter_failed: settings.ip_filter?.includes("missing") ? `reading ${settings.ip_filter}: No such file or directory (os error 2)` : null,
        ip_filter_lines_unread: settings.ip_filter && !settings.ip_filter.includes("missing") ? 3 : 0,
      },
    };
  },
  async details(id): Promise<TorrentDetails> {
    const t = find(id);
    const done = t.progress_bytes / t.total_bytes;
    return {
      summary: structuredClone(t),
      files: files(t.name, t.total_bytes).map((f) => ({ ...f, priority: filePriorities.get(id)?.get(f.index) ?? "normal", included: fileChoices.get(id)?.has(f.index) ?? f.included })),
      trackers: trackersNow(t),
      web_seeds: webSeedsOf(t),
      private: false,
      peers:
        t.peers_connected === 0
          ? []
          : Array.from({ length: Math.min(t.peers_connected, 14) }, (_, i) => ({
              address: `185.21.${40 + i * 3}.${12 + i * 7}:${51000 + i * 113}`,
              client: ["qBittorrent 5.1.2", "Transmission 4.1.0", "libtorrent 2.0.11", "rqbit 9.1.0", null][i % 5],
              connection: i % 3 === 0 ? "utp" : "tcp",
              downloaded_bytes: Math.round((14 - i) * 37 * MIB),
              uploaded_bytes: Math.round(i * 2.5 * MIB),
            })),
      total_pieces: 2480,
      piece_length: 2 * MIB,
      // One torrent has a part nobody asked for: its row is full, the map here is not.
      pieces: t.state === "checking" ? [] : partly(t) ? Array.from({ length: 480 }, (_, i) => (i < 300 ? 255 : 0)) : done >= 1 ? Array(480).fill(255) : scattered(480, done),
      pieces_chosen: partly(t) ? Array.from({ length: 480 }, (_, i) => i < 300) : [],
      play_file: 0,
    };
  },
  async preview(source) {
    await wait(source.kind === "link" ? 1800 : 200);
    // A link to anything with "music" in it is a discography: a torrent of many folders.
    if (source.kind === "link" && /music/i.test(source.value)) {
      const name = "Breaking Benjamin";
      const all = discography();
      return { id: "c".repeat(40), name, total_bytes: all.reduce((a, f) => a + f.length, 0), files: all, output_folder: `${settings.download_folder}/${name}`, play_file: null, existing_files: [] };
    }
    const name = "Spring (2019) Blender Open Movie";
    return { id: "b".repeat(40), name, total_bytes: 1.4 * GIB, files: files(name, 1.4 * GIB).map((f) => ({ ...f, progress_bytes: 0, included: !skipped(f.path) })), output_folder: `${settings.download_folder}/${name}`, play_file: 0, existing_files: source.kind === "path" ? [1, 2] : [] };
  },
  async existingFiles(_id, folder) {
    return folder ? [] : [1, 2];
  },
  async cancelPending() {},
  async add(_source, options) {
    // A folder chosen for it is offered first next time.
    if (options.folder && options.folder !== settings.download_folder) settings.recent_folders = [options.folder, ...settings.recent_folders.filter((f) => f !== options.folder)].slice(0, 10);
    const t = torrent(torrents.length + 1, "Spring (2019) Blender Open Movie", options.paused ? "paused" : "downloading", 1.4 * GIB, 0, options.paused ? {} : { download_speed: 4.1 * MIB, peers_connected: 21, peers_seen: 180 });
    torrents.push(t);
    return { id: t.id, already_present: false };
  },
  async pause(ids) {
    for (const t of ids.map(find)) {
      if (t.state === "downloading" || t.state === "seeding") Object.assign(t, { state: t.state === "seeding" ? "completed" : "paused", download_speed: 0, upload_speed: 0, eta_secs: null, peers_connected: 0 });
    }
  },
  async resume(ids) {
    for (const t of ids.map(find)) {
      if (t.state === "paused" || t.state === "queued") Object.assign(t, { state: "downloading", download_speed: 2.3 * MIB, peers_connected: 14 });
      if (t.state === "completed") {
        if (t.seeded_enough) seedOn.add(t.id);
        Object.assign(t, { state: "seeding", upload_speed: 200 * 1024, peers_connected: 4 });
      }
    }
  },
  async remove(ids) {
    torrents = torrents.filter((t) => !ids.includes(t.id));
  },
  async setFiles(id, chosen) {
    fileChoices.set(id, new Set(chosen));
  },
  async startNow(ids) {
    await this.resume(ids);
  },
  async setTorrentLimits(id, download, upload) {
    Object.assign(find(id), { download_limit: download, upload_limit: upload });
    shareOut();
  },
  async setPriority(ids, priority) {
    for (const t of ids.map(find)) t.priority = priority;
    shareOut();
  },
  async setFilePriority(id, list, priority) {
    const of = filePriorities.get(id) ?? new Map<number, Priority>();
    for (const f of list) of.set(f, priority);
    filePriorities.set(id, of);
  },
  async moveFiles(id, folder) {
    const t = find(id);
    if (t.state === "checking") throw "moving the files: the files are being checked";
    if (t.state === "moving") throw "its files are being moved already";
    const to = `${folder.replace(/\/$/, "")}/${t.name}`;
    const nothing = { folder: to, moved: false, moved_files: 0, moved_bytes: 0, copied: false, found_files: 0, left_behind: 0, no_room: null, short_by: null };
    if (to === t.output_folder) return nothing;
    // A small disk, as a thumb drive is: what does not fit there is not moved.
    if (folder.startsWith("/Volumes/Small")) return { ...nothing, no_room: { need: t.progress_bytes + 64 * MIB, free: Math.round(t.progress_bytes / 3) } };
    // As to another disk: a few seconds of copying, which can be called off.
    const was = { state: t.state, speeds: [t.download_speed, t.upload_speed] };
    const total = t.progress_bytes;
    Object.assign(t, { state: "moving", download_speed: 0, upload_speed: 0, eta_secs: null, moving: { moved_bytes: 0, total_bytes: total } });
    movesOff.delete(id);
    for (let step = 1; step <= 20; step++) {
      await new Promise((r) => setTimeout(r, 200));
      if (movesOff.has(id)) break;
      t.moving = { moved_bytes: Math.round((total * step) / 20), total_bytes: total };
    }
    Object.assign(t, { state: was.state, download_speed: was.speeds[0], upload_speed: was.speeds[1], moving: null });
    if (movesOff.delete(id)) throw `moving the files to ${to}: the move was called off`;
    t.output_folder = to;
    const toCome = t.total_bytes - t.progress_bytes;
    // A disk with room for what there is, and not for the rest.
    const short = folder.startsWith("/Volumes/Tight") && toCome > 0 ? toCome - 200 * MIB : null;
    return { folder: to, moved: true, moved_files: 5, moved_bytes: total, copied: true, found_files: 0, left_behind: 0, no_room: null, short_by: short };
  },
  async cancelMove(id) {
    if (find(id).state === "moving") movesOff.add(id);
  },
  async addTrackers(id, typed) {
    const list = trackersOf(find(id).id);
    const lines = typed.flatMap((x) => x.split("\n")).map((x) => x.trim());
    for (const line of lines) if (line && !/^[a-z]+:\/\/[^/]+/i.test(line)) throw `not an address: ${line}`;
    // After the last tier; an empty line begins the next one.
    let tier = (list.at(-1)?.tier ?? -1) + 1;
    let added = 0;
    let inTier = 0;
    for (const line of lines) {
      if (!line) {
        if (inTier) tier++;
        inTier = 0;
        continue;
      }
      if (list.some((r) => r.url === line)) continue;
      const known = /^(https?|udp):/.test(line);
      list.push({ url: line, tier, status: known ? "waiting" : "unsupported", message: null, peers: null, seeders: null, leechers: null, downloaded: null, last_at: null, next_at: Date.now() + 1500 });
      added++;
      inTier++;
    }
    return added;
  },
  async setTrackerTier(id, tracker, tier) {
    const list = trackersOf(find(id).id);
    const row = list.find((r) => r.url === tracker);
    if (!row) throw `not one of the torrent's trackers: ${tracker}`;
    const tiers = (list.at(-1)?.tier ?? -1) + 1;
    if (tier > tiers) throw `the torrent has ${tiers} tiers of trackers`;
    // Last in the tier it goes to, the others in their order.
    list.splice(list.indexOf(row), 1);
    for (const r of list) r.tier *= 2;
    Object.assign(row, { tier: tier * 2, current: false });
    list.push(row);
    list.sort((a, b) => a.tier - b.tier);
    renumber(list);
  },
  async addWebSeeds(id, typed) {
    const t = find(id);
    webSeedsOf(t);
    const list = webSeedLists.get(t.id)!;
    let added = 0;
    for (const line of typed.flatMap((x) => x.split("\n")).map((x) => x.trim()).filter(Boolean)) {
      if (!/^https?:\/\/[^/]+/i.test(line)) throw `a web seed is an http or https address: ${line}`;
      if (list.some((r) => r.url === line)) continue;
      const local = /\/\/(localhost|127\.|192\.168\.|10\.)/.test(line);
      list.push({ url: line, status: local ? "refused" : "idle", message: local ? "it is on this machine or the local network" : null, downloaded_bytes: 0 });
      added++;
    }
    return added;
  },
  async removeWebSeeds(id, urls) {
    const t = find(id);
    const list = webSeedsOf(t);
    webSeedLists.set(t.id, (webSeedLists.get(t.id) ?? []).filter((r) => !urls.includes(r.url)));
    return list.length - webSeedLists.get(t.id)!.length;
  },
  async removeTrackers(id, urls) {
    const list = trackersOf(find(id).id);
    const before = list.length;
    trackerLists.set(id, list.filter((r) => !urls.includes(r.url)));
    renumber(trackerLists.get(id)!);
    return before - trackerLists.get(id)!.length;
  },
  async announce(ids, tracker) {
    let asked = 0;
    for (const t of ids.map(find)) {
      if (!running(t)) continue;
      const reserve = inReserve(trackersOf(t.id));
      for (const r of trackersOf(t.id)) {
        if ((tracker && r.url !== tracker) || neverAsked(r) || (!tracker && reserve.has(r))) continue;
        // Not sooner than a minute after it was last asked.
        r.next_at = Math.min(r.next_at, Math.max(Date.now(), (r.last_at ?? 0) * 1000 + 60_000));
        asked++;
      }
    }
    return asked;
  },
  async recheck(ids) {
    for (const t of ids.map(find)) {
      if (t.state === "checking") throw "the files are being checked already";
      checks.set(t.id, { was: t.state, had: t.progress_bytes, speeds: [t.download_speed, t.upload_speed], started: Date.now() });
      Object.assign(t, { state: "checking", progress_bytes: 0, download_speed: 0, upload_speed: 0, eta_secs: null, pieces: [] });
    }
  },
  async setSeeding(ids, rule) {
    for (const t of ids.map(find)) {
      t.seeding = structuredClone(rule);
      seedOn.delete(t.id);
    }
  },
  async takeNotices() {
    return [];
  },
  async measureSource(path) {
    if (!path.startsWith("/")) throw `not a file or a folder: ${path}`;
    const total = 3.6 * GIB;
    return { name: path.replace(/\/$/, "").split("/").pop() ?? path, total_bytes: total, files: 14, piece_length: 2 * MIB };
  },
  async createTorrent(torrent) {
    if (torrent.private && !torrent.trackers.join("").trim()) throw "a private torrent needs a tracker: its peers come from nowhere else";
    const m = await this.measureSource(torrent.path);
    madeOff = false;
    for (let step = 1; step <= 20; step++) {
      making = { hashed_bytes: Math.round((m.total_bytes * step) / 20), total_bytes: m.total_bytes };
      await new Promise((r) => setTimeout(r, 150));
      if (madeOff) {
        making = null;
        throw "making the torrent: making the torrent was called off";
      }
    }
    making = null;
    const length = torrent.piece_length ?? m.piece_length;
    const id = "c".repeat(40);
    if (torrent.seed && !torrents.some((t) => t.id === id)) torrents.push({ ...torrent_(90, m.name, "seeding", m.total_bytes, 1), id, output_folder: torrent.path });
    return { id, name: m.name, total_bytes: m.total_bytes, piece_length: length, pieces: Math.ceil(m.total_bytes / length), files: m.files, magnet: `magnet:?xt=urn:btih:${id}`, saved_to: torrent.save_to, seeding: torrent.seed };
  },
  async creating() {
    return making;
  },
  async cancelCreate() {
    madeOff = true;
  },
  async setCategory(ids, category) {
    const name = category?.trim() || null;
    if (name && !categories.some((c) => c.name === name)) categories.push({ name, folder: null });
    for (const t of ids.map(find)) t.category = name;
  },
  async setTags(ids, add, remove) {
    const typed = (list: string[]) => list.flatMap((x) => x.split(",")).map((x) => x.trim()).filter(Boolean);
    for (const t of ids.map(find)) t.tags = [...new Set([...t.tags.filter((x) => !typed(remove).includes(x)), ...typed(add)])].sort();
  },
  async saveCategory(name, folder) {
    const known = categories.find((c) => c.name === name.trim());
    if (known) known.folder = folder;
    else if (name.trim()) categories.push({ name: name.trim(), folder });
    else throw "a name is needed";
  },
  async renameCategory(from, to) {
    if (from !== to && categories.some((c) => c.name === to.trim())) throw `there is a category "${to.trim()}" already`;
    const known = categories.find((c) => c.name === from);
    if (!known) throw "no such category";
    known.name = to.trim();
    for (const t of torrents) if (t.category === from) t.category = known.name;
  },
  async feeds() {
    return structuredClone(feeds);
  },
  async addFeed(url) {
    if (!/^https?:\/\//.test(url.trim())) throw `a feed is an http or https address: ${url}`;
    if (feeds.feeds.some((f) => f.url === url.trim())) throw "this feed is in the list already";
    const feed: Feed = { url: url.trim(), name: new URL(url.trim()).host, named: false, items: [], checked_at: null, error: null };
    feeds.feeds.push(feed);
    feeds.checking = [feed.url];
    await wait(900);
    feeds.checking = [];
    Object.assign(feed, { checked_at: Math.floor(Date.now() / 1000), name: "Releases", items: [feedItem("n1", "Spring (2019) Blender Open Movie 4K", 3, 1.4 * GIB, { first_look: true }), feedItem("n2", "Agent 327: Operation Barbershop 1080p", 12, 870 * MIB, { first_look: true })] });
  },
  async removeFeed(url) {
    feeds.feeds = feeds.feeds.filter((f) => f.url !== url);
  },
  async renameFeed(url, name) {
    const feed = feeds.feeds.find((f) => f.url === url);
    if (!feed) throw "no such feed";
    feed.named = name != null && name.trim() !== "";
    if (feed.named) feed.name = name!.trim();
  },
  async refreshFeeds(url) {
    feeds.checking = feeds.feeds.filter((f) => url == null || f.url === url).map((f) => f.url);
    await wait(1200);
    for (const f of feeds.feeds) if (feeds.checking.includes(f.url) && !f.error) f.checked_at = Math.floor(Date.now() / 1000);
    feeds.checking = [];
  },
  async markRead(url, ids) {
    for (const f of feeds.feeds) if (url == null || f.url === url) for (const i of f.items) if (!ids.length || ids.includes(i.id)) i.read = true;
  },
  async feedItemAdded(url, id) {
    const item = feeds.feeds.find((f) => f.url === url)?.items.find((i) => i.id === id);
    if (item) Object.assign(item, { added: true, read: true });
  },
  async setFeedOptions(everyMinutes, auto) {
    Object.assign(feeds, { every_minutes: everyMinutes, auto });
  },
  async saveRule(rule, was) {
    if (!rule.name.trim()) throw "a name is needed";
    if (feeds.rules.some((r) => r.name === rule.name.trim() && r.name !== was)) throw `there is a rule called "${rule.name.trim()}" already`;
    if (rule.regex) {
      try {
        new RegExp(rule.must);
      } catch (e) {
        throw `what a title must have: ${String(e)}`;
      }
    }
    const old = feeds.rules.find((r) => r.name === was);
    const saved = { ...structuredClone(rule), name: rule.name.trim(), made_at: old?.made_at ?? Math.floor(Date.now() / 1000), episodes: old?.episodes ?? [] };
    feeds.rules = old ? feeds.rules.map((r) => (r === old ? saved : r)) : [...feeds.rules, saved];
  },
  async removeRule(name) {
    feeds.rules = feeds.rules.filter((r) => r.name !== name);
  },
  async matchRule(rule) {
    const out = [];
    for (const f of feeds.feeds) {
      if (rule.feeds.length && !rule.feeds.includes(f.url)) continue;
      for (const i of f.items) {
        let hit = false;
        try {
          hit = ruleMatches(rule, i.title);
        } catch (e) {
          throw `what a title must have: ${String(e)}`;
        }
        if (!hit) continue;
        const episode = rule.once_per_episode ? episodeOf(i.title) : null;
        out.push({ feed: f.url, id: i.id, title: i.title, episode, had: episode != null && rule.episodes.includes(episode) });
      }
    }
    return out;
  },
  async forgetFolders(folder) {
    settings.recent_folders = folder == null ? [] : settings.recent_folders.filter((f) => f !== folder);
  },
  async removeCategory(name) {
    categories = categories.filter((c) => c.name !== name);
    for (const t of torrents) if (t.category === name) t.category = null;
  },
  async setInOrder(ids, inOrder) {
    for (const t of ids.map(find)) t.in_order = inOrder;
  },
  async setSuperSeed(ids, on) {
    for (const t of ids.map(find)) t.super_seed = on;
  },
  async setSpeedLimits(download, upload) {
    settings = settings.alt_limits ? { ...settings, alt_download_limit: download, alt_upload_limit: upload } : { ...settings, download_limit: download, upload_limit: upload };
    shareOut();
  },
  async setAltLimits(second) {
    settings = { ...settings, alt_limits: second };
    shareOut();
  },
  async takeIncoming() {
    return [];
  },
  async streamUrl(id, file) {
    return `http://127.0.0.1:62698/468a8a470fc2207a/${id}/${file}/film.mkv`;
  },
  async placeOf(id, path) {
    const t = find(id);
    return [t.output_folder, path].filter(Boolean).join("/");
  },
  async folderPlaces() {
    return [
      { kind: "downloads", path: "/storage/emulated/0/Download" },
      { kind: "documents", path: "/storage/emulated/0/Documents" },
      { kind: "app", path: "/storage/emulated/0/Android/data/dev.bitspring.torrent/files/Download" },
    ];
  },
  async toBackground() {},
  async openPlace() {
    throw "Opening files is up to the system, which a browser does not have.";
  },
  async revealPlace() {
    throw "Showing files is up to the system, which a browser does not have.";
  },
  async play() {
    throw "BitSpring Video was not found. Choose the player in the settings.";
  },
  async getSettings() {
    return { settings: structuredClone(settings), restart_pending: false };
  },
  async updateSettings(given) {
    // As the engine takes them: what is said is as it is said, the rest stays.
    const s = { ...settings, ...structuredClone(given) };
    const restart = (["listen_port", "dht", "utp", "upnp", "connections", "upload_slots", "upload_slots_all", "dscp", "preallocate", "mark_unfinished", "encryption", "anonymous", "proxy", "proxy_trackers"] as const).some((k) => s[k] !== settings[k]);
    // Which set holds is not saved with the rest; a schedule that is new is followed at once.
    const follow = s.alt_schedule.on && JSON.stringify(s.alt_schedule) !== JSON.stringify(settings.alt_schedule);
    // Nor are the folders saved into of late, or those kept out by hand.
    settings = { ...s, alt_limits: follow ? holds(s.alt_schedule, minuteOfWeekNow()) : settings.alt_limits, recent_folders: settings.recent_folders, banned: settings.banned };
    shareOut();
    return restart;
  },
  async ban(addresses) {
    const said = addresses.map((a) => a.trim()).filter(Boolean);
    const odd = said.find((a) => !/^[0-9a-f.:]+(\/\d+|\s*-\s*[0-9a-f.:]+)?$/i.test(a));
    if (odd) throw `not an address, a range of them or a network: ${odd}`;
    settings = { ...settings, banned: [...settings.banned, ...said.filter((a) => !settings.banned.includes(a))] };
  },
  async unban(addresses) {
    settings = { ...settings, banned: settings.banned.filter((a) => !addresses.includes(a)) };
  },
  async readIpFilterAgain() {},
  async systemLocales() {
    return [...navigator.languages];
  },
  async speedWording() {},
};
