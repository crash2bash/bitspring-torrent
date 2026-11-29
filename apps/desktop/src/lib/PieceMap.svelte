<script lang="ts">
  // A torrent from its first byte to its last, as cells: lit where the data is on disk.
  // This is the app's progress bar, and for something being played while it downloads it
  // answers the question a bar cannot: is the part I want to jump to already here?

  type Tone = "have" | "give" | "idle" | "alarm";

  let {
    pieces,
    chosen = [],
    fraction,
    tone = "have",
    rows = 1,
    label,
  }: {
    /** Fill of each stretch, 0-255. Empty when not known: `fraction` is drawn instead. */
    pieces: number[];
    /** Which stretches hold something of the files chosen for download; empty when all do.
        One that does not, with nothing in it, is drawn as a thin line: not waited for. */
    chosen?: boolean[];
    /** Overall progress, 0-1. */
    fraction: number;
    tone?: Tone;
    /** The map wrapped onto this many lines (the details panel's large one). */
    rows?: number;
    label: string;
  } = $props();

  /** One line of the map as a gradient with hard stops; equal neighbours share a stop. */
  function gradient(colours: string[]): string {
    const stops: string[] = [];
    let from = 0;
    for (let i = 1; i <= colours.length; i++) {
      if (i < colours.length && colours[i] === colours[from]) continue;
      const a = ((from / colours.length) * 100).toFixed(2);
      const b = ((i / colours.length) * 100).toFixed(2);
      stops.push(`${colours[from]} ${a}% ${b}%`);
      from = i;
    }
    return `linear-gradient(to right, ${stops.join(", ")})`;
  }

  // A partly filled stretch is dimmer, never invisible: 30 % is the faintest lit cell.
  const colour = (fill: number) => `color-mix(in srgb, var(--lit) ${fill === 0 ? 0 : 30 + Math.round((fill / 255) * 70)}%, var(--unlit))`;

  const lines = $derived.by(() => {
    // Not known yet (files being checked): plain progress, in the same cells.
    const cells = pieces.length > 0 ? pieces : Array.from({ length: 64 }, (_, i) => (i < Math.round(fraction * 64) ? 255 : 0));
    const left = (i: number) => chosen.length === cells.length && !chosen[i] && cells[i] === 0;
    const per = Math.ceil(cells.length / rows);
    return Array.from({ length: Math.ceil(cells.length / per) || 0 }, (_, r) => {
      const at = Array.from({ length: Math.min(per, cells.length - r * per) }, (_, i) => r * per + i);
      return {
        cells: gradient(at.map((i) => (left(i) ? "transparent" : colour(cells[i])))),
        left: at.some(left) ? gradient(at.map((i) => (left(i) ? "var(--left)" : "transparent"))) : "none",
      };
    });
  });
</script>

<div class="map {tone}" class:large={rows > 1} role="progressbar" aria-label={label} aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.floor(fraction * 100)}>
  {#each lines as line}
    <div class="line" style:background-image="{line.left}, {line.cells}"></div>
  {/each}
</div>

<style>
  .map {
    --lit: var(--brass);
    --unlit: color-mix(in srgb, var(--porcelain) 11%, transparent);
    /* What was not chosen for download: a line where its cells would be. */
    --left: color-mix(in srgb, var(--porcelain) 24%, transparent);
    --cell: 5px;
    --gap: 1px;
    display: grid;
    gap: 2px;
    width: 100%;
  }
  .map.give {
    --lit: var(--patina);
  }
  .map.idle {
    --lit: var(--mist);
  }
  .map.alarm {
    --lit: var(--alarm);
  }
  .map.large {
    --cell: 7px;
    --gap: 2px;
  }
  .line {
    height: 8px;
    border-radius: 1px;
    background-repeat: no-repeat;
    background-position: center;
    background-size:
      100% 2px,
      100% 100%;
    /* The cells: the gradient shows through a comb, so they stay the same width however
       wide the map is drawn. */
    mask-image: repeating-linear-gradient(to right, #000 0 var(--cell), transparent var(--cell) calc(var(--cell) + var(--gap)));
    -webkit-mask-image: repeating-linear-gradient(to right, #000 0 var(--cell), transparent var(--cell) calc(var(--cell) + var(--gap)));
  }
  .map.large .line {
    height: 12px;
  }
</style>
