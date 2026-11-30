<script lang="ts">
  // The rules that download from feeds by themselves: the list of them on one side, the
  // one chosen on the other, and under it what it would take of what the feeds have now.
  // A rule takes what comes after it is made; what was there already it only shows.
  import { onDestroy, onMount, untrack } from "svelte";
  import { api, inTauri, message, type Category, type FeedRule, type FeedsView, type RuleMatch } from "./api";
  import Combo from "./Combo.svelte";
  import { plural, t } from "./i18n.svelte";
  import Icon from "./Icon.svelte";

  let {
    view,
    categories,
    onchanged,
    ondownload,
    onclose,
  }: {
    view: FeedsView;
    categories: Category[];
    /** Something was saved: the feeds are to be read again. */
    onchanged: () => void;
    /** Add this entry by hand, as the feed's page would. */
    ondownload: (feed: string, id: string) => void;
    onclose: () => void;
  } = $props();

  const blank = (): FeedRule => ({ name: "", on: true, must: "", must_not: "", regex: false, feeds: [], once_per_episode: false, category: null, folder: null, paused: false, made_at: 0, episodes: [] });

  /** The rule being looked at: its name as saved (null for a new one), and what is typed. */
  let was = $state<string | null>(untrack(() => view.rules[0]?.name ?? null));
  let draft = $state<FeedRule>(untrack(() => structuredClone($state.snapshot(view.rules[0]) ?? blank())));
  let error = $state("");
  const saved = $derived(was == null ? null : (view.rules.find((r) => r.name === was) ?? null));
  const dirty = $derived(saved == null ? draft.name.trim() !== "" || draft.must.trim() !== "" : JSON.stringify(strip(draft)) !== JSON.stringify(strip(saved)));
  /** What the engine keeps of a rule itself, which is not compared. */
  function strip(r: FeedRule) {
    const { made_at: _m, episodes: _e, ...rest } = $state.snapshot(r) as FeedRule;
    return rest;
  }

  let every = $state(untrack(() => view.every_minutes));
  let auto = $state(untrack(() => view.auto));

  // What the rule takes, worked out again a moment after the typing stops.
  let matches = $state<RuleMatch[]>([]);
  let matchError = $state("");
  let timer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    const rule = $state.snapshot(draft) as FeedRule;
    clearTimeout(timer);
    timer = setTimeout(async () => {
      try {
        matches = await api.matchRule(rule);
        matchError = "";
      } catch (e) {
        matches = [];
        matchError = message(e);
      }
    }, 250);
  });
  onDestroy(() => clearTimeout(timer));

  const feedName = (url: string) => view.feeds.find((f) => f.url === url)?.name ?? url;
  const allFeeds = $derived(draft.feeds.length === 0);

  /** Keeps what was typed in the rule being left. Says whether the other may be gone to. */
  async function keep(): Promise<boolean> {
    if (!dirty) return true;
    return save();
  }

  async function save(): Promise<boolean> {
    error = "";
    try {
      const rule = { ...($state.snapshot(draft) as FeedRule), name: draft.name.trim(), category: draft.category || null, folder: draft.folder?.trim() || null };
      await api.saveRule(rule, was);
      was = rule.name;
      onchanged();
      return true;
    } catch (e) {
      error = message(e);
      return false;
    }
  }

  async function open(rule: FeedRule | null) {
    if (!(await keep())) return;
    was = rule?.name ?? null;
    draft = rule ? (structuredClone($state.snapshot(rule)) as FeedRule) : blank();
    error = "";
  }

  async function toggle(rule: FeedRule) {
    try {
      await api.saveRule({ ...($state.snapshot(rule) as FeedRule), on: !rule.on }, rule.name);
      if (rule.name === was) draft.on = !rule.on;
      onchanged();
    } catch (e) {
      error = message(e);
    }
  }

  async function remove() {
    if (was == null) {
      draft = blank();
      return;
    }
    try {
      await api.removeRule(was);
      const next = view.rules.find((r) => r.name !== was) ?? null;
      was = next?.name ?? null;
      draft = next ? (structuredClone($state.snapshot(next)) as FeedRule) : blank();
      onchanged();
    } catch (e) {
      error = message(e);
    }
  }

  function chooseFeed(url: string, on: boolean) {
    const now = draft.feeds.length ? draft.feeds : [];
    draft.feeds = on ? [...now, url] : now.filter((f) => f !== url);
  }

  async function chooseFolder() {
    const { open: pick } = await import("@tauri-apps/plugin-dialog");
    const path = await pick({ directory: true, title: t("rules.folderTitle") });
    if (typeof path === "string") draft.folder = path;
  }

  async function setOptions() {
    const minutes = Math.round(Number(every));
    if (!Number.isFinite(minutes) || minutes < 1) {
      every = view.every_minutes;
      return;
    }
    try {
      await api.setFeedOptions(minutes, auto);
      onchanged();
    } catch (e) {
      error = message(e);
    }
  }

  async function close() {
    if (await keep()) onclose();
  }

  let nameField = $state<HTMLInputElement>();
  onMount(() => {
    if (view.rules.length === 0) nameField?.focus();
  });
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && void close()} />

