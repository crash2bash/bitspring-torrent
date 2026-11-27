<script lang="ts">
  // A torrent from its first byte to its last, as cells: lit where the data is on disk.
  // This is the app's progress bar, and for something being played while it downloads it
  // answers the question a bar cannot: is the part I want to jump to already here?

  type Tone = "have" | "give" | "idle" | "alarm";

  let {
    pieces,
    fraction,
    tone = "have",
    rows = 1,
    label,
  }: {
    /** Fill of each stretch, 0-255. Empty when not known: `fraction` is drawn instead. */
    pieces: number[];
    /** Overall progress, 0-1. */
    fraction: number;
    tone?: Tone;
    /** The map wrapped onto this many lines (the details panel's large one). */
    rows?: number;
    label: string;
  } = $props();

  /** One line of the map as a gradient with hard stops; equal neighbours share a stop. */
  function gradient(cells: number[]): string {
    if (cells.length === 0) return "none";
    const stops: string[] = [];
    let from = 0;
    for (let i = 1; i <= cells.length; i++) {
      if (i < cells.length && cells[i] === cells[from]) continue;
      const a = ((from / cells.length) * 100).toFixed(2);
      const b = ((i / cells.length) * 100).toFixed(2);
      // A partly filled stretch is dimmer, never invisible: 30 % is the faintest lit cell.
      const lit = cells[from] === 0 ? 0 : 30 + Math.round((cells[from] / 255) * 70);
      stops.push(`color-mix(in srgb, var(--lit) ${lit}%, var(--unlit)) ${a}% ${b}%`);
      from = i;
    }
    return `linear-gradient(to right, ${stops.join(", ")})`;
  }

  const lines = $derived.by(() => {
    // Not known yet (files being checked): plain progress, in the same cells.
    const cells = pieces.length > 0 ? pieces : Array.from({ length: 64 }, (_, i) => (i < Math.round(fraction * 64) ? 255 : 0));
    const per = Math.ceil(cells.length / rows);
    return Array.from({ length: rows }, (_, r) => gradient(cells.slice(r * per, (r + 1) * per))).filter((g) => g !== "none");
  });
</script>

<div class="map {tone}" class:large={rows > 1} role="progressbar" aria-label={label} aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.floor(fraction * 100)}>
  {#each lines as line}
    <div class="line" style:background-image={line}></div>
  {/each}
</div>

<style>
  .map {
    --lit: var(--brass);
    --unlit: color-mix(in srgb, var(--porcelain) 11%, transparent);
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
    /* The cells: the gradient shows through a comb, so they stay the same width however
       wide the map is drawn. */
    mask-image: repeating-linear-gradient(to right, #000 0 var(--cell), transparent var(--cell) calc(var(--cell) + var(--gap)));
    -webkit-mask-image: repeating-linear-gradient(to right, #000 0 var(--cell), transparent var(--cell) calc(var(--cell) + var(--gap)));
  }
  .map.large .line {
    height: 12px;
  }
</style>
