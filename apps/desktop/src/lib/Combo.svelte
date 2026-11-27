<script lang="ts" module>
  let made = 0;
</script>

<script lang="ts">
  // A choice from a list, found by typing: a field that shows what is chosen and, once it is
  // clicked or typed into, the choices that match under it. The list is the one from the
  // BitSpring player's headphone picker (every word typed must be in the name, what matched
  // is set in bold, the arrow keys move a marked row), here opening from the field instead
  // of filling a dialog.
  import { tick } from "svelte";
  import Icon from "./Icon.svelte";
  import { t } from "./i18n.svelte";

  export interface Choice {
    value: string;
    label: string;
    /** A word or two more about it, shown small at the row's end. */
    meta?: string;
  }

  let {
    value = $bindable(),
    choices,
    label,
  }: {
    value: string;
    choices: Choice[];
    /** What is being chosen, for those who cannot see the field's caption. */
    label: string;
  } = $props();

  const id = `combo-${++made}`;

  let open = $state(false);
  let query = $state("");
  let active = $state(0);
  let input = $state<HTMLInputElement>();
  let list = $state<HTMLUListElement>();
  /** Where the list goes, in the window: under the field, or over it when there is no room. */
  let place = $state({ left: 0, width: 0, top: 0, bottom: 0, height: 0, above: false });

  const chosen = $derived(choices.find((c) => c.value === value));

  // Lower case, accents dropped: "русский" finds "Русский", "francais" finds "Français".
  const fold = (s: string) => s.toLowerCase().normalize("NFKD").replace(/[̀-ͯ]/g, "");
  const words = (s: string) => fold(s).split(/[^\p{L}\p{N}]+/u).filter(Boolean);
  /** Letters and digits only, so "hd600" finds "HD 600". */
  const compact = (s: string) => words(s).join("");

  /** The choices matching what was typed, best first; all of them while nothing is typed. */
  const shown = $derived.by(() => {
    const q = words(query);
    if (!q.length) return choices;
    const joined = q.join("");
    const scored: [number, Choice][] = [];
    for (const c of choices) {
      const name = compact(c.label);
      const all = name + compact(c.meta ?? "");
      if (!q.every((w) => all.includes(w))) continue;
      scored.push([name.startsWith(joined) ? 0 : 1, c]);
    }
    return scored.sort((a, b) => a[0] - b[0]).map((s) => s[1]);
  });

  /** The name in pieces, the parts matching a typed word marked. */
  function pieces(name: string): { text: string; hit: boolean }[] {
    const q = words(query);
    if (!q.length) return [{ text: name, hit: false }];
    // Each letter and digit remembers where it is in the name.
    let letters = "";
    const at: number[] = [];
    for (let i = 0; i < name.length; i++) {
      const c = fold(name[i]);
      if (/^[\p{L}\p{N}]+$/u.test(c)) {
        letters += c;
        for (let k = 0; k < c.length; k++) at.push(i);
      }
    }
    const hit = new Array<boolean>(name.length).fill(false);
    for (const w of q) {
      let i = letters.indexOf(w);
      while (i >= 0) {
        for (let k = i; k < i + w.length; k++) hit[at[k]] = true;
        i = letters.indexOf(w, i + w.length);
      }
    }
    // The spaces inside a marked run belong to it.
    for (let i = 1; i < name.length - 1; i++) if (!hit[i] && hit[i - 1] && hit[i + 1]) hit[i] = true;
    const out: { text: string; hit: boolean }[] = [];
    for (let i = 0; i < name.length; i++) {
      const last = out[out.length - 1];
      if (last && last.hit === hit[i]) last.text += name[i];
      else out.push({ text: name[i], hit: hit[i] });
    }
    return out;
  }

  function measure() {
    const r = input!.parentElement!.getBoundingClientRect();
    const below = window.innerHeight - r.bottom - 12;
    const above = r.top - 12;
    const wanted = Math.min(280, choices.length * 37 + 12);
    const over = below < Math.min(wanted, 140) && above > below;
    place = { left: r.left, width: r.width, top: r.bottom + 6, bottom: window.innerHeight - r.top + 6, height: Math.max(80, Math.min(280, (over ? above : below) - 6)), above: over };
  }

  async function show() {
    if (open) return;
    measure();
    query = "";
    active = Math.max(0, choices.findIndex((c) => c.value === value));
    open = true;
    await tick();
    list?.querySelector(`#${id}-${active}`)?.scrollIntoView({ block: "nearest" });
  }

  function hide() {
    open = false;
    query = "";
  }

  function pick(c: Choice) {
    value = c.value;
    hide();
  }

  async function onkeydown(e: KeyboardEvent) {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (!open) return show();
      if (!shown.length) return;
      active = (active + (e.key === "ArrowDown" ? 1 : shown.length - 1)) % shown.length;
      await tick();
      list?.querySelector(`#${id}-${active}`)?.scrollIntoView({ block: "nearest" });
    } else if (e.key === "Enter") {
      if (!open) return;
      e.preventDefault();
      if (shown[active]) pick(shown[active]);
    } else if (e.key === "Escape" && open) {
      // The list closes; the dialog the field is in stays.
      e.preventDefault();
      e.stopPropagation();
      hide();
    }
  }

  function oninput() {
    active = 0;
    if (!open) {
      measure();
      open = true;
    }
  }

  // Scrolling what is under an open list would leave it hanging where its field was. (Scrolls
  // do not bubble: they are caught on the way down.)
  $effect(() => {
    if (!open) return;
    const onscroll = (e: Event) => {
      if (!list?.contains(e.target as Node)) hide();
    };
    window.addEventListener("scroll", onscroll, true);
    return () => window.removeEventListener("scroll", onscroll, true);
  });

  // The list is put on the page itself, not inside the dialog: a scrolling dialog would cut
  // it off, and a pane of glass is the frame of reference for whatever is fixed inside it.
  function onPage(node: HTMLElement) {
    document.body.appendChild(node);
    return { destroy: () => node.remove() };
  }