<div class="scrim" role="presentation" onclick={(e) => e.target === e.currentTarget && void close()}>
  <div class="dialog rules" role="dialog" aria-modal="true" aria-labelledby="rules-title">
    <header>
      <h2 id="rules-title">{t("rules.title")}</h2>
      <button class="icon-btn" onclick={close} aria-label={t("common.close")}><Icon name="close" /></button>
    </header>
    <div class="body">
      <aside class="list">
        <ul aria-label={t("rules.title")}>
          {#each view.rules as rule (rule.name)}
            <li class:on={rule.name === was}>
              <input type="checkbox" checked={rule.on} onchange={() => toggle(rule)} aria-label={t("rules.onOf", { name: rule.name })} title={t("rules.on")} />
              <button onclick={() => open(rule)} aria-current={rule.name === was}>{rule.name}</button>
            </li>
          {/each}
          {#if was == null}
            <li class="on"><span class="new-mark"></span><span class="new">{draft.name.trim() || t("rules.new")}</span></li>
          {/if}
        </ul>
        <button class="btn" onclick={() => open(null)} disabled={was == null}><Icon name="plus" size={16} />{t("rules.add")}</button>

        <div class="options">
          <label class="check"><input type="checkbox" bind:checked={auto} onchange={setOptions} /><span>{t("rules.auto")}</span></label>
          <label class="every">
            <span>{t("rules.every")}</span>
            <input class="field figures" type="number" min="1" max="10080" bind:value={every} onchange={setOptions} />
            <span>{t("rules.minutes")}</span>
          </label>
        </div>
      </aside>

      <form
        class="edit"
        onsubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <div class="row">
          <label for="rule-name">{t("rules.name")}</label>
          <input id="rule-name" class="field" bind:value={draft.name} bind:this={nameField} maxlength="64" placeholder={t("rules.namePlaceholder")} />
        </div>
        <div class="row">
          <label for="rule-must">{t("rules.must")}</label>
          <input id="rule-must" class="field" bind:value={draft.must} spellcheck="false" placeholder={draft.regex ? "Expanse\\.S0[5-6]E\\d+.*1080p" : t("rules.mustPlaceholder")} />
        </div>
        <div class="row">
          <label for="rule-not">{t("rules.mustNot")}</label>
          <input id="rule-not" class="field" bind:value={draft.must_not} spellcheck="false" placeholder={draft.regex ? "" : t("rules.mustNotPlaceholder")} />
          <p class="hint">{t(draft.regex ? "rules.regexHint" : "rules.wordsHint")}</p>
        </div>
        <label class="check"><input type="checkbox" bind:checked={draft.regex} /><span>{t("rules.regex")}</span></label>
        <label class="check"><input type="checkbox" bind:checked={draft.once_per_episode} /><span>{t("rules.episodes")}<small>{t("rules.episodesHint")}</small></span></label>

        <fieldset>
          <legend>{t("rules.feeds")}</legend>
          <label class="check"><input type="checkbox" checked={allFeeds} onchange={() => (draft.feeds = allFeeds ? view.feeds.map((f) => f.url) : [])} /><span>{t("rules.allFeeds")}</span></label>
          {#if !allFeeds}
            {#each view.feeds as f (f.url)}
              <label class="check inset"><input type="checkbox" checked={draft.feeds.includes(f.url)} onchange={(e) => chooseFeed(f.url, e.currentTarget.checked)} /><span>{f.name}</span></label>
            {/each}
          {/if}
        </fieldset>

        <div class="row two">
          <div>
            <span class="label">{t("category.of")}</span>
            <Combo label={t("category.of")} choices={[{ value: "", label: t("category.none") }, ...categories.map((c) => ({ value: c.name, label: c.name, meta: c.folder ?? undefined }))]} bind:value={() => draft.category ?? "", (v) => (draft.category = v || null)} />
          </div>
          <div>
            <label class="label" for="rule-folder">{t("rules.folder")}</label>
            <div class="with-button">
              <input id="rule-folder" class="field" bind:value={() => draft.folder ?? "", (v) => (draft.folder = v || null)} placeholder={t("rules.folderAuto")} spellcheck="false" />
              {#if inTauri}<button type="button" class="btn" onclick={chooseFolder}><Icon name="folder" size={16} /></button>{/if}
            </div>
          </div>
        </div>
        <label class="check"><input type="checkbox" bind:checked={draft.paused} /><span>{t("rules.paused")}</span></label>

        <section class="matches" aria-label={t("rules.matches")}>
          <h3>{t("rules.matches")}<span class="figures">{matchError ? "" : plural("rules.matchCount", matches.length)}</span></h3>
          {#if matchError}
            <p class="error">{matchError}</p>
          {:else if matches.length === 0}
            <p class="hint">{t(view.feeds.length === 0 ? "rules.noFeeds" : "rules.noMatches")}</p>
          {:else}
            <ul>
              {#each matches.slice(0, 50) as m (m.feed + "\n" + m.id)}
                <li class:had={m.had}>
                  <span class="name" title={m.title}>{m.title}</span>
                  {#if m.episode}<span class="episode figures" title={m.had ? t("rules.had") : undefined}>{m.episode}</span>{/if}
                  {#if view.feeds.length > 1}<span class="from">{feedName(m.feed)}</span>{/if}
                  <button type="button" class="icon-btn" onclick={() => ondownload(m.feed, m.id)} aria-label={t("feeds.download", { name: m.title })} title={t("feeds.downloadShort")}><Icon name="down" size={16} /></button>
                </li>
              {/each}
            </ul>
            <p class="hint">{t("rules.matchesNote")}</p>
          {/if}
        </section>
        {#if error}<p class="error" role="alert">{error}</p>{/if}
        <!-- Enter in a field saves. -->
        <button type="submit" hidden aria-hidden="true" tabindex="-1"></button>
      </form>
    </div>
    <footer>
      <button class="btn danger" onclick={remove} disabled={was == null && !dirty}>{t(was == null ? "rules.discard" : "rules.remove")}</button>
      <span class="spacer"></span>
      <button class="btn" onclick={close}>{t("common.close")}</button>
      <button class="btn primary" onclick={save} disabled={!dirty}>{t("rules.save")}</button>
    </footer>
  </div>
</div>

<style>
  .rules {
    width: min(920px, 100%);
    max-height: min(820px, 100%);
  }
  .body {
    display: grid;
    grid-template-columns: 230px minmax(0, 1fr);
    gap: 22px;
    min-height: 0;
  }
  /* The rules and what holds for all of them stay in sight while the one chosen is
     scrolled through. */
  .list {
    position: sticky;
    top: 0;
    align-self: start;
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
  }
  .list ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 2px;
  }
  .list li {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 8px;
    min-height: 34px;
    border-radius: var(--r-md);
  }
  .list li.on {
    background: var(--glass-on);
    box-shadow: var(--rim);
  }
  .list li button,
  .list .new {
    flex: 1;
    min-width: 0;
    padding: 7px 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    text-align: start;
  }
  .list .new {
    color: var(--mist);
    font-style: italic;
  }
  .new-mark {
    width: 16px;
    flex: none;
  }
  .list > .btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    align-self: flex-start;
  }
  .options {
    margin-top: 12px;
    padding-top: 14px;
    border-top: 1px solid var(--hairline);
    display: grid;
    gap: 8px;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .every {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .every .field {
    width: 64px;
    padding-block: 4px;
    text-align: end;
  }

  .edit {
    min-width: 0;
  }
  .row {
    margin-bottom: 12px;
  }
  .row label,
  .label,
  legend,
  h3 {
    display: block;
    margin-bottom: 4px;
    color: var(--mist);
    font-size: var(--t-sm);
    font-weight: 400;
  }
  .row .field,
  .with-button .field {
    width: 100%;
  }
  .row.two {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 14px;
    margin-top: 12px;
  }
  .with-button {
    display: flex;
    gap: 8px;
  }
  .with-button .field {
    flex: 1;
    min-width: 0;
  }
  .hint {
    margin: 6px 0 0;
    color: var(--mist-dim);
    font-size: var(--t-xs);
  }
  .check {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    padding: 5px 0;
    cursor: pointer;
  }
  .check.inset {
    margin-inline-start: 26px;
  }
  .check small {
    display: block;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  input[type="checkbox"] {
    accent-color: var(--porcelain);
    width: 16px;
    height: 16px;
    margin-top: 2px;
    flex: none;
  }
  .list li input[type="checkbox"] {
    margin-top: 0;
  }
  fieldset {
    margin: 10px 0 0;
    padding: 0;
    border: 0;
  }

  .matches {
    margin-top: 16px;
    padding-top: 12px;
    border-top: 1px solid var(--hairline);
  }
  h3 {
    display: flex;
    justify-content: space-between;
  }
  .matches ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .matches li {
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: 32px;
    border-bottom: 1px solid var(--hairline);
    font-size: var(--t-sm);
  }
  .matches .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .episode {
    flex: none;
    color: var(--brass);
  }
  .from {
    flex: none;
    max-width: 140px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--mist);
  }
  /* An episode it has had: it would be passed by. */
  li.had .name,
  li.had .episode {
    color: var(--mist-dim);
    text-decoration: line-through;
  }
  .error {
    margin: 10px 0 0;
    color: var(--alarm);
    overflow-wrap: anywhere;
  }
  .spacer {
    flex: 1;
  }

  @media (max-width: 720px) {
    .body {
      grid-template-columns: 1fr;
    }
    .list {
      position: static;
    }
    .row.two {
      grid-template-columns: 1fr;
    }
  }
</style>
