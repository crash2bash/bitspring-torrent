<script lang="ts">
  // Adding a torrent: say where it comes from, look at what is in it, choose what to download.
  import { onMount } from "svelte";
  import { open } from "@tauri-apps/plugin-dialog";
  import { api, inTauri, message, type Category, type Preview, type Source } from "./api";
  import Combo from "./Combo.svelte";
  import { size } from "./format";
  import { plural, t } from "./i18n.svelte";
  import Icon from "./Icon.svelte";

  let {
    initial,
    categories = [],
    oncreate,
    onclose,
    onadded,
  }: {
    /** The categories there are to put the torrent in. */
    categories?: Category[];
    /** Asked for the other dialog: a torrent made of one's own files. */
    oncreate?: () => void;
    /** A source the dialog was opened with (a dropped file, a pasted link): looked at right away. */
    initial: Source | null;
    onclose: () => void;
    onadded: (id: string, alreadyPresent: boolean) => void;
  } = $props();

  let link = $state("");
  let looking = $state(false);
  let adding = $state(false);
  let error = $state("");
  let preview = $state<Preview | null>(null);
  let chosen = $state<Set<number>>(new Set());
  let folder = $state<string | null>(null);
  let startNow = $state(true);
  let category = $state("");
  /** A category with a folder of its own is where its torrents are saved. */
  async function pickCategory(name: string) {
    category = name;
    const own = categories.find((c) => c.name === name)?.folder;
    if (!own || !preview) return;
    folder = own;
    overExisting = false;
    try {
      existing = await api.existingFiles(preview.id, own);
    } catch (e) {
      error = message(e);
    }
  }
  /** From each file's start to its end, and not the rarest pieces first. */
  let inOrder = $state(false);
  /** Files of the torrent's names that are in the folder already, and whether the person
      has said to go on over them. */
  let existing = $state<number[]>([]);
  let overExisting = $state(false);
  // Closing or going back while a magnet link is still being looked up: its answer, when it
  // comes, belongs to nobody.
  let attempt = 0;

  const chosenBytes = $derived(preview ? preview.files.filter((f) => chosen.has(f.index)).reduce((a, f) => a + f.length, 0) : 0);
  const allChosen = $derived(preview != null && chosen.size === preview.files.length);

  async function look(source: Source) {
    const mine = ++attempt;
    looking = true;
    error = "";
    try {
      const p = await api.preview(source);
      if (mine !== attempt) return;
      preview = p;
      chosen = new Set(p.files.map((f) => f.index));
      existing = p.existing_files;
      overExisting = false;
    } catch (e) {
      if (mine === attempt) error = message(e);
    } finally {
      if (mine === attempt) looking = false;
    }
  }

  function stopLooking() {
    attempt++;
    looking = false;
    void api.cancelPending();
  }

  async function chooseFile() {
    if (!inTauri) return look({ kind: "path", value: "/mock/file.torrent" });
    const path = await open({ multiple: false, filters: [{ name: t("add.torrentFiles"), extensions: ["torrent"] }] });
    if (typeof path === "string") await look({ kind: "path", value: path });
  }

  async function chooseFolder() {
    if (!inTauri) return;
    const path = await open({ directory: true, defaultPath: folder ?? undefined });
    if (typeof path !== "string" || !preview) return;
    folder = path;
    // Another folder, other files in it: asked about anew.
    overExisting = false;
    try {
      existing = await api.existingFiles(preview.id, path);
    } catch (e) {
      error = message(e);
    }
  }

  async function add() {
    if (!preview || chosen.size === 0) return;
    adding = true;
    error = "";
    try {
      const r = await api.add(
        { kind: "previewed", value: preview.id },
        { folder, only_files: allChosen ? null : [...chosen].sort((a, b) => a - b), paused: !startNow, over_existing: existing.length > 0 && overExisting, in_order: inOrder, category: category || null },
      );
      onadded(r.id, r.already_present);
    } catch (e) {
      error = message(e);
    } finally {
      adding = false;
    }
  }

  function toggle(index: number) {
    const next = new Set(chosen);
    if (!next.delete(index)) next.add(index);
    chosen = next;
  }

  function toggleAll() {
    chosen = allChosen ? new Set() : new Set(preview!.files.map((f) => f.index));
  }

  function close() {
    if (looking) stopLooking();
    onclose();
  }

  function back() {
    preview = null;
    error = "";
  }

  // Where it will be saved: the chosen folder, with the torrent's own folder inside it.
  const destination = $derived.by(() => {
    if (!preview) return "";
    if (!folder) return preview.output_folder;
    const own = preview.files.length > 1 ? preview.output_folder.split(/[\\/]/).pop() : "";
    return own ? `${folder.replace(/[\\/]$/, "")}/${own}` : folder;
  });

  let linkField = $state<HTMLTextAreaElement>();

  // Once, when the dialog opens: the line of torrents behind this one changing must not
  // make it ask the network again, or forget what has been chosen.
  onMount(() => {
    if (initial) void look(initial);
  });
  // Opened to paste a link: the field is ready for it.
  $effect(() => linkField?.focus());
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && close()} />