</script>

<svelte:window onresize={() => open && hide()} />

<div class="combo" class:open>
  <input
    bind:this={input}
    class="field"
    type="text"
    role="combobox"
    aria-autocomplete="list"
    aria-expanded={open}
    aria-controls={`${id}-list`}
    aria-activedescendant={open && shown.length ? `${id}-${active}` : undefined}
    aria-label={label}
    value={open ? query : (chosen?.label ?? "")}
    placeholder={chosen?.label ?? ""}
    autocomplete="off"
    autocorrect="off"
    spellcheck="false"
    oninput={(e) => {
      query = e.currentTarget.value;
      oninput();
    }}
    onclick={show}
    onblur={hide}
    {onkeydown}
  />
  <span class="chevron"><Icon name="chevron" size={16} /></span>
</div>

{#if open}
  <!-- Pressing on the list must not take the typing away from the field: it would close. -->
  <div
    class="panel"
    class:above={place.above}
    use:onPage
    role="presentation"
    onmousedown={(e) => e.preventDefault()}
    style:left={`${place.left}px`}
    style:width={`${place.width}px`}
    style:top={place.above ? "auto" : `${place.top}px`}
    style:bottom={place.above ? `${place.bottom}px` : "auto"}
    style:max-height={`${place.height}px`}
  >
    <ul class="list" id={`${id}-list`} role="listbox" aria-label={label} bind:this={list}>
      {#each shown as c, i (c.value)}
        <li id={`${id}-${i}`} role="option" aria-selected={c.value === value} class:active={i === active}>
          <button tabindex="-1" onclick={() => pick(c)} onmouseenter={() => (active = i)}>
            <span class="name">{#each pieces(c.label) as p, k (k)}{#if p.hit}<mark>{p.text}</mark>{:else}{p.text}{/if}{/each}</span>
            {#if c.meta}<span class="meta">{c.meta}</span>{/if}
            {#if c.value === value}<span class="tick"><Icon name="check" size={14} /></span>{/if}
          </button>
        </li>
      {/each}
    </ul>
    {#if shown.length === 0}<p class="none">{t("combo.none", { q: query.trim() })}</p>{/if}
  </div>
{/if}

<style>
  .combo {
    position: relative;
  }
  .combo .field {
    padding-inline-end: 34px;
    text-overflow: ellipsis;
    cursor: default;
  }
  .combo.open .field {
    cursor: text;
  }
  /* While the list is open the field is for typing; what is chosen stays in sight as a
     plain placeholder, not as a hint of something missing. */
  .combo.open .field::placeholder {
    color: var(--mist);
    font-style: normal;
  }
  .chevron {
    position: absolute;
    inset-block: 0;
    inset-inline-end: 10px;
    display: grid;
    place-items: center;
    color: var(--mist);
    pointer-events: none;
    transition: transform 0.2s ease;
  }
  .combo.open .chevron {
    transform: rotate(180deg);
  }

  .panel {
    position: fixed;
    z-index: 40;
    display: flex;
    flex-direction: column;
    padding: 6px;
    background: var(--glass-menu);
    -webkit-backdrop-filter: var(--blur);
    backdrop-filter: var(--blur);
    border: 1px solid var(--field-edge);
    border-radius: var(--r-lg);
    box-shadow:
      var(--rim),
      0 24px 60px rgba(0, 0, 0, 0.45);
    /* Grows out of the field it belongs to. */
    transform-origin: top center;
    animation:
      grow 0.42s var(--spring-soft) backwards,
      fade 0.16s ease-out backwards;
  }
  .panel.above {
    transform-origin: bottom center;
  }
  @keyframes grow {
    from {
      transform: scale(0.94) translateY(-6px);
    }
  }
  @keyframes fade {
    from {
      opacity: 0;
    }
  }
  .list {
    flex: 1;
    min-height: 0;
    margin: 0;
    padding: 0;
    list-style: none;
    overflow-y: auto;
  }
  .list li button {
    width: 100%;
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 10px;
    border-radius: var(--r-md);
    font-size: var(--t-sm);
    text-align: start;
    cursor: default;
  }
  /* The row the arrow keys and the pointer are on: lit. (The player marks it with a bar at
     its start as well; its rows are square, and on a rounded one the bar bends into a hook.) */
  .list li.active button {
    background: var(--field-edge);
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  mark {
    background: none;
    color: var(--porcelain);
    font-weight: 600;
  }
  .meta {
    flex-shrink: 0;
    color: var(--mist);
    font-size: var(--t-xs);
  }
  .tick {
    flex-shrink: 0;
    align-self: center;
    display: grid;
    color: var(--porcelain);
  }
  .none {
    margin: 0;
    padding: 8px 10px;
    color: var(--mist);
    font-size: var(--t-sm);
    overflow-wrap: anywhere;
  }
</style>
