<script lang="ts" module>
  import type { ComponentProps } from "svelte";
  import Icon from "./Icon.svelte";

  export interface MenuItem {
    label: string;
    /** A second line under it, small: a folder's whole path under its name. Cut at its
        start when it does not fit, the end being what tells one from another. */
    detail?: string;
    icon?: ComponentProps<typeof Icon>["name"];
    /** One to three cells of the piece map in place of an icon: the mark of a priority. */
    cells?: number;
    /** One of several choices, and whether it is the one in force. */
    checked?: boolean;
    /** `checked` is of this item alone, on or off, and not one choice among its neighbours. */
    toggle?: boolean;
    disabled?: boolean;
    /** Takes something away for good. */
    danger?: boolean;
    onpick: () => void;
  }

  /** Items that belong together, with a line between one group and the next. */
  export interface MenuGroup {
    title?: string;
    items: MenuItem[];
  }
</script>

<script lang="ts">
  // What can be done with the thing under the pointer, where the pointer is: the menu a right
  // click opens (a long press, on a phone). The web view's own menu, which this stands in for,
  // offers to reload the page.
  import { onMount, tick } from "svelte";

  let {
    x,
    y,
    label,
    groups,
    onclose,
  }: {
    /** Where it was asked for, in the window. */
    x: number;
    y: number;
    /** What the menu is of, for those who cannot see what it opened over. */
    label: string;
    groups: MenuGroup[];
    onclose: () => void;
  } = $props();

  let menu = $state<HTMLElement>();
  /** Where it is put: at the pointer, moved to stay whole inside the window. */
  let place = $state<{ left: number; top: number; up: boolean } | null>(null);
  /** Taller than the window: it scrolls. A menu that fits does not, which is also what
      keeps Android's web view from drawing a second copy of a blurred box that could. */
  let tall = $state(false);

  const items = () => [...(menu?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [])];

  onMount(() => {
    const r = menu!.getBoundingClientRect();
    const edge = 8;
    tall = menu!.scrollHeight > menu!.clientHeight + 1;
    const up = y + r.height > window.innerHeight - edge && y - r.height >= edge;
    place = {
      left: Math.max(edge, Math.min(x, window.innerWidth - r.width - edge)),
      top: up ? y - r.height : Math.max(edge, Math.min(y, window.innerHeight - r.height - edge)),
      up,
    };
    // The keys are in the menu from the start; no item is lit until one is moved to. Not
    // before it is drawn: hidden until placed, it would not take the focus, and the keys
    // would go to whatever had it.
    void tick().then(() => menu?.focus());
  });

  function onkeydown(e: KeyboardEvent) {
    const all = items();
    const at = all.indexOf(document.activeElement as HTMLButtonElement);
    let to: number | undefined;
    if (e.key === "ArrowDown") to = (at + 1) % all.length;
    else if (e.key === "ArrowUp") to = (at <= 0 ? all.length : at) - 1;
    else if (e.key === "Home") to = 0;
    else if (e.key === "End") to = all.length - 1;
    else if (e.key === "Escape" || e.key === "Tab") {
      e.preventDefault();
      e.stopPropagation();
      onclose();
      return;
    } else return;
    e.preventDefault();
    e.stopPropagation();
    all[to]?.focus();
  }

  function pick(item: MenuItem) {
    onclose();
    item.onpick();
  }
</script>

<svelte:window onresize={onclose} onblur={onclose} />

<!-- Under the menu: a press anywhere else puts it away (and a right click there asks anew). -->
<div class="away" role="presentation" onpointerdown={onclose} oncontextmenu={(e) => e.preventDefault()} onwheel={onclose}></div>

<div
  bind:this={menu}
  class="menu"
  class:up={place?.up}
  class:placed={place != null}
  class:tall
  role="menu"
  tabindex="-1"
  aria-label={label}
  style:left={`${place?.left ?? x}px`}
  style:top={`${place?.top ?? y}px`}
  {onkeydown}
  oncontextmenu={(e) => e.preventDefault()}
