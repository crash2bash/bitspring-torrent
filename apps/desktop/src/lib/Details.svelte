<script lang="ts" module>
  export type Tab = "overview" | "speed" | "files" | "peers" | "trackers";
</script>

<script lang="ts">
  // Everything about one torrent: where its data is, its files, who it is talking to.
  import type { FileEntry, Priority, SeedRule, SessionSummary, TorrentDetails, TrackerEntry, Category } from "./api";
  import { buildTree, matching, type Row } from "./filetree";
  import type { MenuGroup, MenuItem } from "./ContextMenu.svelte";
  import FileTree from "./FileTree.svelte";
  import { eta, percent, rate, ratio, size, speed, times, typed } from "./format";
  import { plural, t } from "./i18n.svelte";
  import Icon from "./Icon.svelte";
  import PieceMap from "./PieceMap.svelte";
  import Combo from "./Combo.svelte";
  import PrioritySwitch, { CELLS } from "./PrioritySwitch.svelte";
  import { mayOpen } from "./may-open";
  import SpeedScale from "./SpeedScale.svelte";
  import { isRunning, tone } from "./state";
  import { slide } from "./slide";

  let {
    details,
    tab = $bindable("overview"),
    session,
    canReveal,
    onclose,
    onpause,
    onresume,
    onremove,
    onreveal,
    onplace,
    oncopy,
    onmenu,
    onplay,
    onstream,
    onfiles,
    onlimits,
    onpriority,
    onfilepriority,
    oncheck,
    oninorder,
    onseeding,
    ontrackersadd,
    ontrackerremove,
    ontrackertier,
    onwebseedsadd,
    onwebseedremove,
    categories,
    oncategory,
    ontags,
    onannounce,
    onmove,
    oncancelmove,
  }: {
    details: TorrentDetails;
    /** The tab that is open; the list's menu opens the panel on the one it means. */
    tab?: Tab;
    /** The limits over all torrents, which this one's stand under. */
    session: SessionSummary;
    /** The platform has a file manager to show the folder in. */
    canReveal: boolean;
    onclose: () => void;
    onpause: () => void;
    onresume: () => void;
    onremove: () => void;
    onreveal: () => void;
    /** Open a file or a folder of the torrent (`path` as its files have it) with what the
     *  system opens it with, or show it in the file manager; where `canReveal`. */
    onplace: (path: string, how: "open" | "reveal") => void;
    /** Put this text on the clipboard; the full path of a file or folder (`path`) when it
     *  is not text. */
    oncopy: (what: string | { path: string }) => void;
    /** Open this menu where it was asked for. */
    onmenu: (e: MouseEvent, label: string, groups: MenuGroup[]) => void;
    /** Watch this video in the player while it downloads; absent where no player can be started. */
    onplay?: (file: number) => void;
    /** Hand out the address a player opens to play this file. It need not be downloaded yet,
     *  but it has to be chosen for download: a file left out is not played. */
    onstream: (file: number) => void;
    onfiles: (files: number[]) => void;
    /** The torrent's own speed limits, bytes per second; null for none. */
    onlimits: (download: number | null, upload: number | null) => void;
    onpriority: (priority: Priority) => void;
    onfilepriority: (files: number[], priority: Priority) => void;
    /** Read the files again and check them against the torrent's hashes. */
    oncheck: () => void;
    /** Download from each file's start to its end, or the rarest pieces first. */
    oninorder: (inOrder: boolean) => void;
    /** For how long it seeds once it has everything. */
    onseeding: (rule: SeedRule) => void;
    /** Add the trackers typed, an address to a line; resolves to whether that went well. */
    ontrackersadd: (typed: string) => Promise<boolean>;
    ontrackerremove: (url: string) => void;
    /** Put a tracker in another tier: one there is (from 0), or one past the last. */
    ontrackertier: (url: string, tier: number) => void;
    /** Web seeds as typed, an address to a line; whether they were taken. */
    onwebseedsadd: (typed: string) => Promise<boolean>;
    onwebseedremove: (url: string) => void;
    /** The categories there are to choose from. */
    categories: Category[];
    oncategory: (name: string | null) => void;
    /** Tags to put on the torrent, and tags to take off it. */
    ontags: (add: string[], remove: string[]) => void;
    /** Ask the trackers for peers now: the one named, or all. */
    onannounce: (url?: string) => void;
    /** Choose another folder and move the files there; absent where no folder can be chosen. */
    onmove?: () => void;
    /** Call off the move that is under way. */
    oncancelmove: () => void;
  } = $props();


  const s = $derived(details.summary);
  const fraction = $derived(s.total_bytes > 0 ? s.progress_bytes / s.total_bytes : 0);
  /** The file "watch" means for the torrent as a whole. */
  // By the file's index: a torrent's list leaves out its padding, so a place in the list is not one.
  const playFile = $derived(details.play_file != null ? details.files.find((f) => f.index === details.play_file) : undefined);

  const tabs = $derived<{ id: Tab; label: string; count?: number }[]>([
    { id: "overview", label: t("details.overview") },
    { id: "speed", label: t("details.speedTab") },
    { id: "files", label: t("details.files"), count: details.files.length },
    { id: "peers", label: t("details.peers"), count: details.peers.length },
    { id: "trackers", label: t("details.trackers"), count: details.trackers.length },
  ]);

  /** The limits of seeding in words: "until 2.00 given or 600 min", or that there are none. */
  function limits(r: number | null, m: number | null): string {
    const parts = [r ? t("seed.toRatio", { ratio: times(r) }) : "", m ? t("seed.toTime", { time: eta(m * 60) }) : ""].filter(Boolean);
    return parts.length ? parts.join(t("seed.or")) : t("seed.noLimit");
  }

  // The torrent's own limits as they are being typed; sent when a field is left.
  let ownRatio = $state("");
  let ownMinutes = $state("");
  let ownOf = "";
  $effect(() => {
    // Another torrent, or its rule changed elsewhere: the fields show what holds.
    const key = `${s.id} ${JSON.stringify(s.seeding)}`;
    if (key === ownOf) return;
    ownOf = key;
    ownRatio = s.seeding.rule === "own" && s.seeding.ratio ? new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 }).format(s.seeding.ratio) : "";
    ownMinutes = s.seeding.rule === "own" && s.seeding.minutes ? String(s.seeding.minutes) : "";
  });
  function sendOwn() {
    const minutes = typed(ownMinutes);
    onseeding({ rule: "own", ratio: typed(ownRatio), minutes: minutes ? Math.round(minutes) : null });
  }

  /** Everything chosen for download is there. */
  const whole = $derived(s.total_bytes > 0 && s.progress_bytes >= s.total_bytes);
  /** What the last check of the files came to, in a sentence or two. */
  const checkSaid = $derived.by(() => {
    const c = s.check;
    if (!c) return "";
    const said: string[] = [];
    if (c.lost_pieces > 0) {
      const more = c.lost_files - c.lost_names.length;
      const names = c.lost_names.join(", ") + (more > 0 ? t("check.andMore", { n: more }) : "");
      said.push(t("check.lost", { pieces: c.lost_pieces, size: size(c.lost_bytes), names }));
      // What became of them since: fetched again, being fetched, or waiting for a start.
      said.push(t(whole ? "check.lostBack" : isRunning(s.state) ? "check.lostFetching" : "check.lostWaiting"));
    } else {
      said.push(t(c.good_pieces === c.total_pieces ? "check.whole" : "check.clean"));
    }
    if (c.found_pieces > 0) said.push(t("check.found", { size: size(c.found_bytes) }));
    said.push(c.took_ms < 1000 ? t("check.readAtOnce", { size: size(c.checked_bytes) }) : t("check.read", { size: size(c.checked_bytes), time: eta(Math.round(c.took_ms / 1000)) }));
    return said.join(" ");
  });

  // Trackers being typed in, and the one about to be taken off (asked twice: an address
  // with a key in it is not something to lose to a slip of the hand).
  let adding = $state(false);
  let typedTrackers = $state("");
  let removing = $state("");
  let trackersOf = "";
  $effect(() => {
    // Another torrent: nothing half done is carried over to it.
    if (s.id === trackersOf) return;
    trackersOf = s.id;
    adding = false;
    typedTrackers = "";
    removing = "";
    addingSeeds = false;
    typedSeeds = "";
  });
  // A tag being typed.
  let typedTag = $state("");
  function addTag(e: SubmitEvent) {
    e.preventDefault();
    if (!typedTag.trim()) return;
    ontags([typedTag], []);
    typedTag = "";
  }
  // The same for web seeds, on the tab they share with the peers.
  let addingSeeds = $state(false);
  let typedSeeds = $state("");
  async function addWebSeeds(e: SubmitEvent) {
    e.preventDefault();
    if (!typedSeeds.trim()) return;
    if (await onwebseedsadd(typedSeeds)) {
      addingSeeds = false;
      typedSeeds = "";
    }
  }
  async function addTrackers(e: SubmitEvent) {
    e.preventDefault();
    if (!typedTrackers.trim()) return;
    if (await ontrackersadd(typedTrackers)) {
      adding = false;
      typedTrackers = "";
    }
  }
  /** A tracker is asked only while the torrent runs, and never one that is not asked at all. */
  const asks = (r: TrackerEntry) => isRunning(s.state) && (r.status === "waiting" || r.status === "working" || r.status === "failed");
  /** One in reserve is asked when asked for by name, once. */
  const asksByHand = (r: TrackerEntry) => asks(r) || (isRunning(s.state) && r.status === "standby");
  /** What there is to say of a tracker under its address: why it is not asked, what went
   *  wrong, or what it said itself. */
  function said(r: TrackerEntry): string {
    if (r.status === "refused") return t("trackers.refusedWhy");
    if (r.status === "unsupported") return t("trackers.unsupportedWhy");
    if (r.status === "standby") {
      const inTier = details.trackers.some((o) => o.tier === r.tier && o.url !== r.url && o.status !== "standby" && o.status !== "refused" && o.status !== "unsupported");
      return t(inTier ? "trackers.standbyTier" : "trackers.standbyEarlier");
    }
    return r.status === "failed" || r.status === "working" || r.status === "asking" ? (r.message ?? "") : "";
  }
  /** How many tiers the torrent's trackers are in; a torrent with one to each needs no word on them. */
  const tierCount = $derived(details.trackers.length ? details.trackers[details.trackers.length - 1].tier + 1 : 0);
  const count = (n: number | null) => (n == null ? "–" : new Intl.NumberFormat().format(n));

  /** The files in their folders, and those that have what was typed to look for. */
  const tree = $derived(buildTree(details.files));
  let find = $state("");
  const matches = $derived(matching(tree, find));

  /** Chooses these files for download, or leaves them out. */
  function chooseFiles(files: FileEntry[], on: boolean) {
    const these = new Set(files.map((f) => f.index));
    const chosen = details.files.filter((f) => (these.has(f.index) ? on : f.included)).map((f) => f.index);
    // A torrent with no files chosen is a torrent to remove, not a selection.
    if (chosen.length > 0) onfiles(chosen);
  }

  /** What a right click on a row of the files offers: for a file, or for all of a folder's. */
  function fileMenu(e: MouseEvent, row: Row<FileEntry>, files: FileEntry[]) {
    e.preventDefault();
    e.stopPropagation();
    const file = row.kind === "file" ? row.file : null;
    const path = row.kind === "file" ? row.file.path : row.folder.path;
    const name = row.kind === "file" ? row.name : row.folder.name;
    const groups: MenuGroup[] = [];

    // A file that can be played: chosen, and of a kind a player takes.
    if (file?.kind && file.included) {
      const items: MenuItem[] = [];
      if (onplay && file.kind === "video") items.push({ label: t("action.watch"), icon: "play", onpick: () => onplay(file.index) });
      items.push({ label: t("action.stream"), icon: "copy", onpick: () => onstream(file.index) });
      groups.push({ items });
    }

    // A file is opened once it is all there; a folder once anything of it is. Only what is
    // looked at, listened to or read: a torrent's files are a stranger's (may-open.ts).
    if (canReveal) {
      const there = file ? file.length > 0 && file.progress_bytes >= file.length : files.some((f) => f.progress_bytes > 0);
      const runs = !mayOpen(path, !file);
      groups.push({
        items: [
          { label: t(file ? "files.open" : "files.openFolder"), detail: runs ? t("files.runs") : undefined, disabled: !there || runs, onpick: () => onplace(path, "open") },
          { label: t("action.reveal"), icon: "folder", onpick: () => onplace(path, "reveal") },
        ],
      });
    }

    // Leaving out every file of the torrent would be removing it: not from here.
    const on = files.every((f) => f.included);
    const these = new Set(files.map((f) => f.index));
    const nothingLeft = on && details.files.every((f) => these.has(f.index) || !f.included);
    groups.push({ items: [{ label: t("files.download"), toggle: true, checked: on, disabled: nothingLeft, onpick: () => chooseFiles(files, !on) }] });

    const left = waiting(files);
    const level = (p: Priority): MenuItem => ({
      label: t(`priority.${p}`),
      cells: CELLS[p],
      checked: left.length > 0 && left.every((f) => f.priority === p),
      disabled: left.length === 0,
      onpick: () => onfilepriority(left.map((f) => f.index), p),
    });
    groups.push({ title: t("priority.title"), items: [level("high"), level("normal"), level("low")] });

    groups.push({
      items: [
        { label: t("files.copyName"), icon: "copy", onpick: () => oncopy(name) },
        { label: t("files.copyPath"), onpick: () => oncopy({ path }) },
      ],
    });
    onmenu(e, name, groups);
  }

  /** The files whose priority still matters: chosen, and not all there. */
  const waiting = (files: FileEntry[]) => files.filter((f) => f.included && f.progress_bytes < f.length);
  /** The priority they all have, or null when they differ. */
  function common(files: FileEntry[]): Priority | null {
    const first = files[0]?.priority ?? null;
    return files.every((f) => f.priority === first) ? first : null;
  }
  /** How much of a folder is there, of what was chosen of it (of all of it, none being). */
  function folderDone(files: FileEntry[]): string {
    const counted = files.some((f) => f.included) ? files.filter((f) => f.included) : files;
    return percent(
      counted.reduce((a, f) => a + f.progress_bytes, 0),
      counted.reduce((a, f) => a + f.length, 0),
    );
  }

  /** What stands over the torrent's own limit, said under its scale. */
  function over(share: number | null, all: number | null): string {
    if (share != null) return t("limit.share", { speed: rate(share) });
    return all != null ? t("limit.all", { speed: rate(all) }) : "";
  }
