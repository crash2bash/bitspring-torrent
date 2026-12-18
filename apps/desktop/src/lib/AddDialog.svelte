<script lang="ts">
  // Adding a torrent: say where it comes from, look at what is in it, choose what to download.
  import { onMount } from "svelte";
  import { open } from "@tauri-apps/plugin-dialog";
  import { chooseFolder as pick, onPhone } from "./folders";
  import { api, inTauri, message, type Category, type FileEntry, type Preview, type Source } from "./api";
  import Combo from "./Combo.svelte";
  import ContextMenu, { type MenuGroup } from "./ContextMenu.svelte";
  import { buildTree, matching } from "./filetree";
  import FileTree from "./FileTree.svelte";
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
    if (own) await useFolder(own);
  }

  /** The download folder, and the folders torrents were saved into of late: offered
      beside "Change", so that the folder music goes to is one click away. */
  let downloads = $state("");
  let recent = $state<string[]>([]);
  onMount(async () => {
    try {
      const { settings } = await api.getSettings();
      downloads = settings.download_folder;
      recent = settings.recent_folders;
    } catch {
      // Without them there is "Change", as before.
    }
  });
  let recentMenu = $state<{ x: number; y: number } | null>(null);
  const folderName = (path: string) => path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || path;
  const recentGroups = $derived.by((): MenuGroup[] => {
    const at = folder ?? downloads;
    const groups: MenuGroup[] = [{ items: [{ label: t("add.downloadFolder"), detail: downloads, checked: at === downloads, onpick: () => void useFolder(null) }] }];
    if (recent.length > 0) {
      groups.push({ title: t("add.recent"), items: recent.map((f) => ({ label: folderName(f), detail: f, checked: at === f, onpick: () => void useFolder(f) })) });
      groups.push({
        items: [
          {
            label: t("add.forgetRecent"),
            onpick: async () => {
              try {
                await api.forgetFolders(null);
                recent = [];
              } catch (e) {
                error = message(e);
              }
            },
          },
        ],
      });
    }
    return groups;
  });

  /** Saves into `path`, or the download folder (null): the files of the torrent's names
      that are there are another set, and asked about anew. */
  async function useFolder(path: string | null) {
    if (!preview) return;
    folder = path === downloads ? null : path;
    overExisting = false;
    try {
      existing = await api.existingFiles(preview.id, folder);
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
  // All of them, and all as the engine would have them with nothing said: one it leaves out
  // by its name and that is chosen here has to be asked for by name.
  const allChosen = $derived(preview != null && chosen.size === preview.files.length && preview.files.every((f) => f.included));

  async function look(source: Source) {
    const mine = ++attempt;
    looking = true;
    error = "";
    try {
      const p = await api.preview(source);
      if (mine !== attempt) return;
      preview = p;
      // As the engine has them: a file it leaves out by its name (the settings' list) comes
      // not chosen.
      chosen = new Set(p.files.filter((f) => f.included).map((f) => f.index));
      find = "";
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
    if (!inTauri && !onPhone) return;
    const path = await pick(t("add.saveTo"), folder ?? downloads);
    if (path) await useFolder(path);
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

  /** The files in their folders, and those that have what was typed to look for. */
  const tree = $derived(buildTree(preview?.files ?? []));
  let find = $state("");
  const matches = $derived(matching(tree, find));
  /** What the box at the head of the list is about: every file, or those found. */
  const headFiles = $derived(matches ? [...matches] : tree.all);
  const headState = $derived(headFiles.filter((f) => chosen.has(f.index)).length);
  /** Enough files that one is looked for rather than found by eye. */
  const FIND_FROM = 20;

  function choose(files: FileEntry[], on: boolean) {
    const next = new Set(chosen);
    for (const f of files) {
      if (on) next.add(f.index);
      else next.delete(f.index);
    }
    chosen = next;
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
          {#if downloads && (recent.length > 0 || folder != null)}
            <button
              class="btn recent"
              aria-haspopup="menu"
              aria-expanded={recentMenu != null}
              onclick={(e) => {
                const r = e.currentTarget.getBoundingClientRect();
                recentMenu = recentMenu ? null : { x: r.left, y: r.bottom + 6 };
              }}
            >
              {t("add.recentShort")}<Icon name="chevron" size={14} />
            </button>
          {/if}
          {#if inTauri || onPhone}<button class="btn" onclick={chooseFolder}>{t("add.changeFolder")}</button>{/if}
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
          <label>
            <input type="checkbox" checked={headState === headFiles.length && headFiles.length > 0} indeterminate={headState > 0 && headState < headFiles.length} onchange={() => choose(headFiles, headState < headFiles.length)} />
            {matches ? plural("tree.found", matches.size) : plural("add.files", preview.files.length)}
          </label>
          {#if preview.files.length >= FIND_FROM}
            <input class="field find" type="search" bind:value={find} placeholder={t("tree.find")} aria-label={t("tree.find")} spellcheck="false" />
          {/if}
          <span class="figures">{t("add.chosenSize", { chosen: size(chosenBytes), total: size(preview.total_bytes) })}</span>
        </div>
        <FileTree {tree} {matches} key={preview.id} label={t("details.files")} chosen={(f) => chosen.has(f.index)} onchoose={choose} cells="auto 76px">
          {#snippet after(row)}
            {#if row.kind === "file"}
              <span class="there-mark">{existing.includes(row.file.index) ? t("add.existingMark") : ""}</span>
              <span class="figures">{size(row.file.length)}</span>
            {:else}
              {@const there = row.folder.all.filter((f) => existing.includes(f.index)).length}
              <span class="there-mark">{there > 0 ? t("add.existingMark") : ""}</span>
              <span class="figures">{size(row.folder.length)}</span>
            {/if}
          {/snippet}
        </FileTree>
        {#if matches && matches.size === 0}<p class="nothing">{t("tree.nothing")}</p>{/if}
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

<!-- Outside the dialog: its blurred glass would be what the menu is placed against, not
     the window. -->
{#if recentMenu}
  <ContextMenu x={recentMenu.x} y={recentMenu.y} label={t("add.recent")} groups={recentGroups} onclose={() => (recentMenu = null)} />
{/if}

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
  .files-head .figures {
    flex: none;
    white-space: nowrap;
  }
  .find {
    flex: 1;
    min-width: 0;
    max-width: 260px;
    margin-inline-start: auto;
    padding-block: 5px;
    font-weight: 400;
  }
  .figures {
    color: var(--mist);
    text-align: end;
    white-space: nowrap;
  }
  .nothing {
    margin: 12px 0 0;
    color: var(--mist);
  }
  .recent {
    display: inline-flex;
    align-items: center;
    gap: 4px;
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
  .start {
    margin-top: 16px;
  }
  .start + .start {
    margin-top: 8px;
  }
</style>
