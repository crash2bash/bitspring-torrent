// Tauri has no Node.js server for SSR: adapter-static with a fallback to index.html puts the
// site in SPA mode (https://v2.tauri.app/start/frontend/sveltekit/).
import { api, inTauri } from "$lib/api";
import { setSystemLanguages } from "$lib/i18n.svelte";

export const ssr = false;

// Ask the OS for its language before the first paint, so the UI doesn't flash in English.
export async function load() {
  if (!inTauri) return;
  try {
    setSystemLanguages(await api.systemLocales());
  } catch {
    // navigator.languages stays in charge
  }
}