>
  {#each groups as group, g (g)}
    {#if g > 0}<hr />{/if}
    {#if group.title}<div class="title" id="menu-group-{g}">{group.title}</div>{/if}
    <div role="group" aria-labelledby={group.title ? `menu-group-${g}` : undefined}>
      {#each group.items as item (item.label + (item.detail ?? ""))}
        <button
          role={item.checked == null ? "menuitem" : item.toggle ? "menuitemcheckbox" : "menuitemradio"}
          aria-checked={item.checked}
          tabindex="-1"
          disabled={item.disabled}
          class:danger={item.danger}
          onclick={() => pick(item)}
          onpointermove={(e) => e.currentTarget.focus()}
        >
          <span class="lead">
            {#if item.cells}
              <span class="cells">{#each [1, 2, 3] as n (n)}<i class:lit={n <= (item.cells ?? 0)}></i>{/each}</span>
            {:else if item.icon}
              <Icon name={item.icon} size={16} />
            {/if}
          </span>
          {#if item.detail}
            <span class="label two" title={item.detail}>{item.label}<small><bdi dir="ltr">{item.detail}</bdi></small></span>
          {:else}
            <span class="label">{item.label}</span>
          {/if}
          {#if item.checked}<span class="tick"><Icon name="check" size={14} /></span>{/if}
        </button>
      {/each}
    </div>
  {/each}
</div>

<style>
  .away {
    position: fixed;
    inset: 0;
    z-index: 39;
  }
  .menu {
    position: fixed;
    z-index: 40;
    min-width: 232px;
    max-width: min(320px, calc(100vw - 16px));
    max-height: calc(100vh - 16px);
    padding: 6px;
    background: var(--glass-menu);
    -webkit-backdrop-filter: var(--blur);
    backdrop-filter: var(--blur);
    border: 1px solid var(--field-edge);
    border-radius: 14px;
    box-shadow:
      var(--rim),
      0 24px 60px rgba(0, 0, 0, 0.45);
    outline: none;
    /* Not seen until it has been measured and put where it fits. */
    visibility: hidden;
    transform-origin: top left;
  }
  .menu.tall {
    overflow-y: auto;
  }
  .menu.placed {
    visibility: visible;
    /* Grows out of the point it was asked for at. */
    animation:
      grow 0.34s var(--spring-soft) backwards,
      fade 0.12s ease-out backwards;
  }
  .menu.up {
    transform-origin: bottom left;
  }
  @keyframes grow {
    from {
      transform: scale(0.92);
    }
  }
  @keyframes fade {
    from {
      opacity: 0;
    }
  }

  hr {
    height: 1px;
    margin: 5px 10px;
    border: 0;
    background: var(--hairline);
  }
  .title {
    padding: 4px 10px 3px;
    color: var(--mist);
    font-size: var(--t-xs);
  }
  button {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    padding: 6px 10px;
    border-radius: 8px;
    font-size: var(--t-sm);
    text-align: start;
    cursor: default;
  }
  /* The item the pointer or the arrow keys are on: lit, as a row of a list of choices is. */
  button:focus {
    outline: none;
    background: var(--field-edge);
  }
  button:disabled {
    color: var(--mist-dim);
  }
  button.danger {
    color: var(--alarm);
  }
  button.danger:focus {
    background: color-mix(in srgb, var(--alarm) 18%, transparent);
  }
  .lead {
    display: grid;
    place-items: center;
    flex: none;
    width: 19px;
    color: var(--mist);
  }
  button.danger .lead {
    color: inherit;
  }
  .label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .two {
    display: grid;
  }
  .two small {
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--mist);
    font-size: var(--t-xs);
    white-space: nowrap;
    /* Laid out from the right, so what does not fit is the path's start; the path itself
       reads left to right inside. */
    direction: rtl;
    text-align: left;
  }
  .tick {
    display: grid;
    flex: none;
  }
  .cells {
    display: flex;
    gap: 2px;
    color: var(--porcelain);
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

  @media (max-width: 720px) {
    /* A finger is wider than a pointer. */
    button {
      padding-block: 10px;
      font-size: var(--t-md);
    }
  }
</style>
