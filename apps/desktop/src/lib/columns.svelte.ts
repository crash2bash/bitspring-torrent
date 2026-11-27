// The widths of the list's columns, where the user has set them. A column nobody has touched
// keeps the width the layout gives it (the map's grows with the window); one that has been
// dragged keeps the width it was left at, here and after a restart.

/** The columns that have a width of their own. The name takes whatever the others leave. */
export const SIZED = ["size", "map", "down", "up", "eta", "peers"] as const;
export type Sized = (typeof SIZED)[number];

/** Narrower than this a column cannot show what is in it; wider is of no use. */
export const LIMITS: Record<Sized, [number, number]> = {
  size: [52, 160],
  map: [48, 640],
  down: [56, 180],
  up: [56, 180],
  eta: [56, 200],
  peers: [30, 120],
};

/** What the name keeps for itself however the others are dragged. */
export const NAME_LEAST = 160;

const KEY = "columns";

function load(): Partial<Record<Sized, number>> {
  try {
    const saved = JSON.parse(localStorage.getItem(KEY) ?? "{}");
    const out: Partial<Record<Sized, number>> = {};
    for (const c of SIZED) if (typeof saved?.[c] === "number") out[c] = fit(c, saved[c]);
    return out;
  } catch {
    return {};
  }
}

/** A width for the column, within what the column can be and, if given, within `room`. */
export function fit(column: Sized, width: number, room = Infinity): number {
  const [least, most] = LIMITS[column];
  return Math.round(Math.max(least, Math.min(most, room, width)));
}

const state = $state({ widths: load() });

function save() {
  try {
    localStorage.setItem(KEY, JSON.stringify(state.widths));
  } catch {}
}

export const columns = {
  get widths(): Partial<Record<Sized, number>> {
    return state.widths;
  },
  /** While it is dragged: `room` is the widest it may get without squeezing the name. */
  set(column: Sized, width: number, room?: number) {
    state.widths = { ...state.widths, [column]: fit(column, width, room) };
  },
  /** Back to the width the layout gives it. */
  reset(column: Sized) {
    const { [column]: _, ...rest } = state.widths;
    state.widths = rest;
    save();
  },
  save,
};
