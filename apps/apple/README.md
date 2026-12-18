# BitSpring Torrent for Mac, native

The Mac app in SwiftUI over the same Rust engine the Tauri app runs. The design it follows is in
`design/canvas/project` (a Design canvas: Transfers, Add a torrent, Speed limits, and the other screens).

- `../../crates/door`: the C door into the engine (`bitspring_torrent.h`): `bst_start`,
  `bst_invoke(command, args JSON)`, `bst_free`, `bst_shutdown`. The commands are the Tauri app's,
  by the same names and with the same answers (`src/commands.rs`).
- `TorrentKit`: a Swift package. `TorrentCore` holds the engine's types, the calls, the window's
  model, numbers and words (the web interface's `locales/*.json`, read at runtime) and a stand-in
  engine; `TorrentUI` the window.
- `macOS`: the app target, and `project.yml`, from which xcodegen writes the Xcode project.

## Building

```bash
crates/door/build.sh --debug --host-only   # the engine as TorrentCore.xcframework
cd apps/apple && xcodegen                   # BitSpringTorrent.xcodeproj
xcodebuild -project BitSpringTorrent.xcodeproj -scheme BitSpringTorrent -configuration Debug -derivedDataPath ../../target/xcode build
```

`build.sh` without `--host-only` makes an arm64 + x86_64 library; without `--debug`, an optimised
one. A Release build has the Tauri app's identifier (`dev.bitspring.torrent`), so it uses the same
settings and torrents (`~/Library/Application Support/dev.bitspring.torrent`) and claims magnet
links and .torrent files. A Debug build (`BitSpring Torrent N`, `dev.local.torrent.native`) keeps a
state of its own and claims neither.

## Launch arguments

- `-demo YES`: the stand-in engine with the design's torrents; no network, no files.
- `-state DIR -downloads DIR`: the engine's state and the first download folder somewhere else.
- `-AppleLanguages "(ru)"`: the window in another language.
- For screenshots: `-windowSize 1040x660`, `-select <start of a name>`, `-show add|type|limits|remove|settings|create|creating|made`,
  `-add <magnet link>` (with `-commit YES`, added as soon as it is described).
  `-settingsTab general|folders|network|privacy` picks the Settings window's tab; `-tab files|peers|trackers|speed|info`
  the torrent card's; `-show feeds|rule|tabs` opens the Feeds screen, a rule's sheet, or walks the filters.
- The list: `-sortKey name|size|progress|down|up|eta` with `-sortDescending YES|NO` sorts it (both kept
  from the last run otherwise); `-columns '{map = 200; down = 90;}'` gives columns the widths they
  would have been dragged to. `-show categories` opens the categories and tags, narrowed to Films and
  the first tag.
- A feed: `-feed <address>` adds it and shows the Feeds screen.
- Making a torrent: `-create <file or folder>`, with `-piece <bytes>` and `-saveTo <file.torrent>`; with
  `-commit YES` it is made as soon as it is measured.
- The interface's language is the system's unless one is picked in Settings › General (kept as
  the `language` default).

## Tests

```bash
cargo test -p torrent-door
cd apps/apple/TorrentKit && swift test
```

`BST_ENGINE_STATE=<an empty folder> swift test` also runs the Settings window's changes through the
real engine and reads them back from its `settings.json` in that folder.
