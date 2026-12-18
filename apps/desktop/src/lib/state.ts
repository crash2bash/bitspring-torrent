// What a torrent's state means to the interface.

import type { TorrentState, TorrentSummary } from "./api";

/** Talking to peers right now (so "pause" is the action that makes sense). */
export function isRunning(state: TorrentState): boolean {
  return state === "downloading" || state === "seeding" || state === "checking";
}

/** The colour of a torrent's data: brass arriving, patina being given, grey when stopped. */
export function tone(state: TorrentState, away = false): "have" | "give" | "idle" | "alarm" {
  switch (state) {
    case "downloading":
      return "have";
    case "seeding":
      return "give";
    case "error":
      // A disk that is away is waited for: nothing is wrong that is to be put right.
      return away ? "idle" : "alarm";
    default:
      return "idle";
  }
}

export type Filter = "all" | "downloading" | "seeding" | "completed" | "paused" | "error";

export const FILTERS: Filter[] = ["all", "downloading", "seeding", "completed", "paused", "error"];

export function matches(t: TorrentSummary, filter: Filter): boolean {
  // One that has everything and waits its turn to seed: complete, and no download.
  const waitsToSeed = t.state === "queued" && t.total_bytes > 0 && t.progress_bytes >= t.total_bytes;
  switch (filter) {
    case "all":
      return true;
    // Those waiting their turn are downloads too: they start by themselves.
    case "downloading":
      return t.state === "downloading" || t.state === "checking" || (t.state === "queued" && !waitsToSeed);
    // "Completed" is about the data, not the activity: a seeding torrent is complete too.
    case "completed":
      return t.state === "completed" || t.state === "seeding" || waitsToSeed;
    default:
      return t.state === filter;
  }
}

export type SortKey = "order" | "name" | "size" | "progress" | "down" | "up" | "eta" | "peers";

const VALUE: Record<SortKey, (t: TorrentSummary) => number | string> = {
  order: (t) => t.order,
  name: (t) => t.name.toLocaleLowerCase(),
  size: (t) => t.total_bytes,
  progress: (t) => (t.total_bytes > 0 ? t.progress_bytes / t.total_bytes : 0),
  down: (t) => t.download_speed,
  up: (t) => t.upload_speed,
  // Nothing arriving sorts as "never", after every real estimate.
  eta: (t) => t.eta_secs ?? Number.MAX_SAFE_INTEGER,
  peers: (t) => t.peers_connected,
};

export function sorted(list: TorrentSummary[], key: SortKey, descending: boolean, locale: string): TorrentSummary[] {
  const value = VALUE[key];
  const collator = new Intl.Collator(locale, { numeric: true });
  const out = [...list].sort((a, b) => {
    const x = value(a);
    const y = value(b);
    const c = typeof x === "string" ? collator.compare(x, y as string) : x - (y as number);
    // Equal values keep the order torrents were added in, so rows do not jump around.
    return c !== 0 ? c : a.order - b.order;
  });
  return descending ? out.reverse() : out;
}
