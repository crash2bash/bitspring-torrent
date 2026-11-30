<script lang="ts">
  // Making a torrent of a file or a folder: say what of, with what in it, and where the
  // .torrent file goes. Every byte is read and hashed, which takes as long as the disk
  // does: how far that has got is shown, and it can be called off.
  import { onDestroy } from "svelte";
  import { api, inTauri, message, type CreatedTorrent, type CreateProgress, type SourceMeasure } from "./api";
  import Combo from "./Combo.svelte";
  import { percent, size } from "./format";
  import Icon from "./Icon.svelte";
  import { plural, t } from "./i18n.svelte";

  let { onclose, oncreated }: { onclose: () => void; oncreated: (made: CreatedTorrent) => void } = $props();

  const KIB = 1024;
  /** The piece lengths there are to choose from: powers of two, 32 KiB to 16 MiB. */
  const LENGTHS = Array.from({ length: 10 }, (_, i) => 32 * KIB * 2 ** i);

  let path = $state("");
  let measured = $state<SourceMeasure | null>(null);
  let pieceLength = $state("auto");
  let trackers = $state("");
  let webSeeds = $state("");
  let comment = $state("");
  let isPrivate = $state(false);
  let source = $state("");
  let seed = $state(true);
  let error = $state("");
  let progress = $state<CreateProgress | null>(null);
  let making = $state(false);
  let watch: ReturnType<typeof setInterval> | undefined;
  onDestroy(() => clearInterval(watch));

  const length = $derived(pieceLength === "auto" ? (measured?.piece_length ?? 0) : Number(pieceLength));
  const pieces = $derived(measured && length > 0 ? Math.ceil(measured.total_bytes / length) : 0);

  /** Looks at what is at the path: its name, its size, how many files. */
  async function measure(at: string) {
    path = at;
    measured = null;
    error = "";
    if (!at.trim()) return;
    try {
      measured = await api.measureSource(at.trim());
    } catch (e) {
      error = message(e);
    }
  }

  async function choose(directory: boolean) {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const chosen = await open({ directory, multiple: false, title: t(directory ? "create.chooseFolder" : "create.chooseFile") });
    if (typeof chosen === "string") await measure(chosen);
  }

  async function create() {
    if (!measured || making) return;
    error = "";
    let saveTo: string | null = null;
    if (inTauri) {
      const { save } = await import("@tauri-apps/plugin-dialog");
      saveTo = await save({ title: t("create.saveTitle"), defaultPath: `${measured.name}.torrent`, filters: [{ name: t("add.torrentFiles"), extensions: ["torrent"] }] });
      // Nowhere to write it and nothing to seed: nothing would come of the reading.
      if (saveTo == null && !seed) return;
    }
    making = true;
    progress = { hashed_bytes: 0, total_bytes: measured.total_bytes };
    watch = setInterval(async () => (progress = (await api.creating().catch(() => null)) ?? progress), 300);
    try {
      const made = await api.createTorrent({
        path: path.trim(),
        piece_length: pieceLength === "auto" ? null : Number(pieceLength),
        private: isPrivate,
        trackers: [trackers],
        web_seeds: [webSeeds],
        comment: comment.trim() || null,
        source: isPrivate && source.trim() ? source.trim() : null,
        save_to: saveTo,
        seed,
      });
      oncreated(made);
    } catch (e) {
      error = message(e);
    } finally {
      clearInterval(watch);
      making = false;
      progress = null;
    }
  }

  function close() {
    if (making) void api.cancelCreate();
    onclose();
  }
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && close()} />

