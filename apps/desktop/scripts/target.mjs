// Run by `tauri dev` and `tauri build` (their before-commands) before anything is built. The
// Tauri app is for Linux and Android; the Mac and Windows have apps of their own, over the same
// engine: apps/apple (SwiftUI) and apps/windows (WinUI). `npm run dev` alone, the interface in a
// browser on stand-in data, is not asked about.
const own = { darwin: "apps/apple (see its README)", windows: "apps/windows (build.ps1)" };
const platform = process.env.TAURI_ENV_PLATFORM;
if (platform && own[platform]) {
  console.error(`The Tauri app is not built for ${platform}: the app there is ${own[platform]}.`);
  process.exit(1);
}
