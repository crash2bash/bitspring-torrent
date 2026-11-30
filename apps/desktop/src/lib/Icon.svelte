<script lang="ts">
  // The app's few icons, drawn on a 20-unit grid with a 1.6 stroke.
  const PATHS = {
    plus: "M10 4v12M4 10h12",
    play: "M6.5 4.5v11l9-5.5z",
    pause: "M7 4.5v11M13 4.5v11",
    trash: "M4 6h12M8 6V4h4v2M6 6l.7 10h6.6L14 6M8.5 9v4.5M11.5 9v4.5",
    // A toothed wheel, eight teeth, with its hub.
    gear: "M8.57 4.48L8.86 2.38L11.14 2.38L11.43 4.48L12.89 5.09L14.58 3.81L16.19 5.42L14.91 7.11L15.52 8.57L17.62 8.86L17.62 11.14L15.52 11.43L14.91 12.89L16.19 14.58L14.58 16.19L12.89 14.91L11.43 15.52L11.14 17.62L8.86 17.62L8.57 15.52L7.11 14.91L5.42 16.19L3.81 14.58L5.09 12.89L4.48 11.43L2.38 11.14L2.38 8.86L4.48 8.57L5.09 7.11L3.81 5.42L5.42 3.81L7.11 5.09zM10 7.6a2.4 2.4 0 1 0 0 4.8 2.4 2.4 0 0 0 0-4.8z",
    search: "M9 3.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 0 0 0-11zM13 13l3.5 3.5",
    folder: "M3 6.5V15h14V7.5H10L8.5 5H3z",
    close: "M5 5l10 10M15 5L5 15",
    down: "M10 4v11M5.5 10.5L10 15l4.5-4.5",
    up: "M10 16V5M5.5 9.5L10 5l4.5 4.5",
    check: "M4.5 10.5l3.5 3.5 7.5-8",
    alert: "M10 3.5l7.5 13h-15zM10 8.5v4M10 14.6v.1",
    copy: "M7.5 7.5h8v8h-8zM4.5 12.5v-8h8",
    back: "M12 4.5L6.5 10l5.5 5.5",
    chevron: "M5.5 8l4.5 4.5L14.5 8",
    scan: "M10 3.5a6.5 6.5 0 1 0 6.5 6.5M10 6.5V10l2.5 1.5",
    // Once more, round again: asking anew.
    again: "M15.5 10a5.5 5.5 0 1 1-1.9-4.2M16 3.5v3.3h-3.3",
    // Waiting in line: the ones ahead, and its own place below them.
    line: "M5 5.5h10M5 10h10M5 14.5h4.5",
    // A speed held at a stop.
    stop: "M3.5 10h8M8.5 6.5L12 10l-3.5 3.5M15.5 4.5v11",
    // More that can be done: three dots in a row.
    more: "M4.5 10h1M9.5 10h1M14.5 10h1",
    // A feed: the source, and what goes out from it in rings.
    feed: "M5 15.2v.1M5 9.5a5.5 5.5 0 0 1 5.5 5.5M5 4.5A10.5 10.5 0 0 1 15.5 15",
    // Held at the second stop: the other set of limits.
    stop2: "M2.5 10h7M6.5 6.5L10 10l-3.5 3.5M13 4.5v11M16.5 4.5v11",
  } as const;

  let { name, size = 20 }: { name: keyof typeof PATHS; size?: number } = $props();
</script>

<svg width={size} height={size} viewBox="0 0 20 20" fill={name === "play" ? "currentColor" : "none"} stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
  <path d={PATHS[name]} />
</svg>