<div class="scrim" role="presentation" onclick={(e) => e.target === e.currentTarget && close()}>
  <div class="dialog create" role="dialog" aria-modal="true" aria-labelledby="create-title">
    <header>
      <h2 id="create-title">{t("create.title")}</h2>
      <button type="button" class="icon-btn" onclick={close} aria-label={t("common.close")}><Icon name="close" /></button>
    </header>
    <div class="body">
      <div class="row">
        <label for="create-path">{t("create.of")}</label>
        <div class="with-button">
          <input id="create-path" class="field" value={path} onchange={(e) => measure(e.currentTarget.value)} placeholder={t("create.pathHint")} spellcheck="false" disabled={making} />
          {#if inTauri}
            <button type="button" class="btn" onclick={() => choose(false)} disabled={making}>{t("create.file")}</button>
            <button type="button" class="btn" onclick={() => choose(true)} disabled={making}><Icon name="folder" size={16} />{t("create.folder")}</button>
          {/if}
        </div>
        {#if measured}
          <p class="note">{t("create.measured", { name: measured.name, size: size(measured.total_bytes) })}, {plural("create.files", measured.files)}</p>
        {/if}
      </div>

      <div class="row two">
        <div>
          <label for="create-piece">{t("create.piece")}</label>
          <Combo
            bind:value={pieceLength}
            label={t("create.piece")}
            choices={[{ value: "auto", label: t("create.pieceAuto"), meta: measured ? size(measured.piece_length) : undefined }, ...LENGTHS.map((l) => ({ value: String(l), label: size(l) }))]}
          />
        </div>
        <p class="note beside">{pieces > 0 ? plural("create.pieces", pieces) : ""}</p>
      </div>

      <div class="row">
        <label for="create-trackers">{t("create.trackers")}</label>
        <textarea id="create-trackers" class="field" rows="3" bind:value={trackers} placeholder={t("create.trackersHint")} spellcheck="false" autocapitalize="off" disabled={making}></textarea>
      </div>
      <div class="row">
        <label for="create-seeds">{t("create.webSeeds")}</label>
        <textarea id="create-seeds" class="field" rows="2" bind:value={webSeeds} placeholder={t("webseeds.addLabel")} spellcheck="false" autocapitalize="off" disabled={making}></textarea>
      </div>
      <div class="row">
        <label for="create-comment">{t("create.comment")}</label>
        <input id="create-comment" class="field" bind:value={comment} disabled={making} />
      </div>

      <label class="check"><input type="checkbox" bind:checked={isPrivate} disabled={making} /><span>{t("create.private")}<small>{t("create.privateHint")}</small></span></label>
      {#if isPrivate}
        <div class="row inset">
          <label for="create-source">{t("create.source")}</label>
          <input id="create-source" class="field" bind:value={source} placeholder={t("create.sourceHint")} spellcheck="false" disabled={making} />
        </div>
      {/if}
      <label class="check"><input type="checkbox" bind:checked={seed} disabled={making} /><span>{t("create.seed")}<small>{t("create.seedHint")}</small></span></label>

      {#if progress}
        {@const done = progress.total_bytes > 0 ? progress.hashed_bytes / progress.total_bytes : 0}
        <div class="reading" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow={Math.floor(done * 100)} aria-label={t("create.reading", { percent: percent(progress.hashed_bytes, progress.total_bytes), done: size(progress.hashed_bytes), total: size(progress.total_bytes) })}>
          <div class="bar"><i style:width="{(done * 100).toFixed(1)}%"></i></div>
          <span class="figures">{t("create.reading", { percent: percent(progress.hashed_bytes, progress.total_bytes), done: size(progress.hashed_bytes), total: size(progress.total_bytes) })}</span>
        </div>
      {/if}
      {#if error}<p class="error" role="alert">{error}</p>{/if}
    </div>
    <footer>
      <button type="button" class="btn" onclick={close}>{t("common.cancel")}</button>
      <button type="button" class="btn primary" onclick={create} disabled={!measured || making}>{t(inTauri ? "create.doSave" : "create.do")}</button>
    </footer>
  </div>
</div>

<style>
  .create {
    width: min(620px, 100%);
    max-height: min(760px, 100%);
  }
  .row {
    margin-bottom: 12px;
  }
  .row.two {
    display: grid;
    grid-template-columns: minmax(0, 240px) 1fr;
    align-items: end;
    gap: 14px;
  }
  .row.inset {
    margin-inline-start: 26px;
  }
  .row label {
    display: block;
    margin-bottom: 4px;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .with-button {
    display: flex;
    gap: 8px;
  }
  .with-button .field {
    flex: 1;
    min-width: 0;
  }
  .with-button .btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    white-space: nowrap;
  }
  textarea.field {
    width: 100%;
    resize: vertical;
    font: inherit;
  }
  .note {
    margin: 6px 0 0;
    color: var(--mist);
    font-size: var(--t-sm);
    overflow-wrap: anywhere;
  }
  .note.beside {
    margin: 0 0 7px;
  }
  .check {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    padding: 6px 0;
    cursor: pointer;
  }
  .check input {
    accent-color: var(--porcelain);
    width: 16px;
    height: 16px;
    margin-top: 3px;
    flex: none;
  }
  .check small {
    display: block;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  /* How far the reading has got: one line, lit from its start in the colour of data given. */
  .reading {
    display: grid;
    gap: 6px;
    margin-top: 12px;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .bar {
    height: 6px;
    border-radius: 3px;
    background: var(--well);
    overflow: hidden;
  }
  .bar i {
    display: block;
    height: 100%;
    background: var(--patina);
    transition: width 0.3s linear;
  }
  .error {
    margin: 12px 0 0;
    color: var(--alarm);
  }
</style>
