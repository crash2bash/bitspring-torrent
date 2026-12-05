#!/bin/sh
# Rebuilds every app icon from make-icon.swift (macOS: needs swift, sips and npx tauri).
#   sh apps/desktop/src-tauri/icons/source/build-icons.sh
set -eu

SOURCE=$(cd "$(dirname "$0")" && pwd)
ICONS=$(dirname "$SOURCE")
TAURI=$(dirname "$ICONS")
DESKTOP=$(dirname "$TAURI")
RES="$TAURI/gen/android/app/src/main/res"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

# 1. The four masters.
swiftc -O "$SOURCE/make-icon.swift" -o "$TMP/make-icon"
for master in mac windows full-bleed android-foreground; do
    "$TMP/make-icon" "$master" "$SOURCE/$master.png"
done

# 2. Tauri's sets, one per framing.
for master in mac windows full-bleed; do
    (cd "$DESKTOP" && npx tauri icon "$SOURCE/$master.png" -o "$TMP/$master" >/dev/null 2>&1)
done

# 3. The desktop PNGs (Linux), in the Mac's framing; the Mac app's and the Windows app's icons
#    (apps/apple, apps/windows), which are not Tauri's.
(cd "$TMP/mac" && cp 32x32.png 64x64.png 128x128.png 128x128@2x.png icon.png "$ICONS/")
cp "$TMP/mac/icon.icns" "$DESKTOP/../apple/macOS/"
cp "$TMP/windows/icon.ico" "$DESKTOP/../windows/BitSpringTorrent/Assets/"

# 4. iPhone, without alpha: the App Store refuses an icon with an alpha channel.
mkdir -p "$ICONS/ios"
for png in "$TMP/full-bleed/ios/"*.png; do
    sips -s format jpeg "$png" --out "$TMP/flat.jpg" >/dev/null
    sips -s format png "$TMP/flat.jpg" --out "$ICONS/ios/$(basename "$png")" >/dev/null
done

# 5. Android, into the icon folder and the generated project (which is what gets built).
for target in "$ICONS/android" "$RES"; do
    [ "$target" = "$RES" ] && [ ! -d "$RES" ] && continue
    for density in mdpi:108 hdpi:162 xhdpi:216 xxhdpi:324 xxxhdpi:432; do
        name=${density%%:*}
        px=${density##*:}
        mkdir -p "$target/mipmap-$name"
        cp "$TMP/full-bleed/android/mipmap-$name/ic_launcher.png" \
            "$TMP/full-bleed/android/mipmap-$name/ic_launcher_round.png" "$target/mipmap-$name/"
        sips -z "$px" "$px" "$SOURCE/android-foreground.png" \
            --out "$target/mipmap-$name/ic_launcher_foreground.png" >/dev/null
    done
    mkdir -p "$target/mipmap-anydpi-v26" "$target/values"
    cp "$TMP/full-bleed/android/mipmap-anydpi-v26/ic_launcher.xml" "$target/mipmap-anydpi-v26/"
    printf '<?xml version="1.0" encoding="utf-8"?>\n<resources>\n  <color name="ic_launcher_background">#1E2C34</color>\n</resources>\n' \
        > "$target/values/ic_launcher_background.xml"
done

echo "icons rebuilt in $ICONS"
