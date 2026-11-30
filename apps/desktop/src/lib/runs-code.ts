// What "Open" is not offered for: what would run when the system opens it. The backend
// refuses it whatever the page says (src-tauri/src/runs_code.rs, whose test holds the two
// lists to each other); this greys the item out and says why.

/** Kinds of file that run, or have something run, when opened. Lower case, no dot. */
export const RUNS = new Set([
  "app", "action", "appex", "applescript", "bundle", "command", "fileloc", "framework",
  "inetloc", "kext", "mpkg", "pkg", "plugin", "prefpane", "qlgenerator", "saver", "scpt",
  "scptd", "terminal", "tool", "workflow", "xpc", "mobileconfig", "dylib", "application",
  "appref-ms", "bat", "chm", "cmd", "com", "cpl", "exe", "gadget", "hta", "inf", "ins", "isp",
  "jse", "lnk", "msc", "msi", "msix", "msixbundle", "appx", "appxbundle", "msp", "mst", "pif",
  "ps1", "ps1xml", "psc1", "psd1", "psm1", "reg", "scf", "scr", "sct", "shb", "url", "vb",
  "vbe", "vbs", "website", "ws", "wsc", "wsf", "wsh", "library-ms", "settingcontent-ms",
  "appimage", "bash", "csh", "deb", "desktop", "fish", "jar", "js", "ksh", "pl", "py", "pyw",
  "rb", "rpm", "run", "sh", "snap", "zsh",
]);

/** Whether opening this file or folder (a path with `/` between folders) would run something. */
export function runsCode(path: string): boolean {
  const name = path.slice(path.lastIndexOf("/") + 1);
  const dot = name.lastIndexOf(".");
  return dot > 0 && RUNS.has(name.slice(dot + 1).toLowerCase());
}
