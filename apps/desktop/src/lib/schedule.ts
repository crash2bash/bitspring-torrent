// The schedule of the second set of speed limits, as the interface writes and reads it.
// The engine follows it (crates/engine/src/schedule.rs); what is here is the wording of
// times and days, and the same reckoning for the stand-in data.

import type { Schedule, Span } from "./api";

const DAY = 24 * 60;
const WEEK = 7 * DAY;

/** Minutes from midnight as the value of a time field: "07:05". */
export function toTime(minutes: number): string {
  const two = (n: number) => String(n).padStart(2, "0");
  return `${two(Math.floor(minutes / 60) % 24)}:${two(minutes % 60)}`;
}

/** What was typed into a time field as minutes from midnight; null when it is not a time. */
export function fromTime(typed: string): number | null {
  const m = /^\s*(\d{1,2})[:.](\d{2})/.exec(typed);
  if (!m) return null;
  const [hours, minutes] = [Number(m[1]), Number(m[2])];
  return hours < 24 && minutes < 60 ? hours * 60 + minutes : null;
}

/** A time of the day in the words of a language: "7:05 AM", "07:05". */
export function clock(locale: string, minutes: number): string {
  return new Intl.DateTimeFormat(locale, { hour: "numeric", minute: "2-digit" }).format(new Date(2024, 0, 1, Math.floor(minutes / 60), minutes % 60));
}

/** The days of the week, Monday first, short and in full. */
export function weekdays(locale: string): { short: string; long: string }[] {
  // The first of January 2024 was a Monday.
  const day = (i: number) => new Date(2024, 0, 1 + i);
  const [short, long] = [new Intl.DateTimeFormat(locale, { weekday: "short" }), new Intl.DateTimeFormat(locale, { weekday: "long" })];
  return Array.from({ length: 7 }, (_, i) => ({ short: short.format(day(i)), long: long.format(day(i)) }));
}

/** A moment the clock switches at, in the words of a language: the time, and the day when
    that is not within the next day and night. */
export function switchTime(locale: string, at: number, now = Date.now() / 1000): string {
  const far = at - now >= DAY * 60;
  return new Intl.DateTimeFormat(locale, { weekday: far ? "short" : undefined, hour: "numeric", minute: "2-digit" }).format(new Date(at * 1000));
}

/** The stretch a new schedule starts with: working hours on weekdays. */
export function workingHours(): Span {
  return { days: [true, true, true, true, true, false, false], from: 9 * 60, to: 18 * 60 };
}

function spanHolds(s: Span, minuteOfWeek: number): boolean {
  const [day, minute] = [Math.floor(minuteOfWeek / DAY) % 7, minuteOfWeek % DAY];
  if (s.from < s.to) return s.days[day] && minute >= s.from && minute < s.to;
  return (s.days[day] && minute >= s.from) || (s.days[(day + 6) % 7] && minute < s.to);
}

/** Whether the second set holds at this minute of the week (from Monday 00:00). */
export function holds(schedule: Schedule, minuteOfWeek: number): boolean {
  return schedule.on && schedule.spans.some((s) => spanHolds(s, ((minuteOfWeek % WEEK) + WEEK) % WEEK));
}

/** In how many minutes the clock next switches away from the set that holds now. */
export function nextSwitch(schedule: Schedule, minuteOfWeek: number, second: boolean): number | null {
  if (!schedule.on) return null;
  let soonest: number | null = null;
  for (const s of schedule.spans) {
    for (let day = 0; day < 7; day++) {
      for (const at of [day * DAY + s.from, day * DAY + s.to]) {
        const after = holds(schedule, at);
        if (holds(schedule, at - 1) === after || after === second) continue;
        const ahead = (at + WEEK - (minuteOfWeek % WEEK)) % WEEK || WEEK;
        if (soonest == null || ahead < soonest) soonest = ahead;
      }
    }
  }
  return soonest;
}

/** This minute of the week, from Monday 00:00, by the clock here. */
export function minuteOfWeekNow(now = new Date()): number {
  return ((now.getDay() + 6) % 7) * DAY + now.getHours() * 60 + now.getMinutes();
}
