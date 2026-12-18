<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { api, hasEverything, inTauri, message, type Category, type Feed, type FeedItem, type FeedsView, type Priority, type SessionSummary, type Snapshot, type Source, type TorrentDetails, type TorrentSummary } from "$lib/api";
  import { eta, percent, rate, size, speed, speedWording } from "$lib/format";
  import { i18n, plural, t } from "$lib/i18n.svelte";
  import { switchTime } from "$lib/schedule";
  import { FILTERS, isRunning, matches, sorted, tone, type Filter, type SortKey } from "$lib/state";
  import { columns, NAME_LEAST, type Sized } from "$lib/columns.svelte";
  import { Rows } from "$lib/rows.svelte";
  import { chooseFolder } from "$lib/folders";
  import AddDialog from "$lib/AddDialog.svelte";
  import CreateDialog from "$lib/CreateDialog.svelte";
  import ContextMenu, { type MenuGroup, type MenuItem } from "$lib/ContextMenu.svelte";
  import Details, { type Tab } from "$lib/Details.svelte";
  import FeedView from "$lib/FeedView.svelte";
  import RulesDialog from "$lib/RulesDialog.svelte";
  import Icon from "$lib/Icon.svelte";
  import PieceMap from "$lib/PieceMap.svelte";
  import { CELLS } from "$lib/PrioritySwitch.svelte";
  import SettingsDialog from "$lib/SettingsDialog.svelte";
  import SpeedScale from "$lib/SpeedScale.svelte";

  const ua = typeof navigator !== "undefined" ? navigator.userAgent : "";
  const mobile = /Android|iPhone|iPad/.test(ua);

  // What the engine says comes whole each time and is never changed here: held as it is,
  // without a proxy over each of thousands of torrents and their fields.
  let snap = $state.raw<Snapshot | null>(null);
  let engineError = $state("");
  let filter = $state<Filter>("all");
  let query = $state("");
  let sortKey = $state<SortKey>("order");
  let sortDescending = $state(true);
  let selected = $state<Set<string>>(new Set());
  /** Where a shift-click range starts. */
  let anchor: string | null = null;
  /** The torrent open in the details panel. */
  let focus = $state<string | null>(null);
  let details = $state.raw<TorrentDetails | null>(null);
  let detailsTab = $state<Tab>("overview");
  /** The menu a right click opened, and where. */
  let menu = $state<{ x: number; y: number; label: string; groups: MenuGroup[] } | null>(null);
  /** Torrents waiting for the add dialog: `null` is the dialog opened empty. */
  let addQueue = $state<{ id: number; source: Source | null }[]>([]);
  let nextAddId = 0;
  /** Lines torrents up for the add dialog, behind whatever it is showing: a dialog a person
   *  is in the middle of is not taken from under them. */
  function queueAdd(...sources: (Source | null)[]) {
    addQueue = [...addQueue, ...sources.map((source) => ({ id: nextAddId++, source }))];
  }
  let settingsOpen = $state(false);

  /** The feeds of torrents, read now and then; and the one shown where the list is
      (`feed` null for all of them), when one is. */
  let feeds = $state.raw<FeedsView | null>(null);
  let showing = $state<{ feed: string | null } | null>(null);
  let rulesOpen = $state(false);
  /** A feed's address being typed in the side panel, or a feed being given a name. */
  let addingFeed = $state<string | null>(null);
  let renamingFeed = $state<{ url: string; name: string } | null>(null);
  /** Entries handed to the add dialog, by the dialog's place in the line: marked added
      when they are. */
  const fromFeeds = new Map<number, { feed: string; id: string }>();
  let feedsRead = 0;
  let feedsTick = 0;
  async function loadFeeds() {
    try {
      feeds = await api.feeds();
    } catch {
      // Without them the torrents are still all there.
    }
  }
  const unreadOf = (f: Feed) => f.items.filter((i) => !i.read).length;
  /** The feed being added: shown while it is asked for the first time, though not yet in
      the list as last read. */
  let pendingFeed = $state<string | null>(null);
  // A feed that is no more is not shown.
  $effect(() => {
    if (showing?.feed != null && showing.feed !== pendingFeed && feeds && !feeds.feeds.some((f) => f.url === showing!.feed)) showing = null;
  });
  /** Puts the keys in a field that has just come up for typing into. After the click that
      brought it: a button that was pressed takes the focus back otherwise. */
  function focusSoon(field: HTMLInputElement) {
    const timer = setTimeout(() => field.focus());
    return { destroy: () => clearTimeout(timer) };
  }

  /** Back to the torrents, narrowed as the side panel says. */
  function showTorrents() {
    showing = null;
  }

  async function addFeed(e: SubmitEvent) {
    e.preventDefault();
    const url = addingFeed?.trim() ?? "";
    addingFeed = null;
    if (!url) return;
    pendingFeed = url;
    showing = { feed: url };
    const adding = api.addFeed(url);
    // It is asked at once, which takes as long as the server does: shown meanwhile.
    setTimeout(() => void loadFeeds(), 150);
    try {
      await adding;
    } catch (err) {
      say(message(err));
      showing = null;
    }
    await loadFeeds();
    pendingFeed = null;
  }

  async function renameFeed(e: SubmitEvent) {
    e.preventDefault();
    const r = renamingFeed;
    renamingFeed = null;
    if (r) await feedRun(() => api.renameFeed(r.url, r.name.trim() || null));
  }

  /** Runs something about feeds, says what went wrong, and reads them again. */
  async function feedRun(action: () => Promise<unknown>) {
    try {
      await action();
    } catch (e) {
      say(message(e));
    }
    await loadFeeds();
  }

  function downloadEntry(feed: string, item: FeedItem) {
    if (!item.torrent) return;
    fromFeeds.set(nextAddId, { feed, id: item.id });
    queueAdd({ kind: "link", value: item.torrent });
    if (!item.read) void feedRun(() => api.markRead(feed, [item.id]));
  }

  /** What can be done with a feed. */
  function feedMenu(e: MouseEvent, f: Feed) {
    e.preventDefault();
    e.stopPropagation();
    const items: MenuItem[] = [
      { label: t("feeds.refresh"), icon: "again", onpick: () => void feedRun(() => api.refreshFeeds(f.url)) },
      { label: t("feeds.readAll"), icon: "check", disabled: unreadOf(f) === 0, onpick: () => void feedRun(() => api.markRead(f.url, [])) },
      { label: t("feeds.rename"), onpick: () => (renamingFeed = { url: f.url, name: f.name }) },
    ];
    if (f.named) items.push({ label: t("feeds.ownName"), onpick: () => void feedRun(() => api.renameFeed(f.url, null)) });
    items.push({ label: t("feeds.copyAddress"), icon: "copy", onpick: () => void copy(f.url) });
    menu = {
      ...menuAt(e),
      label: f.name,
      groups: [{ items }, { items: [{ label: t("feeds.remove"), icon: "trash", danger: true, onpick: () => void feedRun(() => api.removeFeed(f.url)) }] }],
    };
  }

  /** What can be done with an entry of a feed. */
  function entryMenu(e: MouseEvent, f: Feed, item: FeedItem) {
    e.preventDefault();
    e.stopPropagation();
    const items: MenuItem[] = [{ label: t("feeds.downloadShort"), icon: "down", disabled: !item.torrent, onpick: () => downloadEntry(f.url, item) }];
    if (item.torrent) items.push({ label: t(item.torrent.startsWith("magnet:") ? "feeds.copyMagnet" : "feeds.copyLink"), icon: "copy", onpick: () => void copy(item.torrent!) });
    // Only a web page: the feed says what the address is, and a browser is what opens it.
    if (item.page && /^https?:\/\//i.test(item.page) && inTauri) {
      items.push({
        label: t("feeds.openPage"),
        onpick: async () => {
          const { openUrl } = await import("@tauri-apps/plugin-opener");
          await openUrl(item.page!).catch((err) => say(message(err)));
        },
      });
    }
    if (!item.read) items.push({ label: t("feeds.markRead"), icon: "check", onpick: () => void feedRun(() => api.markRead(f.url, [item.id])) });
    menu = { ...menuAt(e), label: item.title, groups: [{ items }] };
  }
  let createOpen = $state(false);
  /** The limits for all torrents, set from the status bar without opening the settings. */
  let limitsOpen = $state(false);
  let removing = $state<string[] | null>(null);
  let toast = $state("");
  let dropping = $state(false);
  let toastTimer: ReturnType<typeof setTimeout> | undefined;

  const torrents = $derived(snap?.torrents ?? []);
  const counts = $derived(Object.fromEntries(FILTERS.map((f) => [f, torrents.filter((x) => matches(x, f)).length])) as Record<Filter, number>);
  const visible = $derived.by(() => {
    const q = query.trim().toLocaleLowerCase();
    const list = torrents.filter((x) => matches(x, filter) && (!category || x.category === category) && (!tag || x.tags.includes(tag)) && (!q || x.name.toLocaleLowerCase().includes(q)));
    return sorted(list, sortKey, sortDescending, i18n.locale);
  });
  const chosen = $derived(torrents.filter((x) => selected.has(x.id)));
  /** The rows of the list that are drawn: those in sight (rows.svelte.ts). */
  const rows = new Rows(() => visible.length, 44);
  const drawn = $derived(visible.slice(rows.start, rows.end));

  /** The category and the tag the list is narrowed to, besides the state. */
  let category = $state<string | null>(null);
  let tag = $state<string | null>(null);
  const categories = $derived(snap?.categories ?? []);
  /** A tag is there for as long as a torrent has it. */
  const tags = $derived([...new Set(torrents.flatMap((x) => x.tags))].sort((a, b) => a.localeCompare(b, i18n.locale)));
  // One that is no more narrows nothing.
  $effect(() => {
    if (category != null && !categories.some((c) => c.name === category)) category = null;
  });
  $effect(() => {
    if (tag != null && !tags.includes(tag)) tag = null;
  });

  /** A category being named in the side panel: a new one (for the torrents it is then given
      to, if any), or one that is getting another name. */
  let naming = $state<{ old: string | null; name: string; ids: string[] } | null>(null);
  async function nameCategory(e: SubmitEvent) {
    e.preventDefault();
    const n = naming;
    naming = null;
    const name = n?.name.trim();
    if (!n || !name || name === n.old) return;
    await run(async () => {
      if (n.old != null) await api.renameCategory(n.old, name);
      else if (n.ids.length > 0) await api.setCategory(n.ids, name);
      // (One of that name keeps its folder.)
      else await api.saveCategory(name, categories.find((c) => c.name === name)?.folder ?? null);
    });
  }

  async function categoryFolder(c: Category) {
    const folder = await chooseFolder(t("category.folderTitle", { name: c.name }), c.folder);
    if (folder) await run(() => api.saveCategory(c.name, folder));
  }

  /** What can be done with a category. */
  function categoryMenu(e: MouseEvent, c: Category) {
    e.preventDefault();
    e.stopPropagation();
    const items: MenuItem[] = [{ label: t("category.rename"), onpick: () => (naming = { old: c.name, name: c.name, ids: [] }) }];
    if (inTauri) items.push({ label: t("category.folder"), icon: "folder", onpick: () => void categoryFolder(c) });
    if (c.folder) items.push({ label: t("category.noFolder"), onpick: () => void run(() => api.saveCategory(c.name, null)) });
    menu = {
      ...menuAt(e),
      label: c.name,
      groups: [
        { title: c.folder ?? undefined, items },
        { items: [{ label: t("category.remove"), icon: "trash", danger: true, onpick: () => void run(() => api.removeCategory(c.name)) }] },
      ],
    };
  }
  const dialogOpen = $derived(addQueue.length > 0 || settingsOpen || createOpen || rulesOpen || removing != null || menu != null);

  /** `sized`: the column whose width the grip at this head's start changes. */
  const COLUMNS: { key: SortKey; label: string; numeric?: boolean; sized?: Sized }[] = [
    { key: "name", label: "col.name" },
    { key: "size", label: "col.size", numeric: true, sized: "size" },
    { key: "progress", label: "col.progress", sized: "map" },
    { key: "down", label: "col.down", numeric: true, sized: "down" },
    { key: "up", label: "col.up", numeric: true, sized: "up" },
    { key: "eta", label: "col.eta", numeric: true, sized: "eta" },
    { key: "peers", label: "col.peers", numeric: true, sized: "peers" },
  ];

  // Column widths. The name is first and takes what the others leave, and the list ends at
  // the window's edge: so a column is sized by its starting edge, which then follows the
  // pointer, and the name gives or takes the difference.
  let head = $state<HTMLElement>();
  /** "Downloaded" heads the map and the percent beside it: the map is what is sized. */
  const PERCENT_AND_GAP = 44 + 12;

  function widthNow(column: Sized): number {
    const cell = head?.querySelector<HTMLElement>(`[data-sized="${column}"]`);
    const w = cell?.getBoundingClientRect().width ?? 0;
    return column === "map" ? w - PERCENT_AND_GAP : w;
  }
  /** How much wider a column may get before the name is down to its least. */
  function spare(): number {
    const name = head?.querySelector<HTMLElement>(".c-name");
    return Math.max(0, (name?.getBoundingClientRect().width ?? NAME_LEAST) - NAME_LEAST);
  }

  function dragColumn(e: PointerEvent, column: Sized) {
    if (e.button !== 0) return;
    e.preventDefault();
    const grip = e.currentTarget as HTMLElement;
    const from = widthNow(column);
    const most = from + spare();
    const x = e.clientX;
    grip.setPointerCapture(e.pointerId);
    grip.classList.add("held");
    const move = (m: PointerEvent) => columns.set(column, from + (x - m.clientX), most);
    const done = () => {
      grip.classList.remove("held");
      grip.removeEventListener("pointermove", move);
      grip.removeEventListener("pointerup", done);
      grip.removeEventListener("pointercancel", done);
      columns.save();
    };
    grip.addEventListener("pointermove", move);
    grip.addEventListener("pointerup", done);
    grip.addEventListener("pointercancel", done);
  }

  const px = (w: number | undefined) => (w == null ? undefined : `${w}px`);

  function nudgeColumn(e: KeyboardEvent, column: Sized) {
    // The edge moves the way the arrow points: left makes the column wider.
    const step = e.key === "ArrowLeft" ? 8 : e.key === "ArrowRight" ? -8 : 0;
    if (step) {
      e.preventDefault();
      e.stopPropagation();
      const from = widthNow(column);
      columns.set(column, from + step, from + spare());
      columns.save();
    } else if (e.key === "Enter" || e.key === "Backspace" || e.key === "Delete") {
      e.preventDefault();
      e.stopPropagation();
      columns.reset(column);
    }
  }

  const STATE_ICON = { downloading: "down", seeding: "up", queued: "line", paused: "pause", completed: "check", checking: "scan", moving: "folder", error: "alert" } as const;

  /** A torrent's own limits, as its mark in the list says them. */
  function ownLimits(x: TorrentSummary): string {
    const parts = [x.download_limit ? `↓ ${rate(x.download_limit)}` : "", x.upload_limit ? `↑ ${rate(x.upload_limit)}` : ""];
    return parts.filter(Boolean).join("  ");
  }

  /** What the status bar says of our own addresses when pointed at: each, and what says
      it is ours; how many peers were passed over as us. */
  function ownTitle(s: SessionSummary): string {
    const lines = [t("status.ipTitle"), ""];
    for (const a of s.own_addresses) {
      const by = [
        a.itself && t("status.ipItself"),
        a.tracker && t("status.ipTracker"),
        a.router && t("status.ipRouter"),
        a.peers > 0 && plural("status.peers", a.peers),
      ].filter(Boolean);
      lines.push(`${a.ip}: ${by.join(", ")}${a.inner ? ` (${t("status.ipInner")})` : ""}`);
    }
    if (s.peers_passed_over > 0) lines.push("", t("status.passedOver", { n: s.peers_passed_over }));
    return lines.join("\n");
  }

  /** The limits of one of the two sets, as its place on the switch between them says them. */
  function setFigures(download: number | null, upload: number | null): string {
    return `↓ ${download ? rate(download) : "∞"}  ↑ ${upload ? rate(upload) : "∞"}`;
  }

  /** The second set of limits, or the usual one again, by hand. */
  function setAlt(second: boolean) {
    void run(() => api.setAltLimits(second));
  }

  function setLimits(download: number | null, upload: number | null) {
    void run(() => api.setSpeedLimits(download, upload));
  }

  async function refresh() {
    try {
      snap = await api.snapshot();
      engineError = "";
    } catch (e) {
      engineError = message(e);
      return;
    }
    tellOfChecks(snap.torrents);
    // What was done unasked meanwhile: a torrent taken from a watched folder, one that was not.
    for (const n of await api.takeNotices().catch(() => [])) {
      if (n.kind === "watch_added") say(t("watch.added", { name: n.name }));
      else if (n.kind === "watch_failed") say(t("watch.failed", { file: n.file, why: n.why }));
      else if (n.kind === "feed_added") say(t("rules.added", { title: n.title, rule: n.rule }));
      else say(t("rules.failed", { title: n.title, rule: n.rule, why: n.why }));
    }
    // The feeds: while one is shown, at every redraw; otherwise when what is unread changes,
    // and now and then for what else may have.
    if (showing != null || rulesOpen || feeds == null || snap.feeds_unread !== feedsRead || ++feedsTick % 10 === 0) {
      feedsRead = snap.feeds_unread;
      void loadFeeds();
    }
    // Torrents removed since (here or by a finished "remove") drop out of the selection.
    if ([...selected].some((id) => !snap!.torrents.some((x) => x.id === id))) {
      selected = new Set([...selected].filter((id) => snap!.torrents.some((x) => x.id === id)));
    }
    if (focus) await loadDetails(focus);
  }

  async function loadDetails(id: string) {
    try {
      const d = await api.details(id);
      if (focus === id) details = d;
    } catch {
      if (focus === id) closeDetails();
    }
  }

  function closeDetails() {
    focus = null;
    details = null;
  }

  /** The checks already told of, torrent by torrent, by when they ended. */
  const toldChecks = new Map<string, number>();

  /** Says what a check of files came to when it ends: one that was asked for always, one
   *  the engine made on its own when it found something damaged. */
  function tellOfChecks(list: TorrentSummary[]) {
    for (const x of list) {
      const c = x.check;
      if (!c || toldChecks.get(x.id) === c.finished_at) continue;
      toldChecks.set(x.id, c.finished_at);
      if (c.lost_pieces > 0) say(t("check.toastLost", { name: x.name, pieces: c.lost_pieces, size: size(c.lost_bytes) }));
      else if (c.asked) say(t("check.toastClean", { name: x.name }));
    }
    for (const id of toldChecks.keys()) if (!list.some((x) => x.id === id)) toldChecks.delete(id);
  }

  function say(text: string) {
    toast = text;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => (toast = ""), 5000);
  }

  /** Runs a command, shows what went wrong if it did, and redraws from the result. */
  async function run(action: () => Promise<unknown>) {
    try {
      await action();
    } catch (e) {
      say(message(e));
    }
    await refresh();
  }

  function pick(e: MouseEvent | KeyboardEvent, id: string) {
    if (!mobile && (e.metaKey || e.ctrlKey)) {
      const next = new Set(selected);
      if (!next.delete(id)) next.add(id);
      selected = next;
    } else if (!mobile && e.shiftKey && anchor) {
      const ids = visible.map((x) => x.id);
      const [a, b] = [ids.indexOf(anchor), ids.indexOf(id)].sort((x, y) => x - y);
      selected = new Set(ids.slice(Math.max(a, 0), b + 1));
    } else {
      selected = new Set([id]);
    }
    if (!e.shiftKey) anchor = id;
    focus = id;
    if (details?.summary.id !== id) details = null;
    void loadDetails(id);
  }

  // The details panel lies over the bottom of the list: the torrent it is about is brought
  // out from under it (the list's scroll padding says how far).
  $effect(() => {
    const id = focus;
    if (!id || mobile) return;
    // Where it is in the list as it is now, not again each time the list is redrawn.
    const at = untrack(() => visible.findIndex((x) => x.id === id));
    void tick().then(() => rows.reveal(at, () => document.querySelector<HTMLElement>(`[data-id="${id}"]`)));
  });

  function sortBy(key: SortKey) {
    if (sortKey === key) {
      sortDescending = !sortDescending;
    } else {
      sortKey = key;
      // Names read A to Z; of numbers, the biggest is what one looks for first.
      sortDescending = key !== "name" && key !== "eta";
    }
  }

  const pause = (ids: string[]) => run(() => api.pause(ids));
  const resume = (ids: string[]) => run(() => api.resume(ids));

  async function remove(deleteFiles: boolean) {
    const ids = removing ?? [];
    removing = null;
    if (focus && ids.includes(focus)) closeDetails();
    await run(() => api.remove(ids, deleteFiles));
  }

  async function reveal(id = focus) {
    if (!id || !inTauri) return;
    await run(async () => {
      const d = details?.summary.id === id ? details : await api.details(id);
      const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
      const folder = d.summary.output_folder;
      // A single file sits right in the download folder: point at the file, not the folder.
      await revealItemInDir(d.files.length === 1 ? `${folder}/${d.files[0].path}` : folder);
    });
  }

  /** Puts text on the clipboard. The text may still be on its way (it is asked of the
   *  engine): the clipboard is given the promise of it while the click that asked is still
   *  fresh, which is the only moment a web view lets a page write there. */
  async function copy(text: string | Promise<string>) {
    try {
      if (typeof text === "string") await navigator.clipboard.writeText(text);
      else await navigator.clipboard.write([new ClipboardItem({ "text/plain": text.then((s) => new Blob([s], { type: "text/plain" })) })]);
      say(t("toast.copied"));
    } catch (e) {
      say(message(e));
    }
  }

  /** The link that adds this torrent anywhere: its hash, its name, and its trackers. */
  async function magnetLinks(ids: string[]): Promise<string> {
    const links = await Promise.all(
      ids.map(async (id) => {
        const d = await api.details(id);
        const trackers = d.trackers.map((r) => `&tr=${encodeURIComponent(r.url)}`).join("");
        return `magnet:?xt=urn:btih:${id}&dn=${encodeURIComponent(d.summary.name)}${trackers}`;
      }),
    );
    return links.join("\n");
  }

  /** Asks for a folder and moves the torrents' files into it, one torrent after another.
   *  A move to another disk takes its time: the rows say how far each is meanwhile. */
  async function moveFiles(ids: string[]) {
    if (!inTauri || ids.length === 0) return;
    const first = torrents.find((x) => x.id === ids[0]);
    const { ask } = await import("@tauri-apps/plugin-dialog");
    // Offered where the torrent's own folder is: a torrent of several files goes into a
    // folder of its name inside the one chosen, and offering that one would nest it twice.
    const own = first?.output_folder;
    const around = own && first && (own.endsWith(`/${first.name}`) || own.endsWith(`\\${first.name}`)) ? own.slice(0, -first.name.length - 1) : own;
    const folder = await chooseFolder(t("move.choose"), around);
    if (!folder) return;
    for (const id of ids) {
      const name = torrents.find((x) => x.id === id)?.name ?? id;
      // The row says "moving" as soon as the move has begun.
      const shown = setTimeout(() => void refresh(), 250);
      try {
        let m = await api.moveFiles(id, folder);
        // Files of its names are there, and its own are not where it had them. They may
        // be its own, moved by hand, or somebody's that a download would write over:
        // which, only a person knows.
        let taken = true;
        if (!m.moved && m.found_files > 0) {
          const said = plural("move.foundAsk", m.found_files).replaceAll("{name}", name).replaceAll("{folder}", m.folder);
          taken = await ask(said, { title: t("move.foundTitle"), kind: "warning", okLabel: t("move.foundTake"), cancelLabel: t("common.cancel") });
          if (taken) m = await api.moveFiles(id, folder, true);
        }
        // Told to leave them: nothing was done, and there is nothing to say.
        if (!taken) continue;
        if (m.no_room) say(t("move.noRoom", { name, folder: m.folder, need: size(m.no_room.need), free: size(m.no_room.free) }));
        else if (m.short_by != null) say(t("move.short", { name, folder: m.folder, short: size(m.short_by) }));
        else if (m.found_files > 0) say(t("move.found", { name, folder: m.folder }));
        else if (m.left_behind > 0) say(plural("move.leftBehind", m.left_behind).replaceAll("{name}", name));
        else if (m.moved_files > 0) say(t("move.done", { name, folder: m.folder }));
        else say(t("move.already", { name }));
      } catch (e) {
        say(t("move.failed", { name, why: message(e) }));
      } finally {
        clearTimeout(shown);
        await refresh();
      }
    }
  }

  /** Asks the torrents' trackers for peers now (or the one tracker), and says what will come of it. */
  async function announce(ids: string[], tracker?: string) {
    try {
      const asked = await api.announce(ids, tracker);
      say(asked > 0 ? plural("trackers.asked", asked) : t("trackers.askedNone"));
    } catch (e) {
      say(message(e));
    }
    await refresh();
  }

  /** Adds the trackers typed to a torrent; whether that went well. */
  async function addTrackers(id: string, typed: string): Promise<boolean> {
    let ok = true;
    try {
      const added = await api.addTrackers(id, [typed]);
      say(added > 0 ? plural("trackers.added", added) : t("trackers.addedNone"));
    } catch (e) {
      say(message(e));
      ok = false;
    }
    await refresh();
    return ok;
  }

  async function addWebSeeds(id: string, typed: string): Promise<boolean> {
    let ok = true;
    try {
      const added = await api.addWebSeeds(id, [typed]);
      say(added > 0 ? plural("webseeds.added", added) : t("webseeds.addedNone"));
    } catch (e) {
      say(message(e));
      ok = false;
    }
    await refresh();
    return ok;
  }

  /** Opens the details panel on a torrent, on the tab meant. */
  function openDetails(id: string, tab: Tab) {
    selected = new Set([id]);
    anchor = id;
    focus = id;
    detailsTab = tab;
    if (details?.summary.id !== id) details = null;
    void loadDetails(id);
  }

  /** Where a menu opens: at the pointer, or by the thing itself when it was asked for
   *  from the keyboard (which reports no place). */
  function menuAt(e: MouseEvent): { x: number; y: number } {
    if (e.clientX || e.clientY) return { x: e.clientX, y: e.clientY };
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    return { x: r.left + 48, y: r.bottom - 6 };
  }

  /** What can be done with a torrent, or with all the chosen ones if it is one of them. */
  function rowMenu(e: MouseEvent, x: TorrentSummary) {
    e.preventDefault();
    e.stopPropagation();
    if (!selected.has(x.id)) {
      selected = new Set([x.id]);
      anchor = x.id;
    }
    const ids = [...selected];
    const these = torrents.filter((y) => selected.has(y.id));
    const one = these.length === 1 ? these[0] : null;
    const stopped = these.filter((y) => !isRunning(y.state));
    const priority = (level: Priority) => ({
      label: t(`priority.${level}`),
      cells: CELLS[level],
      checked: these.every((y) => y.priority === level),
      onpick: () => void run(() => api.setPriority(ids, level)),
    });

    const groups: MenuGroup[] = [
      {
        items: [
          {
            // Waiting its turn already: "resume" can only mean now.
            label: stopped.length > 0 && stopped.every((y) => y.state === "queued") ? t("action.startNow") : t("action.resume"),
            icon: "down",
            disabled: stopped.length === 0,
            onpick: () => void resume(ids),
          },
          { label: t("action.pause"), icon: "pause", disabled: stopped.length === these.length, onpick: () => void pause(ids) },
        ],
      },
      { title: t("priority.title"), items: [priority("high"), priority("normal"), priority("low")] },
      {
        title: t("category.title"),
        items: [
          ...categories.map((c) => ({ label: c.name, checked: these.every((y) => y.category === c.name), onpick: () => void run(() => api.setCategory(ids, c.name)) })),
          ...(categories.length > 0 ? [{ label: t("category.none"), checked: these.every((y) => !y.category), onpick: () => void run(() => api.setCategory(ids, null)) }] : []),
          // Named in the side panel, and given to these torrents once it has a name.
          { label: t("category.add"), icon: "plus" as const, onpick: () => (naming = { old: null, name: "", ids }) },
        ],
      },
      ...(tags.length > 0
        ? [
            {
              title: t("tags.title"),
              items: tags.map((name) => {
                const on = these.every((y) => y.tags.includes(name));
                return { label: name, toggle: true, checked: on, onpick: () => void run(() => api.setTags(ids, on ? [] : [name], on ? [name] : [])) };
              }),
            },
          ]
        : []),
      {
        items: [
          { label: t("order.inOrder"), toggle: true, checked: these.every((y) => y.in_order), onpick: () => void run(() => api.setInOrder(ids, !these.every((y) => y.in_order))) },
          // Only one that has everything has it to show a piece at a time.
          ...(these.every(hasEverything)
            ? [{ label: t("menu.superSeed"), toggle: true, checked: these.every((y) => y.super_seed), onpick: () => void run(() => api.setSuperSeed(ids, !these.every((y) => y.super_seed))) }]
            : []),
          // One that is being checked is not asked to start over.
          { label: t("check.do"), icon: "scan", disabled: these.every((y) => y.state === "checking"), onpick: () => void run(() => api.recheck(ids.filter((id) => these.find((y) => y.id === id)?.state !== "checking"))) },
          // Trackers are asked while a torrent runs.
          { label: t("trackers.askAll"), icon: "again", disabled: these.every((y) => !isRunning(y.state)), onpick: () => void announce(ids) },
        ],
      },
    ];
    if (one) {
      const look: MenuGroup = { items: [{ label: t("menu.limit"), icon: "stop", onpick: () => openDetails(one.id, "speed") }, { label: t("details.files"), icon: "line", onpick: () => openDetails(one.id, "files") }] };
      if (inTauri && !mobile) look.items.push({ label: t("action.reveal"), icon: "folder", onpick: () => void reveal(one.id) });
      groups.push(look);
    }
    // Where a folder can be chosen. One whose files are being checked or moved is not moved.
    if (inTauri) {
      const movable = ids.filter((id) => !["checking", "moving"].includes(these.find((y) => y.id === id)?.state ?? ""));
      groups.push({ items: [{ label: t("move.do"), icon: "folder", disabled: movable.length === 0, onpick: () => void moveFiles(movable) }] });
    }
    groups.push({
      items: [
        { label: t("menu.copyMagnet"), icon: "copy", onpick: () => void copy(magnetLinks(ids)) },
        { label: t("menu.copyName"), onpick: () => void copy(these.map((y) => y.name).join("\n")) },
        { label: t("menu.copyHash"), onpick: () => void copy(ids.join("\n")) },
      ],
    });
    groups.push({ items: [{ label: t("menu.remove"), icon: "trash", danger: true, onpick: () => (removing = ids) }] });
    menu = { ...menuAt(e), label: one ? one.name : plural("list.selected", these.length), groups };
  }

  /** On the list, off any torrent. */
  function listMenu(e: MouseEvent) {
    e.preventDefault();
    menu = {
      ...menuAt(e),
      label: t(`filter.${filter}`),
      groups: [
        {
          items: [
            { label: t("action.add"), icon: "plus", onpick: () => queueAdd(null) },
            // A phone's file picker gives addresses the engine cannot read files at.
            ...(mobile ? [] : [{ label: t("create.open"), onpick: () => (createOpen = true) }]),
            { label: t("menu.selectAll"), disabled: visible.length === 0, onpick: () => (selected = new Set(visible.map((y) => y.id))) },
          ],
        },
        {
          items: [
            { label: t("limit.quick"), icon: "stop", onpick: () => (limitsOpen = true) },
            { label: t(snap?.session.alt_limits ? "limit.toUsual" : "limit.toSecond"), icon: snap?.session.alt_limits ? "stop" : "stop2", onpick: () => setAlt(!snap?.session.alt_limits) },
            { label: t("action.settings"), icon: "gear", onpick: () => (settingsOpen = true) },
          ],
        },
      ],
    };
  }

  /** The web view's own menu offers to reload the page and look things up, which is of no
   *  use in an app: it is kept only where text is typed, for its cut, copy and paste. */
  function oncontextmenu(e: MouseEvent) {
    if (!typing(e)) e.preventDefault();
  }

  /** A file about to be played has to be coming: chosen for download, its torrent running. */
  async function ready(id: string, file: number): Promise<boolean> {
    const d = details?.summary.id === id ? details : await api.details(id);
    // Only files chosen for download are offered; leaving one out means "do not fetch this".
    if (!d.files.find((f) => f.index === file)?.included) return false;
    // Whatever the queue says: somebody is waiting to watch.
    await api.startNow([id]);
    return true;
  }

  /** Watch this video in the player while it downloads. */
  async function play(id: string, file: number) {
    await run(async () => {
      if (await ready(id, file)) await api.play(id, file);
    });
  }

  /** The address a player opens to play this file while it downloads. */
  async function stream(id: string, file: number) {
    await run(async () => {
      if (!(await ready(id, file))) return;
      const url = await api.streamUrl(id, file);
      try {
        await navigator.clipboard.writeText(url);
        say(t("toast.streamCopied"));
      } catch {
        say(t("toast.streamAddress", { url }));
      }
    });
  }

  function added(id: string, alreadyPresent: boolean) {
    const entry = fromFeeds.get(addQueue[0]?.id);
    if (entry) void feedRun(() => api.feedItemAdded(entry.feed, entry.id));
    addQueue = addQueue.slice(1);
    void refresh().then(() => {
      const name = torrents.find((x) => x.id === id)?.name;
      say(alreadyPresent ? t("toast.alreadyPresent") : name ? t("toast.added", { name }) : "");
      selected = new Set([id]);
    });
  }

  const looksLikeTorrent = (text: string) => /^(magnet:\?|https?:\/\/\S+\.torrent(\?\S*)?$|[0-9a-f]{40}$)/i.test(text.trim());
  const typing = (e: Event) => e.target instanceof HTMLElement && e.target.closest("input, textarea, select") != null;

  function onpaste(e: ClipboardEvent) {
    if (dialogOpen || typing(e)) return;
    const text = e.clipboardData?.getData("text") ?? "";
    if (looksLikeTorrent(text)) queueAdd({ kind: "link", value: text.trim() });
  }

  function onkeydown(e: KeyboardEvent) {
    if (dialogOpen || typing(e)) return;
    const ids = [...selected];
    const command = e.metaKey || e.ctrlKey;
    if (command && e.key.toLowerCase() === "a") {
      e.preventDefault();
      selected = new Set(visible.map((x) => x.id));
    } else if (command && (e.key.toLowerCase() === "n" || e.key.toLowerCase() === "o")) {
      e.preventDefault();
      queueAdd(null);
    } else if ((e.key === "Delete" || (e.key === "Backspace" && command)) && ids.length > 0) {
      e.preventDefault();
      removing = ids;
    } else if (e.key === "Escape") {
      if (limitsOpen) limitsOpen = false;
      else if (focus) closeDetails();
      else selected = new Set();
    } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      const list = visible.map((x) => x.id);
      if (list.length === 0) return;
      e.preventDefault();
      const at = focus ? list.indexOf(focus) : -1;
      const next = list[Math.min(list.length - 1, Math.max(0, at + (e.key === "ArrowDown" ? 1 : -1)))];
      pick(e, next);
    }
  }

  /** What the system asked the app to open (a magnet link clicked in a browser, a .torrent
   *  file opened from a file manager) goes to the add dialog, one torrent after another. */
  async function takeIncoming() {
    try {
      queueAdd(...(await api.takeIncoming()));
    } catch (e) {
      say(message(e));
    }
  }

  // The backend writes the download speed on the app's icon, in the words used here: told
  // at start and again when the language changes.
  $effect(() => void api.speedWording(speedWording()).catch(() => {}));

  // A phone's Back closes what is open on top, as Escape does on a computer (a menu, a
  // dialog, a torrent's details); with nothing open it puts the app behind the others,
  // where Android would close it and end the downloads.
  onMount(() => {
    if (!mobile || !inTauri) return;
    let listener: { unregister: () => Promise<void> } | undefined;
    let gone = false;
    void import("@tauri-apps/api/app").then(async ({ onBackButtonPress }) => {
      const l = await onBackButtonPress(() => {
        if (removing) removing = null;
        else if (dialogOpen || focus != null || limitsOpen || document.querySelector(".scrim")) {
          (document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        } else void api.toBackground().catch(() => {});
      });
      if (gone) void l.unregister();
      else listener = l;
    });
    return () => {
      gone = true;
      void listener?.unregister();
    };
  });

  onMount(() => {
    void refresh();
    // The link the app was started with is waiting already.
    void takeIncoming();
    const timer = setInterval(() => {
      // Nobody is looking: the engine goes on, the redrawing need not.
      if (!document.hidden) void refresh();
    }, 1000);

    let unlisten: (() => void) | undefined;
    let unlistenIncoming: (() => void) | undefined;
    if (inTauri) {
      void import("@tauri-apps/api/event").then(async ({ listen }) => {
        unlistenIncoming = await listen("incoming", () => void takeIncoming());
      });
      void import("@tauri-apps/api/webview").then(async ({ getCurrentWebview }) => {
        unlisten = await getCurrentWebview().onDragDropEvent((event) => {
          const p = event.payload;
          if (p.type === "enter" || p.type === "over") dropping = true;
          else if (p.type === "leave") dropping = false;
          else if (p.type === "drop") {
            dropping = false;
            const files = p.paths.filter((path) => path.toLowerCase().endsWith(".torrent"));
            queueAdd(...files.map((value): Source => ({ kind: "path", value })));
          }
        });
      });
    }
    return () => {
      clearInterval(timer);
      unlisten?.();
      unlistenIncoming?.();
    };
  });
</script>

<svelte:window {onkeydown} {onpaste} {oncontextmenu} />

{#snippet stateMark(x: TorrentSummary)}
  <span class="state {tone(x.state, x.away)}" title={x.away ? t(x.files_gone ? "state.gone" : "state.away") : t(`state.${x.state}`)}><Icon name={STATE_ICON[x.state]} size={16} /></span>
{/snippet}

<div
  class="app"
  class:mobile
  class:with-details={focus != null}
  style:--w-size={px(columns.widths.size)}
  style:--w-map={px(columns.widths.map)}
  style:--w-down={px(columns.widths.down)}
  style:--w-up={px(columns.widths.up)}
  style:--w-eta={px(columns.widths.eta)}
  style:--w-peers={px(columns.widths.peers)}
>
  <aside class="side">
    <div class="lights" data-tauri-drag-region></div>
    <nav aria-label={t("filter.label")}>
      {#each FILTERS as f}
        <button class:on={showing == null && filter === f} aria-pressed={showing == null && filter === f} onclick={() => ((filter = f), showTorrents())}>
          <span class="cell {f}"></span>
          <span class="label">{t(`filter.${f}`)}</span>
          <span class="count figures">{counts[f] || ""}</span>
        </button>
      {/each}
    </nav>
    <nav class="labels" aria-label={t("category.title")}>
      <h2>
        <span>{t("category.title")}</span>
        <button class="icon-btn" onclick={() => (naming = { old: null, name: "", ids: [] })} aria-label={t("category.add")} title={t("category.add")}><Icon name="plus" size={14} /></button>
      </h2>
      {#each categories as c (c.name)}
        {#if naming?.old === c.name}
          {@render nameField()}
        {:else}
          <button class:on={showing == null && category === c.name} aria-pressed={showing == null && category === c.name} onclick={() => ((category = category === c.name && showing == null ? null : c.name), showTorrents())} oncontextmenu={(e) => categoryMenu(e, c)} title={c.folder ?? undefined}>
            <span class="cell of-category"></span>
            <span class="label">{c.name}</span>
            <span class="count figures">{torrents.filter((x) => x.category === c.name).length || ""}</span>
          </button>
        {/if}
      {/each}
      {#if naming && naming.old == null}{@render nameField()}{/if}
    </nav>
    {#if tags.length > 0}
      <nav class="labels" aria-label={t("tags.title")}>
        <h2><span>{t("tags.title")}</span></h2>
        {#each tags as name (name)}
          <button class:on={showing == null && tag === name} aria-pressed={showing == null && tag === name} onclick={() => ((tag = tag === name && showing == null ? null : name), showTorrents())}>
            <span class="cell of-tag"></span>
            <span class="label">{name}</span>
            <span class="count figures">{torrents.filter((x) => x.tags.includes(name)).length || ""}</span>
          </button>
        {/each}
      </nav>
    {/if}
    <nav class="labels feeds" aria-label={t("feeds.title")}>
      <h2>
        <span>{t("feeds.title")}</span>
        <button class="icon-btn" onclick={() => (addingFeed = "")} aria-label={t("feeds.add")} title={t("feeds.add")}><Icon name="plus" size={14} /></button>
      </h2>
      {#if feeds && feeds.feeds.length > 1}
        {@const all = feeds.feeds.reduce((n, f) => n + unreadOf(f), 0)}
        <button class:on={showing != null && showing.feed == null} aria-pressed={showing != null && showing.feed == null} onclick={() => (showing = { feed: null })}>
          <span class="cell of-feed all" class:unread={all > 0}></span>
          <span class="label">{t("feeds.all")}</span>
          <span class="count figures">{all || ""}</span>
        </button>
      {/if}
      {#each feeds?.feeds ?? [] as f (f.url)}
        {#if renamingFeed?.url === f.url}
          <form class="naming" onsubmit={renameFeed}>
            <input class="field" bind:value={renamingFeed.name} aria-label={t("feeds.rename")} placeholder={f.name} maxlength="80" use:focusSoon onblur={() => (renamingFeed = null)} onkeydown={(e) => e.key === "Escape" && (e.stopPropagation(), (renamingFeed = null))} />
          </form>
        {:else}
          {@const n = unreadOf(f)}
          <button class:on={showing?.feed === f.url} aria-pressed={showing?.feed === f.url} onclick={() => (showing = { feed: f.url })} oncontextmenu={(e) => feedMenu(e, f)} title={f.error ?? f.url}>
            <span class="cell of-feed" class:unread={n > 0} class:failed={f.error != null}></span>
            <span class="label">{f.name}</span>
            <span class="count figures">{n || ""}</span>
          </button>
        {/if}
      {/each}
      {#if addingFeed != null}
        <form class="naming" onsubmit={addFeed}>
          <input class="field" type="url" bind:value={addingFeed} aria-label={t("feeds.address")} placeholder={t("feeds.address")} spellcheck="false" use:focusSoon onblur={() => (addingFeed = null)} onkeydown={(e) => e.key === "Escape" && (e.stopPropagation(), (addingFeed = null))} />
        </form>
      {/if}
    </nav>
  </aside>

  {#snippet nameField()}
    <form class="naming" onsubmit={nameCategory}>
      <input
        class="field"
        bind:value={() => naming?.name ?? "", (v) => naming && (naming.name = v)}
        aria-label={t("category.name")}
        placeholder={t("category.name")}
        maxlength="64"
        use:focusSoon
        onblur={() => (naming = null)}
        onkeydown={(e) => {
          if (e.key !== "Escape") return;
          e.stopPropagation();
          naming = null;
        }}
      />
    </form>
  {/snippet}

  <header class="bar" data-tauri-drag-region>
    <button class="btn primary add" onclick={() => queueAdd(null)} aria-label={t("action.add")}>
      <Icon name="plus" size={18} /><span>{t("action.add")}</span>
    </button>
    <div class="selection">
      <button class="icon-btn" disabled={!chosen.some((x) => !isRunning(x.state))} onclick={() => resume([...selected])} aria-label={t("action.resume")} title={t("action.resume")}><Icon name="down" /></button>
      <button class="icon-btn" disabled={!chosen.some((x) => isRunning(x.state))} onclick={() => pause([...selected])} aria-label={t("action.pause")} title={t("action.pause")}><Icon name="pause" /></button>
      <button class="icon-btn" disabled={chosen.length === 0} onclick={() => (removing = [...selected])} aria-label={t("action.remove")} title={t("action.remove")}><Icon name="trash" /></button>
      {#if chosen.length > 1}<span class="selected-count figures">{plural("list.selected", chosen.length)}</span>{/if}
    </div>
    <div class="spacer" data-tauri-drag-region></div>
    <label class="search">
      <Icon name="search" size={16} />
      <input type="search" bind:value={query} placeholder={t("action.search")} aria-label={t("action.search")} spellcheck="false" />
    </label>
    <button class="icon-btn" onclick={() => (settingsOpen = true)} aria-label={t("action.settings")} title={t("action.settings")}><Icon name="gear" /></button>
  </header>

  <main class="list" class:dropping>
    {#if engineError}
      <div class="notice">
        <h1 class="alarm">{t("engine.failed")}</h1>
        <p class="selectable">{engineError}</p>
      </div>
    {:else if showing && feeds}
      <FeedView
        view={feeds}
        url={showing.feed}
        {query}
        ondownload={(f, item) => downloadEntry(f.url, item)}
        onread={(url, ids) => void feedRun(() => api.markRead(url, ids))}
        onrefresh={(url) => void feedRun(() => api.refreshFeeds(url))}
        onrules={() => (rulesOpen = true)}
        onfeedmenu={feedMenu}
        onitemmenu={entryMenu}
      />
    {:else if snap && torrents.length === 0}
      <div class="notice">
        <div class="blank-map"><PieceMap pieces={Array(120).fill(0)} fraction={0} rows={3} label="" /></div>
        <h1>{t("list.empty.title")}</h1>
        <p>{t(mobile ? "list.empty.textPhone" : "list.empty.text")}</p>
        <button class="btn primary" onclick={() => queueAdd(null)}><Icon name="plus" size={18} />{t("action.add")}</button>
      </div>
    {:else if snap}
      <div class="head" bind:this={head}>
        <span></span>
        {#each COLUMNS as c}
          <div class="col c-{c.key}" class:num={c.numeric} data-sized={c.sized}>
            {#if c.sized}
              {@const sized = c.sized}
              <!-- A separator that can be moved is a control (a splitter), though the checker does not know it. -->
              <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
              <span
                class="grip"
                role="separator"
                aria-orientation="vertical"
                aria-label={t("col.width", { column: t(c.label) })}
                aria-valuenow={columns.widths[sized]}
                title={t("col.widthHint")}
                tabindex="0"
                onpointerdown={(e) => dragColumn(e, sized)}
                ondblclick={() => columns.reset(sized)}
                onkeydown={(e) => nudgeColumn(e, sized)}
              ></span>
            {/if}
            <button class:on={sortKey === c.key} onclick={() => sortBy(c.key)} aria-label={t("sort.by", { column: t(c.label) })}>
              {t(c.label)}{#if sortKey === c.key}<Icon name={sortDescending ? "down" : "up"} size={12} />{/if}
            </button>
          </div>
        {/each}
      </div>
      <div class="rows" role="listbox" tabindex="-1" aria-multiselectable="true" aria-label={t(`filter.${filter}`)} oncontextmenu={listMenu} {@attach rows.attach}>
        <div class="space" data-space style:height="{rows.before}px" aria-hidden="true"></div>
        {#each drawn as x, i (x.id)}
          <div
            class="row"
            data-row
            aria-setsize={visible.length}
            aria-posinset={rows.start + i + 1}
            class:selected={selected.has(x.id)}
            class:quiet={!isRunning(x.state)}
            role="option"
            tabindex="0"
            aria-selected={selected.has(x.id)}
            data-id={x.id}
            onclick={(e) => pick(e, x.id)}
            onkeydown={(e) => (e.key === "Enter" || e.key === " ") && (e.preventDefault(), pick(e, x.id))}
            oncontextmenu={(e) => rowMenu(e, x)}
          >
            {@render stateMark(x)}
            <span class="name" title={x.name}>
              <span class="text">{x.name}</span>
              {#if x.priority !== "normal"}
                <span class="cells" title={t("priority.mark", { priority: t(`priority.${x.priority}`).toLocaleLowerCase(i18n.locale) })}>
                  {#each [1, 2, 3] as n (n)}<i class:lit={n <= CELLS[x.priority]}></i>{/each}
                </span>
              {/if}
              {#if x.download_limit || x.upload_limit}
                <span class="held" title={t("limit.own", { limits: ownLimits(x) })}><Icon name="stop" size={14} /></span>
              {/if}
            </span>
            <span class="size figures">{size(x.total_bytes)}</span>
            <span class="map"><PieceMap pieces={x.pieces} fraction={x.total_bytes > 0 ? x.progress_bytes / x.total_bytes : 0} tone={tone(x.state, x.away)} label={t("map.label", { percent: percent(x.progress_bytes, x.total_bytes) })} /></span>
            <span class="pct figures">{percent(x.progress_bytes, x.total_bytes)}</span>
            {#if x.error}
              <!-- What went wrong, where the speeds would be: a stopped torrent has none. -->
              <!-- Of a disk that is away, in the person's words: it is waited for. -->
              <span class="problem" class:waits={x.away} title={x.away ? t(x.files_gone ? "away.gone" : "away.waits") : x.error}>{x.away ? t(x.files_gone ? "state.gone" : "state.away") : x.error}</span>
            {:else if x.holdup && x.upload_speed === 0}
              <!-- Why nothing is coming, where speeds of nothing would be. -->
              <span class="problem waits" title={t(`holdup.${x.holdup.why}`)}>{t(`holdup.${x.holdup.why}`)}</span>
            {:else}
              <!-- One that gives while nothing comes keeps its speeds, and says why by the one that is nothing. -->
              <span class="down figures" title={x.holdup ? t(`holdup.${x.holdup.why}`) : undefined}>{speed(x.download_speed)}</span>
              <span class="up figures">{speed(x.upload_speed)}</span>
              <span class="eta figures">{eta(x.eta_secs)}</span>
              <span class="peers figures">{x.peers_connected || ""}</span>
            {/if}
            <span class="meta figures">
              <span>{t("details.of", { done: size(x.progress_bytes), total: size(x.total_bytes) })}</span>
              <span>
                {#if x.download_speed > 0}<span class="down">↓ {speed(x.download_speed)}</span>{/if}
                {#if x.upload_speed > 0 && x.download_speed === 0}<span class="up">↑ {speed(x.upload_speed)}</span>{/if}
                {#if x.eta_secs != null}<span>{eta(x.eta_secs)}</span>{/if}
                {#if x.download_speed === 0 && x.upload_speed === 0 && !x.error && !x.holdup}<span>{t(`state.${x.state}`)}</span>{/if}
              </span>
            </span>
          </div>
        {/each}
        <div class="space" style:height="{rows.after}px" aria-hidden="true"></div>
        {#if visible.length === 0}
          <div class="notice small">
            <p>{t("list.noMatch")}</p>
            <button
              class="btn"
              onclick={() => {
                filter = "all";
                query = "";
              }}>{t("list.showAll")}</button
            >
          </div>
        {/if}
      </div>
    {/if}
    {#if dropping}<div class="drop">{t("list.drop")}</div>{/if}
  </main>

  {#if focus && details}
    <div class="details-wrap">
      <Details
        {details}
        bind:tab={detailsTab}
        session={snap!.session}
        canReveal={inTauri && !mobile}
        onclose={closeDetails}
        onpause={() => pause([focus!])}
        onresume={() => resume([focus!])}
        onremove={() => (removing = [focus!])}
        onreveal={() => reveal()}
        onplace={(path, how) => run(() => (how === "open" ? api.openPlace(focus!, path) : api.revealPlace(focus!, path)))}
        oncopy={(what) => void copy(typeof what === "string" ? what : api.placeOf(focus!, what.path))}
        onmenu={(e, label, groups) => (menu = { ...menuAt(e), label, groups })}
        onplay={mobile ? undefined : (file) => play(focus!, file)}
        onstream={(file) => stream(focus!, file)}
        onfiles={(files) => run(() => api.setFiles(focus!, files))}
        onlimits={(download, upload) => run(() => api.setTorrentLimits(focus!, download, upload))}
        onpriority={(priority) => run(() => api.setPriority([focus!], priority))}
        onfilepriority={(files, priority) => run(() => api.setFilePriority(focus!, files, priority))}
        oncheck={() => run(() => api.recheck([focus!]))}
        oninorder={(inOrder) => run(() => api.setInOrder([focus!], inOrder))}
        onseeding={(rule) => run(() => api.setSeeding([focus!], rule))}
        ontrackersadd={(typed) => addTrackers(focus!, typed)}
        ontrackerremove={(url) => run(() => api.removeTrackers(focus!, [url]))}
        ontrackertier={(url, tier) => run(() => api.setTrackerTier(focus!, url, tier))}
        onwebseedsadd={(typed) => addWebSeeds(focus!, typed)}
        onwebseedremove={(url) => run(() => api.removeWebSeeds(focus!, [url]))}
        {categories}
        oncategory={(name) => run(() => api.setCategory([focus!], name))}
        ontags={(add, remove) => run(() => api.setTags([focus!], add, remove))}
        onannounce={(url) => announce([focus!], url)}
        onmove={inTauri ? () => moveFiles([focus!]) : undefined}
        oncancelmove={() => run(() => api.cancelMove(focus!))}
      />
    </div>
  {/if}

  <footer class="status figures">
    {#if snap}
      {@const queued = torrents.filter((x) => x.state === "queued").length}
      <!-- The speeds are also where their limits are set: the nearest place to the figures. -->
      <button class="speeds" class:on={limitsOpen} onclick={() => (limitsOpen = !limitsOpen)} aria-expanded={limitsOpen} aria-controls="quick-limits" title={t(snap.session.alt_limits ? "limit.quickSecond" : "limit.quick")}>
        <span class="down">↓ {speed(snap.session.download_speed) || "0"}{#if snap.session.download_limit}<span class="of"> / {rate(snap.session.download_limit)}</span>{/if}</span>
        <span class="up">↑ {speed(snap.session.upload_speed) || "0"}{#if snap.session.upload_limit}<span class="of"> / {rate(snap.session.upload_limit)}</span>{/if}</span>
        <Icon name={snap.session.alt_limits ? "stop2" : "stop"} size={14} />
      </button>
      <span>{plural("status.peers", snap.session.peers_connected)}</span>
      {#if queued > 0}<span>{t("status.queued", { n: queued })}</span>{/if}
      {#if snap.session.dht_nodes != null}<span class="wide-only">{plural("status.dht", snap.session.dht_nodes)}</span>{/if}
      <span class="wide-only">{snap.session.listen_port ? t("status.port", { port: snap.session.listen_port }) : t("status.noPort")}</span>
      <!-- Where the world sees us: the first address of the internet known (IPv4 if any). -->
      {@const outside = snap.session.own_addresses.find((a) => !a.inner)}
      {#if outside}<span class="wide-only own" title={ownTitle(snap.session)}>{t("status.ip", { ip: outside.ip })}</span>{/if}
      {#if snap.session.network_away}<span class="nat" title={t("status.networkAwayHint")}>{t("status.networkAway")}</span>{/if}
      {#if snap.session.provider_nat}<span class="wide-only nat" title={t("status.providerNatHint")}><span class="long">{t("status.providerNat")}</span><span class="short" aria-hidden="true">NAT</span></span>{/if}
    {/if}
  </footer>
</div>

{#if limitsOpen && snap}
  {@const s = snap.session}
  <!-- Under the panel: a press anywhere else puts it away. -->
  <div class="quick-away" role="presentation" onclick={() => (limitsOpen = false)}></div>
  <section class="quick" id="quick-limits" aria-label={t("limit.quick")}>
    <h2>{t("limit.quick")}</h2>
    <!-- Two sets of limits, and which of them holds: each says what it is set to. -->
    <div class="sets" role="radiogroup" aria-label={t("limit.sets")}>
      {#each [false, true] as second (second)}
        {@const on = s.alt_limits === second}
        <button role="radio" aria-checked={on} class:on tabindex={on ? 0 : -1} onclick={() => !on && setAlt(second)}>
          <span>{t(second ? "limit.second" : "limit.usual")}</span>
          <small class="figures">{on ? setFigures(s.download_limit, s.upload_limit) : setFigures(s.other_download_limit, s.other_upload_limit)}</small>
        </button>
      {/each}
    </div>
    <SpeedScale label={t("limit.down")} tone="have" speed={s.download_speed} limit={s.download_limit} onchange={(limit) => setLimits(limit, snap!.session.upload_limit)} />
    <SpeedScale label={t("limit.up")} tone="give" speed={s.upload_speed} limit={s.upload_limit} onchange={(limit) => setLimits(snap!.session.download_limit, limit)} />
    {#if s.alt_switch_at != null}
      <p class="by-clock">{t(s.alt_limits ? "limit.clockUsual" : "limit.clockSecond", { time: switchTime(i18n.locale, s.alt_switch_at) })}</p>
    {/if}
  </section>
{/if}

{#if addQueue.length > 0}
  <!-- One dialog per torrent in the line, made anew for each: what is typed and chosen in
       one does not carry over to the next. -->
  {#key addQueue[0].id}
    <AddDialog {categories} oncreate={mobile ? undefined : () => ((addQueue = []), (createOpen = true))} initial={addQueue[0].source} onclose={() => (addQueue = addQueue.slice(1))} onadded={added} />
  {/key}
{/if}

{#if createOpen}
  <CreateDialog
    onclose={() => (createOpen = false)}
    oncreated={(made) => {
      createOpen = false;
      say(plural(made.seeding ? "create.doneSeeding" : "create.done", made.pieces).replaceAll("{name}", made.name));
      void refresh().then(() => made.seeding && (selected = new Set([made.id])));
    }}
  />
{/if}

{#if rulesOpen && feeds}
  <RulesDialog
    view={feeds}
    {categories}
    onchanged={() => void loadFeeds()}
    ondownload={(feed, id) => {
      const item = feeds?.feeds.find((f) => f.url === feed)?.items.find((i) => i.id === id);
      if (item) downloadEntry(feed, item);
    }}
    onclose={() => (rulesOpen = false)}
  />
{/if}

{#if settingsOpen}
  <SettingsDialog
    {mobile}
    {categories}
    session={snap?.session}
    onclose={() => (settingsOpen = false)}
    onsaved={(restart) => {
      settingsOpen = false;
      say(restart ? t("toast.savedRestart") : t("toast.saved"));
    }}
  />
{/if}

{#if removing}
  {@const names = torrents.filter((x) => removing!.includes(x.id))}
  <div class="scrim" role="presentation" onclick={(e) => e.target === e.currentTarget && (removing = null)}>
    <div class="dialog remove" role="alertdialog" aria-modal="true" aria-labelledby="remove-title">
      <header>
        <h2 id="remove-title">{names.length === 1 ? t("remove.titleNamed", { name: names[0].name }) : plural("remove.title", names.length)}</h2>
      </header>
      <div class="body"><p>{t("remove.text")}</p></div>
      <footer>
        <button class="btn" onclick={() => (removing = null)}>{t("common.cancel")}</button>
        <button class="btn danger" onclick={() => remove(true)}>{t("remove.deleteFiles")}</button>
        <button class="btn primary" onclick={() => remove(false)}>{t("remove.keepFiles")}</button>
      </footer>
    </div>
  </div>
{/if}

{#if menu}
  {@const opened = menu}
  <ContextMenu
    x={opened.x}
    y={opened.y}
    label={opened.label}
    groups={opened.groups}
    onclose={() => {
      menu = null;
      // The keys go back to the list the menu was opened over.
      void tick().then(() => document.querySelector<HTMLElement>(".row.selected")?.focus({ preventScroll: true }));
    }}
  />
{/if}

{#if toast}<div class="toast" role="status">{toast}</div>{/if}

<style>
  .app {
    /* Each column's width is the one it was dragged to, or else the one written here. */
    --cols: 22px minmax(160px, 3fr) var(--w-size, 72px) var(--w-map, minmax(120px, 1.4fr)) 44px var(--w-down, 82px) var(--w-up, 82px)
      var(--w-eta, 86px) var(--w-peers, 40px);
    /* The toolbar and the column heads float over the top of the list, the details panel
       over its bottom: the list runs under all three, and is padded by their heights so
       its first and last rows can still be scrolled clear of them. */
    --bar: 56px;
    --head: 30px;
    --details: min(44vh, 340px);
    display: grid;
    grid-template-columns: 220px minmax(0, 1fr);
    grid-template-rows: var(--bar) minmax(0, 1fr) 30px;
    grid-template-areas:
      "side bar"
      "side list"
      "side status";
    height: 100vh;
    height: 100dvh;
  }

  /* ---------------------------------------------------------------- filters */
  .side {
    grid-area: side;
    display: flex;
    flex-direction: column;
    margin: var(--inset) 0 var(--inset) var(--inset);
    border-radius: var(--r-lg);
    background: var(--sheen), var(--glass);
    box-shadow: var(--rim);
    min-height: 0;
  }
  .lights {
    height: 12px;
    flex: none;
  }
  nav {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 0 10px;
  }
  nav button {
    display: grid;
    grid-template-columns: 10px 1fr auto;
    align-items: center;
    gap: 12px;
    padding: 7px 10px;
    border-radius: var(--r-md);
    text-align: start;
    color: var(--mist);
  }
  nav button:hover {
    color: var(--porcelain);
  }
  nav button.on {
    background: var(--glass-on);
    box-shadow: var(--rim);
    color: var(--porcelain);
  }
  /* Each filter is marked with one cell of the piece map, in its state's colour. */
  .cell {
    width: 10px;
    height: 10px;
    border-radius: 2px;
    background: var(--mist-dim);
  }
  .cell.all {
    background: none;
    box-shadow: inset 0 0 0 1.5px var(--mist);
  }
  .cell.downloading {
    background: var(--brass);
  }
  .cell.seeding {
    background: var(--patina);
  }
  .cell.completed {
    background: var(--porcelain);
  }
  .cell.error {
    background: var(--alarm);
  }
  /* Categories and tags: the list narrowed further, by what a person has called things. */
  .labels {
    margin-top: 14px;
  }
  .labels h2 {
    display: flex;
    align-items: center;
    justify-content: space-between;
    min-height: 26px;
    margin: 0;
    padding: 0 4px 0 10px;
    color: var(--mist-dim);
    font-size: var(--t-sm);
    font-weight: 500;
  }
  .labels .label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cell.of-category {
    border-radius: 50%;
    background: none;
    box-shadow: inset 0 0 0 1.5px var(--mist-dim);
  }
  .cell.of-tag {
    background: none;
    box-shadow: inset 0 0 0 1.5px var(--mist-dim);
    transform: rotate(45deg) scale(0.8);
  }
  .naming .field {
    width: 100%;
  }
  /* A feed: a quarter of a disc, as feeds are drawn; the colour of what is coming while it
     has something nobody has looked at, the alarm's when it does not answer. */
  .cell.of-feed {
    border-radius: 2px 10px 2px 2px;
    background: none;
    box-shadow: inset 0 0 0 1.5px var(--mist-dim);
  }
  .cell.of-feed.all {
    border-radius: 2px;
  }
  .cell.of-feed.unread {
    background: var(--brass);
    box-shadow: none;
  }
  .cell.of-feed.failed {
    background: none;
    box-shadow: inset 0 0 0 1.5px var(--alarm);
  }
  .count {
    color: var(--mist-dim);
    font-size: var(--t-sm);
  }

  /* ---------------------------------------------------------------- toolbar */
  .bar {
    grid-area: bar;
    z-index: 3;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 0 12px 0 var(--gutter);
  }
  /* What is done to the chosen torrents: three buttons in one capsule. */
  .selection {
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 0 3px;
    border-radius: var(--r-pill);
    background: var(--sheen), var(--glass);
    box-shadow: var(--rim);
    -webkit-backdrop-filter: var(--blur);
    backdrop-filter: var(--blur);
  }
  .selection .icon-btn {
    width: 32px;
    height: 28px;
    margin-block: 3px;
  }
  .bar > .icon-btn {
    background: var(--sheen), var(--glass);
    box-shadow: var(--rim);
    -webkit-backdrop-filter: var(--blur);
    backdrop-filter: var(--blur);
  }
  .bar > .icon-btn:hover {
    background: var(--sheen), var(--glass-hover);
  }
  .selected-count {
    margin-inline: 6px 10px;
    color: var(--mist);
    font-size: var(--t-sm);
    white-space: nowrap;
  }
  .spacer {
    flex: 1;
    align-self: stretch;
  }
  .search {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 220px;
    height: 34px;
    padding: 0 12px;
    background: var(--field);
    border: 1px solid var(--field-edge);
    -webkit-backdrop-filter: var(--blur);
    backdrop-filter: var(--blur);
    border-radius: var(--r-pill);
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .search:focus-within {
    border-color: var(--mist);
    box-shadow: var(--field-ring);
  }
  .search input {
    flex: 1;
    min-width: 0;
    background: none;
    border: 0;
    outline: 0;
    color: var(--porcelain);
    user-select: text;
    -webkit-user-select: text;
  }
  .search input::placeholder {
    color: var(--mist-dim);
    font-style: italic;
  }
  .search input::-webkit-search-cancel-button {
    filter: grayscale(1) brightness(1.6);
  }

  /* ---------------------------------------------------------------- list */
  .list {
    grid-column: 2;
    grid-row: 1 / 3;
    position: relative;
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  /* Where the list passes under the toolbar it goes out of focus and dims, so what floats
     there is read against a calm ground and the rows are still seen to go on. */
  .list::before {
    content: "";
    position: absolute;
    inset: 0 0 auto;
    height: calc(var(--bar) + var(--head) + 22px);
    z-index: 1;
    pointer-events: none;
    background: linear-gradient(
      color-mix(in srgb, var(--slate-800) 95%, transparent) calc(var(--bar) + var(--head) - 2px),
      transparent
    );
    -webkit-backdrop-filter: blur(14px);
    backdrop-filter: blur(14px);
    -webkit-mask-image: linear-gradient(#000 calc(var(--bar) + var(--head) - 4px), transparent);
    mask-image: linear-gradient(#000 calc(var(--bar) + var(--head) - 4px), transparent);
  }
  .head,
  .row {
    display: grid;
    grid-template-columns: var(--cols);
    align-items: center;
    column-gap: 12px;
    padding: 0 var(--gutter);
  }
  .head {
    position: absolute;
    inset: var(--bar) 0 auto;
    z-index: 2;
    height: var(--head);
  }
  .col {
    position: relative;
    display: flex;
    min-width: 0;
    height: 100%;
  }
  .col.num {
    justify-content: flex-end;
  }
  /* "Downloaded" heads the map and its percent together. */
  .col.c-progress {
    grid-column: span 2;
  }
  .head button {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    height: 100%;
    overflow: hidden;
    color: var(--mist);
    font-size: var(--t-xs);
    font-weight: 500;
    white-space: nowrap;
  }
  .head button:hover,
  .head button.on {
    color: var(--porcelain);
  }
  /* The edge a column is sized by: in the gap before it, wider to the hand than to the eye.
     The lines show when the pointer is over the heads, so the list is not ruled by them. */
  .grip {
    position: absolute;
    inset-block: 3px;
    inset-inline-start: -11px;
    width: 11px;
    cursor: col-resize;
    touch-action: none;
    border-radius: var(--r-sm);
  }
  .grip::after {
    content: "";
    position: absolute;
    inset-block: 5px;
    inset-inline-start: 5px;
    width: 1px;
    background: var(--porcelain);
    opacity: 0;
    transition: opacity 0.15s;
  }
  .head:hover .grip::after {
    opacity: 0.2;
  }
  .grip:hover::after,
  .grip:focus-visible::after,
  :global(.grip.held)::after {
    opacity: 0.9;
    width: 2px;
    inset-inline-start: 4.5px;
  }

  .rows {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding-block: calc(var(--bar) + var(--head) + 4px) var(--inset);
    scroll-padding-block: calc(var(--bar) + var(--head) + 4px) var(--inset);
  }
  .with-details .rows {
    padding-bottom: calc(var(--details) + 2 * var(--inset));
    scroll-padding-bottom: calc(var(--details) + 2 * var(--inset));
  }
  /* A row is rounded and stands a little in from the edges, so a chosen one is a pane lying
     on the list and not a band across the window. Head and row keep the same columns. */
  .row {
    height: 42px;
    margin: 0 var(--inset) 2px;
    padding: 0 calc(var(--gutter) - var(--inset));
    border-radius: var(--r-md);
    cursor: default;
    outline-offset: -2px;
  }
  .row:hover {
    background: var(--glass);
  }
  .row.selected {
    background: var(--glass-on);
    box-shadow: var(--rim);
  }
  .state {
    display: grid;
    place-items: center;
    color: var(--mist);
  }
  .state.have {
    color: var(--brass);
  }
  .state.give {
    color: var(--patina);
  }
  .state.alarm {
    color: var(--alarm);
  }
  .name {
    display: flex;
    align-items: center;
    gap: 9px;
    min-width: 0;
    font-weight: 500;
  }
  .name .text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* What sets a torrent apart from the rest: its priority in cells of the map, as on the
     switch that sets it, and a stop where it has a limit of its own. Nothing for the usual. */
  .cells {
    display: flex;
    flex: none;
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
  .held {
    display: grid;
    flex: none;
    color: var(--mist);
  }
  .row.quiet .name {
    color: color-mix(in srgb, var(--porcelain) 78%, var(--slate-800));
  }
  .problem {
    grid-column: 6 / -1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--alarm);
    font-size: var(--t-sm);
  }
  /* Nothing is wrong that the person has to put right: it waits. */
  .problem.waits {
    color: color-mix(in srgb, var(--porcelain) 62%, var(--slate-800));
  }
  .size,
  .pct,
  .down,
  .up,
  .eta,
  .peers {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    text-align: end;
    white-space: nowrap;
  }
  .size,
  .eta,
  .peers,
  .pct {
    color: var(--mist);
  }
  .down {
    color: var(--brass);
  }
  .up {
    color: var(--patina);
  }
  .meta {
    display: none;
  }

  .notice {
    margin: auto;
    padding: 24px;
    max-width: 440px;
    text-align: center;
  }
  .notice h1 {
    margin: 0 0 6px;
    font-size: var(--t-xl);
    font-weight: 600;
  }
  .notice p {
    margin: 0 0 18px;
    color: var(--mist);
  }
  .notice.small {
    margin-top: 48px;
  }
  .blank-map {
    width: 240px;
    margin: 0 auto 22px;
  }
  .alarm {
    color: var(--alarm);
  }
  .selectable {
    user-select: text;
    -webkit-user-select: text;
  }
  .drop {
    position: absolute;
    inset: calc(var(--bar) + 4px) var(--inset) var(--inset);
    z-index: 4;
    display: grid;
    place-items: center;
    border: 2px dashed var(--porcelain);
    border-radius: var(--r-lg);
    background: var(--glass-panel);
    -webkit-backdrop-filter: var(--blur);
    backdrop-filter: var(--blur);
    font-size: var(--t-lg);
    font-weight: 500;
  }

  /* ---------------------------------------------------------------- details, status */
  /* Over the bottom of the list, not below it: the rows go on under the panel. */
  .details-wrap {
    grid-area: list;
    align-self: end;
    z-index: 2;
    height: var(--details);
    min-height: 0;
    margin: 0 var(--inset) var(--inset);
  }
  .status {
    grid-area: status;
    display: flex;
    align-items: center;
    gap: 22px;
    padding: 0 var(--gutter) var(--safe-bottom);
    color: var(--mist);
    font-size: var(--t-sm);
    white-space: nowrap;
    overflow: hidden;
  }
  .speeds {
    display: flex;
    align-items: center;
    gap: 16px;
    height: 24px;
    margin-inline-start: -10px;
    padding: 0 10px;
    border-radius: var(--r-pill);
    color: var(--mist);
    font: inherit;
    font-size: inherit;
  }
  .speeds:hover,
  .speeds.on {
    background: var(--glass-hover);
    color: var(--porcelain);
  }
  .speeds .of {
    color: var(--mist);
  }
  .status .own {
    user-select: text;
    -webkit-user-select: text;
  }
  /* Not an error, and nothing to fix here: what holds for incoming connections. Where the
     bar is short of room, the one word, the rest in the hint. */
  .status .nat {
    color: var(--brass);
  }
  .status .nat .short {
    display: none;
  }
  @media (max-width: 1150px) {
    .status .nat .long {
      display: none;
    }
    .status .nat .short {
      display: inline;
    }
  }
  .quick-away {
    position: fixed;
    inset: 0;
    z-index: 14;
  }
  /* The limits for all torrents, out of the status bar that shows the speeds they hold. */
  .quick {
    position: fixed;
    z-index: 15;
    left: calc(220px + var(--gutter) - 10px);
    bottom: calc(34px + var(--safe-bottom));
    display: grid;
    gap: 12px;
    width: min(460px, calc(100vw - 2 * var(--inset)));
    padding: 14px 16px 10px;
    border-radius: var(--r-lg);
    background: var(--sheen), var(--glass-sheet);
    box-shadow:
      var(--rim),
      0 24px 60px rgba(0, 0, 0, 0.45);
    -webkit-backdrop-filter: var(--blur-deep);
    backdrop-filter: var(--blur-deep);
    transform-origin: bottom left;
    animation: arrive 0.18s cubic-bezier(0.2, 0.8, 0.2, 1);
  }
  .quick h2 {
    margin: 0;
    font-size: var(--t-sm);
    font-weight: 500;
    color: var(--mist);
  }
  /* The two sets of limits: a switch with two positions, each with what it is set to. */
  .sets {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 2px;
    padding: 3px;
    border-radius: var(--r-md, 10px);
    background: var(--well);
  }
  .sets button {
    display: grid;
    gap: 1px;
    padding: 5px 12px 6px;
    border-radius: calc(var(--r-md, 10px) - 3px);
    color: var(--mist);
    font-weight: 500;
    text-align: start;
  }
  .sets button:hover {
    color: var(--porcelain);
  }
  .sets button.on {
    color: var(--porcelain);
    background: var(--glass-on);
    box-shadow: var(--rim);
  }
  .sets small {
    color: var(--mist);
    font-size: var(--t-sm);
    font-weight: 400;
    white-space: pre;
  }
  .by-clock {
    margin: -4px 0 2px;
    color: var(--mist);
    font-size: var(--t-sm);
  }

  .remove {
    width: min(480px, 100%);
  }
  .remove h2 {
    overflow-wrap: anywhere;
  }
  .remove p {
    margin: 0;
    color: var(--mist);
  }
  .remove footer {
    flex-wrap: wrap;
  }

  .toast {
    position: fixed;
    left: 50%;
    bottom: calc(44px + var(--safe-bottom));
    transform: translateX(-50%);
    z-index: 30;
    max-width: min(560px, calc(100% - 32px));
    padding: 9px 18px;
    background: var(--sheen), var(--glass-bright);
    border-radius: 20px;
    font-weight: 500;
    box-shadow: var(--rim-bright), var(--lift);
    -webkit-backdrop-filter: var(--blur-deep);
    backdrop-filter: var(--blur-deep);
    overflow-wrap: anywhere;
  }

  /* Narrower than the columns need: the peers and upload columns go first. */
  @media (max-width: 1040px) {
    .app {
      --cols: 22px minmax(140px, 3fr) var(--w-size, 72px) var(--w-map, minmax(100px, 1.4fr)) 44px var(--w-down, 82px) var(--w-eta, 86px);
    }
    .col.c-up,
    .col.c-peers,
    .row > .up,
    .row > .peers {
      display: none;
    }
  }

  /* ---------------------------------------------------------------- a phone */
  @media (max-width: 720px) {
    /* The filters are a strip over the list here, with no room for more. */
    .labels {
      display: none;
    }
    .app {
      grid-template-columns: minmax(0, 1fr);
      grid-template-rows: auto auto minmax(0, 1fr) auto;
      grid-template-areas: "bar" "side" "list" "status";
    }
    /* Nothing floats over the list here: the toolbar and the filters are above it. */
    .list {
      grid-area: list;
    }
    .list::before {
      content: none;
    }
    .rows,
    .with-details .rows {
      padding-block: 0 var(--inset);
      scroll-padding-block: 0;
    }
    .selection,
    .bar > .icon-btn {
      -webkit-backdrop-filter: none;
      backdrop-filter: none;
    }
    .bar {
      padding: calc(8px + var(--safe-top)) 10px 8px 12px;
    }
    .add span,
    .selection,
    .spacer {
      display: none;
    }
    .add {
      padding: 0;
      width: 38px;
      min-height: 38px;
    }
    .search {
      flex: 1;
      width: auto;
      height: 38px;
    }
    .side {
      margin: 0;
      border-radius: 0;
      background: none;
      box-shadow: none;
    }
    .lights {
      display: none;
    }
    nav {
      flex-direction: row;
      gap: 6px;
      padding: 0 12px 10px;
      overflow-x: auto;
      scrollbar-width: none;
    }
    /* Older Android web views know nothing of scrollbar-width and draw a bar under the row. */
    nav::-webkit-scrollbar {
      display: none;
    }
    nav button {
      grid-template-columns: 10px auto auto;
      gap: 8px;
      padding: 6px 13px;
      background: var(--glass);
      box-shadow: var(--rim);
      border-radius: var(--r-pill);
      white-space: nowrap;
    }
    nav button.on {
      background: var(--glass-bright);
      box-shadow: var(--rim-bright);
    }
    .head {
      display: none;
    }
    .row {
      grid-template-columns: 22px minmax(0, 1fr);
      grid-template-rows: auto auto auto;
      row-gap: 7px;
      column-gap: 10px;
      height: auto;
      margin: 0 var(--inset) 4px;
      padding: 12px 10px;
    }
    .row > .size,
    .row > .pct,
    .row > .down,
    .row > .up,
    .row > .eta,
    .row > .peers {
      display: none;
    }
    .row > .map,
    .row > .meta {
      grid-column: 1 / -1;
    }
    .meta {
      display: flex;
      justify-content: space-between;
      gap: 12px;
      color: var(--mist);
      font-size: var(--t-sm);
    }
    .meta > span:last-child {
      display: flex;
      gap: 12px;
    }
    .row > .problem {
      grid-column: 1 / -1;
      white-space: normal;
    }
    .details-wrap {
      position: fixed;
      inset: 0;
      z-index: 10;
      /* The whole screen, not its bottom edge: without this the box keeps to the size of
         its content and to the end it was aligned to. */
      align-self: stretch;
      height: auto;
      margin: 0;
    }
    .status {
      gap: 16px;
      padding-inline: 14px;
      min-height: 30px;
    }
    .quick {
      left: var(--inset);
      bottom: calc(44px + var(--safe-bottom));
    }
    /* Android draws its gesture bar over the page's bottom edge and reports no inset for it. */
    .mobile .status {
      padding-block: 6px max(var(--safe-bottom), 22px);
    }
    .wide-only {
      display: none;
    }
  }
</style>
