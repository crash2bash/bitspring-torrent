<script lang="ts" module>
  const KIB = 1024;
  const MIB = 1024 * KIB;
  /** The ends of the scale. Under the lower one a limit is a stop in all but name; over the
      upper one no home line is held back by it. */
  const LEAST = 10 * KIB;
  const MOST = 100 * MIB;
  /** The round figures of a decade, as on a slide rule: where the stop settles when dragged. */
  const ROUND = [1, 1.5, 2, 2.5, 3, 4, 5, 6, 8];
  const STOPS: number[] = [
    ...ROUND.map((n) => n * 10 * KIB),
    ...ROUND.map((n) => n * 100 * KIB),
    ...ROUND.map((n) => n * MIB),
    ...ROUND.map((n) => n * 10 * MIB),
    MOST,
  ];
  /** The part of the track the scale is drawn on. The rest is where the stop is put away
      when there is no limit. */
  const SCALE = 0.9;

  /** Where a speed is on the track, 0 to 1. Equal steps are equal ratios. */
  function at(speed: number): number {
    return SCALE * Math.min(1, Math.max(0, Math.log(speed / LEAST) / Math.log(MOST / LEAST)));
  }

  /** The limit a place on the track means: the nearest round figure, or none past the scale. */
  function limitAt(place: number): number | null {
    if (place > (SCALE + 1) / 2) return null;
    const speed = LEAST * Math.pow(MOST / LEAST, Math.max(0, place) / SCALE);
    return STOPS.reduce((best, s) => (Math.abs(Math.log(s / speed)) < Math.abs(Math.log(best / speed)) ? s : best));
  }

  /** The marks: every whole figure of each decade, the decade's own longer and named. */
  const MARKS: { at: number; value: number; kind: "decade" | "five" | "unit" }[] = [10 * KIB, 100 * KIB, MIB, 10 * MIB].flatMap((decade) =>
    [1, 2, 3, 4, 5, 6, 7, 8, 9].map((n) => ({ at: at(n * decade), value: n * decade, kind: n === 1 ? ("decade" as const) : n === 5 ? ("five" as const) : ("unit" as const) })),
  );
  MARKS.push({ at: at(MOST), value: MOST, kind: "decade" });
</script>

<script lang="ts">
  // A speed and its limit on one scale. The track is the line from a trickle to all it can
  // carry; what moves on it now is lit from the start, in the colour of that data; the limit
  // is a stop standing across the track, and the track past the stop is shut. Dragging the
  // stop off the end of the scale lifts the limit.
  import { tick } from "svelte";
  import { rate, round, speed as speedText } from "./format";
  import { t } from "./i18n.svelte";

  let {
    label,
    tone,
    speed = 0,
    limit = $bindable(),
    ceiling = null,
    share = null,
    note = "",
    onchange,
  }: {
    /** What is limited: "Download". */
    label: string;
    /** The data's colour: what arrives, or what is given. */
    tone: "have" | "give";
    /** Bytes per second moving now. */
    speed?: number;
    /** Bytes per second; null for no limit. */
    limit: number | null;
    /** A limit over this one (the one for all torrents, over a torrent's own): the track is
        shut from there whatever this one says. */
    ceiling?: number | null;
    /** What this torrent may use right now of a speed divided between several. */
    share?: number | null;
    /** A line under the scale. */
    note?: string;
    /** The limit was set (the stop let go of, a figure entered): not called while dragging. */
    onchange?: (limit: number | null) => void;
  } = $props();

  let track = $state<HTMLElement>();
  let field = $state<HTMLInputElement>();
  /** While the stop is held: where it is, before that is the limit. */
  let held = $state<{ limit: number | null } | null>(null);
  let editing = $state(false);
  let typed = $state("");

  const value = $derived(held ? held.limit : limit);
  const stopAt = $derived(value == null ? 1 : at(value));
  /** Where the track shuts: at the stop, or sooner at the limit over it. */
  const shutAt = $derived(Math.min(stopAt, ceiling != null ? at(ceiling) : 1));
  // Anything moving shows, however little.
  const lit = $derived(speed > 0 ? Math.max(at(speed), 0.012) : 0);
  const step = $derived(value == null ? STOPS.length : STOPS.findIndex((s) => s >= value));
  const arrow = $derived(tone === "have" ? "↓" : "↑");

  const percent = (place: number) => `${(place * 100).toFixed(2)}%`;

  function set(next: number | null) {
    if (next === limit) return;
    limit = next;
    onchange?.(next);
  }

  function place(e: PointerEvent): number {
    const r = track!.getBoundingClientRect();
    return (e.clientX - r.left) / r.width;
  }

  function onpointerdown(e: PointerEvent) {
    if (e.button !== 0) return;
    // (Not prevented: the press also puts the keys on the track, as on any control.)
    track!.setPointerCapture(e.pointerId);
    held = { limit: limitAt(place(e)) };
    const move = (m: PointerEvent) => (held = { limit: limitAt(place(m)) });
    const done = (m: PointerEvent) => {
      track!.removeEventListener("pointermove", move);
      track!.removeEventListener("pointerup", done);
      track!.removeEventListener("pointercancel", done);
      const next = held!.limit;
      held = null;
      if (m.type === "pointerup") set(next);
    };
    track!.addEventListener("pointermove", move);
    track!.addEventListener("pointerup", done);
    track!.addEventListener("pointercancel", done);
  }

  function onkeydown(e: KeyboardEvent) {
    const by = { ArrowRight: 1, ArrowUp: 1, ArrowLeft: -1, ArrowDown: -1, PageUp: 4, PageDown: -4 }[e.key];
    let to: number;
    if (by) {
      // From between two round figures, a step back lands on the lower one.
      const from = by < 0 && value != null && STOPS[step] !== value ? step : step + by;
      to = Math.max(0, Math.min(STOPS.length, from));
    } else if (e.key === "Home") to = 0;
    else if (e.key === "End") to = STOPS.length;
    else return;
    e.preventDefault();
    e.stopPropagation();
    set(to === STOPS.length ? null : STOPS[to]);
  }

  // The figure, entered exactly: in KiB/s while it is being typed, as a speed otherwise.
  async function onfocus() {
    typed = value ? String(Math.round(value / KIB)) : "";
    editing = true;
    await tick();
    field?.select();
  }
  function enter() {
    if (!editing) return;
    editing = false;
    const n = Number.parseInt(typed.replace(/\s/g, ""), 10);
    set(Number.isFinite(n) && n > 0 ? Math.min(n, 4_000_000) * KIB : null);
  }
  function onfieldkey(e: KeyboardEvent) {
    if (e.key === "Enter") {
      e.preventDefault();
      field?.blur();
    } else if (e.key === "Escape") {
      // The figure is given up; the dialog the scale is in stays.
      e.preventDefault();
      e.stopPropagation();
      editing = false;
      field?.blur();
    }
  }
