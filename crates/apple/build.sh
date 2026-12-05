#!/usr/bin/env bash
# Build libbitspring_torrent_apple.a for the Mac and wrap it as TorrentCore.xcframework, the
# binary target of the Swift package apps/apple/TorrentKit.
#
#   crates/apple/build.sh [--debug] [--host-only]
#
#   --debug      the dev profile: much quicker to build (dependencies are optimised anyway,
#                see the root Cargo.toml, so the engine keeps up with a fast swarm).
#   --host-only  only this Mac's own architecture, for quick work; otherwise arm64 and x86_64
#                joined with lipo.
#
# Written to apps/apple/TorrentKit/Frameworks/TorrentCore.xcframework (git ignores it). Needs
# Xcode and the Rust targets aarch64-apple-darwin and x86_64-apple-darwin.
set -euo pipefail

profile=release
profile_args=(--release)
host_only=0
for arg in "$@"; do
  case "$arg" in
    --debug) profile=debug profile_args=() ;;
    --host-only) host_only=1 ;;
    *) echo "usage: $0 [--debug] [--host-only]" >&2; exit 2 ;;
  esac
done

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
out="$root/apps/apple/TorrentKit/Frameworks/TorrentCore.xcframework"
work="$target_dir/torrent-apple"

build() {
  echo "== $1 ($profile)" >&2
  # The oldest system the app runs on (the Swift package's platform): objects built for it,
  # so the linker doesn't warn about objects newer than the app.
  env MACOSX_DEPLOYMENT_TARGET=15.0 \
    cargo build --manifest-path "$root/Cargo.toml" -p torrent-apple --target "$1" ${profile_args[@]+"${profile_args[@]}"}
}

lib() {
  echo "$target_dir/$1/$profile/libbitspring_torrent_apple.a"
}

rm -rf "$work"
headers="$work/Headers"
mkdir -p "$headers/TorrentFFI"
cp "$here/include/bitspring_torrent.h" "$here/include/module.modulemap" "$headers/TorrentFFI/"

if [ "$host_only" = 1 ]; then
  case "$(uname -m)" in
    arm64) host=aarch64-apple-darwin ;;
    x86_64) host=x86_64-apple-darwin ;;
    *) echo "not a Mac: $(uname -m)" >&2; exit 1 ;;
  esac
  build "$host"
  library="$(lib "$host")"
else
  build aarch64-apple-darwin
  build x86_64-apple-darwin
  mkdir -p "$work/macos"
  library="$work/macos/libbitspring_torrent_apple.a"
  lipo -create "$(lib aarch64-apple-darwin)" "$(lib x86_64-apple-darwin)" -output "$library"
fi

rm -rf "$out"
mkdir -p "$(dirname "$out")"
xcodebuild -create-xcframework -library "$library" -headers "$headers" -output "$out" >&2
echo "$out"