</script>

<section class="details" aria-label={s.name}>
  <header>
    <button class="icon-btn back" onclick={onclose} aria-label={t("common.back")}><Icon name="back" /></button>
    <h2 title={s.name}>{s.name}</h2>
    <div class="actions">
      {#if playFile && onplay && playFile.kind === "video"}
        <button class="btn primary" onclick={() => onplay(playFile.index)}><Icon name="play" size={14} />{t("action.watch")}</button>
      {:else if playFile}
        <button class="btn" onclick={() => onstream(playFile.index)}><Icon name="copy" size={16} />{t("action.streamShort")}</button>
      {/if}
      {#if isRunning(s.state)}
        <button class="icon-btn" onclick={onpause} aria-label={t("action.pause")} title={t("action.pause")}><Icon name="pause" /></button>
      {:else}
        {@const start = s.state === "queued" ? t("action.startNow") : t("action.resume")}
        <!-- While its files are being moved a torrent is neither started nor removed. -->
        <button class="icon-btn" onclick={onresume} disabled={s.state === "moving"} aria-label={start} title={start}><Icon name="down" /></button>
      {/if}
      {#if canReveal}
        <button class="icon-btn" onclick={onreveal} aria-label={t("action.reveal")} title={t("action.reveal")}><Icon name="folder" /></button>
      {/if}
      <button class="icon-btn" onclick={onremove} disabled={s.state === "moving"} aria-label={t("action.remove")} title={t("action.remove")}><Icon name="trash" /></button>
      <button class="icon-btn close" onclick={onclose} aria-label={t("common.close")} title={t("common.close")}><Icon name="close" /></button>
    </div>
  </header>

  <div class="tabs" role="tablist" use:slide>
    {#each tabs as item}
      <button role="tab" aria-selected={tab === item.id} class:on={tab === item.id} onclick={() => (tab = item.id)}>
        {item.label}{#if item.count}<span class="count figures">{item.count}</span>{/if}
      </button>
    {/each}
  </div>

  <div class="pane" role="tabpanel">
    {#if tab === "overview"}
      {#if s.error}
        <p class="error" class:waits={s.away}><Icon name={s.away ? "pause" : "alert"} size={18} />{s.away ? t(s.files_gone ? "away.gone" : "away.waits") : s.error}</p>
      {/if}
      <PieceMap pieces={details.pieces} chosen={details.pieces_chosen} {fraction} tone={tone(s.state, s.away)} rows={3} label={t("map.label", { percent: percent(s.progress_bytes, s.total_bytes) })} />
      <p class="map-note">{t("map.note")}{#if details.pieces_chosen.includes(false)} {t("map.notChosen")}{/if}</p>
      <dl>
        <div>
          <dt>{t("col.status")}</dt>
          <dd>{s.away ? t(s.files_gone ? "state.gone" : "state.away") : t(`state.${s.state}`)}{#if s.eta_secs != null}, {t("details.left", { time: eta(s.eta_secs) })}{/if}{#if s.holdup}. {t(`holdup.${s.holdup.why}`)}{/if}</dd>
        </div>
        <div>
          <dt>{t("details.downloaded")}</dt>
          <dd class="figures">{t("details.of", { done: size(s.progress_bytes), total: size(s.total_bytes) })} ({percent(s.progress_bytes, s.total_bytes)})</dd>
        </div>
        <div>
          <dt>{t("details.uploaded")}</dt>
          <dd class="figures">{size(s.uploaded_bytes)}{#if ratio(s.uploaded_bytes, s.progress_bytes)}, {t("details.ratio", { ratio: ratio(s.uploaded_bytes, s.progress_bytes) })}{/if}</dd>
        </div>
        <div>
          <dt>{t("seed.title")}</dt>
          <dd class="figures" class:reached={s.seeded_enough}>
            {[s.seeded_secs > 0 ? t("seed.for", { time: eta(s.seeded_secs) }) : "", limits(s.seed_ratio, s.seed_minutes)].filter(Boolean).join("; ")}{s.seeded_enough ? `. ${t("seed.enough")}` : ""}
          </dd>
        </div>
        <div>
          <dt>{t("details.speed")}</dt>
          <dd class="figures"><span class="have">↓ {speed(s.download_speed) || "0"}</span> <span class="give">↑ {speed(s.upload_speed) || "0"}</span></dd>
        </div>
        <div>
          <dt>{t("details.peers")}</dt>
          <dd class="figures">{t("details.peersOf", { connected: s.peers_connected, seen: s.peers_seen })}</dd>
        </div>
        <div>
          <dt>{t("details.pieces")}</dt>
          <dd class="figures">{details.total_pieces} × {size(details.piece_length)}</dd>
        </div>
        <div class="wide">
          <dt>{t("check.title")}</dt>
          <dd class="check">
            <span class:lost={s.state !== "checking" && !whole && (s.check?.lost_pieces ?? 0) > 0}>
              {#if s.state === "checking"}
                {t("check.running", { percent: percent(s.progress_bytes, s.total_bytes) })}
              {:else}
                {checkSaid || t("check.never")}
              {/if}
            </span>
            <button class="btn" onclick={oncheck} disabled={s.state === "checking"}><Icon name="scan" size={14} />{t("check.do")}</button>
          </dd>
        </div>
        <div class="wide">
          <dt>{t("details.folder")}</dt>
          <dd class="check">
            <span class="selectable">
              {s.output_folder}
              {#if s.moving}
                <small class="moving figures">{t("move.running", { percent: percent(s.moving.moved_bytes, s.moving.total_bytes), moved: size(s.moving.moved_bytes), total: size(s.moving.total_bytes) })}</small>
              {/if}
            </span>
            {#if s.state === "moving"}
              <button class="btn" onclick={oncancelmove}>{t("common.cancel")}</button>
            {:else if onmove}
              <button class="btn" onclick={onmove} disabled={s.state === "checking"}><Icon name="folder" size={14} />{t("move.do")}</button>
            {/if}
          </dd>
        </div>
        <div>
          <dt>{t("category.of")}</dt>
          <dd class="category">
            <Combo label={t("category.of")} choices={[{ value: "", label: t("category.none") }, ...categories.map((c) => ({ value: c.name, label: c.name, meta: c.folder ?? undefined }))]} bind:value={() => s.category ?? "", (v) => oncategory(v || null)} />
          </dd>
        </div>
        <div class="wide">
          <dt>{t("tags.title")}</dt>
          <dd class="tags">
            {#each s.tags as name (name)}
              <span class="tag">{name}<button class="icon-btn" onclick={() => ontags([], [name])} aria-label={t("tags.remove", { tag: name })} title={t("tags.remove", { tag: name })}><Icon name="close" size={12} /></button></span>
            {/each}
            <form onsubmit={addTag}><input class="field" bind:value={typedTag} placeholder={t("tags.add")} aria-label={t("tags.add")} maxlength="64" /></form>
          </dd>
        </div>
        <div class="wide">
          <dt>{t("details.hash")}</dt>
          <dd class="selectable figures">{s.id}</dd>
        </div>
      </dl>
    {:else if tab === "speed"}
      <div class="speed">
        <div class="scales">
          <SpeedScale
            label={t("limit.down")}
            tone="have"
            speed={s.download_speed}
            limit={s.download_limit}
            ceiling={session.download_limit}
            share={s.download_share}
            note={over(s.download_share, session.download_limit)}
            onchange={(limit) => onlimits(limit, s.upload_limit)}
          />
          <SpeedScale
            label={t("limit.up")}
            tone="give"
            speed={s.upload_speed}
            limit={s.upload_limit}
            ceiling={session.upload_limit}
            share={s.upload_share}
            note={over(s.upload_share, session.upload_limit)}
            onchange={(limit) => onlimits(s.download_limit, limit)}
          />
        </div>
        <div class="standing">
          <h3 id="priority-title">{t("priority.title")}</h3>
          <PrioritySwitch value={s.priority} label={t("priority.title")} onchange={onpriority} />
          <p>{t("priority.note")}</p>
          {#if s.state === "queued"}
            <p class="queued"><Icon name="line" size={16} />{t("queue.waiting")}</p>
          {/if}
          <label class="in-order"><input type="checkbox" checked={s.in_order} onchange={(e) => oninorder(e.currentTarget.checked)} />{t("order.inOrder")}</label>
          <p>{t("order.note")}</p>
        </div>
        <fieldset class="standing seeding">
          <legend>{t("seed.title")}</legend>
          <label><input type="radio" name="seed-rule" checked={s.seeding.rule === "common"} onchange={() => onseeding({ rule: "common" })} />{t("seed.common")}</label>
          <label><input type="radio" name="seed-rule" checked={s.seeding.rule === "forever"} onchange={() => onseeding({ rule: "forever" })} />{t("seed.forever")}</label>
          <label><input type="radio" name="seed-rule" checked={s.seeding.rule === "own"} onchange={sendOwn} />{t("seed.own")}</label>
          {#if s.seeding.rule === "own"}
            <div class="own">
              <label>{t("seed.ratio")}<input class="field figures" inputmode="decimal" bind:value={ownRatio} onchange={sendOwn} placeholder="—" /></label>
              <label>{t("seed.minutes")}<input class="field figures" inputmode="numeric" bind:value={ownMinutes} onchange={sendOwn} placeholder="—" /></label>
            </div>
          {/if}
          <p>{t("seed.holds", { limits: limits(s.seed_ratio, s.seed_minutes) })}{s.seeded_enough ? ` ${t("seed.enough")}` : ""}</p>
        </fieldset>
      </div>
    {:else if tab === "files"}
      {#if details.files.length >= 20}
        <input class="field find" type="search" bind:value={find} placeholder={t("tree.find")} aria-label={t("tree.find")} spellcheck="false" />
      {/if}
      <div class="files">
        <FileTree {tree} {matches} key={s.id} label={t("details.files")} chosen={(f) => f.included} onchoose={chooseFiles} onmenu={fileMenu}>
          {#snippet after(row)}
            {#if row.kind === "file"}
              {@const f = row.file}
              <span class="order">
                {#if f.included && f.progress_bytes < f.length}
                  <PrioritySwitch bare value={f.priority} label={t("priority.ofFile", { name: f.path })} onchange={(p) => onfilepriority([f.index], p)} />
                {/if}
              </span>
              <span class="figures dim">{percent(f.progress_bytes, f.length)}</span>
              <span class="figures">{size(f.length)}</span>
              <span class="file-actions">
                {#if f.kind && f.included}
                  {#if onplay && f.kind === "video"}
                    <button class="icon-btn" onclick={() => onplay(f.index)} aria-label={t("action.watchFile", { name: f.path })} title={t("action.watch")}><Icon name="play" size={14} /></button>
                  {/if}
                  <button class="icon-btn" onclick={() => onstream(f.index)} aria-label={t("action.streamFile", { name: f.path })} title={t("action.stream")}><Icon name="copy" size={16} /></button>
                {/if}
              </span>
            {:else}
              {@const left = waiting(row.folder.all)}
              <span class="order">
                {#if left.length > 0}
                  <PrioritySwitch bare value={common(left)} label={t("priority.ofFile", { name: row.folder.path })} onchange={(p) => onfilepriority(left.map((f) => f.index), p)} />
                {/if}
              </span>
              <span class="figures dim">{folderDone(row.folder.all)}</span>
              <span class="figures">{size(row.folder.length)}</span>
              <span></span>
            {/if}
          {/snippet}
        </FileTree>
        {#if matches && matches.size === 0}<p class="nothing">{t("tree.nothing")}</p>{/if}
      </div>
    {:else if tab === "peers"}
      <!-- Web seeds: servers the files come from besides the peers, and above them. -->
      <div class="tracker-bar">
        <button class="btn" onclick={() => (addingSeeds = !addingSeeds)} aria-expanded={addingSeeds}><Icon name="plus" size={14} />{t("webseeds.add")}</button>
        {#if details.web_seeds.length === 0}<span class="dim">{t("webseeds.none")}</span>{/if}
      </div>
      {#if addingSeeds}
        <form class="tracker-add" onsubmit={addWebSeeds}>
          <!-- svelte-ignore a11y_autofocus -->
          <textarea class="field" rows="2" bind:value={typedSeeds} aria-label={t("webseeds.addLabel")} placeholder={t("webseeds.addLabel")} spellcheck="false" autocapitalize="off" autofocus></textarea>
          <div>
            <button class="btn primary" type="submit" disabled={!typedSeeds.trim()}>{t("trackers.addDo")}</button>
            <button class="btn" type="button" onclick={() => (addingSeeds = false)}>{t("common.cancel")}</button>
          </div>
        </form>
      {/if}
      {#if details.web_seeds.length > 0}
        <table class="trackers web-seeds">
          <thead>
            <tr><th>{t("webseeds.address")}</th><th>{t("trackers.status")}</th><th class="num">↓</th><th></th></tr>
          </thead>
          <tbody>
            {#each details.web_seeds as r (r.url)}
              <tr class={r.status === "idle" ? "idle" : r.status}>
                <td class="address">
                  <span class="selectable">{r.url}</span>
                  {#if r.status === "refused"}<small>{t("webseeds.refusedWhy")}</small>{:else if r.message}<small>{r.message}</small>{/if}
                </td>
                <td class="status"><i></i>{t(`webseeds.is.${r.status}`)}</td>
                <td class="num figures">{r.downloaded_bytes > 0 ? size(r.downloaded_bytes) : "–"}</td>
                <td class="row-actions">
                  {#if removing === r.url}
                    <button class="btn danger" onclick={() => ((removing = ""), onwebseedremove(r.url))} onblur={() => (removing = "")}>{t("trackers.removeDo")}</button>
                  {:else}
                    <button class="icon-btn" onclick={() => (removing = r.url)} aria-label={t("trackers.removeOne", { url: r.url })} title={t("webseeds.remove")}><Icon name="close" size={16} /></button>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
      {#if details.peers.length === 0}
        <p class="empty">{isRunning(s.state) ? t("peers.none") : t("peers.stopped")}</p>
      {:else}
        <table>
          <thead>
            <tr><th>{t("peers.address")}</th><th>{t("peers.client")}</th><th>{t("peers.via")}</th><th class="num">↓</th><th class="num">↑</th></tr>
          </thead>
          <tbody>
            {#each details.peers as p (p.address)}
              <tr>
                <td class="figures selectable">{p.address}</td>
                <td>{p.client ?? ""}</td>
                <td>{p.connection ?? ""}</td>
                <td class="num figures">{size(p.downloaded_bytes)}</td>
                <td class="num figures">{size(p.uploaded_bytes)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if s.peers_connected > details.peers.length}
          <p class="empty">{plural("peers.more", s.peers_connected - details.peers.length)}</p>
        {/if}
      {/if}
    {:else}
      <div class="tracker-bar">
        <button class="btn" onclick={() => (adding = !adding)} aria-expanded={adding}><Icon name="plus" size={14} />{t("trackers.add")}</button>
        <button class="btn" onclick={() => onannounce()} disabled={!details.trackers.some(asks)}><Icon name="again" size={14} />{t("trackers.askAll")}</button>
        {#if details.private}<span class="dim">{t("trackers.private")}</span>{/if}
      </div>
      {#if adding}
        <form class="tracker-add" onsubmit={addTrackers}>
          <!-- svelte-ignore a11y_autofocus -->
          <textarea class="field" rows="3" bind:value={typedTrackers} aria-label={t("trackers.addLabel")} placeholder={t("trackers.addLabel")} spellcheck="false" autocapitalize="off" autofocus></textarea>
          <div>
            <button class="btn primary" type="submit" disabled={!typedTrackers.trim()}>{t("trackers.addDo")}</button>
            <button class="btn" type="button" onclick={() => (adding = false)}>{t("common.cancel")}</button>
          </div>
        </form>
      {/if}
      {#if details.trackers.length === 0}
        <p class="empty">{t(details.private ? "trackers.nonePrivate" : "trackers.none")}</p>
      {:else}
        <table class="trackers">
          <thead>
            <tr>
              <th class="tier" title={t("trackers.tiersHint")}>{t("trackers.tier")}</th><th>{t("trackers.address")}</th><th>{t("trackers.status")}</th><th class="num">{t("trackers.peers")}</th><th class="num">{t("trackers.seeds")}</th><th class="num">{t("trackers.leeches")}</th><th class="num" title={t("trackers.downloadedHint")}>{t("trackers.downloaded")}</th><th class="num">{t("trackers.next")}</th><th></th>
            </tr>
          </thead>
          <tbody>
            {#each details.trackers as r, i (r.url)}
              <!-- The trackers of a tier together, under one rule; the tier's number on each, to
                   move one to another. -->
              <tr class={r.status} class:tier-next={i > 0 && details.trackers[i - 1].tier === r.tier}>
                <td class="tier">
                  <label class="tier-pick" title={t("trackers.tiersHint")}>
                    <select class="figures" value={r.tier} onchange={(e) => ontrackertier(r.url, Number(e.currentTarget.value))} aria-label={t("trackers.tierOf", { url: r.url })}>
                      {#each { length: tierCount } as _, n (n)}<option value={n}>{n + 1}</option>{/each}
                      <option value={tierCount}>{t("trackers.tierNew")}</option>
                    </select>
                    <span class="figures" aria-hidden="true">{r.tier + 1}</span><Icon name="chevron" size={12} />
                  </label>
                </td>
                <td class="address">
                  <span class="selectable">{r.url}</span>
                  {#if said(r)}<small>{said(r)}</small>{/if}
                </td>
                <td class="status"><i></i>{t(`trackers.is.${r.status}`)}</td>
                <td class="num figures">{count(r.peers)}</td>
                <td class="num figures">{count(r.seeders)}</td>
                <td class="num figures">{count(r.leechers)}</td>
                <td class="num figures">{count(r.downloaded)}</td>
                <td class="num figures">{r.next_in_secs == null || !asks(r) ? "–" : r.next_in_secs === 0 ? t("trackers.now") : eta(r.next_in_secs)}</td>
                <td class="row-actions">
                  {#if removing === r.url}
                    <button class="btn danger" onclick={() => ((removing = ""), ontrackerremove(r.url))} onblur={() => (removing = "")}>{t("trackers.removeDo")}</button>
                  {:else}
                    <button class="icon-btn" onclick={() => onannounce(r.url)} disabled={!asksByHand(r)} aria-label={t("trackers.askOne", { url: r.url })} title={t("trackers.ask")}><Icon name="again" size={16} /></button>
                    <button class="icon-btn" onclick={() => (removing = r.url)} aria-label={t("trackers.removeOne", { url: r.url })} title={t("trackers.remove")}><Icon name="close" size={16} /></button>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    {/if}
  </div>
</section>

<style>
  /* The tags on a torrent, each with the way to take it off, and the field for another. */
  .tags {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .tag {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 1px 2px 1px 10px;
    border-radius: var(--r-pill);
    background: var(--well);
    box-shadow: var(--rim);
    font-size: var(--t-sm);
  }
  .tags .field {
    width: 150px;
    padding-block: 3px;
  }
  .category {
    max-width: 260px;
  }
  .details {
    display: flex;
    flex-direction: column;
    min-height: 0;
    height: 100%;
    overflow: hidden;
    border-radius: var(--r-lg);
    background: var(--sheen), var(--glass-panel);
    box-shadow: var(--rim), var(--lift);
    -webkit-backdrop-filter: var(--blur);
    backdrop-filter: var(--blur);
  }
  header {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 10px 0 var(--gutter);
  }
  h2 {
    flex: 1;
    min-width: 0;
    margin: 0;
    font-size: var(--t-md);
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .actions {
    display: flex;
    align-items: center;
    gap: 2px;
  }
  .actions .btn {
    min-height: 30px;
    margin-inline-end: 6px;
  }
  .back {
    display: none;
  }

  /* One control with four positions: a track sunk into the panel, and a pane of glass over
     the position it is in. */
  .tabs {
    display: flex;
    align-self: flex-start;
    gap: 2px;
    max-width: calc(100% - 2 * (var(--gutter) - 4px));
    margin: 8px calc(var(--gutter) - 4px) 0;
    padding: 3px;
    background: var(--well);
    border-radius: var(--r-pill);
    flex: none;
  }
  .tabs button {
    padding: 4px 13px;
    border-radius: var(--r-pill);
    color: var(--mist);
    font-weight: 500;
    white-space: nowrap;
  }
  .tabs button:hover {
    color: var(--porcelain);
  }
  .tabs button.on {
    color: var(--porcelain);
    background: var(--glass-on);
    box-shadow: var(--rim);
  }
  .count {
    margin-inline-start: 6px;
    color: var(--mist-dim);
    font-size: var(--t-sm);
  }

  .pane {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 14px var(--gutter) calc(14px + var(--safe-bottom));
  }
  .map-note {
    margin: 6px 0 14px;
    color: var(--mist-dim);
    font-size: var(--t-xs);
  }
  .error {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    margin: 0 0 12px;
    color: var(--alarm);
    user-select: text;
    -webkit-user-select: text;
  }
  /* A disk that is away is waited for: nothing is wrong that is to be put right. */
  .error.waits {
    color: color-mix(in srgb, var(--porcelain) 62%, var(--slate-800));
  }

  dl {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(230px, 1fr));
    gap: 10px 24px;
    margin: 0;
  }
  dl > div.wide {
    grid-column: 1 / -1;
  }
  dt {
    color: var(--mist);
    font-size: var(--t-xs);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .have {
    color: var(--brass);
  }
  .give {
    color: var(--patina);
    margin-inline-start: 10px;
  }
  .selectable {
    user-select: text;
    -webkit-user-select: text;
  }
  .dim {
    color: var(--mist);
  }

  /* The torrent's two scales, and beside them where it stands among the others. */
  .speed {
    display: grid;
    /* Side by side where there is room for both; one under the other where there is not. */
    grid-template-columns: repeat(auto-fit, minmax(min(264px, 100%), 1fr));
    gap: 20px 32px;
    align-items: start;
  }
  .scales {
    display: grid;
    gap: 10px;
  }
  .standing h3 {
    margin: 0 0 8px;
    font-size: inherit;
    font-weight: 500;
  }
  .standing p {
    margin: 10px 0 0;
    color: var(--mist);
    font-size: var(--t-sm);
    max-width: 44ch;
  }
  .seeding {
    display: grid;
    gap: 8px;
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
  }
  .seeding legend {
    padding: 0;
    margin-bottom: 8px;
    font-weight: 500;
  }
  .seeding label {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .seeding input[type="radio"] {
    accent-color: var(--porcelain);
    width: 16px;
    height: 16px;
    margin: 0;
    flex: none;
  }
  .seeding .own {
    display: flex;
    gap: 12px;
    padding-inline-start: 24px;
  }
  .seeding .own label {
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .seeding .own .field {
    width: 58px;
    min-width: 0;
    color: var(--porcelain);
  }
  .seeding p {
    margin-top: 4px;
  }
  .reached {
    color: var(--brass);
  }
  .in-order {
    display: flex;
    gap: 8px;
    align-items: center;
    margin-top: 18px;
  }
  .standing .in-order + p {
    margin-top: 6px;
  }
  .in-order input {
    accent-color: var(--porcelain);
    width: 16px;
    height: 16px;
    flex: none;
  }
  .check {
    display: flex;
    gap: 6px 16px;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
  }
  .check span {
    flex: 1 1 28ch;
    max-width: 72ch;
  }
  .check .moving {
    display: block;
    margin-top: 2px;
    font-size: var(--t-sm);
    color: var(--brass);
    user-select: none;
    -webkit-user-select: none;
  }
  .check .lost {
    color: var(--alarm);
  }
  .standing .queued {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    color: var(--porcelain);
  }
  .standing .queued :global(svg) {
    flex: none;
    margin-top: 2px;
  }

  /* The cells at the end of a file's row: its priority, how much is there, its size, and
     what can be done with it. */
  .files {
    --cells: 104px 52px 84px 68px;
  }
  .files > .nothing {
    margin: 12px 0 0;
    color: var(--mist);
  }
  .find {
    width: min(100%, 300px);
    margin-bottom: 8px;
    padding-block: 5px;
  }
  .files .figures {
    text-align: end;
  }
  .files .order {
    display: flex;
    justify-content: flex-end;
  }
  .file-actions {
    display: flex;
    justify-content: flex-end;
  }
  .tracker-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 10px;
    margin-bottom: 14px;
  }
  .tracker-bar span {
    margin-inline-start: auto;
    font-size: var(--t-sm);
  }
  .tracker-add {
    display: grid;
    gap: 8px;
    margin-bottom: 16px;
  }
  .tracker-add textarea {
    resize: vertical;
    min-height: 68px;
    font-family: var(--font-figures);
  }
  .tracker-add div {
    display: flex;
    gap: 8px;
  }
  /* The address takes what the figures leave, and is the one cell that wraps. */
  .trackers .address {
    width: 100%;
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .trackers .address small {
    display: block;
    margin-top: 2px;
    font-size: var(--t-xs);
    color: var(--mist-dim);
  }
  .trackers tr.failed .address small {
    color: var(--alarm);
  }
  .trackers .status i {
    display: inline-block;
    width: 7px;
    height: 7px;
    margin-inline-end: 7px;
    border-radius: 50%;
    background: var(--mist-dim);
  }
  .trackers tr.working .status i {
    background: var(--patina);
  }
  .trackers tr.failed .status i {
    background: var(--alarm);
  }
  .trackers tr.asking .status i,
  .trackers tr.waiting .status i {
    background: var(--brass);
  }
  .trackers tr:is(.idle, .refused, .unsupported, .standby) :is(.address span, .status) {
    color: var(--mist);
  }
  /* In reserve: a ring, where the ones asked have a dot. */
  .trackers tr.standby .status i {
    background: none;
    box-shadow: inset 0 0 0 1.5px var(--mist-dim);
  }
  /* The trackers of a tier under one rule: no line between them, and their number quieter
     after the first. */
  .trackers tr.tier-next td {
    border-top-color: transparent;
  }
  .trackers tr.tier-next .tier-pick {
    color: var(--mist-dim);
  }
  .trackers .tier {
    padding-inline-end: 6px;
  }
  /* The tier's number, with the list of tiers over it: a native list to choose from, drawn
     as the number it is. */
  .tier-pick {
    position: relative;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    min-width: 34px;
    padding: 2px 6px;
    margin-inline-start: -6px;
    border-radius: var(--r-sm);
    color: var(--porcelain);
  }
  .tier-pick :global(svg) {
    opacity: 0;
    color: var(--mist);
  }
  .tier-pick:hover {
    background: var(--glass);
  }
  .tier-pick:hover :global(svg),
  .tier-pick:focus-within :global(svg) {
    opacity: 1;
  }
  .tier-pick:focus-within {
    outline: 2px solid var(--porcelain);
    outline-offset: 0;
  }
  .tier-pick select {
    position: absolute;
    inset: 0;
    width: 100%;
    opacity: 0;
    cursor: pointer;
    appearance: none;
  }
  .trackers .row-actions {
    padding-inline-end: 0;
    text-align: end;
  }
  .trackers .row-actions .icon-btn {
    width: 28px;
    height: 28px;
  }
  .trackers .row-actions .btn {
    min-height: 28px;
    padding-block: 3px;
  }
  .trackers td {
    vertical-align: top;
  }
  .trackers th {
    white-space: nowrap;
  }
  /* Figures side by side: room between one column's end and the next one's. */
  .trackers :is(th, td).num {
    padding-inline-start: 12px;
  }
  .trackers td:not(.address, .row-actions, .tier) {
    padding-top: 9px;
  }
  .trackers td.tier {
    padding-top: 6px;
  }

  table {
    width: 100%;
    border-collapse: collapse;
  }
  th {
    text-align: start;
    font-weight: 500;
    font-size: var(--t-xs);
    color: var(--mist);
    padding: 0 10px 6px 0;
  }
  td {
    padding: 6px 10px 6px 0;
    border-top: 1px solid var(--hairline);
    white-space: nowrap;
  }
  .num {
    text-align: end;
    padding-inline-end: 0;
  }
  .empty {
    margin: 12px 0 0;
    color: var(--mist);
  }

  @media (max-width: 720px) {
    /* The whole screen: a sheet with nothing left around it to float over. */
    .details {
      border-radius: 0;
      box-shadow: none;
      background: var(--glass-sheet);
      padding-top: var(--safe-top);
    }
    header {
      padding-inline-start: 6px;
      flex-wrap: wrap;
    }
    .back {
      display: inline-grid;
    }
    .close {
      display: none;
    }
    /* The name gets the first line to itself; what can be done with the torrent, the second. */
    h2 {
      flex-basis: calc(100% - 50px);
    }
    .actions {
      flex-basis: 100%;
      padding-inline-start: 8px;
    }
    .tabs {
      overflow-x: auto;
      scrollbar-width: none;
    }
    /* Too narrow for a name and a priority side by side: the priority goes under the
       name, and the row keeps the name, the size and what can be done. */
    .files {
      --cells: 76px auto;
    }
    .files .dim {
      display: none;
    }
    .files .order {
      grid-row: 2;
      grid-column: 1 / -1;
      justify-content: flex-start;
      margin: -6px 0 6px 48px;
    }
    .files .order:empty {
      display: none;
    }
    table th:nth-child(3),
    table td:nth-child(3) {
      display: none;
    }
  }
</style>
