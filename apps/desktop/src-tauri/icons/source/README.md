# BitSpring Torrent icon sources

The mark belongs to the BitSpring family: the same slate tile and thin gold line as the audio
player (a winding disc) and BitSpring Video (a winding play triangle). Here the line draws
download arrows nested inside one another, each smaller than the last, closing in on the tip.

`make-icon.swift` draws it (macOS, no dependencies) and writes four 1024 × 1024 masters:

- `mac.png`: Apple's macOS grid (824 px rounded square on 1024, soft shadow).
- `windows.png`: the same tile with tight margins, no shadow.
- `full-bleed.png`: square, no corners, the mark a little larger.
- `android-foreground.png`: the mark alone on transparent, its outer arrow's corners inside the
  adaptive icon's safe circle. The launcher paints `ic_launcher_background` (#1E2C34, the middle
  of the tile's gradient) behind it.

To regenerate every icon after changing `make-icon.swift`, run `sh build-icons.sh` (from anywhere;
macOS, needs swift, sips and npx tauri). It:

1. draws the four masters;
2. runs `tauri icon` on the mac, windows and full-bleed masters, then takes 32x32, 64x64, 128x128,
   128x128@2x and icon.png (Linux) from the Mac set, and its icon.icns into `apps/apple/macOS`
   for the native Mac app; icon.ico from the Windows set (into
   `apps/windows/BitSpringTorrent/Assets`, for the native Windows app); the Android ic_launcher
   and ic_launcher_round PNGs, and the iPhone AppIcon PNGs from the full-bleed set;
3. re-encodes the iPhone PNGs without alpha (the App Store refuses an icon with an alpha channel);
4. resizes android-foreground.png to 108/162/216/324/432 px as `ic_launcher_foreground.png`;
5. puts the Android files both in `src-tauri/icons/android` and in
   `src-tauri/gen/android/app/src/main/res` (the generated project is what gets built), together
   with `mipmap-anydpi-v26/ic_launcher.xml` and `values/ic_launcher_background.xml`.
