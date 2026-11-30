<script lang="ts">
  // A feed of torrents, or all of them together, where the list of torrents is: what came,
  // newest first, each to be added with the add dialog. A mark at each entry's start says
  // whether it is new (the colour of what is coming), looked at, or added (the colour of
  // what is had), as the piece map does for pieces.
  import type { Feed, FeedItem, FeedsView } from "./api";
  import { ago, size } from "./format";
  import { plural, t } from "./i18n.svelte";
  import Icon from "./Icon.svelte";
  import { Rows } from "./rows.svelte";

  let {
    view,
    url,
    query = "",
    ondownload,
    onread,
    onrefresh,
    onrules,
    onfeedmenu,
    onitemmenu,
  }: {
    view: FeedsView;
    /** The feed shown; null for all of them. */
    url: string | null;
    /** What the toolbar's search narrows the entries to. */
    query?: string;
    ondownload: (feed: Feed, item: FeedItem) => void;
    /** These entries were looked at; none: all of the feed's (all feeds', url null). */
    onread: (url: string | null, ids: string[]) => void;
    onrefresh: (url: string | null) => void;
    onrules: () => void;
    onfeedmenu: (e: MouseEvent, feed: Feed) => void;
    onitemmenu: (e: MouseEvent, feed: Feed, item: FeedItem) => void;
  } = $props();

  const feed = $derived(url == null ? null : (view.feeds.find((f) => f.url === url) ?? null));
  const shown = $derived(feed ? [feed] : url == null ? view.feeds : []);
  // A feed not yet in the list is one being added, and asked for the first time.
  const checking = $derived((url != null && feed == null) || shown.some((f) => view.checking.includes(f.url)));

  /** The entries with the feed each is of, newest first, narrowed by what was searched for. */
  const entries = $derived.by(() => {
    const words = query.toLocaleLowerCase().split(/\s+/).filter(Boolean);
    const all = shown.flatMap((f) => f.items.map((item) => ({ feed: f, item })));
    const when = (i: FeedItem) => i.published ?? i.seen_at;
    if (!feed) all.sort((a, b) => when(b.item) - when(a.item));
    return words.length ? all.filter(({ item }) => words.every((w) => item.title.toLocaleLowerCase().includes(w))) : all;
  });
  // Only the entries in sight are drawn: all feeds together may have thousands.
  const sight = new Rows(() => entries.length, 44);
  const drawn = $derived(entries.slice(sight.start, sight.end));
  const unread = $derived(shown.reduce((n, f) => n + f.items.filter((i) => !i.read).length, 0));
  const ruleCount = $derived(view.rules.length);
</script>

