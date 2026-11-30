<script lang="ts">
  // Where a phone's folder is chosen: Android's own picker gives a document tree (a
  // content:// address), which the engine cannot write files under, and the dialog
  // plugin has none at all on a phone. The places an app may make files in are few, and
  // known: the phone's Downloads and Documents, and the app's own folder. One is chosen,
  // and a folder inside it named, if wanted.
  import { onMount } from "svelte";
  import { api, message, type Place } from "./api";
  import { t } from "./i18n.svelte";

  let {
    title,
    current = null,
    ondone,
  }: {
    title: string;
    /** The folder chosen now, if any: its place is chosen at first, and what is inside it. */
    current?: string | null;
    ondone: (folder: string | null) => void;
  } = $props();

  let places = $state<Place[]>([]);
  let place = $state<string | null>(null);
  let inside = $state("");
  let error = $state("");

  onMount(async () => {
    try {
      places = await api.folderPlaces();
    } catch (e) {
      error = message(e);
    }
    // The current folder, taken apart into its place and what is under it.
    const within = current ? places.filter((p) => current === p.path || current.startsWith(p.path + "/")).sort((a, b) => b.path.length - a.path.length)[0] : undefined;
    place = within?.path ?? places[0]?.path ?? null;
    inside = within && current ? current.slice(within.path.length).replace(/^\/+/, "") : "";
  });

  /** A folder inside: names between slashes, none of them empty or a way up. */
  const parts = $derived(inside.split("/").map((p) => p.trim()).filter(Boolean));
  const fine = $derived(parts.every((p) => p !== "." && p !== ".." && !/[\\:*?"<>|]/.test(p)));
  const chosen = $derived(place == null ? null : [place, ...parts].join("/"));

  // Before the dialog it was opened from hears it: Escape (and a phone's Back) closes this
  // one alone.
  function onkeydown(e: KeyboardEvent) {
    if (e.key !== "Escape") return;
    e.stopImmediatePropagation();
    ondone(null);
  }
</script>

<svelte:window onkeydowncapture={onkeydown} />

<div class="scrim" role="presentation" onclick={(e) => e.target === e.currentTarget && ondone(null)}>
  <div class="dialog chooser" role="dialog" aria-modal="true" aria-labelledby="chooser-title">
    <header><h2 id="chooser-title">{title}</h2></header>
    <div class="body">
      <div class="places" role="radiogroup" aria-label={t("folders.place")}>
        {#each places as p (p.path)}
          <label class="place" class:on={place === p.path}>
            <input type="radio" name="place" value={p.path} bind:group={place} />
            <span class="what">
              <span class="name">{t(`folders.${p.kind}`)}</span>
              <span class="path">{p.path}</span>
            </span>
          </label>
        {/each}
      </div>
      <label class="inside">
        <span>{t("folders.inside")}</span>
        <input class="field" bind:value={inside} placeholder={t("folders.insideHint")} autocapitalize="off" spellcheck="false" />
      </label>
      {#if !fine}<p class="error" role="alert">{t("folders.badName")}</p>{/if}
      {#if error}<p class="error" role="alert">{error}</p>{/if}
      {#if chosen && fine}<p class="result">{chosen}</p>{/if}
    </div>
    <footer>
      <button class="btn" onclick={() => ondone(null)}>{t("common.cancel")}</button>
      <button class="btn primary" disabled={!chosen || !fine} onclick={() => ondone(chosen)}>{t("folders.choose")}</button>
    </footer>
  </div>
</div>

<style>
  .chooser {
    width: min(100%, 460px);
  }
  .places {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .place {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 12px;
    border-radius: var(--r-md);
    background: var(--glass);
    cursor: pointer;
  }
  .place.on {
    background: var(--glass-on);
    box-shadow: var(--rim);
  }
  .place input {
    accent-color: var(--porcelain);
    flex: none;
  }
  .what {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .path {
    color: var(--mist);
    font-size: var(--t-xs);
    overflow-wrap: anywhere;
  }
  .inside {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-top: 16px;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .result {
    margin: 12px 0 0;
    color: var(--mist-dim);
    font-size: var(--t-xs);
    overflow-wrap: anywhere;
  }
  .error {
    margin: 10px 0 0;
    color: var(--alarm);
    font-size: var(--t-sm);
  }
</style>