<div class="scrim" role="presentation" onclick={(e) => e.target === e.currentTarget && close()}>
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="add-title">
    <header>
      <h2 id="add-title">{preview ? preview.name : t("add.title")}</h2>
      <button class="icon-btn" onclick={close} aria-label={t("common.close")}><Icon name="close" /></button>
    </header>

    {#if !preview}
      <form
        class="body source"
        onsubmit={(e) => {
          e.preventDefault();
          if (link.trim() && !looking) void look({ kind: "link", value: link });
        }}
      >
        <label for="add-link">{t("add.linkLabel")}</label>
        <textarea
          id="add-link"
          class="field lead"
          rows="3"
          bind:value={link}
          bind:this={linkField}
          placeholder="magnet:?xt=urn:btih:…"
          disabled={looking}
          spellcheck="false"
          onkeydown={(e) => {
            // A link is one line: Enter is "continue", not a line break.
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              e.currentTarget.form?.requestSubmit();
            }
          }}
        ></textarea>
        <div class="or">
          <button type="button" class="btn" onclick={chooseFile} disabled={looking}><Icon name="folder" size={16} />{t("add.chooseFile")}</button>
          <span class="hint">{t("add.dropHint")}</span>
        </div>
        {#if oncreate}
          <!-- The other way round: a torrent of one's own files. -->
          <button type="button" class="link" onclick={oncreate} disabled={looking}>{t("create.open")}</button>
        {/if}
        {#if looking}
          <p class="looking" role="status"><span class="pulse"></span>{t("add.looking")}</p>
        {/if}
        {#if error}<p class="error" role="alert">{error}</p>{/if}
        <footer class="in-form">
          <button type="button" class="btn" onclick={close}>{t("common.cancel")}</button>
          <button type="submit" class="btn primary" disabled={!link.trim() || looking}>{t("add.continue")}</button>
        </footer>
      </form>
    {:else}
      <div class="body">
        <div class="where">
          <div class="where-text">
            <span class="label">{t("add.saveTo")}</span>
            <span class="path">{destination}</span>
          </div>
          {#if inTauri}<button class="btn" onclick={chooseFolder}>{t("add.changeFolder")}</button>{/if}
        </div>
        {#if categories.length > 0}
          <div class="category">
            <span class="label">{t("category.of")}</span>
            <Combo label={t("category.of")} choices={[{ value: "", label: t("category.none") }, ...categories.map((c) => ({ value: c.name, label: c.name, meta: c.folder ?? undefined }))]} bind:value={() => category, (v) => void pickCategory(v)} />
          </div>
        {/if}

        {#if existing.length > 0}
          <!-- Not an error, and not to be passed by: these may be the person's own files. -->
          <div class="there">
            <Icon name="alert" size={18} />
            <div>
              <p>{plural("add.existing", existing.length)}</p>
              <label><input type="checkbox" bind:checked={overExisting} />{t("add.overExisting")}</label>
            </div>
          </div>
        {/if}

        <div class="files-head">
          <label><input type="checkbox" checked={allChosen} indeterminate={chosen.size > 0 && !allChosen} onchange={toggleAll} />{plural("add.files", preview.files.length)}</label>
          <span class="figures">{t("add.chosenSize", { chosen: size(chosenBytes), total: size(preview.total_bytes) })}</span>
        </div>
        <ul class="files">
          {#each preview.files as f (f.index)}
            <li>
              <label><input type="checkbox" checked={chosen.has(f.index)} onchange={() => toggle(f.index)} /><span class="name" title={f.path}>{f.path}</span></label>
              {#if existing.includes(f.index)}<span class="there-mark">{t("add.existingMark")}</span>{/if}
              <span class="figures">{size(f.length)}</span>
            </li>
          {/each}
        </ul>
        <label class="start"><input type="checkbox" bind:checked={startNow} />{t("add.startNow")}</label>
        <label class="start"><input type="checkbox" bind:checked={inOrder} />{t("add.inOrder")}</label>
        {#if error}<p class="error" role="alert">{error}</p>{/if}
      </div>
      <footer>
        {#if !initial}<button class="btn" onclick={back}>{t("common.back")}</button>{/if}
        <span class="spacer"></span>
        <button class="btn" onclick={close}>{t("common.cancel")}</button>
        <button class="btn primary" onclick={add} disabled={chosen.size === 0 || adding || (existing.length > 0 && !overExisting)}>{startNow ? t("add.download") : t("add.addPaused")}</button>
      </footer>
    {/if}
  </div>
</div>

<style>
  h2 {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .source {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding-bottom: 0;
  }
  .source label {
    color: var(--mist);
    font-size: var(--t-sm);
  }
  textarea {
    resize: none;
    font-family: var(--font-figures);
    overflow-wrap: anywhere;
  }
  .or {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  .hint {
    color: var(--mist-dim);
    font-size: var(--t-sm);
  }
  .looking {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 4px 0 0;
    color: var(--mist);
  }
  /* The one thing in the app that moves by itself: waiting on the network has no progress
     to show, only that we are still asking. */
  .pulse {
    width: 8px;
    height: 8px;
    border-radius: 1px;
    background: var(--brass);
    animation: pulse 1.2s ease-in-out infinite;
  }
  @keyframes pulse {
    50% {
      opacity: 0.25;
    }
  }
  .error {
    margin: 4px 0 0;
    color: var(--alarm);
    user-select: text;
    -webkit-user-select: text;
    overflow-wrap: anywhere;
  }
  footer.in-form {
    display: flex;
    justify-content: flex-end;
    gap: 10px;
    margin: 6px calc(-1 * var(--gutter)) 0;
    padding: 12px var(--gutter) calc(16px + var(--safe-bottom));
    border-top: 1px solid var(--hairline);
  }
  .spacer {
    flex: 1;
  }

  .category {
    display: grid;
    grid-template-columns: auto minmax(0, 320px);
    align-items: center;
    gap: 12px;
    margin-top: 10px;
  }
  .category .label {
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .link {
    justify-self: start;
    margin-top: 10px;
    padding: 0;
    color: var(--mist);
    font-size: var(--t-sm);
    text-decoration: underline;
    text-underline-offset: 3px;
  }
  .link:hover {
    color: var(--porcelain);
  }
  .where {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 10px 10px 14px;
    background: var(--well);
    box-shadow: inset 0 0 0 1px var(--hairline);
    border-radius: var(--r-md);
  }
  .where-text {
    flex: 1;
    min-width: 0;
    display: grid;
  }
  .label {
    color: var(--mist);
    font-size: var(--t-xs);
  }
  .where .path {
    overflow-wrap: anywhere;
  }

  /* Files of the torrent's names are in the folder already. Said plainly and held to: the
     torrent is not added until it is answered. No colour: nothing has gone wrong yet. */
  .there {
    display: flex;
    gap: 12px;
    align-items: flex-start;
    margin-top: 10px;
    padding: 11px 14px;
    border-radius: var(--r-md);
    background: var(--glass);
    box-shadow: var(--rim);
  }
  .there :global(svg) {
    flex: none;
    margin-top: 1px;
  }
  .there p {
    margin: 0 0 6px;
    font-weight: 500;
  }
  .there label {
    display: flex;
    gap: 9px;
    align-items: flex-start;
    color: var(--mist);
    font-size: var(--t-sm);
    cursor: pointer;
  }
  .there input {
    accent-color: var(--porcelain);
    width: 16px;
    height: 16px;
    margin: 2px 0 0;
    flex: none;
  }
  .there-mark {
    flex: none;
    color: var(--mist);
    font-size: var(--t-xs);
    white-space: nowrap;
  }

  .files-head {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    margin-top: 16px;
    padding-bottom: 8px;
    border-bottom: 1px solid color-mix(in srgb, var(--porcelain) 18%, transparent);
    font-weight: 500;
  }
  .files-head span {
    color: var(--mist);
    font-weight: 400;
  }
  .files {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .files li {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    min-height: 34px;
    border-bottom: 1px solid var(--hairline);
    content-visibility: auto;
    contain-intrinsic-size: auto 34px;
  }
  .files li > span {
    color: var(--mist);
    white-space: nowrap;
  }
  label {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
    cursor: pointer;
  }
  input[type="checkbox"] {
    accent-color: var(--porcelain);
    width: 16px;
    height: 16px;
    flex: none;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .start {
    margin-top: 16px;
  }
  .start + .start {
    margin-top: 8px;
  }
</style>