<section class="feed" aria-label={feed?.name ?? url ?? t("feeds.all")}>
  <header>
    <div class="title">
      <h1>
        <span class="text">{feed?.name ?? url ?? t("feeds.all")}</span>
        {#if unread > 0}<span class="unread figures">{plural("feeds.unread", unread)}</span>{/if}
      </h1>
      <p class="where">
        {#if checking}
          <span class="pulse"></span>{t("feeds.checking")}
        {:else if feed}
          <span class="url" title={feed.url}>{feed.url}</span>
          {#if feed.checked_at != null}<span>{t("feeds.checked", { when: ago(feed.checked_at) })}</span>{/if}
        {:else}
          <span>{plural("feeds.count", view.feeds.length)}</span>
        {/if}
      </p>
      {#if feed?.error}<p class="error" role="alert">{feed.error}</p>{/if}
    </div>
    <div class="actions">
      <button class="icon-btn" onclick={() => onrefresh(url)} disabled={checking} aria-label={t("feeds.refresh")} title={t("feeds.refresh")}><Icon name="again" /></button>
      <button class="icon-btn" onclick={() => onread(url, [])} disabled={unread === 0} aria-label={t("feeds.readAll")} title={t("feeds.readAll")}><Icon name="check" /></button>
      {#if feed}
        <button class="icon-btn" onclick={(e) => onfeedmenu(e, feed!)} aria-label={t("feeds.more", { name: feed.name })} title={t("feeds.more", { name: feed.name })}><Icon name="more" /></button>
      {/if}
      <button class="btn" onclick={onrules}>{t("rules.open")}{#if ruleCount > 0}<span class="figures dim">{ruleCount}</span>{/if}</button>
    </div>
  </header>

  {#if entries.length > 0}
    <ul class="items" class:all={!feed} {@attach sight.attach}>
      <li class="space" data-space style:height="{sight.before}px" aria-hidden="true"></li>
      {#each drawn as { feed: f, item }, i (f.url + "\n" + item.id)}
        <li data-row aria-setsize={entries.length} aria-posinset={sight.start + i + 1} class:read={item.read}>
          <!-- A press on an entry is a look at it; a double one adds it. -->
          <button
            class="entry"
            onclick={() => !item.read && onread(f.url, [item.id])}
            ondblclick={() => item.torrent && ondownload(f, item)}
            oncontextmenu={(e) => onitemmenu(e, f, item)}
            title={item.title}
          >
            <span class="mark" class:new={!item.read && !item.added} class:added={item.added} title={t(item.added ? "feeds.isAdded" : item.read ? "feeds.isRead" : "feeds.isNew")}></span>
            <span class="name">{item.title}</span>
            {#if !feed}<span class="of">{f.name}</span>{/if}
            <span class="figures size">{item.size != null ? size(item.size) : ""}</span>
            <span class="figures when">{ago(item.published ?? item.seen_at)}</span>
          </button>
          {#if item.added}
            <span class="taken" title={t("feeds.isAdded")}><Icon name="check" size={16} /></span>
          {:else}
            <button class="icon-btn get" disabled={!item.torrent} onclick={() => ondownload(f, item)} aria-label={t("feeds.download", { name: item.title })} title={item.torrent ? t("feeds.downloadShort") : t("feeds.nothing")}><Icon name="down" size={18} /></button>
          {/if}
        </li>
      {/each}
      <li class="space" style:height="{sight.after}px" aria-hidden="true"></li>
    </ul>
  {:else}
    <div class="empty">
      {#if query.trim()}
        <p>{t("feeds.noMatch")}</p>
      {:else if feed?.error}
        <p>{t("feeds.emptyError")}</p>
      {:else if view.feeds.length === 0}
        <p>{t("feeds.none")}</p>
      {:else}
        <p>{t(checking ? "feeds.checking" : "feeds.empty")}</p>
      {/if}
    </div>
  {/if}
</section>

<style>
  .feed {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-height: 0;
    padding-top: var(--bar);
  }
  header {
    position: relative;
    z-index: 2;
    display: flex;
    align-items: flex-start;
    gap: 16px;
    padding: 10px var(--gutter) 14px;
  }
  .title {
    flex: 1;
    min-width: 0;
  }
  h1 {
    display: flex;
    align-items: baseline;
    gap: 12px;
    margin: 0;
    font-size: var(--t-lg);
    font-weight: 600;
  }
  h1 .text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .unread {
    flex: none;
    color: var(--brass);
    font-size: var(--t-sm);
    font-weight: 500;
  }
  .where {
    display: flex;
    align-items: center;
    gap: 14px;
    margin: 4px 0 0;
    color: var(--mist);
    font-size: var(--t-sm);
    min-width: 0;
  }
  .where > span {
    flex: none;
  }
  .where .url {
    flex: 0 1 auto;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--mist-dim);
    user-select: text;
    -webkit-user-select: text;
  }
  .error {
    margin: 6px 0 0;
    color: var(--alarm);
    font-size: var(--t-sm);
    overflow-wrap: anywhere;
  }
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
  .actions {
    display: flex;
    align-items: center;
    gap: 4px;
    flex: none;
  }
  .actions .btn {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    margin-inline-start: 8px;
  }
  .dim {
    color: var(--mist);
  }

  .items {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    list-style: none;
    margin: 0;
    padding: 0 0 var(--inset);
  }
  li {
    display: flex;
    align-items: center;
    margin: 0 var(--inset) 2px;
    border-radius: var(--r-md);
  }
  li.space {
    display: block;
    margin: 0;
  }
  li.space:hover {
    background: none;
  }
  li:hover {
    background: var(--glass);
  }
  .entry {
    flex: 1;
    min-width: 0;
    display: grid;
    grid-template-columns: 10px minmax(0, 1fr) 84px 110px;
    align-items: center;
    gap: 14px;
    height: 42px;
    padding: 0 6px 0 calc(var(--gutter) - var(--inset));
    text-align: start;
    cursor: default;
  }
  .all .entry {
    grid-template-columns: 10px minmax(0, 1fr) minmax(0, 180px) 84px 110px;
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  li:not(.read) .name {
    font-weight: 500;
  }
  .of {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .size,
  .when {
    color: var(--mist);
    text-align: end;
    white-space: nowrap;
  }
  /* One cell of the piece map: hollow when looked at, the colour of what is coming when
     new, the colour of what is had once added. */
  .mark {
    width: 10px;
    height: 10px;
    border-radius: 2px;
    box-shadow: inset 0 0 0 1.5px var(--mist-dim);
  }
  .mark.new {
    background: var(--brass);
    box-shadow: none;
  }
  .mark.added {
    background: var(--patina);
    box-shadow: none;
  }
  .get,
  .taken {
    flex: none;
    width: 36px;
    margin-inline-end: calc(var(--gutter) - var(--inset) - 8px);
  }
  .taken {
    display: grid;
    place-items: center;
    color: var(--patina);
  }
  .empty {
    flex: 1;
    display: grid;
    place-items: start center;
    padding-top: 12vh;
    color: var(--mist);
  }

  @media (max-width: 720px) {
    .feed {
      padding-top: 0;
    }
    header {
      padding-inline: 14px;
    }
    .where .url {
      display: none;
    }
    .entry,
    .all .entry {
      grid-template-columns: 10px minmax(0, 1fr) auto;
      padding-inline-start: 12px;
    }
    .size,
    .of {
      display: none;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .pulse {
      animation: none;
    }
  }
</style>
