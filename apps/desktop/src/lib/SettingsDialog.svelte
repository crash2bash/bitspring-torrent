<script lang="ts">
  import { open } from "@tauri-apps/plugin-dialog";
  import { chooseFolder as pick, onPhone } from "./folders";
  import { api, inTauri, message, type Category, type SessionSummary, type Settings } from "./api";
  import { i18n, LOCALES, t } from "./i18n.svelte";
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

  type Section = "general" | "speed" | "seeding" | "network";
  const SECTIONS: { id: Section; label: string }[] = [
    { id: "general", label: "settings.general" },
    { id: "speed", label: "settings.speedTab" },
    { id: "seeding", label: "settings.seeding" },
    { id: "network", label: "settings.network" },
  ];
  let section = $state<Section>("general");

  let s = $state<Settings | null>(null);
  let restartPending = $state(false);
  let error = $state("");
  let saving = $state(false);
  // An empty field is "by itself": as many peers as the engine sees fit, all torrents at once.
  let peers = $state("");
  let active = $state("");
  // And an empty limit of seeding is no limit.
  let seedRatio = $state("");
  let seedMinutes = $state("");

  const count = (v: string, most: number) => {
    const n = Number.parseInt(v, 10);
    return Number.isFinite(n) && n > 0 ? Math.min(n, most) : null;
  };

  api
    .getSettings()
    .then((view) => {
      s = view.settings;
      restartPending = view.restart_pending;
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
      const restart = await api.updateSettings({
        // As plain data: the schedule is a list inside, which is not copied by spreading.
        ...$state.snapshot(s),
        listen_port: port,
        active_downloads: count(active, 99),
        seed_ratio: typed(seedRatio),
        seed_minutes: count(seedMinutes, 5_000_000),
        peers_per_torrent: count(peers, 10_000),
        proxy: s.proxy?.trim() ? s.proxy.trim() : null,
        network: s.network?.trim() ? s.network.trim() : null,
        video_player: s.video_player?.trim() ? s.video_player.trim() : null,
      });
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
          <p class="note after">{t("settings.seedOwnNote")}</p>
          {#if onPhone}
            <!-- Downloading goes on unseen always; seeding only when asked: it spends the battery and the data on others. -->
            <label class="check"><input type="checkbox" bind:checked={s.seed_in_background} /><span>{t("settings.seedBackground")}<small>{t("settings.seedBackgroundHint")}</small></span></label>
          {/if}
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
          <label class="check"><input type="checkbox" bind:checked={s.upnp} /><span>{t("settings.upnp")}<small>{t("settings.upnpHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.dht} /><span>{t("settings.dht")}<small>{t("settings.dhtHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.local_discovery} /><span>{t("settings.lsd")}<small>{t("settings.lsdHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.local_trackers} /><span>{t("settings.localTrackers")}<small>{t("settings.localTrackersHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.announce_every_tracker} /><span>{t("settings.everyTracker")}<small>{t("settings.everyTrackerHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.announce_every_tier} /><span>{t("settings.everyTier")}<small>{t("settings.everyTierHint")}</small></span></label>
          <label class="check"><input type="checkbox" bind:checked={s.utp} /><span>{t("settings.utp")}<small>{t("settings.utpHint")}</small></span></label>
          <div class="row">
            <label for="set-proxy">{t("settings.proxy")}</label>
            <input id="set-proxy" class="field" bind:value={s.proxy} placeholder="socks5://host:1080" spellcheck="false" />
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
  .row.two {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
  }
  .row label {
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