</script>

<div class="scale {tone}" class:held={held != null}>
  <div class="head">
    <span class="what">{label}</span>
    <span class="now figures" class:still={speed === 0}>{arrow} {speedText(speed) || "0"}</span>
    <label class="limit" class:editing>
      <input
        bind:this={field}
        class="field figures"
        type="text"
        inputmode="numeric"
        autocomplete="off"
        aria-label={t("limit.exact", { what: label })}
        placeholder={editing ? "" : t("limit.none")}
        value={editing ? typed : value ? rate(value) : ""}
        oninput={(e) => (typed = e.currentTarget.value)}
        {onfocus}
        onblur={enter}
        onkeydown={onfieldkey}
      />
      {#if editing}<span class="unit figures">{t("limit.unit")}</span>{/if}
    </label>
  </div>

  <div
    bind:this={track}
    class="track"
    role="slider"
    tabindex="0"
    aria-label={t("limit.of", { what: label })}
    aria-valuemin={0}
    aria-valuemax={STOPS.length}
    aria-valuenow={step}
    aria-valuetext={value ? rate(value) : t("limit.none")}
    title={t("limit.hint")}
    {onpointerdown}
    {onkeydown}
    ondblclick={() => set(null)}
  >
    <span class="shut" style:left={percent(shutAt)}></span>
    <span class="lit" style:width={percent(lit)}></span>
    {#if ceiling != null}<span class="ceiling" style:left={percent(at(ceiling))}></span>{/if}
    <span class="stop" class:away={value == null} style:left={percent(stopAt)}></span>
  </div>

  <div class="marks figures" aria-hidden="true">
    {#each MARKS as m (m.value)}
      <span class="mark {m.kind}" style:left={percent(m.at)}>{#if m.kind === "decade"}<i>{round(m.value)}</i>{/if}</span>
    {/each}
    <span class="mark open" style:left="100%"><i>∞</i></span>
    {#if share != null}<span class="share" style:left={percent(at(share))} title={t("limit.share", { speed: rate(share) })}></span>{/if}
  </div>

  {#if note}<p class="note">{note}</p>{/if}
</div>

<style>
  .scale {
    --data: var(--brass);
    min-width: 0;
  }
  .scale.give {
    --data: var(--patina);
  }

  .head {
    display: flex;
    align-items: baseline;
    gap: 10px;
    margin-bottom: 7px;
  }
  .what {
    font-weight: 500;
  }
  .now {
    flex: 1;
    min-width: 0;
    color: var(--data);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .now.still {
    color: var(--mist-dim);
  }
  .limit {
    position: relative;
    flex: none;
    width: 138px;
  }
  .limit .field {
    min-height: 30px;
    padding-block: 4px;
    text-align: end;
  }
  .limit.editing .field {
    padding-inline-end: 50px;
  }
  .unit {
    position: absolute;
    inset-block: 0;
    inset-inline-end: 10px;
    display: grid;
    place-items: center;
    color: var(--mist);
    font-size: var(--t-xs);
    pointer-events: none;
  }

  /* The track: sunk into the panel, like the well the tabs slide in. The stop stands a
     little proud of it at both edges, so the edges of the scale are left clear for it. */
  .track {
    position: relative;
    height: 22px;
    margin-inline: 5px;
    border-radius: 6px;
    background: var(--well);
    box-shadow:
      inset 0 1px 2px rgba(0, 0, 0, 0.35),
      inset 0 0 0 1px var(--hairline);
    cursor: ew-resize;
    /* A finger moving along the track moves the stop; one moving across it scrolls. */
    touch-action: pan-y;
  }
  .track:focus-visible {
    outline-offset: 5px;
  }
  .lit,
  .shut,
  .ceiling,
  .stop {
    position: absolute;
    inset-block: 0;
    pointer-events: none;
  }
  /* What moves now: the data's own colour, brightest at its leading edge. */
  .lit {
    left: 0;
    border-radius: 6px 2px 2px 6px;
    background: linear-gradient(90deg, color-mix(in srgb, var(--data) 38%, transparent), color-mix(in srgb, var(--data) 82%, transparent));
    box-shadow: inset -2px 0 0 var(--data);
    transition: width 0.7s cubic-bezier(0.3, 0.7, 0.3, 1);
  }
  /* Past the stop nothing passes: the track is hatched shut. */
  .shut {
    right: 0;
    border-radius: 0 6px 6px 0;
    background:
      repeating-linear-gradient(135deg, color-mix(in srgb, var(--porcelain) 13%, transparent) 0 1.5px, transparent 1.5px 6px),
      color-mix(in srgb, #000 16%, transparent);
  }
  .ceiling {
    width: 0;
    border-inline-start: 1px dashed var(--mist);
  }
  .stop {
    inset-block: -4px;
    width: 9px;
    margin-inline-start: -4.5px;
    border-radius: 3px;
    background: linear-gradient(180deg, #fff, var(--porcelain) 40%, color-mix(in srgb, var(--porcelain) 78%, var(--slate-600)));
    box-shadow:
      0 0 0 1px rgba(0, 0, 0, 0.35),
      0 3px 8px rgba(0, 0, 0, 0.45);
    transition:
      left 0.22s cubic-bezier(0.2, 0.9, 0.3, 1),
      transform 0.15s;
  }
  /* Put away at the open end: there, but holding nothing back. */
  .stop.away {
    background: color-mix(in srgb, var(--porcelain) 34%, transparent);
    box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.25);
  }
  .track:hover .stop,
  .held .stop {
    transform: scaleY(1.12);
  }
  .held .stop {
    transition: transform 0.15s;
  }

  /* The scale under the track: a slide rule's, each whole figure of each decade. */
  .marks {
    position: relative;
    height: 24px;
    margin-inline: 5px;
    color: var(--mist-dim);
    font-size: 0.6875rem;
    line-height: 1;
  }
  .mark {
    position: absolute;
    top: 3px;
    width: 1px;
    height: 3px;
    background: color-mix(in srgb, var(--porcelain) 22%, transparent);
  }
  .mark.five {
    height: 5px;
  }
  .mark.decade {
    height: 7px;
    background: color-mix(in srgb, var(--porcelain) 46%, transparent);
  }
  .mark.open {
    background: none;
  }
  .mark i {
    position: absolute;
    top: 10px;
    left: 0;
    transform: translateX(-50%);
    font-style: normal;
    white-space: nowrap;
  }
  /* The first name starts at the scale's edge and the last ends at it: neither is cut. */
  .mark:first-child i {
    transform: translateX(-4px);
  }
  .mark.open i {
    transform: translateX(calc(-100% + 4px));
    font-size: 0.875rem;
    top: 8px;
  }
  /* This torrent's part of a divided speed: a pointer at the scale, from below the track. */
  .share {
    position: absolute;
    top: -1px;
    width: 0;
    height: 0;
    margin-inline-start: -4px;
    border: 4px solid transparent;
    border-top: 0;
    border-bottom: 5px solid var(--porcelain);
    transition: left 0.7s cubic-bezier(0.3, 0.7, 0.3, 1);
  }
  .note {
    margin: 4px 5px 0;
    color: var(--mist);
    font-size: var(--t-xs);
  }

  @media (max-width: 720px) {
    .track {
      height: 28px;
    }
    .stop {
      width: 12px;
      margin-inline-start: -6px;
    }
    /* Named decades only at the ends and the middle: five names do not fit a phone. */
    .mark.decade:nth-child(10) i,
    .mark.decade:nth-child(28) i {
      display: none;
    }
  }
</style>
