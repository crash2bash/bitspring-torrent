<script lang="ts" module>
  import type { Priority } from "./api";

  export const LEVELS: Priority[] = ["low", "normal", "high"];
  /** Cells lit for each: the mark of a priority, here and in the list. */
  export const CELLS: Record<Priority, number> = { low: 1, normal: 2, high: 3 };
</script>

<script lang="ts">
  // One of three priorities: a switch with three positions. Each is marked with cells of the
  // piece map, one to three of them lit; `bare` leaves the words out, for a row of a list.
  import { t } from "./i18n.svelte";
  import { slide } from "./slide";

  let {
    value,
    label,
    bare = false,
    onchange,
  }: {
    /** Null for things of more than one priority (a folder's files): no position is on. */
    value: Priority | null;
    /** What the priority is of, for those who cannot see where the switch stands. */
    label: string;
    bare?: boolean;
    onchange: (priority: Priority) => void;
  } = $props();

  function onkeydown(e: KeyboardEvent) {
    const by = { ArrowRight: 1, ArrowUp: 1, ArrowLeft: -1, ArrowDown: -1 }[e.key];
    if (!by) return;
    e.preventDefault();
    e.stopPropagation();
    const next = LEVELS[Math.max(0, Math.min(LEVELS.length - 1, LEVELS.indexOf(value ?? "normal") + (value ? by : 0)))];
    if (next !== value) onchange(next);
    // The position that is on is the one the keys are in.
    const group = e.currentTarget as HTMLElement;
    queueMicrotask(() => group.querySelector<HTMLElement>(`[data-level="${next}"]`)?.focus());
  }
</script>

<!-- svelte-ignore a11y_interactive_supports_focus -->
<div class="switch" class:bare role="radiogroup" aria-label={label} {onkeydown} use:slide={!bare}>
  {#each LEVELS as level (level)}
    <button
      role="radio"
      aria-checked={value === level}
      aria-label={bare ? t(`priority.${level}`) : undefined}
      title={bare ? t(`priority.${level}`) : undefined}
      tabindex={value === level || (value == null && level === "normal") ? 0 : -1}
      data-level={level}
      class:on={value === level}
      onclick={() => value !== level && onchange(level)}
    >
      <span class="cells" aria-hidden="true">
        {#each [1, 2, 3] as n (n)}<i class:lit={n <= CELLS[level]}></i>{/each}
      </span>
      {#if !bare}<span>{t(`priority.${level}`)}</span>{/if}
    </button>
  {/each}
</div>

<style>
  .switch {
    display: inline-flex;
    gap: 2px;
    padding: 3px;
    background: var(--well);
    border-radius: var(--r-pill);
  }
  button {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 4px 13px 4px 11px;
    border-radius: var(--r-pill);
    color: var(--mist);
    font-weight: 500;
    white-space: nowrap;
  }
  button:hover {
    color: var(--porcelain);
  }
  button.on {
    color: var(--porcelain);
    background: var(--glass-on);
    box-shadow: var(--rim);
  }
  .cells {
    display: flex;
    gap: 2px;
  }
  .cells i {
    width: 5px;
    height: 5px;
    border-radius: 1px;
    background: currentColor;
    opacity: 0.22;
  }
  .cells i.lit {
    opacity: 1;
  }

  .bare {
    padding: 2px;
  }
  .bare button {
    padding: 6px 6px;
  }
  /* In a row of a list the switch is one of many: it keeps quiet until it is wanted. */
  .bare button:not(.on) {
    opacity: 0.55;
  }
  .bare:hover button,
  .bare:focus-within button {
    opacity: 1;
  }
</style>
