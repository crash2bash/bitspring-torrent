# BitSpring Torrent for Windows

The native Windows app: WinUI 3 over the engine's C door (`crates/door`, built as
`bitspring_torrent.dll`), as the Mac's SwiftUI app is over the same door. It replaces the Tauri
app on Windows. Its design is `design/canvas` (published as a canvas; the main screen is the
WinUI board on the "WinUI vs Rust" page, the screens after it on "Windows screens").

- `BitSpringTorrent.Core`: everything but the window, plain .NET 10, ready for Native AOT. The
  engine's types and JSON, the door (`Engine.cs`), the window's model (`AppModel.cs`), words
  and numbers, and a stand-in engine with the design's torrents (`DemoBackend.cs`).
- `BitSpringTorrent.Core.Tests`: its tests, against the real engine through the door.
- `BitSpringTorrent`: the WinUI app.
- `ci/shoot.ps1`: starts the app, photographs and measures it (used by CI).
- `compare/`: the two prototypes the stack was chosen with (to be removed).

## Building on Windows

Needs [Rust](https://rustup.rs) (MSVC toolchain), the .NET 10 SDK, and for Native AOT Visual
Studio's "Desktop development with C++".

```powershell
apps\windows\build.ps1 -Run -Demo   # Native AOT into target\windows\BitSpring Torrent, started on sample data
apps\windows\build.ps1 -Run         # the same on your own torrents
apps\windows\build.ps1 -Quick       # the usual build, quicker while working on it
```

The app keeps the Tauri app's state (`%APPDATA%\dev.bitspring.torrent`), so its settings and
torrents carry over; close the Tauri app first. Only one runs per session: a later start (a
magnet link clicked in a browser) hands its links to the one running.

Options for trying things out: `--demo` (the design's torrents, no engine), `--state DIR
--downloads DIR` (the real engine on folders of its own), `--lang ru`, `--select NAME`,
`--filter seeding`, `--show peers|trackers|info`, `--size 1000x700`, `--log FILE` (what it did,
and the time to its first frame).

## On a Mac

The Core and its tests build and run here, against the engine's dylib:

```sh
cargo build -p torrent-door
dotnet test apps/windows/BitSpringTorrent.Core.Tests
```

The WinUI app does not: its XAML compiler runs only on Windows. `.github/workflows/windows.yml`
builds it, runs the tests against the DLL, starts it, photographs it and measures it (the usual
build and the Native AOT one) on every push.
