// Numbers as a person reads them. Sizes are binary (1 MiB = 1024 KiB), which is what file
// managers on most systems and every other torrent client show.

import { i18n, t } from "./i18n.svelte";

const UNITS = ["unit.b", "unit.kib", "unit.mib", "unit.gib", "unit.tib"];

/** 1536 -> "1.5 KiB". One decimal below 100 of a unit, none above: three figures is enough. */
export function size(bytes: number): string {
  let v = bytes;
  let u = 0;
  while (v >= 1024 && u < UNITS.length - 1) {
    v /= 1024;
    u++;
  }
  const digits = u === 0 || v >= 100 ? 0 : 1;
  const n = new Intl.NumberFormat(i18n.locale, { minimumFractionDigits: digits, maximumFractionDigits: digits }).format(v);
  return `${n} ${t(UNITS[u])}`;
}

/** A size somebody chose, not one that was measured: "1 MiB", "1.5 MiB", "250 KiB", with no
    decimal that says nothing. */
export function round(bytes: number): string {
  let v = bytes;
  let u = 0;
  while (v >= 1024 && u < UNITS.length - 1) {
    v /= 1024;
    u++;
  }
  const n = new Intl.NumberFormat(i18n.locale, { maximumFractionDigits: v >= 100 ? 0 : 1 }).format(v);
  return `${n} ${t(UNITS[u])}`;
}

/** A speed limit: "1.5 MiB/s". */
export function rate(bytesPerSecond: number): string {
  return t("unit.perSecond", { size: round(bytesPerSecond) });
}

/** Bytes per second; nothing at all for no traffic, so idle rows stay quiet. */
export function speed(bytesPerSecond: number): string {
  return bytesPerSecond > 0 ? t("unit.perSecond", { size: size(bytesPerSecond) }) : "";
}

/** The parts `speed()` is made of, for the backend, which writes the speed on the Dock icon
    (in the window's title on Windows and Linux) and has no translations of its own. */
export function speedWording() {
  // A phone's notification of work going on unseen: each count in the forms the
  // language has for it (the backend picks the form, knowing the language).
  const forms = (key: string) => Object.fromEntries(["zero", "one", "two", "few", "many", "other"].map((f) => [f, t(`${key}.${f}`)]).filter(([f, s]) => s !== `${key}.${f}`));
  return {
    units: UNITS.map((u) => t(u)),
    per_second: t("unit.perSecond", { size: "{size}" }),
    decimal: new Intl.NumberFormat(i18n.locale, { minimumFractionDigits: 1 }).format(1.5).replace(/\d/g, ""),
    locale: i18n.locale,
    channel: t("notice.channel"),
    downloading: forms("notice.downloading"),
    seeding: forms("notice.seeding"),
  };
}

/** Time left, to two units: "3 h 12 min", "4 min 10 s", "25 s". */
export function eta(seconds: number | null): string {
  if (seconds == null) return "";
  if (seconds >= 86400 * 30) return "∞";
  const d = Math.floor(seconds / 86400);
  const h = Math.floor((seconds % 86400) / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = Math.floor(seconds % 60);
  if (d > 0) return t("dur.dh", { d, h });
  if (h > 0) return t("dur.hm", { h, m });
  if (m > 0) return t("dur.ms", { m, s });
  return t("dur.s", { s });
}

/** Progress as a whole percent that says 100 only when it is all there. */
export function percent(done: number, total: number): string {
  if (total <= 0) return "";
  const p = done >= total ? 100 : Math.min(99, Math.floor((done / total) * 100));
  return `${p} %`;
}

/** Uploaded over downloaded, the figure trackers count. */
export function ratio(uploaded: number, downloaded: number): string {
  if (downloaded <= 0) return "";
  return new Intl.NumberFormat(i18n.locale, { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(uploaded / downloaded);
}

/** A ratio or a count somebody typed, with a comma or a point; null for nothing, or nothing
    that is a number above zero. */
export function typed(text: string): number | null {
  const n = Number.parseFloat(text.trim().replace(",", "."));
  return Number.isFinite(n) && n > 0 ? n : null;
}

/** A ratio as it is shown: "2.00". */
export function times(ratio: number): string {
  return new Intl.NumberFormat(i18n.locale, { minimumFractionDigits: 2, maximumFractionDigits: 2 }).format(ratio);
}

/** How long ago a moment was (seconds since 1970), as the language says it: "5 min ago",
    "yesterday"; the date itself past a week. */
export function ago(at: number | null, now = Date.now() / 1000): string {
  if (at == null) return "";
  const s = Math.max(0, now - at);
  const say = new Intl.RelativeTimeFormat(i18n.locale, { numeric: "auto", style: "short" });
  if (s < 60) return say.format(0, "second");
  if (s < 3600) return say.format(-Math.floor(s / 60), "minute");
  if (s < 86400) return say.format(-Math.floor(s / 3600), "hour");
  if (s < 7 * 86400) return say.format(-Math.floor(s / 86400), "day");
  return new Intl.DateTimeFormat(i18n.locale, { day: "numeric", month: "short", year: s > 300 * 86400 ? "numeric" : undefined }).format(new Date(at * 1000));
}
