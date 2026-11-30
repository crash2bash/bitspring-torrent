<script lang="ts">
  // When the clock switches to the second set of speed limits: stretches of the day, each
  // on the days of the week it is lit for. A stretch that ends before it begins ends the
  // next morning, and says so.
  import type { Schedule } from "./api";
  import Icon from "./Icon.svelte";
  import { i18n, t } from "./i18n.svelte";
  import { clock, fromTime, toTime, weekdays, workingHours } from "./schedule";

  let { schedule = $bindable() }: { schedule: Schedule } = $props();

  const days = $derived(weekdays(i18n.locale));

  function toggle(on: boolean) {
    schedule.on = on;
    // Followed with nothing to follow, it would never switch: it starts with a stretch.
    if (on && schedule.spans.length === 0) schedule.spans = [workingHours()];
  }

  /** A time typed or picked. What is not a time is not taken: the field shows the old one. */
  function setTime(index: number, end: "from" | "to", field: HTMLInputElement) {
    const minutes = fromTime(field.value);
    if (minutes == null) field.value = toTime(schedule.spans[index][end]);
    else schedule.spans[index][end] = minutes;
  }

  function add() {
    // After the last one, for as long: most often the next thing wanted.
    const last = schedule.spans.at(-1);
    schedule.spans = [...schedule.spans, last ? { ...last, days: [...last.days] } : workingHours()];
  }

  /** What a stretch needs said about it; nothing when it is as it reads. */
  function remark(index: number): string {
    const s = schedule.spans[index];
    if (!s.days.some(Boolean)) return t("schedule.noDays");
    if (s.from === s.to) return t("schedule.allDay", { time: clock(i18n.locale, s.from) });
    return s.to < s.from ? t("schedule.nextDay", { time: clock(i18n.locale, s.to) }) : "";
  }
</script>

<label class="follow">
  <input type="checkbox" checked={schedule.on} onchange={(e) => toggle(e.currentTarget.checked)} />
  <span>{t("schedule.on")}<small>{t("schedule.hint")}</small></span>
</label>

{#if schedule.on}
  <ul class="spans">
    {#each schedule.spans as span, index (index)}
      {@const said = remark(index)}
      <li>
        <div class="times figures">
          <input class="field" type="time" aria-label={t("schedule.from")} value={toTime(span.from)} onchange={(e) => setTime(index, "from", e.currentTarget)} />
          <span aria-hidden="true">–</span>
          <input class="field" type="time" aria-label={t("schedule.to")} value={toTime(span.to)} onchange={(e) => setTime(index, "to", e.currentTarget)} />
        </div>
        <div class="days" role="group" aria-label={t("schedule.days")}>
          {#each days as day, d (d)}
            <button type="button" class:on={span.days[d]} aria-pressed={span.days[d]} aria-label={day.long} title={day.long} onclick={() => (span.days[d] = !span.days[d])}>{day.short}</button>
          {/each}
        </div>
        <button type="button" class="icon-btn" aria-label={t("schedule.remove")} title={t("schedule.remove")} onclick={() => (schedule.spans = schedule.spans.filter((_, i) => i !== index))}>
          <Icon name="close" size={16} />
        </button>
        {#if said}<p class="remark" class:warn={!span.days.some(Boolean)}>{said}</p>{/if}
      </li>
    {/each}
  </ul>
  <button type="button" class="btn add" onclick={add}><Icon name="plus" size={16} />{t("schedule.add")}</button>
{/if}

<style>
  .follow {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    padding: 6px 0;
    cursor: pointer;
  }
  .follow input {
    accent-color: var(--porcelain);
    width: 16px;
    height: 16px;
    margin-top: 3px;
    flex: none;
  }
  .follow small {
    display: block;
    max-width: 58ch;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .spans {
    display: grid;
    gap: 8px;
    margin: 8px 0 10px;
    padding: 0;
    list-style: none;
  }
  .spans li {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: center;
    gap: 6px 12px;
    padding: 8px 8px 8px 10px;
    border-radius: var(--r-md, 10px);
    background: var(--well);
  }
  .times {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--mist);
  }
  .times .field {
    width: 7.4em;
    padding-inline: 8px;
  }
  /* The days: seven cells of a week, lit for the ones the stretch begins on. */
  .days {
    display: flex;
    gap: 3px;
    justify-self: end;
  }
  .days button {
    min-width: 34px;
    padding: 4px 6px;
    border-radius: 6px;
    color: var(--mist);
    font-size: var(--t-sm);
    background: color-mix(in srgb, var(--porcelain) 7%, transparent);
  }
  .days button:hover {
    color: var(--porcelain);
  }
  .days button.on {
    color: var(--porcelain);
    background: var(--glass-on);
    box-shadow: var(--rim);
  }
  .remark {
    grid-column: 1 / -1;
    margin: 0;
    color: var(--mist);
    font-size: var(--t-sm);
  }
  .remark.warn {
    color: var(--alarm);
  }
  .add {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  @media (max-width: 560px) {
    .spans li {
      grid-template-columns: minmax(0, 1fr) auto;
    }
    .days {
      grid-column: 1 / -1;
      grid-row: 2;
      justify-self: start;
      flex-wrap: wrap;
    }
  }
</style>
