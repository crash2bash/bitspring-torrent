// The interface's languages. A dictionary per language in ./locales; English is the fallback
// for a key a translation lacks.

type Dict = Record<string, string>;

const DICTS: Record<string, Dict> = Object.fromEntries(
  Object.entries(import.meta.glob<Dict>("./locales/*.json", { eager: true, import: "default" })).map(([path, d]) => [
    path.replace(/^.*\/|\.json$/g, ""),
    d,
  ]),
);

/** Code, and the name in its own language for the picker. */
export const LOCALES: { code: string; name: string }[] = [
  { code: "en", name: "English" },
  { code: "ru", name: "Русский" },
];

const PREF_KEY = "language";

function loadPref(): string {
  try {
    const v = localStorage.getItem(PREF_KEY);
    return v && LOCALES.some((l) => l.code === v) ? v : "auto";
  } catch {
    return "auto";
  }
}

/** First of the user's languages that we have, else English. */
function pick(tags: readonly string[]): string {
  for (const tag of tags) {
    const lang = tag.toLowerCase().split(/[-_]/)[0];
    if (LOCALES.some((l) => l.code === lang)) return lang;
  }
  return "en";
}

const state = $state({
  /** "auto" (follow the OS) or a locale code. */
  pref: loadPref(),
  system: pick(typeof navigator !== "undefined" ? navigator.languages : []),
});

export const i18n = {
  get locale(): string {
    return state.pref === "auto" ? state.system : state.pref;
  },
  get pref(): string {
    return state.pref;
  },
  /** The language the system asks for, of those there are. */
  get system(): string {
    return state.system;
  },
  set pref(v: string) {
    state.pref = v;
    try {
      localStorage.setItem(PREF_KEY, v);
    } catch {}
    if (typeof document !== "undefined") document.documentElement.lang = i18n.locale;
  },
};

/** The OS's own language list, from the backend, which knows it better than the web view. */
export function setSystemLanguages(tags: readonly string[]) {
  if (tags.length) state.system = pick(tags);
  if (typeof document !== "undefined") document.documentElement.lang = i18n.locale;
}

/** The text for `key`, with `{name}` places filled from `params`. */
export function t(key: string, params?: Record<string, string | number>): string {
  let s = DICTS[i18n.locale]?.[key] ?? DICTS.en[key] ?? key;
  if (params) for (const [k, v] of Object.entries(params)) s = s.replaceAll(`{${k}}`, String(v));
  return s;
}

/** "1 file", "3 files": `key.one` / `key.few` / `key.many` / `key.other` by the language's rules. */
export function plural(key: string, n: number): string {
  const form = new Intl.PluralRules(i18n.locale).select(n);
  const dict = DICTS[i18n.locale] ?? DICTS.en;
  const s = dict[`${key}.${form}`] ?? dict[`${key}.other`] ?? DICTS.en[`${key}.other`] ?? key;
  return s.replaceAll("{n}", new Intl.NumberFormat(i18n.locale).format(n));
}
