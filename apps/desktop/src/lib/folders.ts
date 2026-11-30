// Choosing a folder: the system's own picker on a computer; on a phone, which has none the
// engine can use, a choice among the places the app may write to (FolderChooser.svelte).
import { mount, unmount } from "svelte";
import FolderChooser from "./FolderChooser.svelte";

export const onPhone = typeof navigator !== "undefined" && /Android|iPhone|iPad/.test(navigator.userAgent);

/** A folder chosen by the person, or null when they thought better of it. */
export async function chooseFolder(title: string, current?: string | null): Promise<string | null> {
  if (!onPhone) {
    const { open } = await import("@tauri-apps/plugin-dialog");
    const path = await open({ directory: true, title, defaultPath: current ?? undefined });
    return typeof path === "string" ? path : null;
  }
  return new Promise((resolve) => {
    const chooser = mount(FolderChooser, {
      target: document.body,
      props: {
        title,
        current,
        ondone: (folder: string | null) => {
          void unmount(chooser);
          resolve(folder);
        },
      },
    });
  });
}
