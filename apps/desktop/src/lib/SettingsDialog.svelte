<script lang="ts">
  import { open } from "@tauri-apps/plugin-dialog";
  import { chooseFolder as pick, onPhone } from "./folders";
  import { api, inTauri, message, type Category, type SessionSummary, type Settings } from "./api";
  import { i18n, LOCALES, plural, t } from "./i18n.svelte";
  import Combo from "./Combo.svelte";
  import Icon from "./Icon.svelte";
  import ScheduleEditor from "./ScheduleEditor.svelte";
  import SpeedScale from "./SpeedScale.svelte";
  import { slide } from "./slide";
  import { typed } from "./format";

  let {
    onclose,
    onsaved,
    session,
    categories = [],
    mobile = false,
  }: {
    /** The categories there are, for what a watched folder's torrents are put in. */
    categories?: Category[];
    onclose: () => void;
    onsaved: (restart: boolean) => void;
    /** The speeds right now, shown on the scales the limits are set on. */
    session?: SessionSummary;
    mobile?: boolean;
  } = $props();

  type Section = "general" | "speed" | "seeding" | "network" | "privacy";
  const SECTIONS: { id: Section; label: string }[] = [
    { id: "general", label: "settings.general" },
    { id: "speed", label: "settings.speedTab" },
    { id: "seeding", label: "settings.seeding" },
    { id: "network", label: "settings.network" },
    { id: "privacy", label: "settings.privacy" },
  ];
  let section = $state<Section>("general");

  let s = $state<Settings | null>(null);
  // The settings as the engine had them when the dialog opened: only what differs from
  // them is said when it is saved, and the rest stays as the engine has it by then.
  let loaded = $state.raw<Settings | null>(null);
  let restartPending = $state(false);
  let error = $state("");
  let saving = $state(false);
  // An empty field is "by itself": as many peers as the engine sees fit, all torrents at once.
  let peers = $state("");
  let active = $state("");
  // And an empty limit of seeding is no limit.
  let seedRatio = $state("");
  let seedMinutes = $state("");
  let seedIdle = $state("");
  // And as many as there are seed at once and run at once, with as many peers as the engine
  // sees fit.
  let activeUploads = $state("");
  let activeTorrents = $state("");
  let connections = $state("");
  let uploadSlots = $state("");
  let uploadSlotsAll = $state("");
  // How trackers are asked: as everything else, from here, or through a proxy of their
  // own, with its address.
  let trackersVia = $state<"same" | "direct" | "own">("same");
  let trackersProxy = $state("");
  let dscp = $state("");
  // Lists typed a line under another: the trackers every new torrent is given (an empty
  // line before the next tier), and the names of files that are not fetched unasked.
  let trackersForNew = $state("");
  let skippedNames = $state("");
  // What a slow torrent is, in KiB/s and seconds, while those are counted at all.
  let slowOn = $state(false);
  let slowDownload = $state("2");
  let slowUpload = $state("2");
  let slowSecs = $state("60");
  // An address to keep out, as it is being typed, and what the engine said of the last.
  let toBan = $state("");
  let banError = $state("");

  /** Writing far into a file set aside waits for zeros only there. */
  const onWindows = typeof navigator !== "undefined" && /Windows/.test(navigator.userAgent);
  // Windows takes the asking and marks nothing without a policy of its own: said there.
  const dscpHint = $derived(`${t("settings.dscpHint")}${onWindows ? ` ${t("settings.dscpWindows")}` : ""}`);

  const number = (n: number) => new Intl.NumberFormat(i18n.locale, { maximumFractionDigits: 2 }).format(n);

  const count = (v: string, most: number) => {
    const n = Number.parseInt(v, 10);
    return Number.isFinite(n) && n > 0 ? Math.min(n, most) : null;
  };

  api
    .getSettings()
    .then((view) => {
      s = view.settings;
      loaded = structuredClone(view.settings);
      restartPending = view.restart_pending;
      activeUploads = view.settings.active_uploads ? String(view.settings.active_uploads) : "";
      activeTorrents = view.settings.active_torrents ? String(view.settings.active_torrents) : "";
      connections = view.settings.connections ? String(view.settings.connections) : "";
      uploadSlots = view.settings.upload_slots ? String(view.settings.upload_slots) : "";
      uploadSlotsAll = view.settings.upload_slots_all ? String(view.settings.upload_slots_all) : "";
      const theirs = view.settings.proxy_trackers?.trim() ?? "";
      trackersVia = theirs === "" ? "same" : theirs === "direct" ? "direct" : "own";
      trackersProxy = trackersVia === "own" ? theirs : "";
      dscp = view.settings.dscp == null ? "" : String(view.settings.dscp);
      trackersForNew = (view.settings.trackers_for_new ?? []).join("\n");
      skippedNames = (view.settings.skipped_names ?? []).join("\n");
      seedIdle = view.settings.seed_idle_minutes ? String(view.settings.seed_idle_minutes) : "";
      if (view.settings.slow) {
        slowOn = true;
        slowDownload = number(view.settings.slow.download / 1024);
        slowUpload = number(view.settings.slow.upload / 1024);
        slowSecs = String(view.settings.slow.secs);
      }
      peers = view.settings.peers_per_torrent ? String(view.settings.peers_per_torrent) : "";
      active = view.settings.active_downloads ? String(view.settings.active_downloads) : "";
      seedRatio = view.settings.seed_ratio ? new Intl.NumberFormat(i18n.locale, { maximumFractionDigits: 2 }).format(view.settings.seed_ratio) : "";
      seedMinutes = view.settings.seed_minutes ? String(view.settings.seed_minutes) : "";
    })
    .catch((e) => (error = message(e)));

  async function chooseFolder() {
    if ((!inTauri && !onPhone) || !s) return;
    const path = await pick(t("settings.choose"), s.download_folder);
    if (path) s.download_folder = path;
  }

  /** A folder to watch: chosen, or typed where there is no chooser. */
  let typedWatch = $state("");
  async function watchFolder() {
    if (!s) return;
    const path = inTauri || onPhone ? await pick(t("watch.choose")) : typedWatch.trim();
    if (typeof path !== "string" || !path || s.watch.some((w) => w.folder === path)) return;
    s.watch = [...s.watch, { folder: path, category: null }];
    typedWatch = "";
  }

  async function chooseIpFilter() {
    if (!inTauri || !s) return;
    const path = await open({ multiple: false });
    if (typeof path === "string") s.ip_filter = path;
  }

  /** Those kept out by hand are named where they are seen, not saved with the rest: the
      engine is told at once, and says who is kept out after. */
  async function keepOut(command: "ban" | "unban", addresses: string[]) {
    if (!s || addresses.length === 0) return;
    banError = "";
    try {
      await api[command](addresses);
      if (command === "ban") toBan = "";
    } catch (e) {
      banError = message(e);
    }
    try {
      const { banned } = (await api.getSettings()).settings;
      s.banned = banned;
      if (loaded) loaded = { ...loaded, banned: [...banned] };
    } catch (e) {
      banError ||= message(e);
    }
  }

  const ban = () => keepOut("ban", toBan.split(",").map((a) => a.trim()).filter(Boolean));

  /** A speed typed in KiB/s, as bytes; zero for nothing that is a number. */
  /** What was typed a line under another, as a list: each line without the spaces around
      it and none of the empty ones, unless they are kept: then one empty line stays between
      two that are not (the tiers of trackers). */
  function lines(text: string, kept = false): string[] {
    const list: string[] = [];
    for (const line of text.split(/\r?\n/).map((l) => l.trim())) {
      if (line) list.push(line);
      else if (kept && list.length > 0 && list[list.length - 1] !== "") list.push("");
    }
    if (list[list.length - 1] === "") list.pop();
    return list;
  }

  const kib = (text: string) => Math.round((typed(text) ?? 0) * 1024);

  async function choosePlayer() {
    if (!inTauri || !s) return;
    const path = await open({ multiple: false });
    if (typeof path === "string") s.video_player = path;
  }

  async function save() {
    if (!s) return;
    const port = Number(s.listen_port);
    if (!Number.isInteger(port) || port < 1024 || port > 65535) {
      // Said where the port is, not on a page that does not show it.
      section = "network";
      error = t("settings.badPort");
      return;
    }
    saving = true;
    error = "";
    try {
      const now: Settings = {
        // As plain data: the schedule is a list inside, which is not copied by spreading.
        ...$state.snapshot(s),
        listen_port: port,
        active_downloads: count(active, 99),
        active_uploads: count(activeUploads, 99),
        active_torrents: count(activeTorrents, 999),
        slow: slowOn ? { download: kib(slowDownload), upload: kib(slowUpload), secs: count(slowSecs, 86_400) ?? 60 } : null,
        seed_ratio: typed(seedRatio),
        seed_minutes: count(seedMinutes, 5_000_000),
        seed_idle_minutes: count(seedIdle, 5_000_000),
        peers_per_torrent: count(peers, 10_000),
        connections: count(connections, 100_000),
        upload_slots: count(uploadSlots, 1000),
        upload_slots_all: count(uploadSlotsAll, 100_000),
        dscp: /^\d+$/.test(dscp.trim()) ? Math.min(Number(dscp.trim()), 63) : null,
        trackers_for_new: lines(trackersForNew, true),
        skipped_names: lines(skippedNames),
        proxy: s.proxy?.trim() ? s.proxy.trim() : null,
        // Their own proxy chosen and no address typed: as everything else.
        proxy_trackers: trackersVia === "direct" ? "direct" : trackersVia === "own" && trackersProxy.trim() ? trackersProxy.trim() : null,
        network: s.network?.trim() ? s.network.trim() : null,
        ip_filter: s.ip_filter?.trim() ? s.ip_filter.trim() : null,
        video_player: s.video_player?.trim() ? s.video_player.trim() : null,
      };
      // Only what was changed here: a setting this dialog did not touch (or does not know
      // of) is not put back as it was when the dialog opened.
      const was = loaded as Settings;
      const changed = Object.fromEntries(Object.entries(now).filter(([name, value]) => JSON.stringify(value) !== JSON.stringify(was[name as keyof Settings])));
      const restart = await api.updateSettings(changed);
      onsaved(restart);
    } catch (e) {
      error = message(e);
    } finally {
      saving = false;
    }
  }

  function ontabkey(e: KeyboardEvent) {
    const by = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
    if (!by) return;
    e.preventDefault();
    const at = SECTIONS.findIndex((x) => x.id === section);
    section = SECTIONS[(at + by + SECTIONS.length) % SECTIONS.length].id;
    const tabs = e.currentTarget as HTMLElement;
    queueMicrotask(() => tabs.querySelector<HTMLElement>('[aria-selected="true"]')?.focus());
  }
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && onclose()} />

