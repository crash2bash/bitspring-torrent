<script lang="ts" generics="F extends Leaf">
  // A torrent's files in their folders, a row each, with a box to choose each one, or a
  // whole folder at once. The arrow opens a folder; ⌥ with it opens or closes everything
  // inside too. What else a row shows (sizes, progress, priority) is the caller's: the
  // cells it draws go at the row's end, in `cells` columns; and so is the menu a right
  // click (a long press) opens on a row, if there is one.
  import type { Snippet } from "svelte";
  import { untrack } from "svelte";
  import { chosenOf, foldersUnder, openAtFirst, rowsOf, type Folder, type Leaf, type Row } from "./filetree";
  import Icon from "./Icon.svelte";
  import { plural, t } from "./i18n.svelte";
  import { Rows } from "./rows.svelte";

  let {
    tree,
    matches = null,
    key,
    chosen,
    onchoose,
    cells,
    after,
    label,
    onmenu,
  }: {
    tree: Folder<F>;
    /** The files found by what was typed to look for; null when nothing is looked for. */
    matches?: Set<F> | null;
    /** Whose files these are: other files, other folders open at first. */
    key: string;
    chosen: (file: F) => boolean;
    /** These files are to be chosen (`on`), or not. */
    onchoose: (files: F[], on: boolean) => void;
    /** The columns of the cells at a row's end, as for `grid-template-columns`; without
        it, `--cells` as the caller's styles set it (for a phone's narrower row). */
    cells?: string;
    after: Snippet<[Row<F>]>;
    /** What the list is of, for those who cannot see it. */
    label: string;
    /** A menu asked for on a row: a file, or a folder with the files it stands for (those
        found, while looking). */
    onmenu?: (e: MouseEvent, row: Row<F>, files: F[]) => void;
  } = $props();

  // Worked out again for other files only: a torrent's details come anew every second, and
  // the folders opened since are not closed by that. (A derived of `key` was worked out
  // anew with them: reading a prop reads what it is made of, the whole details.)
  let open = $state(untrack(() => openAtFirst(tree)));
  let openFor = untrack(() => key);
  $effect.pre(() => {
    if (key === openFor) return;
    openFor = key;
    open = untrack(() => openAtFirst(tree));
  });
  const rows = $derived(rowsOf(tree, open, matches));
  // Only the rows in sight are drawn: a torrent may have tens of thousands of files, all
  // of them shown once every folder is open (rows.svelte.ts).
  const sight = new Rows(() => rows.length, 35);
  const drawn = $derived(rows.slice(sight.start, sight.end));

  /** A folder's files that a click on its box is about: those found, while looking. */
  const inside = (folder: Folder<F>) => (matches ? folder.all.filter((f) => matches!.has(f)) : folder.all);

  function fold(folder: Folder<F>, all: boolean) {
    const next = new Set(open);
    const opening = !next.has(folder.path);
    for (const path of all ? foldersUnder(folder) : [folder.path]) {
      if (opening) next.add(path);
      else next.delete(path);
    }
    open = next;
  }

  const rowKey = (row: Row<F>) => (row.kind === "folder" ? `d:${row.folder.path}` : `f:${row.file.index}`);
</script>

<ul class="tree" aria-label={label} style:--cells={cells ?? null} {@attach sight.attach}>
  <li class="space" data-space style:height="{sight.before}px" aria-hidden="true"></li>
  {#each drawn as row, i (rowKey(row))}
    <li
      data-row
      aria-setsize={rows.length}
      aria-posinset={sight.start + i + 1}
      class:folder={row.kind === "folder"}
      class:off={row.kind === "file" && !chosen(row.file)}
      oncontextmenu={onmenu ? (e) => onmenu(e, row, row.kind === "folder" ? inside(row.folder) : [row.file]) : undefined}
    >
      <div class="lead" style:--depth={row.depth}>
        {#if row.kind === "folder"}
          {@const state = chosenOf(inside(row.folder), chosen)}
          <button
            class="fold"
            class:open={row.open}
            aria-expanded={row.open}
            aria-label={t(row.open ? "tree.close" : "tree.open", { name: row.folder.name })}
            title={t("tree.allHint")}
            disabled={matches != null}
            onclick={(e) => fold(row.folder, e.altKey)}
          >
            <Icon name="chevron" size={14} />
          </button>
          <label>
            <input type="checkbox" checked={state === "all"} indeterminate={state === "some"} onchange={() => onchoose(inside(row.folder), state !== "all")} />
            <Icon name="folder" size={16} />
            <span class="name" title={row.folder.path}>{row.folder.name}</span>
            <span class="count">{plural("tree.files", row.folder.all.length)}</span>
          </label>
        {:else}
          <span class="fold-space"></span>
          <label>
            <input type="checkbox" checked={chosen(row.file)} onchange={() => onchoose([row.file], !chosen(row.file))} />
            <span class="name" title={row.file.path}>{row.name}</span>
          </label>
        {/if}
      </div>
      {@render after(row)}
    </li>
  {/each}
  <li class="space" style:height="{sight.after}px" aria-hidden="true"></li>
</ul>

<style>
  .tree {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  li {
    display: grid;
    grid-template-columns: minmax(0, 1fr) var(--cells);
    align-items: center;
    gap: 10px;
    min-height: 34px;
    border-bottom: 1px solid var(--hairline);
  }
  li.space {
    display: block;
    min-height: 0;
    border: 0;
  }
  /* Each level in by the width of an arrow, so a file sits under its folder's name. */
  .lead {
    display: flex;
    align-items: center;
    gap: 2px;
    min-width: 0;
    padding-inline-start: calc(var(--depth) * 22px);
  }
  .fold,
  .fold-space {
    flex: none;
    width: 22px;
    height: 22px;
  }
  .fold {
    display: grid;
    place-items: center;
    border-radius: var(--r-sm, 4px);
    color: var(--mist);
  }
  .fold:hover:not(:disabled) {
    color: var(--porcelain);
    background: var(--glass);
  }
  .fold :global(svg) {
    transform: rotate(-90deg);
    transition: transform 0.12s ease-out;
  }
  .fold.open :global(svg) {
    transform: none;
  }
  .fold:disabled {
    cursor: default;
    opacity: 0.5;
  }
  label {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    cursor: pointer;
  }
  input {
    accent-color: var(--porcelain);
    width: 16px;
    height: 16px;
    margin: 0 2px 0 0;
    flex: none;
  }
  label > :global(svg) {
    flex: none;
    color: var(--mist);
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .folder .name {
    font-weight: 500;
  }
  .count {
    flex: none;
    color: var(--mist-dim);
    font-size: var(--t-xs);
    white-space: nowrap;
  }
  li.off .name {
    color: var(--mist-dim);
  }
  @media (prefers-reduced-motion: reduce) {
    .fold :global(svg) {
      transition: none;
    }
  }
</style>