<div class="scrim" role="presentation" onclick={(e) => e.target === e.currentTarget && onclose()}>
  <div class="dialog settings" role="dialog" aria-modal="true" aria-labelledby="settings-title">
    <header>
      <h2 id="settings-title">{t("settings.title")}</h2>
      <button class="icon-btn" onclick={onclose} aria-label={t("common.close")}><Icon name="close" /></button>
    </header>
    <div class="sections" role="tablist" tabindex="-1" use:slide aria-label={t("settings.sections")} onkeydown={ontabkey}>
      {#each SECTIONS as item (item.id)}
        <button role="tab" id="settings-tab-{item.id}" aria-selected={section === item.id} tabindex={section === item.id ? 0 : -1} class:on={section === item.id} onclick={() => (section = item.id)}>
          {t(item.label)}
        </button>
      {/each}
    </div>
    <div class="body" role="tabpanel" aria-labelledby="settings-tab-{section}">
      {#if s}
        {#if section === "general"}
          <h3>{t("settings.downloads")}</h3>
          <div class="row">
            <label for="set-folder">{t("settings.folder")}</label>
            <div class="with-button">
              <input id="set-folder" class="field" bind:value={s.download_folder} spellcheck="false" />
              {#if inTauri || onPhone}<button class="btn" onclick={chooseFolder}>{t("settings.choose")}</button>{/if}
            </div>
          </div>
          <div class="row">
            <label for="set-skipped">{t("settings.skippedNames")}</label>
            <textarea id="set-skipped" class="field" rows="3" bind:value={skippedNames} placeholder={"*.lnk\n*.url\nThumbs.db"} spellcheck="false" autocapitalize="off"></textarea>
            <p class="note after">{t("settings.skippedNamesHint")}</p>
          </div>

          <h3>{t("settings.disk")}</h3>
          <label class="check"
            ><input type="checkbox" bind:checked={s.preallocate} /><span
              >{t("settings.preallocate")}<small>{t("settings.preallocateHint")}{onWindows ? ` ${t("settings.preallocateWindows")}` : ""} {t("settings.afterRestart")}</small></span
            ></label
          >
          <label class="check"
            ><input type="checkbox" bind:checked={s.mark_unfinished} /><span>{t("settings.markUnfinished")}<small>{t("settings.markUnfinishedHint")} {t("settings.afterRestart")}</small></span></label
          >

          {#if !mobile}
            <h3>{t("watch.title")}</h3>
            <p class="note">{t("watch.note")}</p>
            {#if s.watch.length > 0}
              <ul class="watched">
                {#each s.watch as w, index (w.folder)}
                  <li>
                    <span class="path selectable" title={w.folder}>{w.folder}</span>
                    {#if categories.length > 0}
                      <Combo label={t("category.of")} choices={[{ value: "", label: t("category.none") }, ...categories.map((c) => ({ value: c.name, label: c.name }))]} bind:value={() => w.category ?? "", (v) => (s!.watch[index].category = v || null)} />
                    {/if}
                    <button type="button" class="icon-btn" onclick={() => (s!.watch = s!.watch.filter((x) => x.folder !== w.folder))} aria-label={t("watch.remove", { folder: w.folder })} title={t("watch.removeOne")}><Icon name="close" size={16} /></button>
                  </li>
                {/each}
              </ul>
            {/if}
            <div class="with-button">
              {#if !inTauri && !onPhone}<input class="field" bind:value={typedWatch} placeholder={t("watch.choose")} spellcheck="false" />{/if}
              <button type="button" class="btn" onclick={watchFolder}><Icon name="plus" size={16} />{t("watch.add")}</button>
            </div>

            <h3>{t("settings.playing")}</h3>
            <div class="row">
              <label for="set-player">{t("settings.player")}</label>
              <div class="with-button">
                <input id="set-player" class="field" bind:value={s.video_player} placeholder={t("settings.playerAuto")} spellcheck="false" />
                {#if inTauri}<button class="btn" onclick={choosePlayer}>{t("settings.choose")}</button>{/if}
              </div>
            </div>
          {/if}

          <h3>{t("settings.language")}</h3>
          <Combo
            bind:value={i18n.pref}
            label={t("settings.language")}
            choices={[
              { value: "auto", label: t("settings.systemLanguage"), meta: LOCALES.find((l) => l.code === i18n.system)?.name },
              ...LOCALES.map((l) => ({ value: l.code, label: l.name })),
            ]}
          />
        {:else if section === "speed"}
          <h3>{t("settings.speed")}</h3>
          <p class="note">{t("settings.limitsNote")}</p>
          <div class="scales">
            <SpeedScale label={t("limit.down")} tone="have" speed={session?.download_speed ?? 0} bind:limit={s.download_limit} />
            <SpeedScale label={t("limit.up")} tone="give" speed={session?.upload_speed ?? 0} bind:limit={s.upload_limit} />
          </div>
          <p class="note after">{t("settings.shareNote")}</p>

          <h3>{t("settings.second")}</h3>
          <p class="note">{t("settings.secondNote")}</p>
          <div class="scales">
            <SpeedScale label={t("limit.down")} tone="have" speed={session?.download_speed ?? 0} bind:limit={s.alt_download_limit} />
            <SpeedScale label={t("limit.up")} tone="give" speed={session?.upload_speed ?? 0} bind:limit={s.alt_upload_limit} />
          </div>
          <div class="schedule"><ScheduleEditor bind:schedule={s.alt_schedule} /></div>

          <h3>{t("settings.queue")}</h3>
          <div class="row inline">
            <label for="set-active">{t("settings.active")}</label>
            <input id="set-active" class="field figures" inputmode="numeric" bind:value={active} placeholder={t("settings.activeAll")} />
          </div>
          <p class="note">{t("settings.activeHint")}</p>
          <div class="row inline">
            <label for="set-active-uploads">{t("settings.activeUploads")}</label>
            <input id="set-active-uploads" class="field figures" inputmode="numeric" bind:value={activeUploads} placeholder={t("settings.activeAll")} />
          </div>
          <p class="note">{t("settings.activeUploadsHint")}</p>
          <div class="row inline">
            <label for="set-active-torrents">{t("settings.activeTorrents")}</label>
            <input id="set-active-torrents" class="field figures" inputmode="numeric" bind:value={activeTorrents} placeholder={t("seed.noLimit")} />
          </div>
          <p class="note">{t("settings.activeTorrentsHint")}</p>
          <label class="check"><input type="checkbox" bind:checked={slowOn} /><span>{t("settings.slow")}<small>{t("settings.slowHint")}</small></span></label>
          {#if slowOn}
            <div class="row three">
              <div>
                <label for="set-slow-down">{t("settings.slowDownload")}</label>
                <input id="set-slow-down" class="field figures" inputmode="decimal" bind:value={slowDownload} />
              </div>
              <div>
                <label for="set-slow-up">{t("settings.slowUpload")}</label>
                <input id="set-slow-up" class="field figures" inputmode="decimal" bind:value={slowUpload} />
              </div>
              <div>
                <label for="set-slow-secs">{t("settings.slowSecs")}</label>
                <input id="set-slow-secs" class="field figures" inputmode="numeric" bind:value={slowSecs} />
              </div>
            </div>
          {/if}
        {:else if section === "seeding"}
          <h3>{t("settings.seedStop")}</h3>
          <p class="note">{t("settings.seedNote")}</p>
          <div class="row two">
            <div>
              <label for="set-seed-ratio">{t("settings.seedRatio")}</label>
              <input id="set-seed-ratio" class="field figures" inputmode="decimal" bind:value={seedRatio} placeholder={t("seed.noLimit")} />
            </div>
            <div>
              <label for="set-seed-minutes">{t("settings.seedMinutes")}</label>
              <input id="set-seed-minutes" class="field figures" inputmode="numeric" bind:value={seedMinutes} placeholder={t("seed.noLimit")} />
            </div>
          </div>
          <div class="row inline">
            <label for="set-seed-idle">{t("settings.seedIdle")}</label>
            <input id="set-seed-idle" class="field figures" inputmode="numeric" bind:value={seedIdle} placeholder={t("seed.noLimit")} />
          </div>
          <p class="note">{t("settings.seedIdleHint")}</p>
          <p class="note after">{t("settings.seedOwnNote")}</p>

          <h3>{t("settings.seededThen")}</h3>
          <Combo
            bind:value={s.seeded_then}
            label={t("settings.seededThen")}
            choices={(["stop", "remove", "remove_with_files", "super_seed"] as const).map((then) => ({ value: then, label: t(`settings.seededThen.${then}`) }))}
          />
          <!-- Files deleted with nobody asked: said for as long as it is chosen. -->
          {#if s.seeded_then === "remove_with_files"}<p class="warning" role="alert">{t("settings.seededThenWarn")}</p>{/if}
          {#if onPhone}
            <!-- Downloading goes on unseen always; seeding only when asked: it spends the battery and the data on others. -->
            <label class="check"><input type="checkbox" bind:checked={s.seed_in_background} /><span>{t("settings.seedBackground")}<small>{t("settings.seedBackgroundHint")}</small></span></label>
          {/if}
        {:else if section === "privacy"}
          <p class="note lead">{t("settings.encryptionHint")}</p>
          <Combo
            bind:value={s.encryption}
            label={t("settings.encryption")}
            choices={(["preferred", "required", "off"] as const).map((how) => ({ value: how, label: t(`settings.encryption.${how}`) }))}
          />
          <label class="check"><input type="checkbox" bind:checked={s.anonymous} /><span>{t("settings.anonymous")}<small>{t("settings.anonymousHint")}</small></span></label>
          <p class="note after">{t("settings.afterRestart")}</p>

          <h3>{t("settings.keptOutTitle")}</h3>
          <div class="row">
            <label for="set-ip-filter">{t("settings.ipFilter")}</label>
            <div class="with-button">
              <input id="set-ip-filter" class="field" bind:value={s.ip_filter} placeholder={t("settings.ipFilterNone")} spellcheck="false" />
              {#if inTauri}<button class="btn" onclick={chooseIpFilter}>{t("settings.choose")}</button>{/if}
              <!-- The file the engine has, read again: not one only typed here so far. -->
              {#if loaded?.ip_filter && loaded.ip_filter === s.ip_filter}
                <button class="btn" title={t("settings.ipFilterReloadHint")} onclick={() => api.readIpFilterAgain().catch((e) => (error = message(e)))}>{t("settings.ipFilterReload")}</button>
              {/if}
            </div>
          </div>
          <p class="note">{t("settings.ipFilterHint")}</p>
          {#if session?.ip_filter_failed}<p class="warning" role="alert">{t("settings.ipFilterFailed", { why: session.ip_filter_failed })}</p>{/if}
          <p class="note">
            {session?.kept_out ? plural("settings.keptOut", session.kept_out) : t("settings.keptOutNone")}
            {#if session?.ip_filter_lines_unread}{plural("settings.ipFilterUnread", session.ip_filter_lines_unread)}{/if}
          </p>

          <h3>{t("settings.banned")}</h3>
          <p class="note">{t("settings.bannedHint")} {t("settings.keptOutNote")}</p>
          {#if s.banned.length > 0}
            <ul class="watched banned">
              {#each s.banned as address (address)}
                <li>
                  <span class="path selectable figures">{address}</span>
                  <button type="button" class="icon-btn" onclick={() => keepOut("unban", [address])} aria-label={t("settings.unbanOne", { address })} title={t("settings.unban")}><Icon name="close" size={16} /></button>
                </li>
              {/each}
            </ul>
          {:else}
            <p class="note">{t("settings.bannedNone")}</p>
          {/if}
          <div class="with-button">
            <input class="field figures" bind:value={toBan} placeholder="1.2.3.4, 1.2.3.0/24" spellcheck="false" autocapitalize="off" aria-label={t("settings.banned")} onkeydown={(e) => e.key === "Enter" && (e.preventDefault(), void ban())} />
            <button type="button" class="btn" onclick={ban} disabled={!toBan.trim()}>{t("settings.ban")}</button>
          </div>
          {#if banError}<p class="error" role="alert">{banError}</p>{/if}
        {:else}
          <p class="note lead">{restartPending ? t("settings.restartPending") : t("settings.restartNote")}</p>
          <div class="row two">
            <div>
              <label for="set-port">{t("settings.port")}</label>
              <input id="set-port" class="field figures" inputmode="numeric" bind:value={s.listen_port} />
            </div>
            <div>
              <label for="set-peers">{t("settings.peers")}</label>
              <input id="set-peers" class="field figures" inputmode="numeric" bind:value={peers} placeholder={t("settings.auto")} />
            </div>
          </div>
          <div class="row two">
            <div>
              <label for="set-connections" title={t("settings.connectionsHint")}>{t("settings.connections")}</label>
              <input id="set-connections" class="field figures" inputmode="numeric" bind:value={connections} placeholder={t("settings.auto")} title={t("settings.connectionsHint")} />
            </div>
            <div>
              <label for="set-upload-slots" title={t("settings.uploadSlotsHint")}>{t("settings.uploadSlots")}</label>
              <input id="set-upload-slots" class="field figures" inputmode="numeric" bind:value={uploadSlots} placeholder={t("settings.auto")} title={t("settings.uploadSlotsHint")} />
            </div>
          </div>
          <div class="row two">
            <div>
              <label for="set-upload-slots-all" title={t("settings.uploadSlotsAllHint")}>{t("settings.uploadSlotsAll")}</label>
              <input id="set-upload-slots-all" class="field figures" inputmode="numeric" bind:value={uploadSlotsAll} placeholder={t("seed.noLimit")} title={t("settings.uploadSlotsAllHint")} />
            </div>
            <div>
              <label for="set-dscp" title={dscpHint}>{t("settings.dscp")}</label>
              <input id="set-dscp" class="field figures" inputmode="numeric" bind:value={dscp} placeholder={t("settings.dscpNone")} title={dscpHint} />
            </div>
          </div>
          <label class="check"><input type="checkbox" bind:checked={s.upnp} /><span>{t("settings.upnp")}<small>{t("settings.upnpHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.dht} /><span>{t("settings.dht")}<small>{t("settings.dhtHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.local_discovery} /><span>{t("settings.lsd")}<small>{t("settings.lsdHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.local_trackers} /><span>{t("settings.localTrackers")}<small>{t("settings.localTrackersHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.announce_every_tracker} /><span>{t("settings.everyTracker")}<small>{t("settings.everyTrackerHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.announce_every_tier} /><span>{t("settings.everyTier")}<small>{t("settings.everyTierHint")}</small></span></label>
          <div class="row">
            <label for="set-trackers-new">{t("settings.trackersForNew")}</label>
            <textarea id="set-trackers-new" class="field" rows="3" bind:value={trackersForNew} placeholder="udp://tracker.example:6969/announce" spellcheck="false" autocapitalize="off"></textarea>
            <p class="note after">{t("settings.trackersForNewHint")}</p>
          </div>
          <label class="check"><input type="checkbox" bind:checked={s.utp} /><span>{t("settings.utp")}<small>{t("settings.utpHint")}</small></span></label>
          <div class="row">
            <label for="set-proxy" title={t("settings.proxyHint")}>{t("settings.proxy")}</label>
            <input id="set-proxy" class="field" bind:value={s.proxy} placeholder="socks5://host:1080" spellcheck="false" autocapitalize="off" title={t("settings.proxyHint")} />
          </div>
          <div class="row">
            <!-- The box below is named by the same words for those who do not see them. -->
            <span class="label" aria-hidden="true">{t("settings.proxyTrackers")}</span>
            <Combo
              bind:value={trackersVia}
              label={t("settings.proxyTrackers")}
              choices={(["same", "direct", "own"] as const).map((way) => ({ value: way, label: t(`settings.proxyTrackers.${way}`) }))}
            />
            {#if trackersVia === "own"}
              <input class="field theirs" bind:value={trackersProxy} placeholder="socks5://host:1080" spellcheck="false" autocapitalize="off" aria-label={t("settings.proxyTrackersAddress")} title={t("settings.proxyHint")} />
            {/if}
            <p class="note after">{t("settings.proxyTrackersHint")}</p>
          </div>
          <div class="row">
            <label for="set-network" title={t("settings.networkHint")}>{t("settings.network")}</label>
            <input id="set-network" class="field" bind:value={s.network} placeholder="utun4, wg0, Wi-Fi" spellcheck="false" autocapitalize="off" title={t("settings.networkHint")} />
          </div>
        {/if}
      {/if}
      {#if error}<p class="error" role="alert">{error}</p>{/if}
    </div>
    <footer>
      <button class="btn" onclick={onclose}>{t("common.cancel")}</button>
      <button class="btn primary" onclick={save} disabled={!s || saving}>{t("settings.save")}</button>
    </footer>
  </div>
</div>

<style>
  /* One height for every section: the dialog does not jump as they are leafed through. */
  .settings {
    height: min(672px, 100%);
  }
  /* The sections: one control with three positions, like the tabs of a torrent's panel. */
  .sections {
    display: flex;
    align-self: flex-start;
    gap: 2px;
    max-width: calc(100% - 2 * (var(--gutter) - 4px));
    margin: 0 calc(var(--gutter) - 4px) 10px;
    padding: 3px;
    background: var(--well);
    border-radius: var(--r-pill);
    flex: none;
    overflow-x: auto;
    scrollbar-width: none;
  }
  .sections button {
    padding: 4px 14px;
    border-radius: var(--r-pill);
    color: var(--mist);
    font-weight: 500;
    white-space: nowrap;
  }
  .sections button:hover {
    color: var(--porcelain);
  }
  .sections button.on {
    color: var(--porcelain);
    background: var(--glass-on);
    box-shadow: var(--rim);
  }

  h3 {
    margin: 18px 0 10px;
    font-size: var(--t-md);
    font-weight: 600;
  }
  h3:first-child {
    margin-top: 6px;
  }
  .row {
    margin-bottom: 12px;
  }
  textarea.field {
    display: block;
    width: 100%;
    resize: vertical;
    font: inherit;
  }
  .row .note.after {
    margin-bottom: 0;
  }
  .row.two {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
  }
  .row.three {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    align-items: end;
    gap: 12px;
    margin-top: 8px;
  }
  .row .theirs {
    margin-top: 8px;
  }
  .row label,
  .row .label {
    display: block;
    margin-bottom: 4px;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  /* A short figure beside what it counts, not under it. */
  .row.inline {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    margin-bottom: 8px;
  }
  .row.inline label {
    margin: 0;
    color: inherit;
    font-size: inherit;
  }
  .row.inline .field {
    width: 168px;
    text-align: end;
  }
  .with-button {
    display: flex;
    gap: 8px;
  }
  .scales {
    display: grid;
    gap: 8px;
    margin-top: 14px;
  }
  .schedule {
    margin-top: 10px;
  }
  /* The watched folders: each a line, with the category its torrents go to. */
  .watched {
    display: grid;
    gap: 6px;
    margin: 0 0 10px;
    padding: 0;
    list-style: none;
  }
  .watched li {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 180px) auto;
    align-items: center;
    gap: 10px;
    padding: 6px 6px 6px 12px;
    border-radius: var(--r-md, 10px);
    background: var(--well);
  }
  .watched .path {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* Those kept out by hand: an address and the way to let it in again. */
  .watched.banned li {
    grid-template-columns: minmax(0, 1fr) auto;
  }
  /* What is lost for good, or did not work, said where it is chosen. */
  .warning {
    margin: 10px 0 12px;
    padding: 8px 12px;
    border-radius: var(--r-md, 10px);
    color: var(--alarm);
    background: color-mix(in srgb, var(--alarm) 14%, transparent);
    font-size: var(--t-sm);
    max-width: 62ch;
  }
  .with-button .btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    white-space: nowrap;
  }
  .note {
    margin: -4px 0 12px;
    color: var(--mist);
    font-size: var(--t-sm);
    max-width: 62ch;
  }
  .note.lead {
    margin-top: 6px;
  }
  .note.after {
    margin-top: 8px;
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
  .check + .row {
    margin-top: 12px;
  }
  .error {
    margin: 14px 0 0;
    color: var(--alarm);
  }

  @media (max-width: 720px) {
    .settings {
      height: 92%;
    }
  }
</style>
